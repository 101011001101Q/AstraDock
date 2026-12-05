//! 已连接屏 / 新屏占位 / 断屏重连的定向测试。
//!
//! 合成 ConnectedMonitor 喂进 AppState；不枚举真实显示器、不读写真实用户配置。

use astradock_gpui_prototype::app_state::{configured_profile_on_screen, AppState, EditKind};
use astradock_gpui_prototype::config::{settings_path, DEFAULT_SLOT_COUNT};
use astradock_gpui_prototype::windows::monitor_identity::{ConnectedMonitor, MonitorIdSource};

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "astradock-connected-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn seed(dir: &std::path::Path, monitors: serde_json::Value) {
    std::fs::write(
        settings_path(dir),
        serde_json::to_string_pretty(&serde_json::json!({
            "schemaVersion": 4,
            "monitors": monitors,
        }))
        .unwrap(),
    )
    .unwrap();
}

fn mon(id: &str, primary: bool) -> ConnectedMonitor {
    ConnectedMonitor {
        id: id.to_string(),
        id_source: MonitorIdSource::Edid,
        model: id.split('\\').nth(1).unwrap_or("").to_string(),
        device: id.to_string(),
        primary,
    }
}

fn a_only() -> serde_json::Value {
    serde_json::json!([{
        "id": "MONITOR\\A\\{G}\\0001",
        "enabled": true,
        "slotCount": 12,
        "shortcuts": [],
        "layout": { "anchor": { "x": 0.5, "y": 1.0 } },
        "params": {}
    }])
}

#[test]
fn new_connected_screen_appears_in_view_only_disabled_by_default() {
    let dir = scratch("new-screen");
    seed(&dir, a_only());
    let mut state = AppState::open(dir.to_path_buf(), Some("MONITOR\\A\\{G}\\0001".into()));
    let disk_before = std::fs::read(settings_path(&dir)).unwrap();

    let added = state.refresh_connected_profiles(vec![
        mon("MONITOR\\A\\{G}\\0001", true),
        mon("MONITOR\\B\\{G}\\0002", false),
    ]);
    assert_eq!(added, vec!["MONITOR\\B\\{G}\\0002".to_string()]);

    // 视图里有占位，且默认关闭（spec F07 新屏默认关闭）
    let view = state.view().clone();
    let placeholder = view.profile("MONITOR\\B\\{G}\\0002").expect("占位");
    assert!(!placeholder.enabled, "新屏默认关闭");
    assert_eq!(placeholder.slot_count, DEFAULT_SLOT_COUNT);
    assert!(placeholder.shortcuts.is_empty());

    // published 未变、磁盘未变、编辑版本号未变
    assert!(state.snapshot().profile("MONITOR\\B\\{G}\\0002").is_none());
    assert_eq!(std::fs::read(settings_path(&dir)).unwrap(), disk_before);
    assert_eq!(state.revision(), 0);
    assert!(state.view_revision() > 0, "视图代次应变化");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn disconnected_screen_keeps_its_configuration_and_editing_target() {
    let dir = scratch("disconnect");
    seed(
        &dir,
        serde_json::json!([
            { "id": "MONITOR\\A\\{G}\\0001", "enabled": true, "slotCount": 12, "shortcuts": [], "params": {} },
            { "id": "MONITOR\\B\\{G}\\0002", "enabled": true, "slotCount": 16, "shortcuts": [], "params": { "k": 1 } }
        ]),
    );
    let mut state = AppState::open(dir.to_path_buf(), Some("MONITOR\\A\\{G}\\0001".into()));
    state.select_screen("MONITOR\\B\\{G}\\0002").unwrap();
    let before = state.snapshot().as_ref().clone();

    // 只连 A：B 断开
    state.refresh_connected_profiles(vec![mon("MONITOR\\A\\{G}\\0001", true)]);
    assert_eq!(
        state.disconnected_configured(),
        vec!["MONITOR\\B\\{G}\\0002".to_string()]
    );
    // 配置原样保留（不删、不改 enabled、不迁移）
    assert_eq!(state.snapshot().as_ref(), &before);
    assert_eq!(
        state
            .snapshot()
            .profile("MONITOR\\B\\{G}\\0002")
            .unwrap()
            .slot_count,
        16
    );
    // 编辑对象不变
    assert_eq!(state.current_screen(), Some("MONITOR\\B\\{G}\\0002"));

    // 重连：仍不改配置、不改编辑对象
    state.refresh_connected_profiles(vec![
        mon("MONITOR\\A\\{G}\\0001", true),
        mon("MONITOR\\B\\{G}\\0002", false),
    ]);
    assert_eq!(state.snapshot().as_ref(), &before);
    assert_eq!(state.current_screen(), Some("MONITOR\\B\\{G}\\0002"));
    assert!(state.disconnected_configured().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn dock_toggle_by_id_does_not_change_the_settings_editing_target() {
    let dir = scratch("dock-toggle");
    seed(
        &dir,
        serde_json::json!([
            { "id": "MONITOR\\A\\{G}\\0001", "enabled": true, "slotCount": 12, "shortcuts": [], "params": {} },
            { "id": "MONITOR\\B\\{G}\\0002", "enabled": true, "slotCount": 12, "shortcuts": [], "params": {} }
        ]),
    );
    let mut state = AppState::open(dir.to_path_buf(), Some("MONITOR\\A\\{G}\\0001".into()));
    state.select_screen("MONITOR\\A\\{G}\\0001").unwrap();

    // Dock 按明确 id 关掉 B 屏。
    let published = state
        .set_screen_enabled("MONITOR\\B\\{G}\\0002", false)
        .unwrap();
    assert!(!published
        .profile("MONITOR\\B\\{G}\\0002")
        .unwrap()
        .enabled);
    // 设置窗的编辑对象仍是 A（不偷偷切）
    assert_eq!(state.current_screen(), Some("MONITOR\\A\\{G}\\0001"));
    // 落盘确认
    let on_disk = astradock_gpui_prototype::config::load_from_dir(&dir).settings;
    assert!(!on_disk.profile("MONITOR\\B\\{G}\\0002").unwrap().enabled);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn enabling_an_unconfigured_screen_is_refused_until_a_profile_exists() {
    let dir = scratch("enable-unconfigured");
    seed(&dir, a_only());
    let mut state = AppState::open(dir.to_path_buf(), Some("MONITOR\\A\\{G}\\0001".into()));
    state.refresh_connected_profiles(vec![
        mon("MONITOR\\A\\{G}\\0001", true),
        mon("MONITOR\\B\\{G}\\0002", false),
    ]);

    let error = state
        .set_screen_enabled("MONITOR\\B\\{G}\\0002", true)
        .unwrap_err();
    assert_eq!(error.kind, EditKind::NoScreen, "{}", error.message);

    // 显式创建 profile 后可以启用
    let published = state
        .ensure_profile_for_screen("MONITOR\\B\\{G}\\0002")
        .unwrap();
    assert!(
        !published
            .profile("MONITOR\\B\\{G}\\0002")
            .unwrap()
            .enabled,
        "创建时仍默认关闭"
    );
    let published = state
        .set_screen_enabled("MONITOR\\B\\{G}\\0002", true)
        .unwrap();
    assert!(published
        .profile("MONITOR\\B\\{G}\\0002")
        .unwrap()
        .enabled);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ensuring_a_profile_for_a_disconnected_screen_is_refused() {
    let dir = scratch("ensure-disconnected");
    seed(&dir, a_only());
    let mut state = AppState::open(dir.to_path_buf(), Some("MONITOR\\A\\{G}\\0001".into()));
    state.refresh_connected_profiles(vec![mon("MONITOR\\A\\{G}\\0001", true)]);
    let error = state
        .ensure_profile_for_screen("MONITOR\\Z\\{G}\\0009")
        .unwrap_err();
    assert_eq!(error.kind, EditKind::NoScreen);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn editing_a_newly_configured_screen_after_explicit_creation_works() {
    let dir = scratch("edit-new");
    seed(&dir, a_only());
    let mut state = AppState::open(dir.to_path_buf(), Some("MONITOR\\A\\{G}\\0001".into()));
    state.refresh_connected_profiles(vec![
        mon("MONITOR\\A\\{G}\\0001", true),
        mon("MONITOR\\B\\{G}\\0002", false),
    ]);
    // 未创建前不能直接编辑该屏（编辑对象也必须先显式选择）
    assert!(state.select_screen("MONITOR\\B\\{G}\\0002").is_err());

    state
        .ensure_profile_for_screen("MONITOR\\B\\{G}\\0002")
        .unwrap();
    state.select_screen("MONITOR\\B\\{G}\\0002").unwrap();
    state.set_param("baseSize", serde_json::json!(0.42)).unwrap();
    assert_eq!(
        state
            .snapshot()
            .profile("MONITOR\\B\\{G}\\0002")
            .unwrap()
            .params
            .get("baseSize"),
        Some(&serde_json::json!(0.42))
    );
    // A 屏不受影响
    assert!(state
        .snapshot()
        .profile("MONITOR\\A\\{G}\\0001")
        .unwrap()
        .params
        .get("baseSize")
        .is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unconfigured_connected_list_excludes_configured_screens() {
    let dir = scratch("unconfigured");
    seed(&dir, a_only());
    let mut state = AppState::open(dir.to_path_buf(), Some("MONITOR\\A\\{G}\\0001".into()));
    state.refresh_connected_profiles(vec![
        mon("MONITOR\\A\\{G}\\0001", true),
        mon("MONITOR\\B\\{G}\\0002", false),
        mon("MONITOR\\C\\{G}\\0003", false),
    ]);
    assert_eq!(
        state.unconfigured_connected(),
        vec![
            "MONITOR\\B\\{G}\\0002".to_string(),
            "MONITOR\\C\\{G}\\0003".to_string()
        ]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn exact_screen_keeps_its_profile_and_a_unique_reconnection_uses_the_same_settings_row() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path(), a_only());
    let original = "MONITOR\\A\\{G}\\0001";
    let reconnected = "MONITOR\\A\\{G}\\0002";
    let same_model = "MONITOR\\A\\{G}\\0003";
    let mut state = AppState::open(dir.path(), Some(original.into()));

    state.set_connected_monitors(vec![mon(original, true), mon(reconnected, false)]);
    assert!(configured_profile_on_screen(state.snapshot(), original, state.connected_monitors()).is_some());
    assert!(configured_profile_on_screen(state.snapshot(), reconnected, state.connected_monitors()).is_none());
    assert!(!state.view().profile(reconnected).unwrap().enabled);

    state.set_connected_monitors(vec![mon(reconnected, true)]);
    let resolved = configured_profile_on_screen(state.snapshot(), reconnected, state.connected_monitors()).unwrap();
    assert_eq!(resolved.id, original);
    assert!(state.disconnected_configured().is_empty());
    assert_eq!(state.view().monitors.len(), 1);
    assert!(state.snapshot().profile(reconnected).is_none());

    state.set_connected_monitors(vec![mon(reconnected, true), mon(same_model, false)]);
    assert!(configured_profile_on_screen(state.snapshot(), reconnected, state.connected_monitors()).is_none());
    assert_eq!(state.disconnected_configured(), [original]);
    assert!(!state.view().profile(reconnected).unwrap().enabled);
    assert!(!state.view().profile(same_model).unwrap().enabled);
}
