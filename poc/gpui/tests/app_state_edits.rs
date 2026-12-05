//! 编辑事务的定向测试：写盘成功才发布、失败保留状态、编辑按稳定身份限定。
//!
//! 全部使用临时目录里的合成配置，不读真实用户配置、不碰系统。

use astradock_gpui_prototype::app_state::{AppState, EditKind, IconDraft};
use astradock_gpui_prototype::config::{settings_path, DEFAULT_SLOT_COUNT, MAX_SLOT_COUNT};

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "astradock-state-{tag}-{}-{}",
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
fn state_opens_with_primary_screen_selected_and_writable() {
    let dir = scratch("open");
    seed(&dir, two_screens());
    let state = open(&dir);
    assert!(state.read_only().is_none());
    assert_eq!(state.current_screen(), Some("MON-A"));
    assert_eq!(state.revision(), 0);
    assert_eq!(state.snapshot().monitors.len(), 2);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn edit_publishes_only_after_a_successful_write() {
    let dir = scratch("publish");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    let revision = state.set_param("baseSize", serde_json::json!(0.75)).unwrap();
    assert_eq!(revision, 1);
    assert_eq!(state.revision(), 1);
    assert_eq!(
        state.current_profile().unwrap().params.get("baseSize"),
        Some(&serde_json::json!(0.75))
    );
    // 磁盘上必须已经有同一份内容（发布与落盘不是两件事）。
    let on_disk = astradock_gpui_prototype::config::load_from_dir(&dir).settings;
    assert_eq!(state.snapshot().as_ref(), &on_disk);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_write_keeps_published_state_and_reports_the_error() {
    let dir = scratch("write-fail");
    // 目录路径被一个同名**文件**顶替：任何创建子目录/写文件的尝试都会失败。
    let blocked = dir.join("blocked");
    std::fs::write(&blocked, "not a directory").unwrap();
    let unwritable = blocked.join("sub");

    // 用一份合法的内存配置构建（不读盘）：状态可写，写盘注定失败。
    let settings = astradock_gpui_prototype::config::parse(
        &serde_json::json!({
            "schemaVersion": 4,
            "monitors": [{
                "id": "MON-A", "enabled": true, "slotCount": 12, "shortcuts": [],
                "layout": { "anchor": { "x": 0.5, "y": 1.0 } }, "params": {}
            }]
        })
        .to_string(),
    )
    .settings;
    let outcome = astradock_gpui_prototype::config::LoadOutcome {
        settings,
        degraded: false,
        reason: None,
        backup: None,
        cap_backup: None,
        cap_exceeded: None,
        warnings: Vec::new(),
    };
    let mut state = AppState::from_load_outcome(
        unwritable,
        Some("MON-A".to_string()),
        outcome,
    );
    assert!(state.read_only().is_none(), "内存状态可写");
    let before: astradock_gpui_prototype::config::Settings = state.snapshot().as_ref().clone();
    let revision_before = state.revision();

    let error = state
        .set_param("baseSize", serde_json::json!(0.1))
        .unwrap_err();
    assert_eq!(error.kind, EditKind::Write, "{}", error.message);
    assert_eq!(state.revision(), revision_before, "失败不得推进版本号");
    let now: astradock_gpui_prototype::config::Settings = (**state.snapshot()).clone();
    assert_eq!(before, now, "失败不得发布新快照");
    assert!(state.last_error().is_some());
    // 待重试候选被保留，但**没有**被发布。
    assert!(state
        .current_profile()
        .unwrap()
        .params
        .get("baseSize")
        .is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn edits_are_scoped_to_the_selected_screen() {
    let dir = scratch("scope");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    state.set_param("baseSize", serde_json::json!(0.33)).unwrap();
    assert_eq!(
        state.snapshot().profile("MON-A").unwrap().params.get("baseSize"),
        Some(&serde_json::json!(0.33))
    );
    assert!(
        state.snapshot().profile("MON-B").unwrap().params.get("baseSize").is_none(),
        "另一块屏不得被顺手改动"
    );
    // 切屏后编辑落在 B。
    state.select_screen("MON-B").unwrap();
    state.set_param("baseSize", serde_json::json!(0.66)).unwrap();
    assert_eq!(
        state.snapshot().profile("MON-B").unwrap().params.get("baseSize"),
        Some(&serde_json::json!(0.66))
    );
    assert_eq!(
        state.snapshot().profile("MON-A").unwrap().params.get("baseSize"),
        Some(&serde_json::json!(0.33)),
        "A 屏的旧值不得被 B 屏的编辑覆盖"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn selecting_an_unknown_screen_is_rejected_without_changing_state() {
    let dir = scratch("unknown-screen");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    let error = state.select_screen("MON-NOPE").unwrap_err();
    assert_eq!(error.kind, EditKind::NoScreen);
    assert_eq!(state.current_screen(), Some("MON-A"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn edits_without_a_selected_screen_are_refused() {
    let dir = scratch("no-screen");
    seed(&dir, serde_json::json!([]));
    let mut state = AppState::open(dir.to_path_buf(), None);
    assert_eq!(state.current_screen(), None);
    let error = state.set_param("baseSize", serde_json::json!(0.5)).unwrap_err();
    assert_eq!(error.kind, EditKind::NoScreen);
    assert_eq!(state.revision(), 0);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn read_only_state_refuses_every_edit_and_leaves_disk_bytes_intact() {
    let dir = scratch("readonly");
    seed(&dir, two_screens());
    let path = settings_path(&dir);
    let before = std::fs::read(&path).unwrap();
    // 手工制造超限（21 槽声明），载入后进入只读。
    let oversized = serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{ "id": "MON-A", "enabled": true, "slotCount": 21, "shortcuts": [] }]
    });
    std::fs::write(&path, serde_json::to_string_pretty(&oversized).unwrap()).unwrap();
    let cap_bytes = std::fs::read(&path).unwrap();
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".to_string()));
    assert!(state.read_only().is_some(), "超限必须只读");
    let error = state.set_param("baseSize", serde_json::json!(0.2)).unwrap_err();
    assert_eq!(error.kind, EditKind::ReadOnly);
    assert_eq!(std::fs::read(&path).unwrap(), cap_bytes, "只读时磁盘一个字节不动");
    assert_ne!(before, cap_bytes);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn slot_append_stops_at_the_twenty_slot_cap() {
    let dir = scratch("cap-append");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    for _ in 0..(MAX_SLOT_COUNT - DEFAULT_SLOT_COUNT) {
        state.append_slot().unwrap();
    }
    assert_eq!(state.current_profile().unwrap().slot_count, MAX_SLOT_COUNT);
    let error = state.append_slot().unwrap_err();
    assert_eq!(error.kind, EditKind::Invalid);
    assert!(error.message.contains("上限"), "{}", error.message);
    assert_eq!(state.current_profile().unwrap().slot_count, MAX_SLOT_COUNT);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn removing_a_slot_remaps_bindings_appearance_order_and_scroll() {
    let dir = scratch("remove-slot");
    let monitors = serde_json::json!([{
        "id": "MON-A",
        "enabled": true,
        "slotCount": 4,
        "shortcuts": [
            { "id": "id0", "slot": 0, "name": "A", "source": "C:\\a.exe", "kind": "exe" },
            { "id": "id2", "slot": 2, "name": "C", "source": "C:\\c.exe", "kind": "exe" }
        ],
        "slotAppearance": {
            "i3": { "kind": "text", "text": "三", "foreground": "#FFFFFFFF", "background": "#333333FF" }
        },
        "layout": { "anchor": { "x": 0.5, "y": 1.0 }, "iconOrder": ["i4", "i3", "i2", "i1"] },
        "scroll": { "anchorSlotId": "i3", "offsetFraction": 0.25 },
        "params": {}
    }]);
    seed(&dir, monitors);
    let mut state = open(&dir);
    // 删掉第 2 个位置（0 基 1）：i3 的绑定/外观/顺序/锚点都要前移成 i2。
    state.remove_slot(1).unwrap();
    let profile = state.current_profile().unwrap();
    assert_eq!(profile.slot_count, 3);
    assert_eq!(profile.shortcuts.len(), 2);
    assert_eq!(profile.shortcuts[0].slot, 0);
    assert_eq!(profile.shortcuts[1].slot, 1, "原第 3 槽前移到第 2");
    assert!(profile.slot_appearance.contains_key("i2"), "外观键随身份前移");
    assert_eq!(
        profile.slot_appearance.get("i2").unwrap().text,
        "三"
    );
    assert_eq!(
        profile.layout.icon_order.as_ref().unwrap(),
        &vec!["i3".to_string(), "i2".to_string(), "i1".to_string()],
        "顺序里移除被删身份，其余前移且保持相对顺序"
    );
    assert_eq!(
        profile.scroll.as_ref().unwrap().anchor_slot_id,
        "i2",
        "指向被删项的锚点回退到前一位置"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_last_slot_cannot_be_removed() {
    let dir = scratch("last-slot");
    let monitors = serde_json::json!([{
        "id": "MON-A",
        "enabled": true,
        "slotCount": 1,
        "shortcuts": [],
        "layout": { "anchor": { "x": 0.5, "y": 1.0 } },
        "params": {}
    }]);
    seed(&dir, monitors);
    let mut state = open(&dir);
    let error = state.remove_slot(0).unwrap_err();
    assert!(error.message.contains("至少保留 1 个"), "{}", error.message);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn bindings_are_added_removed_and_updated_by_slot_identity() {
    let dir = scratch("bindings");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    state
        .add_binding(0, "编辑器".into(), "C:\\Apps\\editor.exe".into(), "exe".into(), None)
        .unwrap();
    let binding = state.current_profile().unwrap().shortcuts[0].clone();
    assert_eq!(binding.slot, 0);
    assert_eq!(binding.name, "编辑器");
    assert_eq!(binding.programs.as_ref().unwrap().len(), 1, "旧绑定也要有启动真源");

    // 同一槽位再绑第二个 = 拒绝（槽位占用）。
    let error = state
        .add_binding(0, "别的".into(), "C:\\Apps\\other.exe".into(), "exe".into(), None)
        .unwrap_err();
    assert!(error.message.contains("已被占用"), "{}", error.message);

    state.update_binding(0, Some("改名".into()), None, None).unwrap();
    assert_eq!(state.current_profile().unwrap().shortcuts[0].name, "改名");

    state.remove_binding(0).unwrap();
    assert!(state.current_profile().unwrap().shortcuts.is_empty());
    assert_eq!(
        state.current_profile().unwrap().slot_count,
        DEFAULT_SLOT_COUNT,
        "移除绑定不删槽位"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reorder_uses_stable_identities_and_keeps_missing_ones_at_the_end() {
    let dir = scratch("reorder");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    state
        .reorder_slots(&["i3".to_string(), "i1".to_string()])
        .unwrap();
    let order = state.display_order("MON-A").unwrap();
    assert_eq!(&order[..2], &["i3".to_string(), "i1".to_string()]);
    assert_eq!(order.len(), DEFAULT_SLOT_COUNT as usize, "没出现的身份接在末尾");
    assert!(order.contains(&"i2".to_string()));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn style_and_sound_edits_validate_and_normalize() {
    let dir = scratch("style-sound");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    state.set_dock_style(Some("Orbit")).unwrap();
    assert_eq!(
        state.current_profile().unwrap().layout.dock_style.as_deref(),
        Some("orbit")
    );
    let error = state.set_dock_style(Some("orbit2")).unwrap_err();
    assert_eq!(error.kind, EditKind::Invalid);
    state.set_dock_style(None).unwrap();
    assert!(state.current_profile().unwrap().layout.dock_style.is_none());

    state
        .set_sound(Some(astradock_gpui_prototype::config::SoundSettings {
            enabled: true,
            volume: 260.0,
            name: "thunder".into(),
        }))
        .unwrap();
    let sound = state.current_profile().unwrap().sound.clone().unwrap();
    assert_eq!(sound.volume, 100.0);
    assert_eq!(sound.name, "bright");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn icon_draft_never_writes_before_apply_and_is_scoped_to_screen_and_slot() {
    let dir = scratch("draft");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    state.start_icon_draft("i2").unwrap();
    state
        .update_icon_draft(Some("测".into()), Some("#FF0000".into()), Some("#000000".into()))
        .unwrap();
    // 草稿期间磁盘与快照都没变。
    assert!(state.current_profile().unwrap().slot_appearance.is_empty());
    assert_eq!(state.revision(), 0);

    // 非法颜色：错误保留在草稿上，最后有效值不变。
    let error = state
        .update_icon_draft(None, Some("rgb(1,2,3)".into()), None)
        .unwrap_err();
    assert_eq!(error.kind, EditKind::Invalid);
    let draft: &IconDraft = state.draft().unwrap();
    assert_eq!(draft.foreground.as_deref(), Some("#FF0000FF"));
    assert!(draft.error.is_some());

    state.apply_icon_draft().unwrap();
    let appearance = state
        .current_profile()
        .unwrap()
        .slot_appearance
        .get("i2")
        .cloned()
        .expect("applied");
    assert_eq!(appearance.text, "测");
    assert_eq!(appearance.foreground, "#FF0000FF");
    assert!(state.draft().is_none());

    // 切屏丢弃草稿，不会写进另一块屏。
    state.start_icon_draft("i1").unwrap();
    state.select_screen("MON-B").unwrap();
    assert!(state.draft().is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reset_current_screen_only_touches_the_selected_screen() {
    let dir = scratch("reset");
    let monitors = serde_json::json!([
        {
            "id": "MON-A", "enabled": true, "slotCount": 5,
            "shortcuts": [{ "id": "id0", "slot": 0, "name": "A", "source": "C:\\a.exe", "kind": "exe" }],
            "slotAppearance": { "i1": { "kind": "text", "text": "一", "foreground": "#FFFFFFFF", "background": "#333333FF" } },
            "scroll": { "anchorSlotId": "i2", "offsetFraction": 0.5 },
            "runningIndicatorEnabled": true,
            "layout": { "anchor": { "x": 0.3, "y": 0.7 }, "iconOrder": ["i5", "i1"] },
            "params": { "baseSize": 0.6 }
        },
        {
            "id": "MON-B", "enabled": true, "slotCount": 16,
            "shortcuts": [{ "id": "idb", "slot": 0, "name": "B", "source": "C:\\b.exe", "kind": "exe" }],
            "layout": { "anchor": { "x": 0.1, "y": 0.2 } }, "params": { "baseSize": 0.9 }
        }
    ]);
    seed(&dir, monitors);
    let mut state = open(&dir);
    state.reset_current_screen().unwrap();
    let a = state.snapshot().profile("MON-A").unwrap();
    assert_eq!(a.slot_count, DEFAULT_SLOT_COUNT);
    assert!(a.shortcuts.is_empty());
    assert!(a.slot_appearance.is_empty());
    assert!(a.scroll.is_none());
    assert!(!a.running_indicator_enabled);
    assert!(a.layout.icon_order.is_none(), "显示顺序回到默认");
    assert_eq!(a.params.get("baseSize"), Some(&serde_json::json!(0.6)), "外观参数不重置");
    assert_eq!(a.layout.anchor.x, 0.3, "位置不重置");
    let b = state.snapshot().profile("MON-B").unwrap();
    assert_eq!(b.slot_count, 16, "其他屏不碰");
    assert_eq!(b.shortcuts.len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn concurrent_external_edit_is_merged_not_overwritten() {
    let dir = scratch("merge");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    // 另一个窗口（直接写盘）在 B 屏上加了参数。
    let mut external = astradock_gpui_prototype::config::load_from_dir(&dir).settings;
    if let Some(profile) = external.profile_mut("MON-B") {
        profile.params.insert("external".into(), serde_json::json!(42));
    }
    astradock_gpui_prototype::config::save_to_dir(&dir, &external).unwrap();
    // 本窗口仍停在旧基线上改 A 屏。
    state.set_param("baseSize", serde_json::json!(0.44)).unwrap();
    let on_disk = astradock_gpui_prototype::config::load_from_dir(&dir).settings;
    assert_eq!(
        on_disk.profile("MON-B").unwrap().params.get("external"),
        Some(&serde_json::json!(42)),
        "别人已落盘的改动必须保住"
    );
    assert_eq!(
        on_disk.profile("MON-A").unwrap().params.get("baseSize"),
        Some(&serde_json::json!(0.44)),
        "本次编辑也要落盘"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn concurrent_coupled_edit_reports_a_conflict_without_writing() {
    let dir = scratch("conflict");
    seed(&dir, two_screens());
    let mut state = open(&dir);
    // 另一个窗口改了 A 屏的绑定（耦合组）。
    let mut external = astradock_gpui_prototype::config::load_from_dir(&dir).settings;
    if let Some(profile) = external.profile_mut("MON-A") {
        profile.shortcuts.push(astradock_gpui_prototype::config::SlotBinding {
            id: "external".into(),
            slot: 5,
            name: "外部".into(),
            source: "C:\\ext.exe".into(),
            kind: "exe".into(),
            ..Default::default()
        });
    }
    astradock_gpui_prototype::config::save_to_dir(&dir, &external).unwrap();
    let disk_before = std::fs::read(settings_path(&dir)).unwrap();

    // 本窗口仍停在旧基线，且也要改绑定：这是耦合组冲突。
    let error = state
        .add_binding(0, "本窗口".into(), "C:\\mine.exe".into(), "exe".into(), None)
        .unwrap_err();
    assert_eq!(error.kind, EditKind::Conflict);
    assert_eq!(std::fs::read(settings_path(&dir)).unwrap(), disk_before, "冲突不写盘");
    assert_eq!(state.revision(), 0, "冲突不推进版本号");
    assert!(state.last_error().is_some());
    std::fs::remove_dir_all(dir).unwrap();
}
