//! 任务 4：F27 临时唤出的状态转移，以及任务 3 之后 only-aboveIcons 的模式契约。

use astradock_gpui_prototype::windows::desktop_layer::{
    ConfigMode, DesktopLayerMode, ModeArg,
};
use astradock_gpui_prototype::windows::summon::{
    self, ScreenBounds, SummonAction, SummonEvent, SummonReason, SummonState, HOTKEY_MODS,
    HOTKEY_VK, MAX_RAISED_MS,
};

fn inst(name: &str) -> Option<String> {
    Some(name.to_string())
}

#[test]
fn hotkey_raises_the_screen_under_the_pointer_only() {
    let mut state = SummonState::default();
    let outcome = state.handle(SummonEvent::Hotkey { now_ms: 0, target: inst("DISPLAY2") });
    assert_eq!(
        outcome.action,
        SummonAction::Raise { instance: "DISPLAY2".into() }
    );
    assert_eq!(state.raised_instance(), Some("DISPLAY2"));
    assert_eq!(state.deadline_ms(), MAX_RAISED_MS);
}

#[test]
fn hotkey_with_no_screen_under_pointer_does_nothing() {
    let mut state = SummonState::default();
    let outcome = state.handle(SummonEvent::Hotkey { now_ms: 0, target: None });
    assert_eq!(outcome.action, SummonAction::None);
    assert!(!state.is_raised());
    assert!(outcome.note.contains("pointer"));
}

#[test]
fn second_hotkey_on_same_screen_toggles_back() {
    let mut state = SummonState::default();
    state.handle(SummonEvent::Hotkey { now_ms: 0, target: inst("DISPLAY1") });
    let outcome = state.handle(SummonEvent::Hotkey { now_ms: 500, target: inst("DISPLAY1") });
    assert_eq!(
        outcome.action,
        SummonAction::Restore { instance: "DISPLAY1".into(), reason: SummonReason::Toggle }
    );
    assert!(!state.is_raised());
}

#[test]
fn hotkey_on_other_screen_restores_first_and_never_raises_two() {
    let mut state = SummonState::default();
    state.handle(SummonEvent::Hotkey { now_ms: 0, target: inst("DISPLAY1") });
    let outcome = state.handle(SummonEvent::Hotkey { now_ms: 100, target: inst("DISPLAY2") });
    assert_eq!(
        outcome.action,
        SummonAction::Restore { instance: "DISPLAY1".into(), reason: SummonReason::Superseded }
    );
    assert!(!state.is_raised(), "two screens must never be topmost at once");
    assert_eq!(state.pending(), Some("DISPLAY2"));

    // 下一 tick 才抬升新目标，中间没有任何时刻两屏同时置顶。
    let next = state.handle(SummonEvent::Tick { now_ms: 140 });
    assert_eq!(
        next.action,
        SummonAction::Raise { instance: "DISPLAY2".into() }
    );
    assert_eq!(state.raised_instance(), Some("DISPLAY2"));
}

#[test]
fn timeout_restores_at_ten_seconds_and_not_before() {
    let mut state = SummonState::default();
    state.handle(SummonEvent::Hotkey { now_ms: 0, target: inst("DISPLAY1") });

    let early = state.handle(SummonEvent::Tick { now_ms: MAX_RAISED_MS - 1 });
    assert_eq!(early.action, SummonAction::None);
    assert!(state.is_raised());

    let due = state.handle(SummonEvent::Tick { now_ms: MAX_RAISED_MS });
    assert_eq!(
        due.action,
        SummonAction::Restore { instance: "DISPLAY1".into(), reason: SummonReason::Timeout }
    );
    assert!(!state.is_raised());
}

#[test]
fn own_tile_click_restores() {
    let mut state = SummonState::default();
    state.handle(SummonEvent::Hotkey { now_ms: 0, target: inst("DISPLAY1") });
    let outcome = state.handle(SummonEvent::OwnTile);
    assert_eq!(
        outcome.action,
        SummonAction::Restore { instance: "DISPLAY1".into(), reason: SummonReason::OwnTile }
    );
}

#[test]
fn outside_click_restores_without_swallowing() {
    let mut state = SummonState::default();
    state.handle(SummonEvent::Hotkey { now_ms: 0, target: inst("DISPLAY1") });
    let outcome = state.handle(SummonEvent::OutsideClick);
    assert_eq!(
        outcome.action,
        SummonAction::Restore { instance: "DISPLAY1".into(), reason: SummonReason::OutsideClick }
    );
    // 状态机只产出"恢复"，从不产出任何吞点击/合成输入的指令。
    assert!(!matches!(outcome.action, SummonAction::Raise { .. }));
}

#[test]
fn screen_change_window_invalid_and_shutdown_all_restore() {
    for (event, reason) in [
        (SummonEvent::ScreenChanged, SummonReason::ScreenChanged),
        (SummonEvent::WindowInvalid, SummonReason::WindowInvalid),
        (SummonEvent::Shutdown, SummonReason::Shutdown),
    ] {
        let mut state = SummonState::default();
        state.handle(SummonEvent::Hotkey { now_ms: 0, target: inst("DISPLAY1") });
        let outcome = state.handle(event);
        assert_eq!(
            outcome.action,
            SummonAction::Restore { instance: "DISPLAY1".into(), reason },
            "every exit path must restore"
        );
        assert!(!state.is_raised());
    }
}

#[test]
fn restore_when_not_raised_is_a_no_op() {
    let mut state = SummonState::default();
    for event in [
        SummonEvent::OutsideClick,
        SummonEvent::OwnTile,
        SummonEvent::WindowInvalid,
        SummonEvent::Shutdown,
    ] {
        let outcome = state.handle(event);
        assert_eq!(outcome.action, SummonAction::None);
    }
}

#[test]
fn pending_target_is_dropped_if_state_is_reset_by_shutdown() {
    let mut state = SummonState::default();
    state.handle(SummonEvent::Hotkey { now_ms: 0, target: inst("DISPLAY1") });
    state.handle(SummonEvent::Hotkey { now_ms: 10, target: inst("DISPLAY2") });
    let outcome = state.handle(SummonEvent::Shutdown);
    assert_eq!(outcome.action, SummonAction::None, "already restored by supersede");
    assert!(!state.is_raised());
}

#[test]
fn hotkey_constants_are_fixed_and_documented() {
    // Ctrl+Alt+F10：MOD_CONTROL|MOD_ALT|MOD_NOREPEAT，VK 0x79。
    assert_eq!(HOTKEY_MODS, 0x0002 | 0x0001 | 0x4000);
    assert_eq!(HOTKEY_VK, 0x79);
    assert_eq!(MAX_RAISED_MS, 10_000);
}

// ---------- F27 选屏依据：整块屏的物理边界，不是 Dock 窗口矩形 ----------

fn screens() -> Vec<ScreenBounds> {
    vec![
        ScreenBounds { instance: "DISPLAY1@2560x1600@0,0".into(), rect: (0, 0, 2560, 1600) },
        ScreenBounds {
            instance: "DISPLAY2@3840x2160@2560,0".into(),
            rect: (2560, 0, 6400, 2160),
        },
    ]
}

#[test]
fn pointer_far_away_from_the_dock_still_selects_its_screen() {
    // 真机尺寸：Dock 是 690x180 位于 (935,682)-(1625,862)。
    // 指针在屏幕左上角，离 Dock 很远，仍必须选中 DISPLAY1。
    let dock_rect = (935, 682, 1625, 862);
    let pointer = (12, 8);
    assert!(
        pointer.0 < dock_rect.0 || pointer.1 < dock_rect.1,
        "test precondition: pointer is outside the dock rect"
    );
    assert_eq!(
        summon::pointer_target(pointer.0, pointer.1, &screens()).as_deref(),
        Some("DISPLAY1@2560x1600@0,0")
    );
}

#[test]
fn pointer_on_the_second_screen_selects_that_instance() {
    assert_eq!(
        summon::pointer_target(3000, 100, &screens()).as_deref(),
        Some("DISPLAY2@3840x2160@2560,0")
    );
    // 负原点场景同样成立。
    let negative = vec![ScreenBounds {
        instance: "DISPLAY3@1920x1080@-1920,0".into(),
        rect: (-1920, 0, 0, 1080),
    }];
    assert_eq!(
        summon::pointer_target(-1900, 50, &negative).as_deref(),
        Some("DISPLAY3@1920x1080@-1920,0")
    );
}

#[test]
fn pointer_outside_every_screen_has_no_target() {
    assert_eq!(summon::pointer_target(9999, 9999, &screens()), None);
}

#[test]
fn screen_boundary_is_half_open_so_screens_do_not_overlap() {
    let s = screens();
    // 2560 属于 DISPLAY2 的左边界，不属于 DISPLAY1 的右边界。
    assert_eq!(
        summon::pointer_target(2560, 10, &s).as_deref(),
        Some("DISPLAY2@3840x2160@2560,0")
    );
    assert_eq!(
        summon::pointer_target(2559, 10, &s).as_deref(),
        Some("DISPLAY1@2560x1600@0,0")
    );
}

#[test]
fn leaving_the_raised_screen_is_detected_for_switching() {
    let s = screens();
    assert!(!summon::pointer_left_screen(100, 100, "DISPLAY1@2560x1600@0,0", &s));
    assert!(summon::pointer_left_screen(3000, 100, "DISPLAY1@2560x1600@0,0", &s));
    // 断屏 / 标识变化：按已离开处理，避免卡在抬升状态。
    assert!(summon::pointer_left_screen(100, 100, "GONE", &s));
}

// ---------- 外点判据：命中窗口，而不是整窗矩形 ----------

#[test]
fn transparent_gap_between_tiles_counts_as_outside() {
    // 图块之间的空隙被 SetWindowRgn 裁掉，点击会穿透到桌面：
    // WindowFromPoint 返回桌面窗口，必须判为"在外"从而恢复。
    let own = 0x1000isize;
    let desktop = 0x2222isize;
    assert!(summon::click_is_outside(Some(desktop), own));
}

#[test]
fn clicking_inside_our_own_window_is_not_outside() {
    let own = 0x1000isize;
    assert!(!summon::click_is_outside(Some(own), own));
}

#[test]
fn no_window_under_pointer_counts_as_outside() {
    assert!(summon::click_is_outside(None, 0x1000));
}

// ---------- 模式契约：belowIcons 已移除 ----------

#[test]
fn cli_accepts_aboveicons_and_none() {
    assert_eq!(DesktopLayerMode::parse_cli("aboveIcons"), ModeArg::Mount(DesktopLayerMode::AboveIcons));
    assert_eq!(DesktopLayerMode::parse_cli(" ABOVE_ICONS "), ModeArg::Mount(DesktopLayerMode::AboveIcons));
    assert_eq!(DesktopLayerMode::parse_cli("none"), ModeArg::NoMount);
    assert_eq!(DesktopLayerMode::parse_cli(""), ModeArg::NoMount);
}

#[test]
fn cli_rejects_removed_belowicons_instead_of_downgrading_it() {
    for raw in ["belowIcons", "BELOW_ICONS", "below"] {
        match DesktopLayerMode::parse_cli(raw) {
            ModeArg::Invalid(value) => assert_eq!(value.to_ascii_lowercase(), raw.to_ascii_lowercase()),
            other => panic!("belowIcons must not be accepted, got {other:?}"),
        }
    }
}

#[test]
fn cli_rejects_unknown_modes_instead_of_silently_mounting() {
    assert!(matches!(DesktopLayerMode::parse_cli("garbage"), ModeArg::Invalid(_)));
    assert!(matches!(DesktopLayerMode::parse_cli("1"), ModeArg::Invalid(_)));
}

#[test]
fn config_import_maps_below_icons_to_above_icons() {
    let mapped: ConfigMode = DesktopLayerMode::from_config(Some("belowIcons"));
    assert_eq!(mapped.mode, Some(DesktopLayerMode::AboveIcons));
    assert_eq!(mapped.mapped_from.as_deref(), Some("belowIcons"));
}

#[test]
fn config_import_keeps_above_icons_untouched() {
    let direct = DesktopLayerMode::from_config(Some("aboveIcons"));
    assert_eq!(direct.mode, Some(DesktopLayerMode::AboveIcons));
    assert!(direct.mapped_from.is_none());

    let missing = DesktopLayerMode::from_config(None);
    assert_eq!(missing.mode, Some(DesktopLayerMode::AboveIcons));
    assert!(missing.mapped_from.is_none());
}

#[test]
fn only_mode_always_sits_above_icons() {
    assert!(DesktopLayerMode::AboveIcons.dock_above_icons());
    assert_eq!(DesktopLayerMode::AboveIcons.as_str(), "aboveIcons");
}
