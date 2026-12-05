//! A second launch can ask the running AstraDock process to show Settings.

use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
};

const EVENT: windows::core::PCWSTR = w!("Local\\AstraDock.GPUI.ShowSettings");

pub struct Activation(HANDLE);

impl Activation {
    pub fn listen() -> Result<Self, String> {
        unsafe { CreateEventW(None, false, false, EVENT) }
            .map(Self)
            .map_err(|error| error.to_string())
    }

    pub fn isolated() -> Result<Self, String> {
        unsafe { CreateEventW(None, false, false, None) }
            .map(Self)
            .map_err(|error| error.to_string())
    }

    pub fn notify_existing() -> bool {
        unsafe {
            let Ok(handle) = OpenEventW(EVENT_MODIFY_STATE, false, EVENT) else {
                return false;
            };
            let notified = SetEvent(handle).is_ok();
            let _ = CloseHandle(handle);
            notified
        }
    }

    pub fn take_requested(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for Activation {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}
