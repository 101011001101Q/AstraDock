//! F08 native preview of the Dock's existing physical trigger rectangle.
//!
//! Owned and updated on the GPUI UI thread. Each border strip is a layered,
//! input-transparent child of Progman, independent of the Dock's window region.

use windows::{
    core::{w, Error, Result},
    Win32::{
        Foundation::{
            COLORREF, ERROR_CLASS_ALREADY_EXISTS, E_FAIL, E_INVALIDARG, HINSTANCE, HWND, LPARAM,
            LRESULT, POINT, RECT, WPARAM,
        },
        Graphics::Gdi::{
            BeginPaint, ClientToScreen, CreateSolidBrush, DeleteObject, EndPaint, FillRect,
            PAINTSTRUCT,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::{
            HiDpi::{
                SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            },
            WindowsAndMessaging::{
                BeginDeferWindowPos, CreateWindowExW, DefWindowProcW, DeferWindowPos,
                DestroyWindow, EndDeferWindowPos, GetClassNameW, GetParent, GetWindowLongPtrW,
                GetWindowThreadProcessId, RegisterClassW, SetLayeredWindowAttributes, SetParent,
                SetWindowLongPtrW, GWL_STYLE, HTTRANSPARENT, HWND_TOP, LWA_ALPHA, MA_NOACTIVATE,
                SWP_NOACTIVATE, SWP_SHOWWINDOW, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCHITTEST,
                WM_PAINT, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
            },
        },
    },
};

const CLASS: windows::core::PCWSTR = w!("AstraDock.Gpui.RevealOverlay");
const GREEN: COLORREF = COLORREF(0x0059_c734);

#[derive(Default)]
pub struct RevealOverlay {
    parent: HWND,
    bars: Vec<HWND>,
    last_placement: Vec<(i32, i32, i32, i32)>,
}

impl RevealOverlay {
    /// Screen-physical rectangle used by the Dock's trigger predicate, already
    /// clipped to the relevant work area. Retry with the current Progman HWND
    /// after Explorer recovery. An empty rectangle clears even with no parent.
    pub fn update(&mut self, desktop_parent: HWND, trigger_screen_px: RECT) -> Result<()> {
        let result = (|| {
            let strips = border_strips(trigger_screen_px)?;
            if strips.is_empty() {
                self.clear();
                return Ok(());
            }

            let mut name = [0u16; 16];
            let len = unsafe { GetClassNameW(desktop_parent, &mut name) };
            if len <= 0
                || !name[..len as usize]
                    .iter()
                    .copied()
                    .eq("Progman".encode_utf16())
            {
                return Err(Error::new(
                    E_INVALIDARG,
                    "F08 desktop parent is not Progman",
                ));
            }

            self.update_bars(desktop_parent, &strips)
        })();
        if result.is_err() {
            self.clear();
        }
        result
    }

    /// Close this preview, for example on leaving the settings page.
    pub fn clear(&mut self) {
        for bar in self.bars.drain(..) {
            if is_owned_by_current_thread(bar) {
                let _ = unsafe { DestroyWindow(bar) };
            }
        }
        self.parent = HWND::default();
        self.last_placement.clear();
    }

    fn update_bars(&mut self, parent: HWND, strips: &[RECT]) -> Result<()> {
        let _dpi = PhysicalCoordinates::enter()?;
        let mut origin = POINT::default();
        if !unsafe { ClientToScreen(parent, &mut origin) }.as_bool() {
            return Err(Error::new(
                E_FAIL,
                "F08 cannot measure desktop client origin",
            ));
        }
        let placement = strips
            .iter()
            .map(|strip| {
                Ok((
                    subtract(strip.left, origin.x)?,
                    subtract(strip.top, origin.y)?,
                    subtract(strip.right, strip.left)?,
                    subtract(strip.bottom, strip.top)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;

        if self.parent != parent
            || self.bars.len() != strips.len()
            || self.bars.iter().any(|bar| {
                !is_owned_by_current_thread(*bar)
                    || (unsafe { GetParent(*bar) }).ok() != Some(parent)
            })
        {
            self.clear();
            self.parent = parent;
            let instance = register_class()?;
            for _ in strips {
                self.make_bar(parent, instance)?;
            }
        }

        if self.last_placement != placement
            || !self.bars.iter().all(|bar| unsafe {
                (GetWindowLongPtrW(*bar, GWL_STYLE) & WS_VISIBLE.0 as isize) != 0
            })
        {
            // HWND_TOP only affects order among Progman's children.
            let mut batch = unsafe { BeginDeferWindowPos(self.bars.len() as i32)? };
            for (&bar, &(x, y, width, height)) in self.bars.iter().zip(&placement) {
                batch = unsafe {
                    DeferWindowPos(
                        batch,
                        bar,
                        Some(HWND_TOP),
                        x,
                        y,
                        width,
                        height,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    )?
                };
            }
            unsafe { EndDeferWindowPos(batch)? };
            self.last_placement = placement;
        }
        Ok(())
    }

    fn make_bar(&mut self, parent: HWND, instance: HINSTANCE) -> Result<()> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                CLASS,
                w!(""),
                WS_POPUP | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        self.bars.push(hwnd);
        unsafe {
            let before = GetWindowLongPtrW(hwnd, GWL_STYLE);
            let child = (before & !(WS_POPUP.0 as isize)) | WS_CHILD.0 as isize;
            SetWindowLongPtrW(hwnd, GWL_STYLE, child);
            if GetWindowLongPtrW(hwnd, GWL_STYLE) != child {
                return Err(Error::new(
                    E_FAIL,
                    "F08 overlay child style did not take effect",
                ));
            }
            // Like the Tauri implementation, create hidden, then attach; a null
            // previous parent is normal, so use parent readback as the criterion.
            let attached = SetParent(hwnd, Some(parent));
            if GetParent(hwnd).ok() != Some(parent) {
                return Err(attached.err().unwrap_or_else(|| {
                    Error::new(E_FAIL, "F08 overlay parent did not take effect")
                }));
            }
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        }
        Ok(())
    }
}

impl Drop for RevealOverlay {
    fn drop(&mut self) {
        self.clear();
    }
}

fn is_owned_by_current_thread(hwnd: HWND) -> bool {
    unsafe { GetWindowThreadProcessId(hwnd, None) == GetCurrentThreadId() }
}

struct PhysicalCoordinates(DPI_AWARENESS_CONTEXT);

impl PhysicalCoordinates {
    fn enter() -> Result<Self> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.0.is_null() {
            Err(Error::from_win32())
        } else {
            Ok(Self(previous))
        }
    }
}

impl Drop for PhysicalCoordinates {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

fn register_class() -> Result<HINSTANCE> {
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        lpszClassName: CLASS,
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        let error = Error::from_win32();
        if error.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(error);
        }
    }
    Ok(instance)
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match message {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut paint);
            if !hdc.0.is_null() {
                let brush = CreateSolidBrush(GREEN);
                if !brush.0.is_null() {
                    FillRect(hdc, &paint.rcPaint, brush);
                    let _ = DeleteObject(brush.into());
                }
                let _ = EndPaint(hwnd, &paint);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

fn subtract(value: i32, origin: i32) -> Result<i32> {
    value.checked_sub(origin).ok_or_else(|| {
        Error::new(
            E_INVALIDARG,
            "F08 overlay coordinates exceed the Win32 range",
        )
    })
}

fn border_strips(rect: RECT) -> Result<Vec<RECT>> {
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return Ok(Vec::new());
    }

    let width = subtract(rect.right, rect.left)?;
    let height = subtract(rect.bottom, rect.top)?;
    let horizontal_top = rect.top + height.min(2);
    let horizontal_bottom = rect.bottom - (height - (horizontal_top - rect.top)).min(2);
    let mut strips = vec![RECT {
        bottom: horizontal_top,
        ..rect
    }];
    if horizontal_bottom < rect.bottom {
        strips.push(RECT {
            top: horizontal_bottom,
            ..rect
        });
    }
    if horizontal_bottom > horizontal_top {
        let left_edge = rect.left + width.min(2);
        let right_edge = rect.right - (width - (left_edge - rect.left)).min(2);
        strips.push(RECT {
            top: horizontal_top,
            right: left_edge,
            bottom: horizontal_bottom,
            ..rect
        });
        if right_edge < rect.right {
            strips.push(RECT {
                left: right_edge,
                top: horizontal_top,
                bottom: horizontal_bottom,
                ..rect
            });
        }
    }
    Ok(strips)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsWindow, IsWindowVisible, SendMessageW, GWL_EXSTYLE,
    };

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn physical_outline_keeps_negative_origin_and_two_pixel_edges() {
        let strips = border_strips(rect(-1500, -200, -1380, -140)).unwrap();
        assert_eq!(
            strips,
            [
                rect(-1500, -200, -1380, -198),
                rect(-1500, -142, -1380, -140),
                rect(-1500, -198, -1498, -142),
                rect(-1382, -198, -1380, -142),
            ]
        );
    }

    #[test]
    fn tiny_outline_is_inset_and_never_overlaps() {
        for width in 1..=7 {
            for height in 1..=7 {
                let strips = border_strips(rect(0, 0, width, height)).unwrap();
                for y in 0..height {
                    for x in 0..width {
                        let expected = x < 2 || y < 2 || x >= width - 2 || y >= height - 2;
                        let count = strips
                            .iter()
                            .filter(|r| r.left <= x && x < r.right && r.top <= y && y < r.bottom)
                            .count();
                        assert_eq!(count, usize::from(expected), "{width}x{height} at {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn empty_outline_clears_and_unrepresentable_width_fails() {
        assert!(border_strips(rect(3, 0, 3, 50)).unwrap().is_empty());
        assert!(border_strips(rect(3, 0, 1, 50)).unwrap().is_empty());
        assert!(border_strips(rect(0, 50, 8, 4)).unwrap().is_empty());
        assert!(border_strips(rect(i32::MIN, 0, i32::MAX, 50)).is_err());
    }

    // Bounded native smoke. Both mock desktop hosts remain hidden; no real
    // Explorer window, focus manipulation, or pointer injection is involved.
    #[test]
    fn hidden_native_preview_moves_reparents_and_destroys_strips() {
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
                        240,
                        160,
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
                unsafe { DestroyWindow(self.0) }.unwrap();
            }
        }

        fn check_bars(preview: &RevealOverlay, parent: HWND, strips: &[RECT]) {
            assert_eq!(preview.bars.len(), strips.len());
            for (&bar, &expected) in preview.bars.iter().zip(strips) {
                unsafe {
                    assert_eq!(GetParent(bar).unwrap(), parent);
                    let ex_style = GetWindowLongPtrW(bar, GWL_EXSTYLE);
                    let flags = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
                    assert_eq!(ex_style & flags.0 as isize, flags.0 as isize);
                    assert!(!IsWindowVisible(bar).as_bool());
                    let mut actual = RECT::default();
                    GetWindowRect(bar, &mut actual).unwrap();
                    assert_eq!(actual, expected);
                    assert_eq!(
                        SendMessageW(bar, WM_NCHITTEST, None, None),
                        LRESULT(HTTRANSPARENT as isize)
                    );
                    assert_eq!(
                        SendMessageW(bar, WM_MOUSEACTIVATE, None, None),
                        LRESULT(MA_NOACTIVATE as isize)
                    );
                }
            }
        }

        let _dpi = PhysicalCoordinates::enter().unwrap();
        let parent = Host::new(100, 120);
        let replacement = Host::new(105, 125);
        let mut preview = RevealOverlay::default();

        let strips = border_strips(rect(108, 128, 180, 166)).unwrap();
        preview.update_bars(parent.0, &strips).unwrap();
        check_bars(&preview, parent.0, &strips);
        let first = preview.bars.clone();

        let moved = border_strips(rect(115, 140, 205, 177)).unwrap();
        preview.update_bars(parent.0, &moved).unwrap();
        check_bars(&preview, parent.0, &moved);
        assert_eq!(preview.bars, first);

        preview.update_bars(replacement.0, &moved).unwrap();
        assert!(first
            .iter()
            .all(|&old| !unsafe { IsWindow(Some(old)) }.as_bool()));
        check_bars(&preview, replacement.0, &moved);

        let expired = preview.bars[0];
        unsafe { DestroyWindow(expired) }.unwrap();
        preview.update_bars(replacement.0, &moved).unwrap();
        check_bars(&preview, replacement.0, &moved);
        assert_ne!(preview.bars[0], expired);

        let open = preview.bars.clone();
        preview.update(HWND::default(), RECT::default()).unwrap();
        assert!(open
            .iter()
            .all(|&bar| !unsafe { IsWindow(Some(bar)) }.as_bool()));
        preview.update_bars(replacement.0, &moved).unwrap();
        let open = preview.bars.clone();
        drop(preview);
        assert!(open
            .iter()
            .all(|&bar| !unsafe { IsWindow(Some(bar)) }.as_bool()));
    }
}
