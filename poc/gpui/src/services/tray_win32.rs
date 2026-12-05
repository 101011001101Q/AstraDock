//! 托盘的 Win32 实现：消息窗、图标注册、菜单弹出、可解绑线程。
//!
//! # 与 [crate::services::tray] 的分工
//!
//! tray.rs 是**纯逻辑**：菜单顺序、动作映射、启用态。它不碰 Win32，所以判定
//! 能在任何环境跑。本模块是**薄壳**：建消息窗、注册图标、弹菜单、处理回调。
//!
//! # 为什么是“不可见顶层窗口”而不是 message-only 窗口
//!
//! 托盘回调需要一个接收 WM_* 的 HWND，而且菜单必须能被“点别处关闭”：
//! `TrackPopupMenu` 的前置 `SetForegroundWindow` 只对**顶层窗口**生效，
//! `HWND_MESSAGE` 的 message-only 窗口永远不是前台窗口，菜单会关不掉。
//!
//! 所以这里建的是普通顶层窗口，只是从不 `ShowWindow`：它不出现在任务栏
//! （无 `WS_EX_APPWINDOW`、且从未显示过），也不出现在 Alt+Tab（无标题、不可见）。
//! 归档原生实现用的是同一形状，这是已在该机器上验证过的用法。
//!
//! # 类名带进程 id
//!
//! 同一台机器上跑两个实例（正式版 + GPUI 迁移版）时，同名窗口类会让第二个实例的
//! RegisterClassExW 返回 ERROR_CLASS_ALREADY_EXISTS，而那个类的 lpfnWndProc
//! 指向**第一个进程**的地址——在另一个进程里是垃圾。所以类名带进程 id，并在
//! ERROR_CLASS_ALREADY_EXISTS 时沿用已注册的类（同进程重复创建）。
//!
//! # 菜单必须在托盘线程上弹
//!
//! TrackPopupMenu 是自己的阻塞消息循环，并且必须由**拥有该 HWND 的线程**调用。
//! 所以右键不是在窗口过程里直接弹菜单，而是打个"菜单待弹"标记：窗口过程返回后
//! 消息泵立刻在同一线程弹菜单，把用户选择通过事件通道交给应用层。应用层因此
//! 永远不会阻塞在菜单上，也不需要在托盘线程里做事。
//!
//! # 图标由主控提供
//!
//! 本模块不读 AstraDock.ico、也不解码 PNG：调用方把已加载的 HICON 原始值传进来
//! （isize，因为 HICON 不是 Send）。这样"根应用图标由主控接资源"这条边界是
//! **接口级**的，不靠约定。传 None 时退回系统默认图标，并用
//! [IconSource::SystemDefault] 把降级说出来。

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Mutex;
use std::sync::Arc;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION,
    NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, HICON, LoadIconW, MF_CHECKED, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostThreadMessageW, RegisterClassExW, SetForegroundWindow,
    TrackPopupMenu, TranslateMessage, WNDCLASSEXW, WM_APP, WM_CONTEXTMENU, WM_DESTROY,
    WM_LBUTTONUP, WM_NCCREATE, WM_NULL, WM_RBUTTONUP, WS_OVERLAPPED, IDI_APPLICATION, TPM_RETURNCMD,
    TPM_RIGHTBUTTON,
};

use super::tray::{menu_action, menu_layout, MenuAction, TrayEvent, TRAY_ID, TRAY_TOOLTIP};

/// 托盘回调消息号。WM_APP + 1 避开系统消息，并留出 WM_APP 给其他自定义消息。
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;

/// WM_QUIT 的数值。crate 里没有导出常量，这里显式声明而不是写魔法数。
const WM_QUIT_MESSAGE: u32 = 0x0012;

/// 图标来源。调用方据此如实报告，不把降级说成成功。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconSource {
    /// 调用方提供的应用图标（正常）。
    Provided,
    /// 取不到提供的图标，退回了系统默认图标（降级，需在日志里说出来）。
    SystemDefault,
}

/// 托盘注册失败的理由。**必须是枚举**：调用方要据此决定"报错"还是"降级"。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayError {
    /// 建消息窗失败（错误码）。
    CreateWindow(u32),
    /// 注册窗口类失败（错误码）。
    RegisterClass(u32),
    /// Shell_NotifyIconW(NIM_ADD) 失败。低完整性下是最常见的一种。
    AddFailed(u32),
    /// NIM_ADD 成功但 NIM_SETVERSION 失败。
    SetVersionFailed(u32),
}

impl TrayError {
    /// 一句话说明 + 该怎么做。
    ///
    /// 不能笼统写"托盘失败"：低完整性要改目录完整性标签，explorer 没就绪要重试，
    /// 两者对应的操作完全不同。
    pub fn describe(&self) -> String {
        match self {
            TrayError::CreateWindow(code) => format!("创建托盘消息窗口失败（Windows 错误码 {code}）"),
            TrayError::RegisterClass(code) => format!("注册托盘窗口类失败（Windows 错误码 {code}）"),
            TrayError::AddFailed(5) => "托盘图标注册被拒绝（ERROR_ACCESS_DENIED）。\
                 本程序当前以低完整性运行，无法与资源管理器通信。\
                 修法：icacls \"<程序目录>\" /setintegritylevel (OI)(CI)Medium，\
                 然后重开程序。这不是程序缺陷。"
                .to_string(),
            TrayError::AddFailed(code) => format!("托盘图标注册失败（Windows 错误码 {code}）"),
            TrayError::SetVersionFailed(code) => format!(
                "托盘图标已注册但版本协商失败（Windows 错误码 {code}）。\
                 图标可能不响应点击 —— 这是可观测的，不是静默失败。"
            ),
        }
    }
}

/// 托盘图标句柄。Drop 时注销图标并销毁消息窗。
pub struct TrayIcon {
    hwnd: HWND,
    registered: bool,
    icon_source: IconSource,
}

impl TrayIcon {
    /// 创建 message-only 窗口并注册托盘图标。
    ///
    /// 失败时窗口会被销毁——否则每次重试都漏一个窗口。
    pub fn create(
        icon: Option<HICON>,
        callback: Arc<dyn Fn(TrayEvent) + Send + Sync>,
    ) -> Result<TrayIcon, TrayError> {
        let hinstance = unsafe { GetModuleHandleW(None) }
            .map_err(|error| TrayError::CreateWindow(error.code().0 as u32))?;

        let class_name_buf: Vec<u16> = format!("AstraDockTray-{}", std::process::id())
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let class_name = PCWSTR(class_name_buf.as_ptr());

        let window_class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(tray_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let atom = unsafe { RegisterClassExW(&window_class) };
        if atom == 0 {
            let error = unsafe { GetLastError() };
            // 1410 = ERROR_CLASS_ALREADY_EXISTS：同进程重复注册，是成功语义。
            if error.0 != 1410 {
                return Err(TrayError::RegisterClass(error.0));
            }
        }

        // 把回调装好：窗口过程在 CreateWindowExW 期间就可能被调用。
        CONTEXT.with(|context| {
            *context.borrow_mut() = Some(TrayContext {
                callback: callback.clone(),
                menu_requested: false,
            });
        });

        let hwnd = match unsafe {
            CreateWindowExW(
                Default::default(),
                class_name,
                PCWSTR::null(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                // 顶层但从不显示：无父窗口，因此 SetForegroundWindow 可以让菜单
                // 因点击别处而关闭；从不 ShowWindow，因此不出现在任务栏/Alt+Tab。
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        } {
            Ok(hwnd) => hwnd,
            Err(error) => {
                CONTEXT.with(|context| *context.borrow_mut() = None);
                return Err(TrayError::CreateWindow(error.code().0 as u32));
            }
        };

        let (icon_source, resolved_icon) = match icon {
            Some(icon) => (IconSource::Provided, icon),
            None => (
                IconSource::SystemDefault,
                unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default(),
            ),
        };

        let mut tray = TrayIcon {
            hwnd,
            registered: false,
            icon_source,
        };

        match tray.register_icon(resolved_icon) {
            Ok(()) => {
                tray.registered = true;
                Ok(tray)
            }
            Err(error) => {
                // 注册失败也要销毁窗口，否则每次重试漏一个。
                trap_destroy(hwnd);
                CONTEXT.with(|context| *context.borrow_mut() = None);
                Err(error)
            }
        }
    }

    fn register_icon(&self, icon: HICON) -> Result<(), TrayError> {
        let data = self.notify_data(icon);
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool();
        if !added {
            return Err(TrayError::AddFailed(unsafe { GetLastError() }.0));
        }
        let set = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) }.as_bool();
        if !set {
            return Err(TrayError::SetVersionFailed(unsafe { GetLastError() }.0));
        }
        Ok(())
    }

    fn notify_data(&self, icon: HICON) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: icon,
            ..Default::default()
        };
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        fill_tip(&mut data.szTip, TRAY_TOOLTIP);
        data
    }

    /// 窗口句柄（诊断用）。
    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    /// 图标来源。
    pub fn icon_source(&self) -> IconSource {
        self.icon_source
    }

    /// 托盘图标是否真的注册上了。create 返回 Ok **不等于**图标已出现在托盘。
    pub fn is_registered(&self) -> bool {
        self.registered
    }

    /// 弹出右键菜单并返回用户选择（None = 取消）。
    ///
    /// 用 TPM_RETURNCMD 而不是让系统发 WM_COMMAND：判据与动作在同一个调用栈上，
    /// 读代码时不用跳。SetForegroundWindow 必须在 TrackPopupMenu **之前**，
    /// 否则菜单不会因点击别处而关闭（Win32 的经典坑）。
    pub fn popup_menu(&self, enabled: bool) -> Option<MenuAction> {
        let menu = unsafe { CreatePopupMenu() }.ok()?;
        let result = (|| {
            for item in menu_layout(enabled) {
                match item {
                    None => unsafe {
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    },
                    Some((id, label, checked)) => {
                        let mut flags = MF_STRING;
                        if checked {
                            flags |= MF_CHECKED;
                        }
                        if menu_action(id).is_none() {
                            // 模板与 id 表分叉时灰掉而不是崩：菜单仍可用，只是该项点不动。
                            flags |= MF_GRAYED;
                        }
                        let wide_label = wide(label);
                        unsafe {
                            let _ = AppendMenuW(menu, flags, id as usize, PCWSTR(wide_label.as_ptr()));
                        }
                    }
                }
            }

            unsafe {
                let _ = SetForegroundWindow(self.hwnd);
            }

            let mut point = Default::default();
            if unsafe { GetCursorPos(&mut point) }.is_err() {
                return None;
            }
            let command = unsafe {
                TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    point.x,
                    point.y,
                    Some(0),
                    self.hwnd,
                    None,
                )
            };
            // Complete the foreground-menu handoff so it can open again after dismissal.
            let _ = unsafe { PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
            menu_action(command.0 as u32)
        })();

        unsafe {
            let _ = DestroyMenu(menu);
        }
        result
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.registered {
            let data = self.notify_data(HICON::default());
            // 返回值不看：注销失败也要继续销毁窗口。留下一个假图标比留下一个
            // 假窗口轻微得多（前者重启后消失，后者占着消息窗）。
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            }
            self.registered = false;
        }
        trap_destroy(self.hwnd);
        CONTEXT.with(|context| *context.borrow_mut() = None);
    }
}

struct TrayContext {
    callback: Arc<dyn Fn(TrayEvent) + Send + Sync>,
    /// 窗口过程打的标记：右键请求弹菜单，等消息泵回到循环里再弹。
    menu_requested: bool,
}

thread_local! {
    static CONTEXT: RefCell<Option<TrayContext>> = const { RefCell::new(None) };
}

/// 把 TRAY_TOOLTIP 拷进 szTip（宽字符、NUL 结尾）。
///
/// 单独抽出来是因为 szTip 长度依赖 NOTIFYICONDATAW 的版本——写死 64 或 128
/// 都会在另一个版本上越界或截断。
fn fill_tip(sz_tip: &mut [u16], text: &str) {
    let encoded: Vec<u16> = text.encode_utf16().collect();
    let count = encoded.len().min(sz_tip.len().saturating_sub(1));
    sz_tip[..count].copy_from_slice(&encoded[..count]);
    sz_tip[count] = 0;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn trap_destroy(hwnd: HWND) {
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// 窗口过程。只做"把消息翻成事件"，不做业务判断。
unsafe extern "system" fn tray_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_NCCREATE => LRESULT(1),
        WM_TRAY_CALLBACK => {
            // NOTIFYICON_VERSION_4 把事件放在 lparam 的低字里。
            let event = (lparam.0 as u32) & 0xFFFF;
            match event {
                WM_LBUTTONUP => emit(TrayEvent::LeftClick),
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    request_menu();
                    // A sent callback can run inside GetMessage without returning a queued
                    // message to the outer pump. Wake it so the menu opens immediately.
                    let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn emit(event: TrayEvent) {
    CONTEXT.with(|context| {
        if let Some(context) = context.borrow().as_ref() {
            (context.callback)(event);
        }
    });
}

fn request_menu() {
    CONTEXT.with(|context| {
        if let Some(context) = context.borrow_mut().as_mut() {
            context.menu_requested = true;
        }
    });
}

/// 取走并清除"菜单待弹"标记。
fn take_menu_request() -> bool {
    CONTEXT.with(|context| {
        let mut context = context.borrow_mut();
        match context.as_mut() {
            Some(context) if context.menu_requested => {
                context.menu_requested = false;
                true
            }
            _ => false,
        }
    })
}

// ---------------------------------------------------------------------------
// 线程版：UI 线程永不阻塞在菜单上
// ---------------------------------------------------------------------------

/// 托盘线程句柄。shutdown 投递 WM_QUIT 并 join；Drop 同样收尾。
pub struct TrayThread {
    /// 消息泵线程 id；0 = 尚未就绪（或已退出）。
    thread_id: Arc<AtomicU32>,
    join: Option<std::thread::JoinHandle<()>>,
    events: Receiver<TrayEvent>,
    /// 持有发送端，让事件通道在托盘线程退出后仍然可读（收尾事件不会因
    /// 通道断开而丢），也避免 `recv_timeout` 提前返回 Disconnected。
    _sender: mpsc::Sender<TrayEvent>,
    enabled: Arc<AtomicBool>,
    /// 请求退出：线程若还没进消息泵就不要再进。
    stop: Arc<AtomicBool>,
    registration: Arc<Mutex<Option<String>>>,
}

impl TrayThread {
    /// 启动托盘线程。图标句柄由主控传入（根 AstraDock.ico 的加载也在主控）。
    ///
    /// 参数用 isize 而不是 HICON：HICON 不是 Send，把它整个搬进线程闭包过不了
    /// 编译器。图标是进程级共享的 GDI 对象，线程间传原始值本身是安全的。
    ///
    /// 线程内的窗口与图标都在同一线程创建与销毁：Shell_NotifyIconW 要求建窗与
    /// 注销同线程，跨线程注销会失败。
    ///
    /// **非阻塞**：立即返回句柄，线程 id 通过共享原子发布，注册失败通过事件通道
    /// 报告。调用方可以照常先建窗口、再取 [TrayThread::try_recv] 补日志——
    /// 不会为了等一个托盘图标把启动流程卡住。
    pub fn start(icon: Option<isize>, enabled: bool) -> Self {
        let (event_sender, events) = mpsc::channel::<TrayEvent>();
        let shared_enabled = Arc::new(AtomicBool::new(enabled));
        let thread_enabled = shared_enabled.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread_id_slot = Arc::new(AtomicU32::new(0));
        let publish_id = thread_id_slot.clone();
        let registration = Arc::new(Mutex::new(None::<String>));
        let publish_error = registration.clone();
        // 外层保留一份作为 keepalive：线程闭包移动自己的克隆，通道仍由本结构
        // 持有一个发送端，于是接收端不会因线程结束而立刻断开。
        let keepalive_sender = event_sender.clone();

        let join = std::thread::Builder::new()
            .name("astradock-tray".to_string())
            .spawn(move || {
                // 还原 HICON 必须在闭包内部：闭包捕获的必须是 Send 的 isize。
                let icon = icon.map(|raw| HICON(raw as *mut core::ffi::c_void));
                let sink_sender = event_sender.clone();
                let callback = Arc::new(move |event: TrayEvent| {
                    let _ = sink_sender.send(event);
                });
                let tray = match TrayIcon::create(icon, callback) {
                    Ok(tray) => tray,
                    Err(error) => {
                        let message = error.describe();
                        if let Ok(mut slot) = publish_error.lock() {
                            *slot = Some(message.clone());
                        }
                        let _ = event_sender.send(TrayEvent::RegistrationFailed(message));
                        return;
                    }
                };
                let thread_id = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
                publish_id.store(thread_id, Ordering::SeqCst);
                // 启动方可能已经放弃等待并置位 stop：不要再进消息循环。
                if thread_stop.load(Ordering::SeqCst) {
                    return;
                }

                let mut message = MSG::default();
                loop {
                    let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
                    // -1 是错误，0 是 WM_QUIT：两种都结束消息泵。
                    if result.0 == -1 || result.0 == 0 {
                        break;
                    }
                    unsafe {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                    if take_menu_request() {
                        let enabled = thread_enabled.load(Ordering::SeqCst);
                        if let Some(action) = tray.popup_menu(enabled) {
                            let _ = event_sender.send(TrayEvent::Menu(action));
                        }
                    }
                }
                // 循环退出即线程结束：TrayIcon 的 Drop 注销图标并销毁窗口。
                drop(tray);
            })
            .expect("无法创建托盘线程");

        Self {
            thread_id: thread_id_slot,
            join: Some(join),
            events,
            _sender: keepalive_sender,
            enabled: shared_enabled,
            stop,
            registration,
        }
    }

    /// 托盘线程是否已就绪（线程已发布消息泵 id）。
    pub fn is_ready(&self) -> bool {
        self.thread_id.load(Ordering::SeqCst) != 0
    }

    /// 消息泵线程 id（0 = 未就绪）。
    pub fn thread_id(&self) -> u32 {
        self.thread_id.load(Ordering::SeqCst)
    }

    /// 注册失败的原因（成功或尚未完成时为 None）。
    pub fn registration_error(&self) -> Option<String> {
        self.registration
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
    }

    /// 更新全局启用态，影响下次弹菜单的勾选与文案。
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    /// 当前共享启用态。
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// 请求退出并等待线程结束。可重复调用。
    ///
    /// 拿到过消息泵 id 时投递 WM_QUIT 并 join；从未拿到时置 stop 后 detach：
    /// 那种情况下线程可能卡在 Shell 调用里，join 会把退出流程一起拖住。
    /// 泄漏一个短命线程是可接受的代价，卡死用户的应用不是。
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let thread_id = self.thread_id.swap(0, Ordering::SeqCst);
        if thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(thread_id, WM_QUIT_MESSAGE, WPARAM(0), LPARAM(0));
            }
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        } else if let Some(join) = self.join.take() {
            // 线程还没进消息泵（或正卡在 Shell 调用里）：此时 join 会把退出流程
            // 一起拖住。置 stop 后 detach —— 它最多再做完一次创建就会自己退出。
            drop(join);
        }
    }

    /// 非阻塞取事件。
    pub fn try_recv(&self) -> Option<TrayEvent> {
        self.events.try_recv().ok()
    }

    /// 带超时取事件。
    pub fn recv_timeout(&self, timeout: std::time::Duration) -> Option<TrayEvent> {
        self.events.recv_timeout(timeout).ok()
    }
}

impl Drop for TrayThread {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetGUIThreadInfo, SendMessageTimeoutW, GUITHREADINFO, GUI_INMENUMODE,
        SMTO_ABORTIFHUNG, WM_CANCELMODE,
    };

    fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    }

    #[test]
    #[ignore = "opens a real menu for the test process on the interactive Windows desktop"]
    fn a_sent_tray_callback_opens_and_reopens_the_native_menu() {
        let mut tray = TrayThread::start(None, true);
        assert!(wait_until(|| tray.is_ready()), "{:?}", tray.registration_error());
        let class = wide(&format!("AstraDockTray-{}", std::process::id()));
        let hwnd = unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) }.unwrap();
        let thread_id = tray.thread_id();
        let menu_visible = || {
            let mut info = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            unsafe { GetGUIThreadInfo(thread_id, &mut info) }.is_ok()
                && info.flags.contains(GUI_INMENUMODE)
        };
        for _ in 0..2 {
            let delivered = unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    WM_TRAY_CALLBACK,
                    WPARAM(0),
                    LPARAM(((TRAY_ID << 16) | WM_CONTEXTMENU) as isize),
                    SMTO_ABORTIFHUNG,
                    1000,
                    None,
                )
            };
            let opened = wait_until(menu_visible);
            unsafe { PostMessageW(Some(hwnd), WM_CANCELMODE, WPARAM(0), LPARAM(0)) }.unwrap();
            assert!(wait_until(|| !menu_visible()), "the real menu did not dismiss");
            assert_ne!(delivered.0, 0);
            assert!(opened, "the sent callback must wake the tray message pump");
            assert!(tray.try_recv().is_none(), "opening or canceling the menu must not run a command");
        }
        tray.shutdown();
    }
}
