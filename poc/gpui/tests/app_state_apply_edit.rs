//! apply_settings_edit 与「设置窗 ↔ Dock」并发的定向测试：
//! 较旧设置窗不得覆盖 Dock 或其他屏的更新；失败/冲突保留状态与错误；未知字段不丢。
//!
//! 全部在临时目录的合成配置上运行，不读写真实用户配置。

use astradock_gpui_prototype::app_state::{AppState, EditKind};
use astradock_gpui_prototype::config::{settings_path, SlotBinding, SoundSettings};

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "astradock-apply-{tag}-{}-{}",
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
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "schemaVersion": 4,
        "monitors": monitors,
    }))
    .unwrap();
    std::fs::write(settings_path(dir), text).unwrap();
}

fn two_screens() -> serde_json::Value {
    serde_json::json!([
        {
            "id": "MON-A",
            "enabled": true,
            "slotCount": 12,
            "shortcuts": [],
            "layout": { "anchor": { "x": 0.5, "y": 1.0 } },
            "params": {}
        },
        {
            "id": "MON-B",
            "enabled": true,
            "slotCount": 12,
            "shortcuts": [],
            "layout": { "anchor": { "x": 0.4, "y": 0.9 } },
            "params": {}
        }
    ])
}

fn open(dir: &std::path::Path) -> AppState {
    AppState::open(dir.to_path_buf(), Some("MON-A".to_string()))
}

#[test]
fn unchanged_candidate_does_not_write_and_returns_published_snapshot() {
    let dir = scratch("noop");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    let before = std::fs::read(settings_path(&dir)).unwrap();
    let baseline = state.snapshot().as_ref().clone();
    let candidate = baseline.clone();
    let published = state.apply_settings_edit(&baseline, &candidate).unwrap();
    assert_eq!(published.as_ref(), &baseline);
    assert_eq!(state.revision(), 0, "无改动不推进版本号");
    assert_eq!(std::fs::read(settings_path(&dir)).unwrap(), before);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stale_settings_window_cannot_overwrite_a_newer_dock_edit_on_another_screen() {
    let dir = scratch("stale-dock");
    seed(&dir, two_screens());
    // 设置窗读到的基线（当时 B 屏没有 external 参数）。
    let mut state = open(&dir);
    let baseline = state.snapshot().as_ref().clone();

    // Dock 侧先改 A 屏并落盘。
    state.set_param("baseSize", serde_json::json!(0.44)).unwrap();
    let dock_written = state.snapshot().as_ref().clone();

    // 设置窗仍停在旧基线上改 B 屏。
    let mut candidate = baseline.clone();
    candidate.monitors[1]
        .params
        .insert("hoverSize".into(), serde_json::json!(0.75));
    let published = state.apply_settings_edit(&baseline, &candidate).unwrap();

    // 两边改动都必须保住。
    assert_eq!(
        published.profile("MON-A").unwrap().params.get("baseSize"),
        Some(&serde_json::json!(0.44)),
        "Dock 已落盘的改动不得被旧设置窗压掉"
    );
    assert_eq!(
        published.profile("MON-B").unwrap().params.get("hoverSize"),
        Some(&serde_json::json!(0.75)),
        "设置窗的改动也要落盘"
    );
    let on_disk = astradock_gpui_prototype::config::load_from_dir(&dir).settings;
    assert_eq!(on_disk, *published);
    assert_ne!(on_disk, dock_written);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stale_settings_window_loses_to_a_newer_dock_edit_on_the_same_screen_field() {
    let dir = scratch("stale-same");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    let baseline = state.snapshot().as_ref().clone();

    // Dock 先把 A 的 baseSize 改成 0.44。
    state.set_param("baseSize", serde_json::json!(0.44)).unwrap();

    // 设置窗基于旧基线（baseSize 不存在）改了别的东西，没有改 baseSize。
    let mut candidate = baseline.clone();
    candidate.monitors[0]
        .params
        .insert("alphaFalloff".into(), serde_json::json!(3));
    let published = state.apply_settings_edit(&baseline, &candidate).unwrap();
    assert_eq!(
        published.profile("MON-A").unwrap().params.get("baseSize"),
        Some(&serde_json::json!(0.44))
    );
    assert_eq!(
        published
            .profile("MON-A")
            .unwrap()
            .params
            .get("alphaFalloff"),
        Some(&serde_json::json!(3))
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn coupled_group_conflict_is_reported_and_nothing_is_written() {
    let dir = scratch("coupled");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    let baseline = state.snapshot().as_ref().clone();

    // Dock 侧加了绑定（耦合组）。
    state
        .add_binding(
            0,
            "Dock".into(),
            "C:\\dock.exe".into(),
            "exe".into(),
            None,
        )
        .unwrap();
    let disk_before = std::fs::read(settings_path(&dir)).unwrap();
    let published_before = state.snapshot().as_ref().clone();
    let revision_before = state.revision();

    // 设置窗也基于旧基线改绑定 → 耦合组冲突。
    let mut candidate = baseline.clone();
    candidate.monitors[0].shortcuts.push(SlotBinding {
        id: "settingswin".into(),
        slot: 4,
        name: "设置窗".into(),
        source: "C:\\settings.exe".into(),
        kind: "exe".into(),
        ..Default::default()
    });
    let error = state
        .apply_settings_edit(&baseline, &candidate)
        .unwrap_err();
    assert_eq!(error.kind, EditKind::Conflict, "{}", error.message);
    assert_eq!(
        std::fs::read(settings_path(&dir)).unwrap(),
        disk_before,
        "冲突不得写盘"
    );
    assert_eq!(state.revision(), revision_before, "冲突不得推进版本号");
    assert_eq!(state.snapshot().as_ref(), &published_before);
    assert!(state.last_error().is_some());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_write_keeps_published_state_and_revision() {
    let dir = scratch("write-fail");
    seed(&dir, two_screens());
    let state = open(&dir);
    let baseline = state.snapshot().as_ref().clone();
    let mut candidate = baseline.clone();
    candidate.monitors[0]
        .params
        .insert("baseSize".into(), serde_json::json!(0.11));

    // 让落盘必然失败：把配置目录换成同名文件（父路径不可用）。
    let blocked = dir.join("blocked");
    std::fs::write(&blocked, "not a directory").unwrap();
    let mut broken = AppState::from_load_outcome(
        blocked.join("sub"),
        Some("MON-A".to_string()),
        astradock_gpui_prototype::config::LoadOutcome {
            settings: baseline.clone(),
            degraded: false,
            reason: None,
            backup: None,
            cap_backup: None,
            cap_exceeded: None,
            warnings: Vec::new(),
        },
    );
    let error = broken
        .apply_settings_edit(&baseline, &candidate)
        .unwrap_err();
    assert_eq!(error.kind, EditKind::Write, "{}", error.message);
    assert_eq!(broken.revision(), 0);
    assert_eq!(broken.snapshot().as_ref(), &baseline, "失败不得发布");
    assert!(broken.last_error().is_some());

    // 原实例不受影响。
    assert_eq!(state.snapshot().as_ref(), &baseline);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn read_only_state_refuses_settings_edits_without_touching_disk() {
    let dir = scratch("readonly");
    seed(
        &dir,
        serde_json::json!([{ "id": "MON-A", "enabled": true, "slotCount": 25, "shortcuts": [] }]),
    );
    let before = std::fs::read(settings_path(&dir)).unwrap();
    let mut state = open(&dir);
    assert!(state.read_only().is_some());
    let baseline = state.snapshot().as_ref().clone();
    let mut candidate = baseline.clone();
    candidate.monitors[0]
        .params
        .insert("baseSize".into(), serde_json::json!(0.2));
    let error = state
        .apply_settings_edit(&baseline, &candidate)
        .unwrap_err();
    assert_eq!(error.kind, EditKind::ReadOnly);
    assert_eq!(std::fs::read(settings_path(&dir)).unwrap(), before);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unknown_fields_at_every_layer_survive_a_settings_edit() {
    let dir = scratch("unknown");
    let monitors = serde_json::json!([{
        "id": "MON-A",
        "enabled": true,
        "slotCount": 12,
        "shortcuts": [{
            "id": "id0", "slot": 0, "name": "A", "source": "C:\\a.exe", "kind": "exe",
            "futureBindingKey": true,
            "programs": [{
                "memberId": "m1", "name": "A", "source": "C:\\a.exe", "kind": "exe",
                "futureMemberKey": 7
            }],
            "groupIcon": { "mode": "all" }
        }],
        "layout": { "anchor": { "x": 0.5, "y": 1.0 }, "futureLayoutKey": "keep" },
        "params": {},
        "slotAppearance": {
            "i1": { "kind": "text", "text": "一", "foreground": "#FFFFFFFF", "background": "#333333FF", "fontSize": 18 }
        },
        "futureMonitorKey": [1, 2]
    }]);
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "schemaVersion": 4,
        "monitors": monitors,
        "futureRootKey": { "a": 1 }
    }))
    .unwrap();
    std::fs::write(settings_path(&dir), &text).unwrap();

    let mut state = open(&dir);
    let baseline = state.snapshot().as_ref().clone();
    let mut candidate = baseline.clone();
    candidate.monitors[0].sound = Some(SoundSettings {
        enabled: true,
        volume: 60.0,
        name: "soft".into(),
    });
    let published = state.apply_settings_edit(&baseline, &candidate).unwrap();

    assert_eq!(
        published.unknown.get("futureRootKey"),
        Some(&serde_json::json!({ "a": 1 }))
    );
    assert_eq!(
        published.monitors[0].unknown.get("futureMonitorKey"),
        Some(&serde_json::json!([1, 2]))
    );
    assert_eq!(
        published.monitors[0].layout.unknown.get("futureLayoutKey"),
        Some(&serde_json::json!("keep"))
    );
    assert_eq!(
        published.monitors[0].shortcuts[0]
            .unknown
            .get("futureBindingKey"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(
        published.monitors[0].shortcuts[0]
            .programs
            .as_ref()
            .unwrap()[0]
            .unknown
            .get("futureMemberKey"),
        Some(&serde_json::json!(7))
    );
    assert_eq!(
        published.monitors[0].slot_appearance["i1"].unknown.get("fontSize"),
        Some(&serde_json::json!(18))
    );
    assert!(published.monitors[0].sound.is_some());

    // 落盘再读：未知字段仍在。
    let reloaded = astradock_gpui_prototype::config::load_from_dir(&dir).settings;
    assert_eq!(reloaded.unknown.get("futureRootKey"), Some(&serde_json::json!({ "a": 1 })));
    assert_eq!(reloaded, *published);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn preview_reports_an_upcoming_conflict_without_writing() {
    let dir = scratch("preview");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    let baseline = state.snapshot().as_ref().clone();
    // Dock 先改 A 屏。
    state.set_param("baseSize", serde_json::json!(0.5)).unwrap();

    // 设置窗想改同一屏的绑定（耦合组）→ 预览判定冲突。
    let mut candidate = baseline.clone();
    candidate.monitors[0].shortcuts.push(SlotBinding {
        id: "x".into(),
        slot: 2,
        name: "X".into(),
        source: "C:\\x.exe".into(),
        kind: "exe".into(),
        ..Default::default()
    });
    // Dock 的改动是 params（非耦合），因此单纯绑定编辑不冲突。
    assert!(state.preview_settings_edit(&baseline, &candidate).is_ok());

    // 但若 Dock 也改了绑定，预览必须报冲突。
    state
        .add_binding(0, "D".into(), "C:\\d.exe".into(), "exe".into(), None)
        .unwrap();
    let error = state.preview_settings_edit(&baseline, &candidate).unwrap_err();
    assert_eq!(error.kind, EditKind::Conflict);
    std::fs::remove_dir_all(dir).unwrap();
}
