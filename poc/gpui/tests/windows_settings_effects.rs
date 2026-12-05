#![cfg(windows)]

use astradock_gpui_prototype::{
    config::SoundSettings,
    services::{autostart, click_sound},
    settings::shortcuts::parse_hotkey,
    windows::product_hotkey::ProductHotkey,
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{RegDeleteKeyW, HKEY_CURRENT_USER},
    },
};

struct RegistrySandbox(String);

impl Drop for RegistrySandbox {
    fn drop(&mut self) {
        let name: Vec<u16> = self.0.encode_utf16().chain([0]).collect();
        let status = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(name.as_ptr())) };
        if !std::thread::panicking() {
            assert!(
                matches!(status, ERROR_FILE_NOT_FOUND | ERROR_SUCCESS),
                "{status:?}"
            );
        }
    }
}

#[test]
fn autostart_changes_and_reads_back_the_real_windows_registry_in_a_sandbox() {
    let key = RegistrySandbox(format!(
        r"Software\AstraDock-Registry-Check-{}",
        std::process::id()
    ));
    let store = autostart::WinRunStore::for_test_key(&key.0, autostart::VALUE_NAME);
    let exe = std::env::current_exe().unwrap();
    assert!(!autostart::status_with(&store, &exe).unwrap().registered);
    let enabled = autostart::set_enabled_with(&store, &exe, true).unwrap();
    assert!(enabled.registered && enabled.matches_current);
    assert_eq!(
        enabled.target.as_deref(),
        Some(autostart::command_line_for(&exe).as_str())
    );
    assert_eq!(autostart::status_with(&store, &exe).unwrap(), enabled);
    assert!(
        !autostart::set_enabled_with(&store, &exe, false)
            .unwrap()
            .registered
    );
    assert!(!autostart::status_with(&store, &exe).unwrap().registered);
}

#[test]
fn native_hotkey_registers_conflicts_and_can_be_cleared() {
    let target = parse_hotkey("Ctrl+Shift+Alt+F23").unwrap();
    let mut first = ProductHotkey::default();
    let mut second = ProductHotkey::default();
    first.set(Some(&target)).unwrap();
    assert_eq!(first.current(), Some(&target));
    assert!(second.set(Some(&target)).is_err());
    assert!(second.current().is_none());
    first.set(None).unwrap();
    assert!(first.current().is_none());
    second.set(Some(&target)).unwrap();
    second.set(None).unwrap();
    assert!(second.current().is_none());
}

#[test]
#[ignore = "plays three quiet test tones through the actual Windows audio endpoint"]
fn windows_accepts_all_three_click_sound_previews() {
    for name in ["bright", "soft", "deep"] {
        let sound = SoundSettings {
            name: name.into(),
            volume: 4.,
            ..Default::default()
        };
        click_sound::play(&sound, true).unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}
