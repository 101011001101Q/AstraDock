//! Input bridge for a finger that starts on a visible shortcut row.

use std::{cell::{Cell, RefCell}, rc::Rc};

use gpui::{point, px, AsyncWindowContext, Bounds, Pixels, Point, WeakEntity};
use gpui_component::WindowExt as _;
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        HiDpi::GetDpiForWindow,
        Input::Pointer::{GetPointerInfo, POINTER_FLAG_CANCELED, POINTER_FLAG_PRIMARY, POINTER_INFO},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            IsWindow, PT_TOUCH, WM_NCDESTROY, WM_POINTERCAPTURECHANGED,
            WM_POINTERDOWN, WM_POINTERUP, WM_POINTERUPDATE,
        },
    }
};

use super::view::SettingsView;

#[derive(Clone, Copy)]
pub(super) struct HitRow {
    pub position: usize,
    pub slot: u32,
    pub bounds: Bounds<Pixels>,
}

pub(super) type TouchRows = Rc<RefCell<Vec<HitRow>>>;

pub(super) enum TouchEvent {
    Start { row: HitRow, point: Point<Pixels> },
    Move { row: Option<HitRow>, point: Point<Pixels> },
    End { row: Option<HitRow>, point: Point<Pixels> },
    Cancel,
}

struct NativeTouch {
    rows: TouchRows,
    contact: Cell<Option<u32>>,
    installed: Cell<bool>,
    view: WeakEntity<SettingsView>,
    window: RefCell<AsyncWindowContext>,
}

pub struct SettingsTouchSubclass {
    hwnd: HWND,
    state: Rc<NativeTouch>,
}

const SUBCLASS_ID: usize = 1;

impl SettingsTouchSubclass {
    pub(super) fn attach(
        hwnd: HWND,
        rows: TouchRows,
        view: WeakEntity<SettingsView>,
        window: AsyncWindowContext,
    ) -> Option<Self> {
        let state = Rc::new(NativeTouch {
            rows,
            contact: Cell::new(None),
            installed: Cell::new(false),
            view,
            window: RefCell::new(window),
        });
        let installed = unsafe {
            SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, Rc::as_ptr(&state) as usize)
        };
        state.installed.set(installed.as_bool());
        installed.as_bool().then(|| Self { hwnd, state })
    }
}

impl Drop for SettingsTouchSubclass {
    fn drop(&mut self) {
        self.state.contact.set(None);
        if self.state.installed.replace(false) && unsafe { IsWindow(Some(self.hwnd)) }.as_bool() {
            let _ = unsafe { RemoveWindowSubclass(self.hwnd, Some(subclass_proc), SUBCLASS_ID) };
        }
    }
}

impl NativeTouch {
    fn dispatch(&self, event: TouchEvent) -> bool {
        let Ok(mut window) = self.window.try_borrow_mut() else { return false; };
        window.update(|window, app| {
            let Some(view) = self.view.upgrade() else { return false; };
            // 右下锚定的重置确认框不是 Root 对话框，也要按模态处理。
            let reset_confirm = view.update(app, |view, _| view.reset_confirm_open());
            let modal = window.has_active_dialog(app) || window.has_active_sheet(app) || reset_confirm;
            if modal && matches!(event, TouchEvent::Start { .. }) {
                return false;
            }
            let event = if modal { TouchEvent::Cancel } else { event };
            view.update(app, |state, cx| state.handle_native_touch(event, window, cx))
        }).unwrap_or(false)
    }

    fn row_at(&self, point: Point<Pixels>) -> Option<HitRow> {
        self.rows.borrow().iter().copied().find(|row| row.bounds.contains(&point))
    }
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _identity: usize,
    data: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        let state = unsafe { &*(data as *const NativeTouch) };
        state.installed.set(false);
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID) };
    } else if matches!(message, WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERCAPTURECHANGED) {
        // The view owns one strong reference while the callback is installed.
        // Keep another for this dispatch in case the callback closes the view.
        let data = data as *const NativeTouch;
        unsafe { Rc::increment_strong_count(data) };
        let state = unsafe { Rc::from_raw(data) };
        if handle_pointer(&state, hwnd, message, (wparam.0 & 0xffff) as u32) {
            return LRESULT(0);
        }
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

fn handle_pointer(state: &NativeTouch, hwnd: HWND, message: u32, id: u32) -> bool {
    let mut info = POINTER_INFO::default();
    if message == WM_POINTERDOWN {
        if state.contact.get().is_some()
            || unsafe { GetPointerInfo(id, &mut info) }.is_err()
            || info.pointerType != PT_TOUCH
            || !info.pointerFlags.contains(POINTER_FLAG_PRIMARY)
            || info.pointerFlags.contains(POINTER_FLAG_CANCELED)
        {
            return false;
        }
        let Some(point) = logical_point(hwnd, info.ptPixelLocation) else { return false; };
        let Some(row) = state.row_at(point) else { return false; };
        if state.dispatch(TouchEvent::Start { row, point }) {
            state.contact.set(Some(id));
            return true;
        }
        return false;
    }
    if state.contact.get() != Some(id) {
        return false;
    }
    if message == WM_POINTERCAPTURECHANGED
        || unsafe { GetPointerInfo(id, &mut info) }.is_err()
        || info.pointerFlags.contains(POINTER_FLAG_CANCELED)
    {
        state.contact.set(None);
        state.dispatch(TouchEvent::Cancel);
        return true;
    }
    if let Some(point) = logical_point(hwnd, info.ptPixelLocation) {
        let row = state.row_at(point);
        if message == WM_POINTERUP {
            state.contact.set(None);
            state.dispatch(TouchEvent::End { row, point });
        } else {
            state.dispatch(TouchEvent::Move { row, point });
        }
    } else {
        state.contact.set(None);
        state.dispatch(TouchEvent::Cancel);
    }
    true
}

fn logical_point(hwnd: HWND, mut screen: POINT) -> Option<Point<Pixels>> {
    if !unsafe { ScreenToClient(hwnd, &mut screen) }.as_bool() {
        return None;
    }
    let scale = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.;
    Some(point(px(screen.x as f32 / scale), px(screen.y as f32 / scale)))
}
