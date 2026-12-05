//! Process-local ownership of the product's Windows summon hotkey.

use std::cell::Cell;

use windows::core::w;
use windows::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT,
    VK_LEFT, VK_NEXT, VK_PAUSE, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SNAPSHOT, VK_SPACE, VK_TAB,
    VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, RegisterClassW,
    SetWindowLongPtrW, GWLP_USERDATA, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY,
    WNDCLASSW,
};

use crate::settings::shortcuts::Hotkey;

const WINDOW_CLASS: windows::core::PCWSTR = w!("AstraDock.Product.Hotkey");
const REGISTRATION_ID: i32 = 1;

fn vk(key: &str) -> Option<u32> {
    let code = match key {
        "Space" => VK_SPACE,
        "Enter" => VK_RETURN,
        "Tab" => VK_TAB,
        "Escape" => VK_ESCAPE,
        "Backspace" => VK_BACK,
        "Delete" => VK_DELETE,
        "Insert" => VK_INSERT,
        "Home" => VK_HOME,
        "End" => VK_END,
        "PageUp" => VK_PRIOR,
        "PageDown" => VK_NEXT,
        "Left" => VK_LEFT,
        "Right" => VK_RIGHT,
        "Up" => VK_UP,
        "Down" => VK_DOWN,
        "PrintScreen" => VK_SNAPSHOT,
        "Pause" => VK_PAUSE,
        _ => {
            if let [byte] = key.as_bytes() {
                return (byte.is_ascii_uppercase() || byte.is_ascii_digit())
                    .then_some(*byte as u32);
            }
            let index = key.strip_prefix('F')?.parse::<u32>().ok()?;
            return (1..=24)
                .contains(&index)
                .then(|| VK_F1.0 as u32 + index - 1);
        }
    };
    Some(code.0 as u32)
}

fn modifiers(hotkey: &Hotkey) -> Option<HOT_KEY_MODIFIERS> {
    let m = hotkey.modifiers;
    let mut result = MOD_NOREPEAT;
    for (enabled, flag) in [
        (m.ctrl, MOD_CONTROL),
        (m.alt, MOD_ALT),
        (m.shift, MOD_SHIFT),
        (m.win, MOD_WIN),
    ] {
        if enabled {
            result |= flag;
        }
    }
    (result != MOD_NOREPEAT).then_some(result)
}

// The message window, registration and its callback data all live on the GPUI UI thread.
unsafe extern "system" fn wndproc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_HOTKEY && wparam.0 == REGISTRATION_ID as usize {
        let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Cell<bool>;
        if let Some(pressed) = unsafe { pointer.as_ref() } {
            pressed.set(true);
            return LRESULT(0);
        }
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

struct Registration {
    hwnd: HWND,
    pressed: Box<Cell<bool>>,
    hotkey: Hotkey,
}

impl Registration {
    fn open(hotkey: &Hotkey) -> Result<Self, String> {
        let vk = vk(&hotkey.key).ok_or_else(|| format!("无法登记主键 {}", hotkey.key))?;
        let mods = modifiers(hotkey).ok_or_else(|| "快捷唤出需要修饰键".to_owned())?;
        let pressed = Box::new(Cell::new(false));
        unsafe {
            let module = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let class = WNDCLASSW {
                hInstance: module.into(),
                lpszClassName: WINDOW_CLASS,
                lpfnWndProc: Some(wndproc),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                let error = windows::core::Error::from_win32();
                // Another registration in this process may already use this class.
                if error.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                    return Err(error.to_string());
                }
            }
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                WINDOW_CLASS,
                None,
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(module.into()),
                None,
            )
            .map_err(|e| e.to_string())?;
            let registration = Self {
                hwnd,
                pressed,
                hotkey: hotkey.clone(),
            };
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                &*registration.pressed as *const Cell<bool> as isize,
            );
            RegisterHotKey(Some(hwnd), REGISTRATION_ID, mods, vk)
                .map_err(|e| format!("{}：{e}", hotkey.canonical()))?;
            Ok(registration)
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), REGISTRATION_ID);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[derive(Default)]
pub struct ProductHotkey {
    registration: Option<Registration>,
}

impl ProductHotkey {
    pub fn current(&self) -> Option<&Hotkey> {
        self.registration
            .as_ref()
            .map(|registration| &registration.hotkey)
    }

    /// Prepare the replacement before releasing the old binding, so a conflict leaves
    /// the existing registration and its press dispatcher intact.
    pub fn set(&mut self, hotkey: Option<&Hotkey>) -> Result<(), String> {
        self.apply(hotkey, || Ok(()))
    }

    /// Publish the requested configuration between validation and activation.
    /// Failed writes drop the provisional registration and leave the prior one active.
    pub fn apply<T>(
        &mut self,
        hotkey: Option<&Hotkey>,
        publish: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        if hotkey == self.current() {
            return publish();
        }
        let replacement = hotkey.map(Registration::open).transpose()?;
        let result = publish()?;
        self.registration = replacement;
        Ok(result)
    }

    pub fn take_press(&self) -> bool {
        self.registration
            .as_ref()
            .is_some_and(|registration| registration.pressed.replace(false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::shortcuts::parse_hotkey;

    #[test]
    fn maps_accepted_hotkey_families() {
        for (text, expected) in [
            ("Ctrl+D", b'D' as u32),
            ("Ctrl+1", b'1' as u32),
            ("Ctrl+F24", VK_F1.0 as u32 + 23),
            ("Alt+PageDown", VK_NEXT.0 as u32),
        ] {
            let hotkey = parse_hotkey(text).unwrap();
            assert_eq!(vk(&hotkey.key), Some(expected));
        }
        assert_eq!(vk("F25"), None);
        assert_eq!(vk("foo"), None);
        let multi = parse_hotkey("Ctrl+Shift+Alt+Win+D").unwrap();
        assert_eq!(
            modifiers(&multi),
            Some(MOD_NOREPEAT | MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_WIN)
        );
    }
}
