//! 路径到 ShortcutEntry：五类目标（.exe / .lnk / .url / 目录 / shell 命名空间）的解析。
//!
//! # 为什么这一层必须存在
//!
//! 用户手里拿到的几乎从来不是一个可执行文件路径 —— 而是桌面上的一个快捷方式、
//! 开始菜单里的一项、或者一个 Microsoft Store 应用。这三者都**没有可直接传给
//! CreateProcess 的东西**：
//!
//! | 用户选的 | 磁盘上没有的东西 | 必须做的事 |
//! |---|---|---|
//! | Chrome.lnk | 目标 exe 的路径、参数、工作目录 | 解 .lnk（IShellLinkW + IPersistFile） |
//! | 计算器（UWP） | 任何可执行路径 | 拿 AppUserModelID，走 COM 激活 |
//! | https 网址 | 任何可执行路径 | 记 URL，交给 shell |
//!
//! # 一条坏不能整排坏
//!
//! 实测本机开始菜单 490 个 .lnk 里有 4 个解不出目标、9 个目标已被卸载。
//! 如果解析失败就整批失败，用户会看到「dock 一个图标都没有」——
//! 而真实原因只是某一个卸载残留。所以：
//!
//! * 单条失败返回 Err，调用方跳过并记 warning；
//! * 单条**部分**失败（解不出目标、参数里有未展开环境变量）仍是 Ok，
//!   把问题写进 ShortcutEntry::warnings，让 UI 能提示但不阻断。
//!
//! # 三个实测过的 .lnk 坑
//!
//! 1. **SLGP_RAWPATH 不展开环境变量** —— 拿到的是 %windir% 开头的字面量。
//!    直接 Path::exists() 判否，于是「文件资源管理器」这种系统程序被误判成失效。
//!    必须二次 ExpandEnvironmentStringsW。
//! 2. **GetIconLocation 的 index 可能是负数**（实测 -114）—— 负数表示
//!    「按资源 ID 取图标」而不是「第 N 个图标」。本文件任何地方都不得转成 u32。
//! 3. **shell 命名空间快捷方式的 GetPath 返回空串** —— File Explorer.lnk
//!    / Control Panel.lnk / Run.lnk 都是这种。它们指向的不是文件，而是 shell
//!    内部对象（CLSID）。GetPath 空时必须用 GetIDList + SHGetNameFromIDList
//!    兜底，否则这些**能正常启动**的快捷方式会被判成坏条。
//!
//! # COM 初始化
//!
//! IShellLinkW 是 COM 对象。CoInitializeEx 的作用域是**线程**，而调用方
//! （GPUI 的任意线程）没有任何保证说已经初始化过。所以每个需要 COM 的入口都用
//! ComScope 自己初始化/反初始化 —— 见该类型的注释，尤其是 RPC_E_CHANGED_MODE
//! 那个分支为什么不能 CoUninitialize。
//!
//! # 分层：纯逻辑与 COM 分离
//!
//! 本文件里有一半是**不碰任何 Win32 的纯函数**：类别判定、路径归一、.url 的
//! INI 解析、默认名推导、「目标是否可用」判据。它们都有单测。另一半
//! （resolve_lnk / resolve_url_file 的读文件部分 / COM 对象）只能用受控
//! fixture 验证 —— COM 对象无法在单测里造出「目标已被卸载的快捷方式」。

use std::path::{Path, PathBuf};

use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::UI::Shell::{
    CommandLineToArgvW, IShellLinkW, SHGetNameFromIDList, ShellLink, SIGDN_DESKTOPABSOLUTEPARSING,
    SIGDN_FILESYSPATH, SLGP_RAWPATH,
};

use super::model::{AppKind, ShortcutEntry};

/// 路径类字段的缓冲区长度。
///
/// MAX_PATH 是 260，但现代程序会写出更长的快捷方式目标（长路径 + 深层目录）。
/// 取 1024 而不是 MAX_PATH：截断的路径**看起来是合法路径**，只会表现为
/// 「目标不存在」，比直接失败更难查。
const PATH_BUF: usize = 1024;

/// 参数缓冲区。GetArguments 能返回很长的串（某些安装器会把整条静默安装命令
/// 塞进来）。
const ARGS_BUF: usize = 4096;

// ---------------------------------------------------------------------------
// COM 作用域
// ---------------------------------------------------------------------------

/// 进入 COM 作用域的结果。
///
/// **三态而不是布尔**：CHANGED_MODE 是「COM 可用但不由我们负责收尾」，
/// 与「初始化失败」混成一个布尔会让调用方把可用的线程当成坏的。
enum ComState {
    /// 我们自己成功初始化了 APARTMENTTHREADED，Drop 时配对反初始化。
    Owned,
    /// 线程已在别的套间（通常 MTA），COM 可用，但**绝不能**反初始化。
    AlreadyInitialized,
    /// 初始化失败，COM 不可用。
    Failed(String),
}

/// 一个「在这个作用域里 COM 可用」的 RAII 守卫。
///
/// ## 为什么每个入口都要自己初始化
///
/// CoInitializeEx 的作用域是**线程**，而我们没有任何保证说调用方已经初始化过。
/// 假设「上层一定做过」是错的：在真机上它表现为 CoCreateInstance 返回
/// CO_E_NOTINITIALIZED（0x800401F0），而这条错误只在**某些**线程上出现，
/// 于是表现为「第一次点图标能启动，之后再点就没反应」这种最难复现的 bug。
///
/// ## 为什么 RPC_E_CHANGED_MODE 不能反初始化
///
/// 在一个已经是 MTA 的线程上请求 STA 会返回 RPC_E_CHANGED_MODE（0x80010106）：
/// **COM 其实可用**，只是模式不是我们要的。这时如果配对调用 CoUninitialize，
/// 会把**别人**（渲染线程 / 某个库）初始化的 MTA 计数减掉 —— 后果是那个库的
/// COM 调用在之后随机失败。
pub struct ComScope {
    state: ComState,
}

impl ComScope {
    /// 进入 COM 作用域。
    pub fn enter() -> Self {
        // SAFETY: CoInitializeEx 只写线程本地状态，pvreserved 必须为 NULL。
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            return Self {
                state: ComState::Owned,
            };
        }
        // RPC_E_CHANGED_MODE = 0x80010106：线程已在别的套间里，COM 仍可用。
        const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;
        let state = if hr.0 == RPC_E_CHANGED_MODE {
            ComState::AlreadyInitialized
        } else {
            ComState::Failed(format!("COM 初始化失败：{}", format_hresult(hr.0)))
        };
        Self { state }
    }

    /// COM 是否可用。
    pub fn usable(&self) -> bool {
        !matches!(self.state, ComState::Failed(_))
    }

    /// 需要记进警告的「异常但可继续」说明。
    ///
    /// AlreadyInitialized 也返回一条：这是**诊断信息** —— 若日志里频繁出现，
    /// 说明调用线程一直是 MTA，与 .lnk 解析的套间假设不符。
    pub fn note(&self) -> Option<String> {
        match &self.state {
            ComState::Owned => None,
            ComState::AlreadyInitialized => {
                Some("COM 套间模式冲突（线程已是 MTA），按可用继续".to_string())
            }
            ComState::Failed(e) => Some(e.clone()),
        }
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        // 只有我们自己初始化成功时才配对调用。AlreadyInitialized 反初始化会把
        // 别人的 COM 计数减掉 —— 见类型注释。
        if matches!(self.state, ComState::Owned) {
            // SAFETY: 与上面的 CoInitializeEx 严格配对。
            unsafe { CoUninitialize() };
        }
    }
}

/// 把 HRESULT 格式化成十六进制加十进制双写。
///
/// 只给 16 进制会让用户/日志读者无从判断，但 Win32 文档与搜索都以 16 进制为准，
/// 所以两个都给。负数 HRESULT 用 u32 打印，避免出现 -2147467259 这种没人认得
/// 出的写法。
pub fn format_hresult(hr: i32) -> String {
    format!("0x{:08X} ({})", hr as u32, hr)
}

// ---------------------------------------------------------------------------
// 来源类别（纯逻辑）
// ---------------------------------------------------------------------------

/// 来源串的类别。
///
/// SourceKind 只看字符串，可以纯逻辑单测。分类错了的表现是「选了一个 exe 却
/// 当成目录打开」—— 这类错误必须在单测里拦。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// 直接是一个可执行映像。
    Exe,
    /// Windows 快捷方式，需要解。
    Lnk,
    /// .url 互联网快捷方式文件（内容是 INI）。
    UrlFile,
    /// 用户直接填的 http(s) 地址。
    UrlLiteral,
    /// shell:AppsFolder 形式的 shell 命名空间项（UWP 等）。
    AppsFolder,
    /// 目录。只能靠 IO 判定（目录名可以没有扩展名，也可以带点）。
    Folder,
    /// 批处理脚本。**刻意不支持**，见 resolve 的说明。
    Batch,
}

/// 只看字符串判类别。None 表示「字符串本身说明不了，需要 IO 再说」。
///
/// ## 为什么 .bat / .cmd 单独一类而不是并进 Exe
///
/// CreateProcessW **不能**直接启动批处理（它不是 PE 映像），必须经 cmd.exe /c。
/// 而一旦走 cmd /c，参数里的 shell 元字符全部变成可注入的 shell 语法。这里单独
/// 归类，让 resolve 能给出「明确不支持」而不是「启动失败」—— 后者会让用户以为
/// 是自己配错了。
pub fn classify_by_string(raw: &str) -> Option<SourceKind> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // shell 命名空间：shell:AppsFolder 加子项，或裸 shell:AppsFolder。
    // 大小写不敏感（用户可能手抄成 Shell:AppsFolder）。
    if s.len() >= 6 && s[..6].eq_ignore_ascii_case("shell:") {
        return Some(SourceKind::AppsFolder);
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(SourceKind::UrlLiteral);
    }
    // 注意：用 Path::extension 会受尾部空格/引号影响。用户从资源管理器
    // 「复制为路径」得到的是带引号的串，这里先剥一层。
    let unquoted = s.trim_matches('"').trim();
    let ext = Path::new(unquoted)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "exe" | "com" => Some(SourceKind::Exe),
        "lnk" => Some(SourceKind::Lnk),
        "url" => Some(SourceKind::UrlFile),
        "bat" | "cmd" => Some(SourceKind::Batch),
        _ => None,
    }
}

/// 归一化第一步：剥引号 + 去两端空白。**不碰斜杠**。
///
/// ## 为什么斜杠替换必须拆成单独一步（真实踩过的坑）
///
/// 直觉上「把所有正斜杠换成反斜杠」对 Windows 路径是安全的，但对 **URL** 是
/// 灾难：网址会被改写成反斜杠形式。而 classify_by_string 是在归一化**之后**
/// 才判「是不是 URL」的，于是这条判定永远为假，用户绑的网址被判成
/// 「不认识的类型」。这个 bug 在基线实现上真实触发过。
///
/// 所以拆两步：
/// 1. 本函数 —— 所有类别都适用；
/// 2. to_windows_path —— **只对路径类**做斜杠替换。
pub fn normalize_source(raw: &str) -> String {
    raw.trim().trim_matches('"').trim().to_string()
}

/// 路径类的斜杠归一化：正斜杠转反斜杠（用 MAIN_SEPARATOR_STR，避免手写转义）。
///
/// ## 为什么路径类必须归一化
///
/// ShortcutEntry::id_for 会做同样的归一化，两处必须一致 —— 否则「同一个程序
/// 从两个入口添加」会得到两条记录（用户侧表现为「加了两次」）。另外
/// IShellItemImageFactory 与 SHGetFileInfoW 都**拒绝**正斜杠（返回
/// E_INVALIDARG），所以归一化不能只为了 id，它是下游调用的前置条件。
pub fn to_windows_path(s: &str) -> String {
    s.replace('/', std::path::MAIN_SEPARATOR_STR)
}

/// 从来源串推一个默认显示名。
///
/// 规则刻意简单，因为名字用户随时能改；复杂度花在这里不划算。
pub fn default_name(source: &str, kind: SourceKind) -> String {
    match kind {
        SourceKind::AppsFolder => {
            // AUMID 形如 Microsoft.WindowsCalculator_8wekyb3d8bbwe!App。整串丢给
            // 用户看没有任何意义，取感叹号之前、下划线之前的那段至少能认出来
            // 是哪个包。
            let tail = source.rsplit(MAIN_SEP).next().unwrap_or(source);
            let head = tail.split('!').next().unwrap_or(tail);
            let pkg = head.split('_').next().unwrap_or(head);
            if pkg.is_empty() {
                source.to_string()
            } else {
                pkg.to_string()
            }
        }
        SourceKind::UrlLiteral => source.to_string(),
        _ => {
            let p = Path::new(source.trim_matches('"'));
            match p.file_stem() {
                Some(stem) if !stem.is_empty() => stem.to_string_lossy().into_owned(),
                _ => source.to_string(),
            }
        }
    }
}

/// 分隔符字符。用 std 的常量而不是字面量，避免源码里出现成对反斜杠。
const MAIN_SEP: char = std::path::MAIN_SEPARATOR;

/// .url 文件是 INI 格式，取 URL= 那一行。
///
/// 真实文件长这样（大小写与顺序都不保证，还可能有空行和 BOM）：
///
///   [InternetShortcut]
///   URL=https://example.com/path
///   IconIndex=0
///
/// 取**第一个** URL= 是因为后面的 IconFile= 之类不会被误中（后缀不同）。
/// URL= 之后的内容原样保留 —— URL 里可以有等号（查询串）。
pub fn parse_url_file(content: &str) -> Option<String> {
    for line in content.lines() {
        let line = line.trim_start_matches(is_bom).trim();
        if let Some(rest) = line.strip_prefix("URL=").or_else(|| {
            // 小写也合法（INI 键名在 Windows 上习惯忽略大小写）
            let l = line.to_ascii_lowercase();
            if l.starts_with("url=") {
                Some(&line[4..])
            } else {
                None
            }
        }) {
            let v = rest.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 是不是 UTF-8 BOM（U+FEFF）。写成函数而不是字面量，是为了避免源码里出现
/// 不可见字符 —— 它一旦被编辑器/工具吃掉，测试会以「键名对不上」的形式失败。
fn is_bom(c: char) -> bool {
    c as u32 == 0xFEFF
}

/// 从 .url 文件内容解析（读文件部分单独抽出来，便于 fixture 单测）。
pub fn url_from_bytes(bytes: &[u8]) -> Result<String, String> {
    // .url 是文本但没有 BOM 声明；Windows 自己写的是 ASCII，用户手改的可能有
    // 中文。from_utf8_lossy 对非法字节是替换而不是失败 —— 这里要的是「尽量
    // 读出来」，因为 URL 本身几乎总是 ASCII。
    let text = String::from_utf8_lossy(bytes);
    parse_url_file(&text).ok_or_else(|| "文件里没有 URL= 行：可能不是互联网快捷方式".to_string())
}

// ---------------------------------------------------------------------------
// Win32 工具
// ---------------------------------------------------------------------------

/// UTF-8 到 NUL 结尾的 UTF-16（Win32 W 系列 API 的通用入参形式）。
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 把 String 转成在整个调用期间存活的 PCWSTR。
///
/// 单独写这个是因为直接取临时 Vec 的指针是**悬垂指针**（临时值在这一行末尾就
/// 释放了）。这类 bug 在 release 下常常「看起来能用」。
struct WideStr(Vec<u16>);

impl WideStr {
    fn new(s: &str) -> Self {
        Self(wide(s))
    }
    fn as_pcwstr(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }
}

/// 读一个以 NUL 结尾的宽字符串字段。
fn read_wide_field(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// 展开 %VAR%，并在仍有残留百分号时给告警。
///
/// ## 为什么必须有这一步
///
/// SLGP_RAWPATH 返回的是 .lnk 里**存的原值**，不展开环境变量。实测
/// File Explorer.lnk 的图标路径是 %SystemRoot% 开头的系统库路径，某些快捷
/// 方式的 target 也是 %windir% 开头。不展开的话 Path::exists() 恒 false，
/// 图标灰化，用户明明能用却点不动。
///
/// ## 为什么要检查残留百分号
///
/// ExpandEnvironmentStringsW 对不认识的变量名**原样返回**，不报错。于是拼错
/// 的变量名会静默保留下来，最后表现为「目标不存在」。这里主动检查并记
/// warning，把「静默」变成「有一条可查的记录」。
pub fn expand_env_vars(raw: &str) -> (String, Vec<String>) {
    if !raw.contains('%') {
        return (raw.to_string(), Vec::new());
    }
    let wide: Vec<u16> = raw.encode_utf16().chain(std::iter::once(0)).collect();
    // 第一遍：问需要多长（lpdst 传 None）。
    // SAFETY: wide 是 NUL 结尾的合法 UTF-16 缓冲，在调用期间存活。
    let needed = unsafe { ExpandEnvironmentStringsW(PCWSTR(wide.as_ptr()), None) };
    if needed == 0 {
        return (
            raw.to_string(),
            vec![format!(
                "环境变量展开失败（ExpandEnvironmentStringsW 返回 0），保留原值：{raw}"
            )],
        );
    }
    let mut buf = vec![0u16; needed as usize];
    // SAFETY: buf 长度为 needed，与声明一致。
    let written = unsafe { ExpandEnvironmentStringsW(PCWSTR(wide.as_ptr()), Some(&mut buf)) };
    if written == 0 || written > needed {
        return (
            raw.to_string(),
            vec![format!("环境变量展开缓冲区异常，保留原值：{raw}")],
        );
    }
    // written 含结尾 NUL。
    let value = String::from_utf16_lossy(&buf[..(written as usize).saturating_sub(1)]);
    if value.contains('%') {
        // 展开后还有百分号，说明变量名没被识别。仍然返回展开结果（部分展开
        // 通常是进步），但必须让用户知道这条可能启动不了。
        return (
            value.clone(),
            vec![format!(
                "环境变量未完全展开（变量名可能拼错），当前值：{value}"
            )],
        );
    }
    (value, Vec::new())
}

/// 用 CommandLineToArgvW 拆参数串。
///
/// ## 为什么不能 split_whitespace
///
/// GetArguments 返回的是**一条命令行片段**，不是 argv。带空格的路径在那里是
/// 带引号的一个整体 —— 按空白拆会得到多个参数，程序收到的 argv 全错。这正是
/// 启动层（crate::shortcuts::launcher）的引号规则要镜像的同一套规则。
///
/// ## 为什么垫一个假程序名
///
/// CommandLineToArgvW 对**第一个** token 有特殊规则（不按引号解析），那是给
/// 程序名的。参数串没有程序名，直接传会被第一个参数误吃规则。垫一个假程序名
/// 再丢掉 argv[0] 就绕开了这个特例。
pub fn split_command_line_args(args: &str) -> Vec<String> {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let cmdline = format!("x.exe {trimmed}");
    let wide: Vec<u16> = cmdline.encode_utf16().chain(std::iter::once(0)).collect();
    let mut argc: i32 = 0;
    // SAFETY: wide NUL 结尾且在调用期间存活；返回的 argv 由 LocalAlloc 分配。
    let argv = unsafe { CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut argc) };
    if argv.is_null() || argc <= 0 {
        // 解析失败时**不丢弃**：原样当成一个参数，至少不会让整条绑定失效。
        return vec![trimmed.to_string()];
    }
    let mut out = Vec::with_capacity(argc as usize);
    // SAFETY: argc 个 PWSTR 是连续数组，argv 非空。
    unsafe {
        let slice = std::slice::from_raw_parts(argv, argc as usize);
        for (i, p) in slice.iter().enumerate() {
            if i == 0 {
                continue; // 垫的假程序名
            }
            out.push((*p).to_string().unwrap_or_default());
        }
        // SAFETY: argv 由 CommandLineToArgvW 用 LocalAlloc 分配，必须 LocalFree。
        let _ = LocalFree(Some(HLOCAL(argv as *mut core::ffi::c_void)));
    }
    out
}

// ---------------------------------------------------------------------------
// .lnk 解析
// ---------------------------------------------------------------------------

/// 用 IPersistFile::Load 打开一个 .lnk。
fn load_shell_link(path: &Path) -> Result<IShellLinkW, String> {
    // SAFETY: 标准的 COM 创建流程；ShellLink 是文档化的 CLSID。
    let pf: IPersistFile = unsafe {
        CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| {
            format!(
                "创建 IShellLink 失败（{}）：{}",
                path.display(),
                format_hresult(e.code().0)
            )
        })?
    };
    let wide_path = WideStr::new(&path.display().to_string());
    // SAFETY: wide_path NUL 结尾且在调用期间存活；STGM_READ 只读打开。
    unsafe {
        pf.Load(wide_path.as_pcwstr(), STGM_READ).map_err(|e| {
            format!(
                "读取快捷方式失败（{}）：{}",
                path.display(),
                format_hresult(e.code().0)
            )
        })?;
    }
    // IPersistFile 与 IShellLinkW 由同一个对象实现（COM 的标准 QueryInterface）。
    pf.cast::<IShellLinkW>().map_err(|e| {
        format!(
            "快捷方式对象不支持 IShellLinkW：{}",
            format_hresult(e.code().0)
        )
    })
}

/// 去重后追加一条告警（避免同一原因在 target / cwd / icon 上重复三次）。
fn push_warning(warnings: &mut Vec<String>, warning: String) {
    if !warnings.iter().any(|w| w == &warning) {
        warnings.push(warning);
    }
}

/// 解析一个 .lnk。
fn resolve_lnk(source: &str, path: &Path) -> Result<ShortcutEntry, String> {
    // COM 必须在**当前线程**初始化。这里（而不是在 resolve 入口）进入，是因为
    // 只有 .lnk 需要 COM —— 对 .exe / 目录做一次 CoInitializeEx/CoUninitialize
    // 配对纯属浪费，且会与调用方自己的 COM 状态干扰。
    let com = ComScope::enter();
    if !com.usable() {
        return Err(format!(
            "快捷方式解析需要 COM，但当前线程 COM 初始化失败：{}",
            com.note().unwrap_or_default()
        ));
    }
    let mut warnings: Vec<String> = com.note().into_iter().collect();
    let sl = load_shell_link(path)?;

    // ---- target（坑 1 + 坑 3）----
    // 用 SLGP_RAWPATH：raw 路径是 .lnk 里存的**原值**，行为确定；传 0 时由 shell
    // 决定是否展开/重定向，跨版本可能变化，无法写稳定的测试。
    let raw_target = {
        let mut buf = vec![0u16; PATH_BUF];
        // SAFETY: 缓冲区正确；pfd 传 null 是文档允许的（我们不需要 WIN32_FIND_DATA）。
        let r = unsafe { sl.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32) };
        match r {
            Ok(()) => read_wide_field(&buf),
            Err(_) => String::new(),
        }
    };

    let target = if raw_target.trim().is_empty() {
        // 坑 3：shell 命名空间快捷方式。File Explorer.lnk 走这里。
        match pidl_fallback(&sl) {
            Some(name) => {
                push_warning(
                    &mut warnings,
                    format!(
                        "该快捷方式指向 shell 命名空间对象（{name}），没有可直接启动的文件路径；启动时交给 shell 解析"
                    ),
                );
                PathBuf::from(&name)
            }
            None => {
                push_warning(
                    &mut warnings,
                    "无法解析快捷方式的目标（GetPath 为空且 IDList 兜底也失败）；启动时交给 shell 解析"
                        .to_string(),
                );
                PathBuf::new()
            }
        }
    } else {
        // 坑 1：SLGP_RAWPATH 不展开环境变量。
        let (expanded, env_warnings) = expand_env_vars(raw_target.trim());
        for warning in env_warnings {
            push_warning(&mut warnings, warning);
        }
        PathBuf::from(&expanded)
    };

    // ---- 参数 / 工作目录 ----
    let args_raw = read_shell_link_field(ARGS_BUF, |buf| {
        // SAFETY: 缓冲区正确。
        unsafe { sl.GetArguments(buf) }
    });
    let args = match args_raw {
        Ok(raw) => split_command_line_args(raw.trim()),
        Err(error) => {
            push_warning(&mut warnings, format!("无法读取快捷方式启动参数：{error}"));
            Vec::new()
        }
    };
    let cwd_raw = read_shell_link_field(PATH_BUF, |buf| {
        // SAFETY: 缓冲区正确。
        unsafe { sl.GetWorkingDirectory(buf) }
    });
    let cwd = match cwd_raw {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                let (expanded, env_warnings) = expand_env_vars(trimmed);
                for warning in env_warnings {
                    push_warning(&mut warnings, warning);
                }
                Some(PathBuf::from(expanded))
            }
        }
        Err(error) => {
            push_warning(&mut warnings, format!("无法读取快捷方式工作目录：{error}"));
            None
        }
    };

    // ---- 图标位置（坑 2：index 可为负）----
    let icon_location = {
        let mut buf = vec![0u16; PATH_BUF];
        let mut index: i32 = 0;
        // SAFETY: buf 与 index 都是合法的出参。
        let ok = unsafe { sl.GetIconLocation(&mut buf, &mut index) }.is_ok();
        if !ok {
            None
        } else {
            let icon_path = read_wide_field(&buf);
            let icon_path = icon_path.trim();
            if icon_path.is_empty() {
                // 空 + index 0 = 「用目标自己的第一个图标」，等价于 None。
                None
            } else {
                let (expanded, env_warnings) = expand_env_vars(icon_path);
                for warning in env_warnings {
                    push_warning(&mut warnings, warning);
                }
                // index 可为负（按资源 ID 取图），**不转 u32**。
                Some((PathBuf::from(expanded), index))
            }
        }
    };

    let kind = AppKind::Lnk {
        path: path.to_path_buf(),
        target,
        args,
        cwd,
        icon_location,
    };
    let mut entry = ShortcutEntry::new(
        default_name(source, SourceKind::Lnk),
        kind,
        source.to_string(),
        // 先填占位值，下一行用统一判据覆写 —— 避免两处逻辑不一致。
        false,
    );
    entry.target_exists = super::model::compute_target_exists(&entry.kind);
    entry.warnings = warnings;
    Ok(entry)
}

/// 读一个 IShellLinkW 的宽字符串字段；读失败或超缓冲时返回可读原因。
fn read_shell_link_field<F>(size: usize, fill: F) -> Result<String, String>
where
    F: FnOnce(&mut [u16]) -> windows::core::Result<()>,
{
    let mut buf = vec![0u16; size];
    fill(&mut buf).map_err(|e| e.to_string())?;
    let end = buf
        .iter()
        .position(|&c| c == 0)
        .ok_or_else(|| "字段超过读取缓冲区".to_string())?;
    if end + 1 >= size {
        return Err("字段可能被截断".to_string());
    }
    String::from_utf16(&buf[..end]).map_err(|e| e.to_string())
}

/// GetIDList + SHGetNameFromIDList 的兜底（坑 3）。
///
/// 顺序有讲究：
/// 1. 先试 SIGDN_FILESYSPATH —— 如果这个 shell 项其实有文件系统路径（例如指向
///    用户目录的快捷方式），拿到的是可直接用的路径。
/// 2. 再试 SIGDN_DESKTOPABSOLUTEPARSING —— 对 CLSID 类的纯 shell 对象，这是
///    唯一能拿到的稳定标识。
///
/// 都拿不到就返回 None，由调用方决定怎么降级。
fn pidl_fallback(sl: &IShellLinkW) -> Option<String> {
    // SAFETY: 返回的 PIDL 由 COM 分配，下方用 CoTaskMemFree 释放，且只在释放前使用。
    let pidl = unsafe { sl.GetIDList() }.ok()?;
    if pidl.is_null() {
        return None;
    }
    let mut out = None;
    for sigdn in [SIGDN_FILESYSPATH, SIGDN_DESKTOPABSOLUTEPARSING] {
        // SAFETY: pidl 非空且由 COM 分配；返回的 PWSTR 同样由 COM 分配。
        if let Ok(name) = unsafe { SHGetNameFromIDList(pidl, sigdn) } {
            // SAFETY: name 是 COM 分配的 NUL 结尾串；to_string 只读。
            if let Ok(s) = unsafe { name.to_string() } {
                if !s.is_empty() {
                    out = Some(s);
                    break;
                }
            }
        }
    }
    // SAFETY: pidl 来自 GetIDList，所有权归调用方，必须释放。
    unsafe { CoTaskMemFree(Some(pidl as *const core::ffi::c_void)) };
    out
}

/// 解析 .url 文件。
fn resolve_url_file(source: &str, path: &Path) -> Result<ShortcutEntry, String> {
    let content =
        std::fs::read(path).map_err(|e| format!("读取 .url 文件失败（{}）：{e}", path.display()))?;
    let url =
        url_from_bytes(&content).map_err(|reason| format!("{reason}（{}）", path.display()))?;
    let kind = AppKind::Url { url };
    let mut entry = ShortcutEntry::new(
        default_name(source, SourceKind::UrlFile),
        kind,
        source.to_string(),
        true,
    );
    entry.target_exists = super::model::compute_target_exists(&entry.kind);
    Ok(entry)
}

/// 解析 shell:AppsFolder 形式或裸 AUMID。
///
/// ## 为什么不验证 AUMID 是否存在
///
/// 验证需要枚举 AppsFolder 下的所有 IShellItem 并读 PKEY_AppUserModel_ID，那要求
/// 额外的 feature 与一次完整的 shell 枚举（几百毫秒）。代价与收益不成比例：错的
/// AUMID 在点击时由 ActivateApplication 立刻返回明确 HRESULT。
fn resolve_apps_folder(source: &str) -> Result<ShortcutEntry, String> {
    // AUMID 是来源串的最后一段；也接受用户直接填 AUMID。
    let aumid = source
        .rsplit(MAIN_SEP)
        .next()
        .unwrap_or(source)
        .trim()
        .to_string();
    if aumid.is_empty() {
        return Err(format!("AppsFolder 来源里没有 AUMID：{source}"));
    }
    let kind = AppKind::AppsFolder {
        app_user_model_id: aumid,
    };
    let mut entry = ShortcutEntry::new(
        default_name(source, SourceKind::AppsFolder),
        kind,
        source.to_string(),
        true,
    );
    entry.target_exists = super::model::compute_target_exists(&entry.kind);
    entry.warnings.push(
        "UWP 应用无法离线检查是否已安装，已按可用处理；若启动失败会返回明确原因".to_string(),
    );
    Ok(entry)
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

/// 解析入口：一条来源串 → ShortcutEntry。
///
/// # 错误语义
///
/// 返回 Err 表示**这条绑定完全不可用**（路径不存在、扩展名不认识、文件读
/// 不了）。调用方应当跳过它并记 warning —— 不要因为一条坏就整批失败。
///
/// 返回 Ok 但 target_exists == false 表示「记录有效，目标当前不在」—— 用户
/// 卸载了软件的情形。**必须保留**，否则重装后图标就消失了。
///
/// # 为什么批处理明确报错
///
/// 见 SourceKind::Batch 的注释。错误消息里直接写「暂不支持」，而不是让它走到
/// CreateProcessW 然后返回一个看不懂的 Win32 错误码。
pub fn resolve(raw: &str) -> Result<ShortcutEntry, String> {
    let source = normalize_source(raw);
    if source.is_empty() {
        return Err("路径为空".to_string());
    }

    let kind = match classify_by_string(&source) {
        Some(k) => k,
        None => {
            // 字符串说明不了 → 用 IO 判目录。
            let p = Path::new(&source);
            if p.is_dir() {
                SourceKind::Folder
            } else {
                return Err(format!(
                    "不认识的绑定类型：{source}（支持 .exe / .lnk / .url / 目录 / shell:AppsFolder 形式）"
                ));
            }
        }
    };

    // AppsFolder / 直接 URL 不是文件系统路径，不能走绝对路径检查。
    if matches!(kind, SourceKind::AppsFolder) {
        return resolve_apps_folder(&source);
    }
    if matches!(kind, SourceKind::UrlLiteral) {
        let k = AppKind::Url {
            url: source.clone(),
        };
        let mut entry = ShortcutEntry::new(
            default_name(&source, SourceKind::UrlLiteral),
            k,
            source.clone(),
            true,
        );
        entry.target_exists = super::model::compute_target_exists(&entry.kind);
        return Ok(entry);
    }
    if matches!(kind, SourceKind::Batch) {
        return Err(format!(
            "暂不支持批处理脚本（{source}）：需要 cmd.exe 转发，会打开参数注入面，留待后续里程碑"
        ));
    }

    // 路径类才做斜杠归一化（URL / AppsFolder 会因此被破坏，见 normalize_source）
    let path_source = to_windows_path(&source);
    let path = PathBuf::from(&path_source);
    if !path.is_absolute() {
        // 相对路径会相对**当前工作目录**解析，而 dock 的 cwd 取决于它是怎么被
        // 启动的。那会让「同一条配置在不同启动方式下启动不同程序」，且无法复现。
        return Err(format!("不是绝对路径：{source}"));
    }

    match kind {
        SourceKind::Exe => {
            let (expanded, mut warnings) = expand_env_vars(&path_source);
            let target = PathBuf::from(&expanded);
            if !target.exists() {
                // 对 .exe 而言「不存在」就是这条绑定坏了 —— 与 .lnk 不同，没有
                // 任何别的线索能启动它。返回 Err 而不是 target_exists=false。
                return Err(format!("目标不存在：{expanded}"));
            }
            // cwd 取 exe 所在目录：这是资源管理器双击的语义。不设的话子进程会
            // 继承 dock 的 cwd（可能是 C:\Windows\System32），依赖相对路径的
            // 程序会读错配置。
            let cwd = target.parent().map(Path::to_path_buf);
            let k = AppKind::Exe {
                target,
                args: Vec::new(),
                cwd,
            };
            let mut entry = ShortcutEntry::new(
                default_name(&path_source, SourceKind::Exe),
                k,
                path_source.clone(),
                true,
            );
            entry.target_exists = super::model::compute_target_exists(&entry.kind);
            entry.warnings.append(&mut warnings);
            Ok(entry)
        }
        SourceKind::Lnk => {
            if !path.exists() {
                return Err(format!("快捷方式不存在：{source}"));
            }
            resolve_lnk(&path_source, &path)
        }
        SourceKind::UrlFile => {
            if !path.exists() {
                return Err(format!(".url 文件不存在：{source}"));
            }
            resolve_url_file(&path_source, &path)
        }
        SourceKind::Folder => {
            let (expanded, warnings) = expand_env_vars(&path_source);
            let k = AppKind::Folder {
                path: PathBuf::from(&expanded),
            };
            let mut entry = ShortcutEntry::new(
                default_name(&path_source, SourceKind::Folder),
                k,
                path_source.clone(),
                false,
            );
            entry.target_exists = super::model::compute_target_exists(&entry.kind);
            entry.warnings = warnings;
            Ok(entry)
        }
        // 上面已提前返回。
        SourceKind::AppsFolder | SourceKind::UrlLiteral | SourceKind::Batch => {
            unreachable!("这三类在入口处已分流")
        }
    }
}

/// 批量解析，**跳过失败项**。
///
/// 返回成功项与失败项。失败项带原始路径与原因，供日志与 UI 提示 —— 静默丢弃
/// 是最坏的选择：用户会看到「我加了 5 个，怎么只有 3 个」。
pub fn resolve_many(sources: &[String]) -> (Vec<ShortcutEntry>, Vec<(String, String)>) {
    let mut ok = Vec::with_capacity(sources.len());
    let mut failed = Vec::new();
    for s in sources {
        match resolve(s) {
            Ok(e) => ok.push(e),
            Err(e) => failed.push((s.clone(), e)),
        }
    }
    (ok, failed)
}
