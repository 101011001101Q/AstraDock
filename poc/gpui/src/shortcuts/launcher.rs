//! 启动决策层：五类目标的分流、参数引号、740 提权回退与失败归因。
//!
//! # 为什么每条路都必须不同
//!
//! 这五种目标**没有共同的启动 API**。硬要统一到一条路上，代价是把能用的一条也弄坏：
//!
//! | kind | 唯一的启动方式 | 用错了会怎样 |
//! |---|---|---|
//! | Exe | CreateProcessW | 走 shell 会被关联程序劫持、拿不到 pid |
//! | Lnk | ShellExecuteExW | CreateProcessW 无法启动 .lnk（不是 PE 映像），返回 193 |
//! | AppsFolder | IApplicationActivationManager | 没有路径可以 CreateProcess，UWP 的 exe 藏在受 ACL 保护的目录下 |
//! | Url | ShellExecuteExW + open | 自己启动浏览器会绕过用户默认浏览器选择 |
//! | Folder | ShellExecuteExW + explore | — |
//!
//! # 为什么 Exe 刻意不经 shell
//!
//! ShellExecuteExW 对 .exe 也能用，但它会把控制权交给 shell 的关联逻辑。对本项目
//! 只有坏处：拿不到可靠的 pid；用户把 .exe 关联改成别的程序时启动的不是绑定的那
//! 个；AppLocker / SmartScreen / UAC 的提示路径与直接 CreateProcessW 不同。所以
//! .exe 直接 CreateProcessW，lpApplicationName 传**完整路径**—— 这样 Windows 不会
//! 到 PATH / 当前目录里去找同名程序（后者是经典的二进制劫持面）。
//!
//! # 参数拼接是这一层最容易出错的地方
//!
//! CreateProcessW 的 lpCommandLine 是**一整个字符串**，不是 argv 数组。子进程的
//! CRT 再用 CommandLineToArgvW 的规则把它拆回 argv。这两段规则**不对称**且反直觉：
//!
//! - 带空格的参数不加引号，会被拆成两个；
//! - 含引号的参数不转义，会破坏引号配对；
//! - 以反斜杠结尾的参数不翻倍，收尾引号会被当成被转义的，整条命令行不闭合。
//!
//! 第三条尤其阴险：**只有当参数以反斜杠结尾**时才发生，而 Windows 路径以反斜杠
//! 结尾非常常见（用户拖一个目录进来）。表现是「某些程序参数一加就启动失败」，
//! 且只在特定路径上复现。
//!
//! # 提权回退（740）的唯一判据
//!
//! 只有 ERROR_ELEVATION_REQUIRED（740）允许换路径重试：CreateProcessW 结构上无法
//! 启动声明了 requireAdministrator 的目标，必须交给 shell 走标准 UAC 交互。其它
//! 错误（找不到、路径非法、被策略拦下）换成 ShellExecute 也不会成功，只会把真实
//! 原因盖成一个更模糊的报错。
//!
//! 回退决策通过 ProcessBackend 注入 —— 测试注入记录器就能断言「成功不走回退」
//! 「非 740 不回退」「740 时参数与 cwd 原样透传」这些**生产决策**，而绝不触发真实
//! 的 UAC 或启动任何用户程序。Win32 实现在 shortcuts::launch_win32。

use std::path::Path;

use super::model::{AppKind, LaunchOutcome, ShortcutEntry};
use super::resolve::format_hresult;

/// ShellExecuteEx 失败时 hInstApp 里的错误码（SE_ERR_*）。
///
/// 失败时 **hInstApp 与 Err(e)/GetLastError 各自可能带码**，而且它们表示的意思
/// 不同：用户点 UAC「否」时 hInstApp 常是 5/32/0，真正的取消码（HRESULT
/// 0x800704C7 或裸码 1223）在 Err(e) 或即时 last error 里。**只看 hInstApp 会把
/// 「用户取消」误报成「权限/安全软件拦截」** —— 这是基线里真实踩过的误归因。
pub const UAC_CANCELLED_HRESULT: u32 = 0x8007_04C7;

/// HRESULT_FROM_WIN32(ERROR_ELEVATION_REQUIRED) = 0x800702E4。
///
/// CreateProcessW 经 windows crate 返回的是 HRESULT 形态；同一份逻辑若改成读
/// GetLastError 会拿到裸码 740。两种形态都必须能识别 —— 只认一种会让提权回退在
/// 对端静默失效，而**静默失效**正是这条缺陷的表现形态。
pub const ELEVATION_REQUIRED_HRESULT: u32 = 0x8007_02E4;

/// 判断一个错误码是否是「用户在 UAC 提示里点了否」。
///
/// 必须两种形态都认：ShellExecuteExW 经 windows crate 返回的是 Err(e)，
/// e.code().0 是 HRESULT（0x800704C7）；而 GetLastError 给的是裸码 1223。
fn is_uac_cancelled(code: u32) -> bool {
    code == UAC_CANCELLED_HRESULT || code == 1223
}

/// ShellExecuteEx 失败的**真实归因**（生产决策，纯函数，可单测）。
///
/// 归因顺序：**先认取消**，再退回 hInstApp 的 SE_ERR_* 兼容映射。旧实现只在
/// hInstApp 已是 1223 时才认 last_error，导致「Err 非取消 + last_error=1223 +
/// hInstApp=5」这种真实组合被误报成拒绝访问。
pub fn shell_failure_text(
    hresult: Option<u32>,
    last_error: Option<u32>,
    hinst_app: usize,
) -> String {
    for code in [hresult, last_error].into_iter().flatten() {
        if is_uac_cancelled(code) {
            return shell_exec_err_text(1223);
        }
    }
    if hinst_app != 0 && is_uac_cancelled(hinst_app as u32) {
        return shell_exec_err_text(1223);
    }
    shell_exec_err_text(hinst_app)
}

/// SE_ERR_* 到中文原因的映射。
pub fn shell_exec_err_text(code: usize) -> String {
    match code {
        0 => "ShellExecuteEx 失败但没有给出错误码（hInstApp=0）".to_string(),
        2 => "找不到文件（SE_ERR_FNF）：目标已被删除或移动".to_string(),
        3 => "找不到路径（SE_ERR_PNF）".to_string(),
        5 => "拒绝访问（SE_ERR_ACCESSDENIED）：可能是权限或安全软件拦截".to_string(),
        26 => "共享冲突（SE_ERR_SHARE）".to_string(),
        27 => "关联不完整（SE_ERR_ASSOCINCOMPLETE）".to_string(),
        28 => "打开 DDE 超时（SE_ERR_DDETIMEOUT）".to_string(),
        29 => "DDE 失败（SE_ERR_DDEBUSY）".to_string(),
        30 => "DDE 忙（SE_ERR_DDEBUSY）".to_string(),
        31 => "没有关联程序（SE_ERR_NOASSOC）：这个文件类型没有默认打开方式".to_string(),
        32 => "DLL 缺失（SE_ERR_DLLNOTFOUND）".to_string(),
        // ERROR_CANCELLED = 1223：用户在 UAC 提示里点了「否」。这是**真实且正常**
        // 的失败，必须如实说是用户取消，而不是落进通用兜底、让用户以为程序坏了。
        1223 => "已取消：用户拒绝了管理员权限请求（UAC）".to_string(),
        other => format!("ShellExecuteEx 失败，hInstApp={other}"),
    }
}

// ---------------------------------------------------------------------------
// 参数引号（纯函数，重点测试）
// ---------------------------------------------------------------------------

/// 判断一个参数是否必须加引号。
///
/// ## 为什么这个清单里有空格之外的字符
///
/// CreateProcessW 本身不看这些；看的是子进程 CRT 里的 CommandLineToArgvW。空格与
/// 制表符会**拆参数**，而引号会**破坏配对**。换行虽然少见，但它是合法的参数内容，
/// 不处理会让整条命令行错位。其余 shell 元字符在这里**不需要**转义 —— 我们全程不
/// 经 cmd.exe，它们只是普通字符。加进清单反而会让命令行出现无意义的引号，且给
/// 后来的人错误暗示（「这里在防注入」）。
pub fn needs_quoting(arg: &str) -> bool {
    arg.is_empty()
        || arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\u{000b}' | '"'))
}

/// 把一个 argv 元素转成 CreateProcessW 命令行里的片段。
///
/// ## 算法（微软 CRT 的 argv 解析规则的反向）
///
/// 1. 不含特殊字符 → 原样返回（**不要**无脑加引号：有些手写 argv 解析器会把引号
///    当成参数内容的一部分）。
/// 2. 否则用双引号包裹。包裹内部：
///    - 连续的 n 个反斜杠后面跟引号 → 输出 2n+1 个反斜杠，再输出引号
///      （n 个给字面量，n+1 个保证那个引号不被当转义）；
///    - 连续的反斜杠后面跟别的字符 → 原样输出；
///    - 连续的反斜杠在**串尾** → 输出 2n 个（否则末尾引号会被当成被转义的，整条
///      命令行不闭合）；
///    - 引号 → 前面补一个反斜杠。
///
/// 这三条正好对应模块文档里的三个坑。
pub fn quote_arg(arg: &str) -> String {
    if !needs_quoting(arg) {
        return arg.to_string();
    }
    let sep = std::path::MAIN_SEPARATOR;
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == sep {
            backslashes += 1;
        } else if ch == '"' {
            // 反斜杠翻倍 + 多一个用于转义这个引号
            for _ in 0..(backslashes * 2 + 1) {
                out.push(sep);
            }
            backslashes = 0;
            out.push('"');
        } else {
            for _ in 0..backslashes {
                out.push(sep);
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    // 串尾反斜杠翻倍，保护我们接下来要加的收尾引号
    for _ in 0..(backslashes * 2) {
        out.push(sep);
    }
    out.push('"');
    out
}

/// 拼出完整的 lpCommandLine：程序本身 + 各参数。
///
/// ## 为什么程序名也要放进去
///
/// CreateProcessW 的 lpApplicationName 决定**启动哪个映像**，而 lpCommandLine 里
/// 的第一个 token 决定**子进程看到的 argv[0]**。两者不一致时，一部分程序（尤其是
/// 把 argv[0] 当自身路径用的便携版/自解压程序）会去找错误的目录，表现为「启动后
/// 立刻退出」。标准做法是两边用同一个路径。
pub fn build_command_line(program: &str, args: &[String]) -> String {
    let mut out = quote_arg(program);
    for a in args {
        out.push(' ');
        out.push_str(&quote_arg(a));
    }
    out
}

/// 把 argv 拼成 ShellExecuteEx 的 lpParameters 需要的单个命令行串。
///
/// 与 CreateProcessW 的 lpCommandLine 用**同一套** quote_arg 规则，保证两条路径
/// 传给目标程序的参数完全一致（含空格、中文路径、引号）。
pub fn build_shell_parameters(args: &[String]) -> String {
    args.iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// 创建进程失败的分类（提权回退的唯一判据）
// ---------------------------------------------------------------------------

/// 创建进程失败的类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateFailure {
    /// 目标声明了 requireAdministrator。只有这一类允许换路径重试。
    ElevationRequired,
    /// 其它一切失败：保持原样上报，不换路径。
    Other,
}

/// 把错误码归类。既接受 HRESULT 形态（0x800702E4）也接受裸 Win32 码（740）。
pub fn classify_create_failure(code: u32) -> CreateFailure {
    if code == ELEVATION_REQUIRED_HRESULT || code == 740 {
        CreateFailure::ElevationRequired
    } else {
        CreateFailure::Other
    }
}

// ---------------------------------------------------------------------------
// 注入点
// ---------------------------------------------------------------------------

/// 真正把进程拉起来的那一层。
///
/// ## 为什么要抽 trait
///
/// 提权回退的**决策**（哪些错误才回退、回退时传什么参数/cwd、取消怎么报）才是
/// 要守的东西，而真正的 ShellExecuteEx 一旦被调用就会弹 UAC、甚至启动真实程序 ——
/// 测试里绝不能触发。抽成 trait 之后，测试注入一个记录器，就能断言上述生产决策，
/// 而不是把逻辑抄一份到测试里去自证。生产实现见 launch_win32。
pub trait ProcessBackend {
    /// CreateProcessW。成功给 pid；失败给原始错误码（HRESULT 形态）。
    fn create_process(
        &self,
        program: &Path,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<u32, u32>;

    /// ShellExecuteExW（verb=open）。用于提权回退。
    fn elevated_shell(
        &self,
        target: &Path,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<u32, String>;
}

// ---------------------------------------------------------------------------
// Exe：CreateProcessW + 740 回退
// ---------------------------------------------------------------------------

/// 生产入口：固定使用真实后端。
pub fn launch_exe(target: &Path, args: &[String], cwd: Option<&Path>) -> Result<u32, String> {
    launch_exe_with(&super::launch_win32::RealBackend, target, args, cwd)
}

/// 可注入版本：与生产 launch_exe 走**同一条**决策代码，只把「真正拉起来」换掉。
pub fn launch_exe_with<B: ProcessBackend>(
    backend: &B,
    target: &Path,
    args: &[String],
    cwd: Option<&Path>,
) -> Result<u32, String> {
    if !target.exists() {
        return Err(format!("目标不存在：{}", target.display()));
    }
    match backend.create_process(target, args, cwd) {
        Ok(pid) => Ok(pid),
        Err(code) => {
            // 只有「需要提权」这一种失败可以换条路走。其它错误（找不到、路径非法、
            // 被策略拦下）换成 ShellExecute 也不会成功，只会把真实原因盖成一个更
            // 模糊的报错。
            if classify_create_failure(code) == CreateFailure::ElevationRequired {
                // 目标要求管理员。CreateProcessW 结构上做不到，必须交给 shell 走
                // 标准 UAC 交互：Windows 弹自己的提权提示，用户点「否」就是真实
                // 失败。这里不强制 runas、不自动接受、不改全局设置；参数与工作
                // 目录原样透传。
                backend.elevated_shell(target, args, cwd)
            } else {
                Err(format!(
                    "CreateProcess 失败：{}（Win32 错误码 {code}）",
                    format_hresult(code as i32)
                ))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

/// 统一把「目标不存在」变成明确失败。
///
/// ## 为什么信 entry.target_exists 而不是在这里再查一次
///
/// 存在性判据已经在 compute_target_exists 里针对五类目标分别处理过（UWP / URL /
/// shell 命名空间这几类**不能**用 Path::exists()）。在这里重查会让两处判据漂移，
/// 而且必然有一种目标被判错 —— 典型后果是「文件资源管理器」这类 shell 命名空间
/// 快捷方式永远启动不了。
fn ensure_launchable(entry: &ShortcutEntry) -> Result<(), LaunchOutcome> {
    if entry.target_exists {
        return Ok(());
    }
    let what = entry
        .kind
        .primary_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| entry.source.clone());
    Err(LaunchOutcome::fail(format!("目标不存在：{what}")))
}

/// 按 ShortcutEntry 的类别启动，返回带 pid 或明确原因的结果。
///
/// **永不 panic**：调用方直接把它显示给用户，panic 会变成「点了没反应且日志里
/// 什么都没有」。目标不存在时返回 ok=false + 明确原因，**不静默返回成功** ——
/// 静默成功会让用户一直点，而 UI 永远显示「启动成功」。
pub fn launch(entry: &ShortcutEntry) -> LaunchOutcome {
    let t0 = std::time::Instant::now();
    let mut outcome = launch_inner(entry);
    outcome.us = t0.elapsed().as_micros() as u64;
    outcome
}

/// 用**已保存**的启动元数据启动；不打开原始 .lnk 源文件。
///
/// 这是 F25「已保存目标」的落点：用户删掉桌面上的快捷方式后，dock 里那条绑定
/// 仍然能启动。
pub fn launch_resolved(entry: &ShortcutEntry) -> LaunchOutcome {
    if let AppKind::Lnk {
        target, args, cwd, ..
    } = &entry.kind
    {
        let t0 = std::time::Instant::now();
        if let Err(failed) = ensure_launchable(entry) {
            return failed;
        }
        let result = if is_executable_extension(target) {
            launch_exe(target, args, cwd.as_deref())
        } else {
            let parameters = build_shell_parameters(args);
            super::launch_win32::shell_execute_with_cwd(
                &target.display().to_string(),
                "open",
                Some(&parameters),
                cwd.as_deref(),
            )
        };
        return match result {
            Ok(pid) => LaunchOutcome {
                ok: true,
                error: None,
                path: Some(target.display().to_string()),
                pid: (pid != 0).then_some(pid),
                us: t0.elapsed().as_micros() as u64,
            },
            Err(error) => LaunchOutcome {
                path: Some(target.display().to_string()),
                us: t0.elapsed().as_micros() as u64,
                ..LaunchOutcome::fail(error)
            },
        };
    }
    launch(entry)
}

/// 目标是不是可执行映像（决定已保存目标走 CreateProcess 还是 shell）。
fn is_executable_extension(target: &Path) -> bool {
    matches!(
        target
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("exe" | "com")
    )
}

fn launch_inner(entry: &ShortcutEntry) -> LaunchOutcome {
    if let Err(e) = ensure_launchable(entry) {
        return e;
    }
    // path 字段：前端展示「实际启动了什么」。UWP 没有路径，用 AUMID。
    let display_path = Some(entry.kind.display_target(&entry.source));

    let result = match &entry.kind {
        // .exe 用 CreateProcessW，**不进 COM**。
        AppKind::Exe { target, args, cwd } => launch_exe(target, args, cwd.as_deref()),
        // .lnk 必须走 shell：它是 shell 对象，不是 PE 映像。
        AppKind::Lnk { path, .. } => super::launch_win32::shell_execute_with_cwd(
            &path.display().to_string(),
            "open",
            None,
            None,
        ),
        AppKind::AppsFolder {
            app_user_model_id,
        } => super::launch_win32::launch_apps_folder(app_user_model_id),
        AppKind::Url { url } => super::launch_win32::shell_execute_with_cwd(url, "open", None, None),
        AppKind::Folder { path } => super::launch_win32::shell_execute_with_cwd(
            &path.display().to_string(),
            "explore",
            None,
            None,
        ),
    };

    match result {
        Ok(pid) => LaunchOutcome {
            ok: true,
            error: None,
            path: display_path,
            // pid == 0 表示「shell 把请求交给了已有进程」，不是失败。
            pid: if pid == 0 { None } else { Some(pid) },
            us: 0,
        },
        Err(e) => LaunchOutcome {
            ok: false,
            error: Some(e),
            path: display_path,
            pid: None,
            us: 0,
        },
    }
}
