//! F27 快捷键唤醒的原型诊断实现（任务 4）。
//!
//! 分两半：
//! - 纯逻辑 SummonState：热键、超时、点自身图块、外点、切屏、失效、退出的状态转移。
//!   全部可单测，不碰 Win32。
//! - win32：热键登记与“先摘后升”的临时置顶 / 恢复。只操作本实例窗口。
//!
//! 原型试验组合键：Ctrl+Alt+F10（MOD_CONTROL | MOD_ALT | MOD_NOREPEAT + VK_F10）。
//! 固定常量、不做用户配置；仅当启动时显式给出 --hotkey 才登记。
//!
//! 外点只“观察”：不装鼠标钩子、不建全屏捕获层，只用 GetAsyncKeyState 读按下沿。

/// 临时置顶的最长持续时间（名义 10 秒）。
pub const MAX_RAISED_MS: u64 = 10_000;

/// 原型试验组合键的人类可读名。
pub const HOTKEY_LABEL: &str = "Ctrl+Alt+F10";

/// RegisterHotKey 的修饰位：MOD_CONTROL | MOD_ALT | MOD_NOREPEAT。
pub const HOTKEY_MODS: u32 = 0x0002 | 0x0001 | 0x4000;

/// VK_F10
pub const HOTKEY_VK: u32 = 0x79;

/// 热键 id（同一线程内唯一）。
pub const HOTKEY_ID: i32 = 0x4153;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummonReason {
    Hotkey,
    Toggle,
    Timeout,
    OutsideClick,
    OwnTile,
    ScreenChanged,
    WindowInvalid,
    Shutdown,
    Superseded,
}

impl SummonReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hotkey => "hotkey",
            Self::Toggle => "toggle",
            Self::Timeout => "timeout",
            Self::OutsideClick => "outsideClick",
            Self::OwnTile => "ownTile",
            Self::ScreenChanged => "screenChanged",
            Self::WindowInvalid => "windowInvalid",
            Self::Shutdown => "shutdown",
            Self::Superseded => "superseded",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SummonEvent {
    Hotkey { now_ms: u64, target: Option<String> },
    Tick { now_ms: u64 },
    OwnTile,
    OutsideClick,
    ScreenChanged,
    WindowInvalid,
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SummonAction {
    None,
    Raise { instance: String },
    Restore { instance: String, reason: SummonReason },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummonOutcome {
    pub action: SummonAction,
    pub reason: Option<SummonReason>,
    pub note: String,
}

impl SummonOutcome {
    fn none(note: impl Into<String>) -> Self {
        Self { action: SummonAction::None, reason: None, note: note.into() }
    }
}

/// 同一时刻最多一个实例处于临时置顶状态。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SummonState {
    raised: Option<String>,
    deadline_ms: u64,
    pending: Option<String>,
}

impl SummonState {
    pub fn is_raised(&self) -> bool { self.raised.is_some() }
    pub fn raised_instance(&self) -> Option<&str> { self.raised.as_deref() }
    pub fn deadline_ms(&self) -> u64 { self.deadline_ms }
    pub fn pending(&self) -> Option<&str> { self.pending.as_deref() }

    fn raise(&mut self, instance: String, now_ms: u64) -> SummonOutcome {
        self.raised = Some(instance.clone());
        self.deadline_ms = now_ms.saturating_add(MAX_RAISED_MS);
        self.pending = None;
        SummonOutcome {
            action: SummonAction::Raise { instance },
            reason: Some(SummonReason::Hotkey),
            note: format!("raise for {MAX_RAISED_MS} ms"),
        }
    }

    fn restore(&mut self, reason: SummonReason) -> SummonOutcome {
        match self.raised.take() {
            Some(instance) => {
                self.deadline_ms = 0;
                SummonOutcome {
                    action: SummonAction::Restore { instance, reason },
                    reason: Some(reason),
                    note: reason.as_str().to_string(),
                }
            }
            None => SummonOutcome::none("restore ignored: not raised"),
        }
    }

    pub fn handle(&mut self, event: SummonEvent) -> SummonOutcome {
        match event {
            SummonEvent::Hotkey { now_ms, target } => match (self.raised.clone(), target) {
                (None, Some(target)) => self.raise(target, now_ms),
                (None, None) => SummonOutcome::none("hotkey ignored: pointer not on a mounted screen"),
                (Some(current), Some(target)) if current == target => self.restore(SummonReason::Toggle),
                (Some(_), Some(target)) => {
                    // 换屏：先恢复当前，下一 tick 再抬升新目标，绝不两屏同时置顶。
                    self.pending = Some(target);
                    self.restore(SummonReason::Superseded)
                }
                (Some(_), None) => self.restore(SummonReason::Toggle),
            },
            SummonEvent::Tick { now_ms } => {
                if self.raised.is_some() && now_ms >= self.deadline_ms {
                    return self.restore(SummonReason::Timeout);
                }
                if self.raised.is_none() {
                    if let Some(target) = self.pending.take() {
                        return self.raise(target, now_ms);
                    }
                }
                SummonOutcome::none("tick: nothing due")
            }
            SummonEvent::OwnTile => self.restore(SummonReason::OwnTile),
            SummonEvent::OutsideClick => self.restore(SummonReason::OutsideClick),
            SummonEvent::ScreenChanged => self.restore(SummonReason::ScreenChanged),
            SummonEvent::WindowInvalid => self.restore(SummonReason::WindowInvalid),
            SummonEvent::Shutdown => self.restore(SummonReason::Shutdown),
        }
    }
}

/// 一块已挂载屏的物理边界（虚拟桌面坐标）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenBounds {
    pub instance: String,
    pub rect: (i32, i32, i32, i32),
}

impl ScreenBounds {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.rect.0 && x < self.rect.2 && y >= self.rect.1 && y < self.rect.3
    }
}

/// 指针所在的已挂载屏。
///
/// F27 的语义是"鼠标所在、已连接且启用屏"，所以判据是**整块屏的物理边界**，
/// 不是 Dock 自己的窗口矩形——指针离 Dock 很远也必须能唤出。
pub fn pointer_target(x: i32, y: i32, screens: &[ScreenBounds]) -> Option<String> {
    screens
        .iter()
        .find(|s| s.contains(x, y))
        .map(|s| s.instance.clone())
}

/// 抬升后指针是否已经离开该屏（切屏）。
pub fn pointer_left_screen(x: i32, y: i32, instance: &str, screens: &[ScreenBounds]) -> bool {
    match screens.iter().find(|s| s.instance == instance) {
        Some(screen) => !screen.contains(x, y),
        // 屏已经不在了（断屏 / 重连换了标识）：按"已离开"处理。
        None => true,
    }
}

/// 一次点击是否落在"窗口之外"从而必须恢复。
///
/// `hit` 是 `WindowFromPoint` 的结果（已经归一到根窗口）；`None` 表示那里
/// 没有任何本进程窗口。**不能用整窗矩形判断**：图块之间的透明空隙会被
/// `SetWindowRgn` 裁掉、点击穿透到桌面，那种点击必须恢复。
pub fn click_is_outside(hit: Option<isize>, own: isize) -> bool {
    match hit {
        None => true,
        Some(h) => h != own,
    }
}

#[cfg(windows)]
pub mod win32 {
    //! 热键登记与“先摘后升”的临时置顶。只操作传入的本实例句柄。

    use super::{HOTKEY_ID, HOTKEY_MODS, HOTKEY_VK};
    use crate::windows::desktop_layer;
    use crate::windows::input_region;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, VK_LBUTTON,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowRect, IsWindowVisible,
        RegisterClassW, SetParent, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
        GWL_EXSTYLE, GWL_STYLE, HWND_MESSAGE, HWND_NOTOPMOST, HWND_TOPMOST, MSG, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE,
        WINDOW_STYLE, WNDCLASSW, WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
    };

    /// WndProc 置位；由 GPUI 侧轮询消费。
    static HOTKEY_PRESSED: AtomicBool = AtomicBool::new(false);
    static HOTKEY_WINDOW: AtomicIsize = AtomicIsize::new(0);
    static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);
    /// 上次观察到的左键物理状态，用于求“按下沿”。
    static LAST_LEFT_DOWN: AtomicBool = AtomicBool::new(false);

    const HOTKEY_CLASS: &str = "AstraDockGpuiHotkeyProbe";
    const WM_HOTKEY: u32 = 0x0312;

    pub fn take_hotkey_press() -> bool {
        HOTKEY_PRESSED.swap(false, Ordering::SeqCst)
    }

    unsafe extern "system" fn hotkey_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_HOTKEY && wparam.0 as i32 == HOTKEY_ID {
            HOTKEY_PRESSED.store(true, Ordering::SeqCst);
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn class_name() -> Vec<u16> {
        HOTKEY_CLASS.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 登记热键。冲突（1409 = 已被占用）原样带回错误码，由调用方如实报错并退出。
    pub fn register_hotkey() -> Result<(), u32> {
        unsafe {
            if !CLASS_REGISTERED.swap(true, Ordering::SeqCst) {
                let name = class_name();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(hotkey_wndproc),
                    lpszClassName: PCWSTR(name.as_ptr()),
                    ..Default::default()
                };
                if RegisterClassW(&wc) == 0 {
                    return Err(GetLastError().0);
                }
            }
            let name = class_name();
            let window = match CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                PCWSTR(name.as_ptr()),
                PCWSTR(name.as_ptr()),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            ) {
                Ok(w) => w,
                Err(e) => return Err(e.code().0 as u32),
            };
            HOTKEY_WINDOW.store(window.0 as isize, Ordering::SeqCst);
            if RegisterHotKey(
                Some(window),
                HOTKEY_ID,
                HOT_KEY_MODIFIERS(HOTKEY_MODS),
                HOTKEY_VK,
            )
            .is_err()
            {
                let code = GetLastError().0;
                let _ = DestroyWindow(window);
                HOTKEY_WINDOW.store(0, Ordering::SeqCst);
                return Err(code);
            }
            Ok(())
        }
    }

    /// 注销热键并销毁消息窗口。退出路径必须调用。
    pub fn unregister_hotkey() {
        unsafe {
            let raw = HOTKEY_WINDOW.swap(0, Ordering::SeqCst);
            if raw != 0 {
                let window = HWND(raw as *mut core::ffi::c_void);
                let _ = UnregisterHotKey(Some(window), HOTKEY_ID);
                let _ = DestroyWindow(window);
            }
        }
        HOTKEY_PRESSED.store(false, Ordering::SeqCst);
    }

    /// 左键按下沿（只观察，不吞截、不合成）。
    pub fn left_button_pressed_edge() -> bool {
        let down = unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
        let previous = LAST_LEFT_DOWN.swap(down, Ordering::SeqCst);
        down && !previous
    }

    pub fn cursor_position() -> Option<(i32, i32)> {
        unsafe {
            let mut p = windows::Win32::Foundation::POINT::default();
            if GetCursorPos(&mut p).is_ok() {
                Some((p.x, p.y))
            } else {
                None
            }
        }
    }

    pub fn cursor_in(rect: (i32, i32, i32, i32)) -> bool {
        match cursor_position() {
            Some((x, y)) => x >= rect.0 && x < rect.2 && y >= rect.1 && y < rect.3,
            None => false,
        }
    }

    pub fn window_rect(dock: isize) -> Option<(i32, i32, i32, i32)> {
        if dock == 0 || !desktop_layer::win32::alive(dock) {
            return None;
        }
        unsafe {
            let mut r = windows::Win32::Foundation::RECT::default();
            if GetWindowRect(input_region::win32::hwnd_from_raw(dock), &mut r).is_ok() {
                Some((r.left, r.top, r.right, r.bottom))
            } else {
                None
            }
        }
    }

    pub fn topmost(dock: isize) -> bool {
        if dock == 0 {
            return false;
        }
        unsafe {
            let ex = GetWindowLongPtrW(input_region::win32::hwnd_from_raw(dock), GWL_EXSTYLE);
            ex & WS_EX_TOPMOST.0 as isize != 0
        }
    }

    pub fn foreground() -> isize {
        unsafe { GetForegroundWindow().0 as isize }
    }

    /// 摘出桌面层并临时置顶：保持矩形、保持无激活。
    ///
    /// 先摘（SetParent NULL + 转回 popup）再升：WS_CHILD 子窗口的置顶位
    /// 会被系统忽略，顺序不能颠倒。
    pub fn raise(dock: isize) -> Result<(i32, i32, i32, i32), String> {
        if dock == 0 || !desktop_layer::win32::alive(dock) {
            return Err("invalid window".into());
        }
        let handle = input_region::win32::hwnd_from_raw(dock);
        unsafe {
            let rect = window_rect(dock).ok_or_else(|| "GetWindowRect failed".to_string())?;
            let style = GetWindowLongPtrW(handle, GWL_STYLE);
            let ex = GetWindowLongPtrW(handle, GWL_EXSTYLE);

            let _ = SetParent(handle, None);
            let popup = (style & !(WS_CHILD.0 as isize)) | WS_POPUP.0 as isize | WS_VISIBLE.0 as isize;
            SetWindowLongPtrW(handle, GWL_STYLE, popup);
            SetWindowLongPtrW(handle, GWL_EXSTYLE, ex & !(WS_EX_TOPMOST.0 as isize));
            let _ = SetWindowPos(
                handle,
                None,
                rect.0,
                rect.1,
                rect.2 - rect.0,
                rect.3 - rect.1,
                SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );

            if SetWindowPos(
                handle,
                Some(HWND_TOPMOST),
                rect.0,
                rect.1,
                rect.2 - rect.0,
                rect.3 - rect.1,
                SWP_NOACTIVATE | SWP_NOSIZE,
            )
            .is_err()
            {
                return Err("SetWindowPos(TOPMOST) failed".into());
            }
            if !topmost(dock) {
                return Err("TOPMOST readback mismatch".into());
            }
            if !IsWindowVisible(handle).as_bool() {
                let _ = ShowWindow(handle, SW_SHOWNOACTIVATE);
                if !IsWindowVisible(handle).as_bool() {
                    return Err("window not visible after raise".into());
                }
            }
            Ok(rect)
        }
    }

    /// 恢复：清 TOPMOST -> 重新挂回桌面层 -> 回读父链与 TOPMOST。
    pub fn restore(dock: isize, mode: desktop_layer::DesktopLayerMode) -> Result<(isize, isize), String> {
        if dock == 0 || !desktop_layer::win32::alive(dock) {
            return Err("invalid window".into());
        }
        let handle = input_region::win32::hwnd_from_raw(dock);
        unsafe {
            if SetWindowPos(
                handle,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .is_err()
            {
                return Err("SetWindowPos(NOTOPMOST) failed".into());
            }
            if topmost(dock) {
                return Err("TOPMOST still set after pre-clear".into());
            }
        }

        let report = desktop_layer::win32::attach(dock, mode, true);
        if !report.ok {
            return Err(format!("re-attach failed: {:?}", report.failure));
        }
        let snapshot = desktop_layer::win32::readback(dock, mode);
        if snapshot.topmost {
            return Err("TOPMOST residual after re-attach".into());
        }
        if !snapshot.visible {
            return Err("window not visible after re-attach".into());
        }
        Ok((snapshot.parent, snapshot.progman))
    }

    /// 恢复失败时的安全收尾：清掉 TOPMOST 并隐藏，绝不留置顶残留。
    pub fn force_clear(dock: isize) {
        if dock == 0 || !desktop_layer::win32::alive(dock) {
            return;
        }
        let handle = input_region::win32::hwnd_from_raw(dock);
        unsafe {
            let _ = SetWindowPos(
                handle,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(handle, SW_HIDE);
        }
    }

    /// 指针下真正接收输入的**根**窗口（`WindowFromPoint` + 归一到非子窗口）。
    ///
    /// GPUI 的窗口里可能嵌有子 HWND，直接比较会误判成"点在外面"。
    /// 返回 0 表示那里没有本线程可识别的窗口。
    pub fn window_from_point_root(x: i32, y: i32) -> isize {
        use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, WindowFromPoint, GA_ROOT};
        unsafe {
            let point = windows::Win32::Foundation::POINT { x, y };
            let hit = WindowFromPoint(point);
            if hit.0.is_null() {
                return 0;
            }
            let root = GetAncestor(hit, GA_ROOT);
            if root.0.is_null() {
                hit.0 as isize
            } else {
                root.0 as isize
            }
        }
    }

    /// 指针下窗口是否归属于给定实例（含桌面层里的子窗口）。
    pub fn pointer_hits(dock: isize, x: i32, y: i32) -> bool {
        if dock == 0 {
            return false;
        }
        let hit = window_from_point_root(x, y);
        hit == dock
    }

    /// 诊断：让出一次消息处理（不参与状态机）。
    pub fn pump_once() {
        unsafe {
            let mut msg = MSG::default();
            if GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
    }

    /// 补 WS_EX_TOOLWINDOW（无任务栏按钮），回读确认。
    pub fn ensure_tool_window(dock: isize) -> bool {
        if dock == 0 || !desktop_layer::win32::alive(dock) {
            return false;
        }
        unsafe {
            let handle = input_region::win32::hwnd_from_raw(dock);
            let ex = GetWindowLongPtrW(handle, GWL_EXSTYLE);
            SetWindowLongPtrW(handle, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW.0 as isize);
            GetWindowLongPtrW(handle, GWL_EXSTYLE) & WS_EX_TOOLWINDOW.0 as isize != 0
        }
    }
}
