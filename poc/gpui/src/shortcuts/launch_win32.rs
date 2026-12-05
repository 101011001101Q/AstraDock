//! 启动决策的 Win32 实现：CreateProcessW、ShellExecuteExW、UWP 激活。
//!
//! 本文件**只做系统调用**，不含任何决策。哪些失败要回退、参数怎么拼、错误怎么
//! 归因，全部在 shortcuts::launcher —— 那一层是纯逻辑、可注入、可单测。把系统调用
//! 隔离在这里，测试就不需要（也不应该）真的启动任何用户程序。
//!
//! # 为什么 CreateProcessW 的命令行缓冲区必须可写
//!
//! 文档明确说该 API 会就地修改 lpCommandLine。传不可变指针在实践中常常不炸，但
//! 会被某些安全软件或未来的 Windows 版本放大成未定义行为。这里用可变 Vec 并把
//! 所有权留在函数内。
//!
//! # 为什么 Exe 分支不进 COM
//!
//! CreateProcessW 不需要 COM。进 COM 只会白白改动调用线程的套间状态，而 ComScope
//! 的整套设计（RPC_E_CHANGED_MODE 不反初始化等）就是为了不干扰别人。能不进就不进。

use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_LOCAL_SERVER};
use windows::Win32::System::Threading::{
    CreateProcessW, GetProcessId, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
    STARTUPINFOW,
};
use windows::Win32::UI::Shell::{
    ApplicationActivationManager, IApplicationActivationManager, ShellExecuteExW, ACTIVATEOPTIONS,
    AO_NONE, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::launcher::{shell_failure_text, ProcessBackend};
use super::resolve::{format_hresult, ComScope};

/// 生产后端：真正调用 Win32。
pub struct RealBackend;

impl ProcessBackend for RealBackend {
    fn create_process(
        &self,
        program: &Path,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<u32, u32> {
        create_process_raw(program, args, cwd)
    }

    fn elevated_shell(
        &self,
        target: &Path,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<u32, String> {
        // ShellExecuteExW 是 COM 入口。所有其它 shell 分支都先 ComScope::enter()，
        // 提权回退同样不能例外 —— 少了这一步在 STA 未初始化的线程上会失败，而且
        // 失败形态很难归因。
        let com = ComScope::enter();
        if !com.usable() {
            return Err(format!(
                "启动目标需要管理员权限，且 COM 初始化失败：{}",
                com.note().unwrap_or_else(|| "未知原因".to_string())
            ));
        }
        let program = target.display().to_string();
        let params = super::launcher::build_shell_parameters(args);
        shell_execute_with_cwd(&program, "open", Some(&params), cwd)
    }
}

/// CreateProcessW 薄壳。失败时把 HRESULT 原样返回，由调用方分类。
pub fn create_process_raw(program: &Path, args: &[String], cwd: Option<&Path>) -> Result<u32, u32> {
    let program_str = program.display().to_string();
    let cmdline = super::launcher::build_command_line(&program_str, args);
    // 命令行缓冲区必须**可写**：CreateProcessW 在文档里声明会就地修改这个串。
    let mut cmd_buf: Vec<u16> = cmdline.encode_utf16().chain(std::iter::once(0)).collect();
    let app = WideStr::new(&program_str);
    let cwd_w = cwd.map(|d| WideStr::new(&d.display().to_string()));

    let mut si = STARTUPINFOW::default();
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi = PROCESS_INFORMATION::default();

    // SAFETY:
    // * app / cmd_buf / cwd_w 在整个调用期间存活，且都以 NUL 结尾
    // * cmd_buf 可变（CreateProcessW 会写它）
    // * si.cb 已按结构体大小设置（不设会返回 ERROR_INVALID_PARAMETER）
    let r = unsafe {
        CreateProcessW(
            app.as_pcwstr(),
            Some(windows::core::PWSTR(cmd_buf.as_mut_ptr())),
            None,
            None,
            false,
            // CREATE_NO_WINDOW：dock 场景不需要给被启动的程序一个控制台窗口，否则
            // 某些 CLI 程序会闪一个黑框。
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            None,
            cwd_w
                .as_ref()
                .map_or_else(PCWSTR::null, WideStr::as_pcwstr),
            &si,
            &mut pi,
        )
    };
    match r {
        Ok(()) => {
            let pid = pi.dwProcessId;
            // 句柄必须关，否则每次点击泄漏两个内核句柄。
            // SAFETY: 两个句柄都由上一次调用产出且非空。
            unsafe {
                let _ = CloseHandle(pi.hThread);
                let _ = CloseHandle(pi.hProcess);
            }
            Ok(pid)
        }
        Err(e) => Err(e.code().0 as u32),
    }
}

/// 用 ShellExecuteExW 打开一个文件/路径。verb 是 open 或 explore。
pub fn shell_execute(file: &str, verb: &str, params: Option<&str>) -> Result<u32, String> {
    shell_execute_with_cwd(file, verb, params, None)
}

/// 同 shell_execute，可指定工作目录。
pub fn shell_execute_with_cwd(
    file: &str,
    verb: &str,
    params: Option<&str>,
    cwd: Option<&Path>,
) -> Result<u32, String> {
    let com = ComScope::enter();
    if !com.usable() {
        return Err(format!(
            "ShellExecuteEx 需要 COM，但当前线程 COM 初始化失败：{}",
            com.note().unwrap_or_default()
        ));
    }

    let file_w = WideStr::new(file);
    let verb_w = WideStr::new(verb);
    let params_w = params.map(WideStr::new);
    let cwd_w = cwd.map(|p| WideStr::new(&p.display().to_string()));

    let mut info = SHELLEXECUTEINFOW::default();
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS // 要 hProcess 才能拿 pid
        | SEE_MASK_NOASYNC // 等 DDE/异步操作完成再返回
        | SEE_MASK_FLAG_NO_UI; // 不弹「找不到程序」对话框，我们自己报
    info.lpVerb = verb_w.as_pcwstr();
    info.lpFile = file_w.as_pcwstr();
    info.lpParameters = params_w
        .as_ref()
        .map_or_else(PCWSTR::null, WideStr::as_pcwstr);
    info.lpDirectory = cwd_w.as_ref().map_or_else(PCWSTR::null, WideStr::as_pcwstr);
    info.nShow = SW_SHOWNORMAL.0;

    // SAFETY: info 完全由我们持有，cbSize 正确，所有 PCWSTR 指向的 WideStr 在调用
    // 期间存活（局部变量，Drop 在函数末尾）。
    let r = unsafe { ShellExecuteExW(&mut info) };
    if let Err(e) = r {
        // 取消码在 Err（HRESULT）或即时 GetLastError 里，**不在 hInstApp**。
        // 先取即时 last error（必须紧接失败后读，晚一步就被别的调用覆盖），再交给
        // 纯决策函数按「取消优先、SE_ERR 兼容」归因。
        let last = unsafe { last_error_code() };
        return Err(shell_failure_text(
            Some(e.code().0 as u32),
            last,
            info.hInstApp.0 as usize,
        ));
    }
    // SEE_MASK_NOCLOSEPROCESS 下 hProcess 是有效句柄，但可能为 NULL（某些 verb 由
    // 已有进程接管，例如打开已在运行的程序）。
    if info.hProcess.is_invalid() {
        return Ok(0);
    }
    // SAFETY: 句柄由 ShellExecuteEx 产出且非空。
    let pid = unsafe { GetProcessId(info.hProcess) };
    // SAFETY: 同上；关掉避免内核句柄泄漏。
    unsafe {
        let _ = CloseHandle(HANDLE(info.hProcess.0));
    }
    Ok(pid)
}

/// 读即时 Win32 错误码。GetLastError 必须紧接失败调用读取，否则会被后续调用覆盖。
///
/// # Safety
///
/// 无前置条件，但调用时机决定结果是否有意义。
unsafe fn last_error_code() -> Option<u32> {
    let code = windows::Win32::Foundation::GetLastError().0;
    if code == 0 {
        None
    } else {
        Some(code)
    }
}

/// 用 IApplicationActivationManager 激活 UWP 应用。
pub fn launch_apps_folder(aumid: &str) -> Result<u32, String> {
    let com = ComScope::enter();
    if !com.usable() {
        return Err(format!(
            "激活 UWP 应用需要 COM，但当前线程 COM 初始化失败：{}",
            com.note().unwrap_or_default()
        ));
    }
    // SAFETY: 标准 COM 创建。ApplicationActivationManager 是文档化的 CLSID，且它是
    // out-of-proc 服务，所以 CLSCTX_LOCAL_SERVER 而不是 INPROC。
    let manager: IApplicationActivationManager = unsafe {
        CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER).map_err(|e| {
            format!(
                "创建 ApplicationActivationManager 失败：{}",
                format_hresult(e.code().0)
            )
        })?
    };
    let aumid_w = WideStr::new(aumid);
    let empty = WideStr::new("");
    // SAFETY: 两个 PCWSTR 都指向存活到调用结束的 WideStr。AO_NONE = 正常激活，
    // 显示启动画面。
    let r = unsafe {
        manager.ActivateApplication(
            aumid_w.as_pcwstr(),
            // 参数传空串而不是 null：某些 AUMID 的实现对 null 会崩。
            empty.as_pcwstr(),
            ACTIVATEOPTIONS(AO_NONE.0),
        )
    };
    match r {
        Ok(pid) => Ok(pid),
        Err(e) => {
            let code = e.code().0;
            // 0x80270254 = E_APPLICATION_NOT_REGISTERED
            const E_APPLICATION_NOT_REGISTERED: i32 = 0x8027_0254u32 as i32;
            if code == E_APPLICATION_NOT_REGISTERED {
                Err(format!(
                    "UWP 应用未安装或 AUMID 不对：{aumid}（{}）",
                    format_hresult(code)
                ))
            } else {
                Err(format!(
                    "激活 UWP 应用失败（{aumid}）：{}",
                    format_hresult(code)
                ))
            }
        }
    }
}

/// 把 String 转成在整个调用期间存活的 PCWSTR。
struct WideStr(Vec<u16>);

impl WideStr {
    fn new(s: &str) -> Self {
        Self(s.encode_utf16().chain(std::iter::once(0)).collect())
    }
    fn as_pcwstr(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }
}
