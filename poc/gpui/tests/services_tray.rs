//! 托盘纯逻辑：id 到动作、文案、菜单顺序、启用态与可见性判定。

use astradock_gpui_prototype::services::tray::{
    action_name, ids, menu_action, menu_layout, plan_left_click, plan_menu, toggle_label,
    window_should_be_visible, EnabledFlag, MenuAction, TrayEffect,
};

#[test]
fn every_menu_id_maps_to_exactly_one_action() {
    let expected = [
        (ids::TOGGLE, MenuAction::Toggle),
        (ids::RELOAD, MenuAction::Reload),
        (ids::RESET_DESKTOP_LAYER, MenuAction::ResetDesktopLayer),
        (ids::OPEN_SETTINGS, MenuAction::OpenSettings),
        (ids::OPEN_LOG, MenuAction::OpenLog),
        (ids::QUIT, MenuAction::Quit),
    ];
    for (id, action) in expected {
        assert_eq!(menu_action(id), Some(action), "id {id} 映射错了");
    }
}

#[test]
fn unknown_menu_ids_are_not_actions() {
    assert_eq!(menu_action(0), None);
    assert_eq!(menu_action(1000), None);
    assert_eq!(menu_action(1007), None);
    assert_eq!(menu_action(9999), None);
}

#[test]
fn menu_ids_are_unique() {
    let all = [
        ids::TOGGLE,
        ids::RELOAD,
        ids::RESET_DESKTOP_LAYER,
        ids::OPEN_SETTINGS,
        ids::OPEN_LOG,
        ids::QUIT,
    ];
    let mut seen = std::collections::BTreeSet::new();
    for id in all {
        assert!(seen.insert(id), "菜单 id 重复：{id}");
    }
}

#[test]
fn toggle_label_tracks_state_in_both_directions() {
    assert_eq!(toggle_label(true), "启用 Dock（已开启）");
    assert_eq!(toggle_label(false), "启用 Dock（已关闭）");
    assert_ne!(toggle_label(true), toggle_label(false));
}

#[test]
fn menu_layout_covers_every_action_exactly_once() {
    let layout = menu_layout(true);
    let listed: Vec<u32> = layout.iter().flatten().map(|(id, _, _)| *id).collect();
    assert_eq!(listed.len(), 6, "六个动作项都必须在菜单里：{listed:?}");
    let mut unique = listed.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), listed.len(), "菜单里不应有重复项");
    for id in listed {
        assert!(menu_action(id).is_some(), "菜单项 {id} 没有对应动作");
    }
}

#[test]
fn the_toggle_item_reflects_the_current_state() {
    for enabled in [true, false] {
        let layout = menu_layout(enabled);
        let item = layout
            .iter()
            .flatten()
            .find(|(id, _, _)| *id == ids::TOGGLE)
            .expect("必须有启用项");
        assert_eq!(item.1, toggle_label(enabled));
        assert!(item.2, "启用项必须是勾选项");
    }
}

#[test]
fn quit_is_last_and_separated() {
    let layout = menu_layout(true);
    let last = layout.last().and_then(|item| *item).expect("末项必须是动作");
    assert_eq!(last.0, ids::QUIT);
    assert!(
        !layout[layout.len() - 2].is_some(),
        "退出前应有分隔符"
    );
}

#[test]
fn plan_menu_never_mutates_on_its_own() {
    assert_eq!(plan_menu(MenuAction::Toggle, true), TrayEffect::SetEnabled(false));
    assert_eq!(plan_menu(MenuAction::Toggle, false), TrayEffect::SetEnabled(true));
    assert_eq!(plan_menu(MenuAction::Reload, true), TrayEffect::Reload);
    assert_eq!(
        plan_menu(MenuAction::ResetDesktopLayer, false),
        TrayEffect::ResetDesktopLayer
    );
    assert_eq!(plan_menu(MenuAction::OpenSettings, true), TrayEffect::OpenSettings);
    assert_eq!(plan_menu(MenuAction::OpenLog, true), TrayEffect::OpenLog);
    assert_eq!(plan_menu(MenuAction::Quit, true), TrayEffect::Quit);
    assert_eq!(plan_left_click(true), TrayEffect::SetEnabled(false));
    assert_eq!(plan_left_click(false), TrayEffect::SetEnabled(true));
}

#[test]
fn only_quit_ends_the_process_and_only_reset_touches_settings() {
    assert!(MenuAction::Quit.quits());
    for action in [
        MenuAction::Toggle,
        MenuAction::Reload,
        MenuAction::ResetDesktopLayer,
        MenuAction::OpenSettings,
        MenuAction::OpenLog,
    ] {
        assert!(!action.quits(), "{action:?} 不得退出进程");
    }
    assert!(MenuAction::ResetDesktopLayer.touches_settings());
    assert!(!MenuAction::Toggle.touches_settings());
}

#[test]
fn action_names_are_stable_log_tokens() {
    assert_eq!(action_name(MenuAction::Toggle), "toggle");
    assert_eq!(action_name(MenuAction::OpenSettings), "open-settings");
    assert_eq!(action_name(MenuAction::Quit), "quit");
    let mut names: Vec<&str> = [
        MenuAction::Toggle,
        MenuAction::Reload,
        MenuAction::ResetDesktopLayer,
        MenuAction::OpenSettings,
        MenuAction::OpenLog,
        MenuAction::Quit,
    ]
    .iter()
    .map(|action| action_name(*action))
    .collect();
    let count = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), count, "日志 token 必须互不相同");
}

#[test]
fn enabled_flag_starts_on_and_toggles() {
    let flag = EnabledFlag::default();
    assert!(flag.get());
    assert!(!flag.toggle());
    assert!(!flag.get());
    assert!(flag.toggle());
    assert!(flag.set(false), "set 返回旧值");
    assert!(!flag.get());
}

#[test]
fn visibility_needs_both_conditions() {
    assert!(window_should_be_visible(true, true));
    assert!(!window_should_be_visible(true, false));
    assert!(!window_should_be_visible(false, true));
    assert!(!window_should_be_visible(false, false));
}
