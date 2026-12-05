//! F13c：左侧底部保存状态与右下按钮的定向回归（无窗口、纯逻辑）。

use astradock_gpui_prototype::settings::footer_status::{status, FooterInput, FooterTone};

const LOCATION: &str = r"D:\Users\fixture\AppData\Roaming\AstraDock";

fn input() -> FooterInput<'static> {
    FooterInput {
        saving: false,
        last_error: None,
        ui_error: None,
        dirty: false,
        hotkey_dirty: false,
        last_saved_location: None,
        config_location: LOCATION,
        read_only_reason: None,
    }
}

#[test]
fn clean_state_keeps_full_location_and_both_actions_ready() {
    let result = status(input());
    assert_eq!(result.label, "所有修改已同步");
    assert_eq!(result.tone, FooterTone::Muted);
    assert_eq!(result.location, LOCATION);
    assert!(result.read_only.is_none());
    assert!(!result.discard_visible);
    assert!(result.save_enabled);
    assert!(result.reset_enabled);
}

#[test]
fn saving_beats_a_previous_error() {
    let result = status(FooterInput {
        saving: true,
        last_error: Some("上一轮的失败"),
        dirty: true,
        ..input()
    });
    assert_eq!(result.label, "保存中…");
    assert_eq!(result.tone, FooterTone::Accent);
    assert!(result.discard_visible);
}

#[test]
fn save_failure_beats_dirty_and_stays_visible() {
    let result = status(FooterInput {
        last_error: Some("磁盘已满"),
        dirty: true,
        ..input()
    });
    assert_eq!(result.label, "保存失败：磁盘已满");
    assert_eq!(result.tone, FooterTone::Danger);
    assert!(result.discard_visible);
}

#[test]
fn operation_error_keeps_the_location_for_diagnosis() {
    let result = status(FooterInput {
        ui_error: Some("该目标已绑定在别处"),
        ..input()
    });
    assert_eq!(result.label, "操作未生效：该目标已绑定在别处");
    assert_eq!(result.tone, FooterTone::Danger);
    assert_eq!(result.location, LOCATION);
}

#[test]
fn dirty_or_pending_hotkey_shows_discard_on_the_left() {
    let dirty = status(FooterInput { dirty: true, ..input() });
    assert_eq!(dirty.label, "有未保存的修改");
    assert!(dirty.discard_visible);
    let hotkey = status(FooterInput { hotkey_dirty: true, ..input() });
    assert_eq!(hotkey.label, "热键修改尚未登记");
    assert!(hotkey.discard_visible);
}

#[test]
fn read_only_disables_both_bottom_right_actions_and_shows_reason() {
    let result = status(FooterInput {
        read_only_reason: Some("本屏有 21 个槽位超出上限"),
        dirty: true,
        ..input()
    });
    assert_eq!(result.read_only.as_deref(), Some("本屏有 21 个槽位超出上限"));
    assert!(!result.save_enabled);
    assert!(!result.reset_enabled);
    assert!(result.discard_visible);
}

#[test]
fn saved_receipt_names_the_exact_location() {
    let result = status(FooterInput {
        last_saved_location: Some(LOCATION),
        ..input()
    });
    assert_eq!(result.label, format!("已保存到 {LOCATION}"));
    assert_eq!(result.tone, FooterTone::Accent);
}
