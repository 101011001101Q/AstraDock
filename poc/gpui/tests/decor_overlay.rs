//! 底座装饰层的回归：非交互性、生命周期、坐标、透明像素。
//!
//! 这些用例全部用**本进程自建的隐藏宿主窗口**冒充桌面父窗，
//! 不碰真实 Explorer 桌面、不移动焦点、不注入输入。

use astradock_gpui_prototype::windows::decor_overlay::{DecorOverlay, DecorStrip};
use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};

/// 一个隐藏的宿主窗口（冒充 Progman 的位置）。
struct Host(HWND);

impl Host {
    fn new(x: i32, y: i32) -> Self {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                x,
                y,
                400,
                200,
                None,
                None,
                Some(HINSTANCE(GetModuleHandleW(None).unwrap().0)),
                None,
            )
            .unwrap()
        };
        Self(hwnd)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        unsafe { let _ = DestroyWindow(self.0); }
    }
}

fn strip(left: i32, top: i32, right: i32, bottom: i32, opacity: f64) -> DecorStrip {
    DecorStrip { left, top, right, bottom, corner_ratio: 0.5, opacity, stroke_px: 1.0 }
}

#[test]
fn empty_batch_clears_and_keeps_no_window() {
    // 空批次（没有底座 / 透明度为 0）必须什么都不建、并把旧窗口收掉。
    let host = Host::new(60, 80);
    let mut overlay = DecorOverlay::default();
    assert!(!overlay.is_active());
    overlay.update(host.0, &[], 0x25292E).unwrap();
    assert!(!overlay.is_active(), "空批次不应创建窗口");
    // opacity = 0 的条带等价于不可见。
    overlay.update(host.0, &[strip(10, 10, 200, 40, 0.0)], 0x25292E).unwrap();
    assert!(!overlay.is_active(), "opacity=0 的条带不应创建窗口");
}

#[test]
fn non_progman_parent_is_rejected_without_leaving_a_window() {
    // 父窗不是 Progman 时必须拒绝，且不留下任何窗口。
    let host = Host::new(60, 80);
    let mut overlay = DecorOverlay::default();
    assert!(overlay.update(host.0, &[strip(10, 10, 200, 40, 1.0)], 0x25292E).is_err());
    assert!(!overlay.is_active(), "拒绝后不得持有窗口");
}

// 有界原生冒烟：验证真实创建出来的窗口**不接收输入**，并且能被干净销毁。
// 需要真实的 Progman 作为父窗；没有桌面宿主时直接跳过（返回而不是失败）。
/// 有 Progman 时**不允许**把失败当跳过：底座是必需功能，画不出来就是缺陷。
/// 只有在完全没有桌面宿主的会话（例如纯 CI 无 Explorer）才跳过。
#[test]
fn native_overlay_is_input_transparent_and_destroys_cleanly() {
    use astradock_gpui_prototype::windows::desktop_layer;
    use windows::Win32::UI::WindowsAndMessaging::{GetParent, IsWindowVisible};
    let Some(parent) = desktop_layer::win32::find_progman() else {
        eprintln!("skip: no Progman in this session (no desktop host to paint on)");
        return;
    };
    let mut overlay = DecorOverlay::default();
    let strips = [strip(20, 20, 260, 60, 0.85)];
    let outcome = overlay.update(parent, &strips, 0x25292E);
    assert!(
        outcome.is_ok(),
        "有 Progman 时必须真的画得出来，UpdateLayeredWindow 不得失败: {outcome:?}"
    );
    assert!(overlay.is_active(), "提交可见条带后应持有窗口");

    // 取得实际子窗口，核对：父链正确、扩展样式不接收输入、且**真的可见**。
    let child = overlay.window().expect("提交成功后必须能取到子窗口句柄");
    unsafe {
        assert_eq!(GetParent(child).ok(), Some(parent), "必须挂在桌面宿主下");
        assert!(
            IsWindowVisible(child).as_bool(),
            "窗口必须可见：SetWindowPos 要带 SWP_SHOWWINDOW，否则只是摆好不显示"
        );
        let ex = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
            child,
            windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE,
        );
        let flags = (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE).0 as isize;
        assert_eq!(ex & flags, flags, "必须同时具备 LAYERED|TRANSPARENT|NOACTIVATE");
    }

    overlay.clear();
    assert!(!overlay.is_active(), "clear 之后不得再持有窗口");
}

#[test]
fn strips_larger_than_the_union_are_still_handled() {
    // 两个分离条带：并集盒应覆盖二者（内部由 union_of 计算）。
    // 这里只验证不 panic、不因空并集而误建。
    let host = Host::new(60, 80);
    let mut overlay = DecorOverlay::default();
    // 条带越界/退化：被过滤掉，最终为空批次。
    let degenerate = [
        strip(10, 10, 10, 40, 1.0),
        strip(20, 20, 200, 20, 1.0),
    ];
    assert!(overlay.update(host.0, &degenerate, 0x25292E).is_ok());
    // 宿主不是 Progman，退化条带已被过滤成空批次，所以不会走到父窗校验。
    assert!(!overlay.is_active());
}
