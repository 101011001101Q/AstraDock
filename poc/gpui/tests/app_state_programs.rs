//! 程序组编辑、导入与重试的定向测试。
//!
//! 全部使用临时目录合成配置。语义对照 1.12.2 `program-groups.ts` / `program-edit.ts`。

use astradock_gpui_prototype::app_state::{preview_import, AppState, EditKind};
use astradock_gpui_prototype::config::{
    settings_path, AppKind, ProgramMode, SlotBinding, MAX_PROGRAMS_PER_GROUP,
};

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "astradock-programs-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn seed_with_binding(dir: &std::path::Path, binding: serde_json::Value) {
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{
            "id": "MON-A",
            "enabled": true,
            "slotCount": 12,
            "shortcuts": [binding],
            "layout": { "anchor": { "x": 0.5, "y": 1.0 } },
            "params": {}
        }]
    }))
    .unwrap();
    std::fs::write(settings_path(dir), text).unwrap();
}

fn single_binding() -> serde_json::Value {
    serde_json::json!({
        "id": "id0",
        "slot": 0,
        "name": "编辑器",
        "source": "C:\\Apps\\editor.exe",
        "kind": "exe",
        "resolvedTarget": {
            "kind": "exe",
            "target": "C:\\Apps\\editor.exe",
            "args": [],
            "cwd": null
        }
    })
}

#[test]
fn switching_to_multiple_keeps_members_and_appearance() {
    let dir = scratch("mode");
    seed_with_binding(&dir, single_binding());
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    state
        .set_program_mode(0, ProgramMode::Multiple)
        .unwrap();
    let binding = &state.current_profile().unwrap().shortcuts[0];
    assert_eq!(binding.program_mode, Some(ProgramMode::Multiple));
    assert_eq!(binding.programs.as_ref().unwrap().len(), 1, "切换不丢成员");

    state.set_program_mode(0, ProgramMode::Single).unwrap();
    let binding = &state.current_profile().unwrap().shortcuts[0];
    assert_eq!(binding.program_mode, Some(ProgramMode::Single));
    assert_eq!(binding.programs.as_ref().unwrap().len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn adding_a_member_appends_with_a_stable_unique_id() {
    let dir = scratch("add");
    seed_with_binding(&dir, single_binding());
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    let (_, first) = state
        .add_member(0, "调试".into(), "C:\\Apps\\editor.exe".into(), "exe".into(), Some(AppKind::Exe {
            target: "C:\\Apps\\editor.exe".into(),
            args: vec!["--debug".into()],
            cwd: None,
        }))
        .unwrap();
    assert!(first.starts_with('m'), "成员 id 由来源派生：{first}");
    let members = state.current_profile().unwrap().shortcuts[0]
        .programs
        .clone()
        .unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[1].member_id, first);
    // 首成员投影（source/kind/resolvedTarget）保持不变。
    assert_eq!(
        state.current_profile().unwrap().shortcuts[0].source,
        "C:\\Apps\\editor.exe"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn duplicate_target_is_rejected_but_same_program_with_other_args_is_allowed() {
    let dir = scratch("dup");
    seed_with_binding(&dir, single_binding());
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    // 同目标、同参数、同 cwd = 重复。
    let error = state
        .add_member(0, "重复".into(), "C:\\Apps\\editor.exe".into(), "exe".into(), Some(AppKind::Exe {
            target: "C:\\Apps\\editor.exe".into(),
            args: vec![],
            cwd: None,
        }))
        .unwrap_err();
    assert_eq!(error.kind, EditKind::Invalid);
    assert!(error.message.contains("相同目标"), "{}", error.message);

    // 同目标、不同参数 = 合法的不同成员（F25 明文允许）。
    state
        .add_member(0, "带参数".into(), "C:\\Apps\\editor.exe".into(), "exe".into(), Some(AppKind::Exe {
            target: "C:\\Apps\\editor.exe".into(),
            args: vec!["--profile".into()],
            cwd: None,
        }))
        .unwrap();
    assert_eq!(
        state.current_profile().unwrap().shortcuts[0]
            .programs
            .as_ref()
            .unwrap()
            .len(),
        2
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn member_cap_is_twenty_per_group() {
    let dir = scratch("member-cap");
    seed_with_binding(&dir, single_binding());
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    for index in 0..(MAX_PROGRAMS_PER_GROUP - 1) {
        state
            .add_member(
                0,
                format!("成员 {index}"),
                format!("C:\\Apps\\app{index}.exe"),
                "exe".into(),
                None,
            )
            .unwrap();
    }
    assert_eq!(
        state.current_profile().unwrap().shortcuts[0]
            .programs
            .as_ref()
            .unwrap()
            .len(),
        MAX_PROGRAMS_PER_GROUP
    );
    let error = state
        .add_member(0, "溢出".into(), "C:\\Apps\\extra.exe".into(), "exe".into(), None)
        .unwrap_err();
    assert!(error.message.contains("最多"), "{}", error.message);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn removing_the_last_member_clears_the_binding_and_keeps_appearance() {
    let dir = scratch("remove-last");
    seed_with_binding(&dir, single_binding());
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    state.start_icon_draft("i1").unwrap();
    state
        .update_icon_draft(Some("文".into()), Some("#FFFFFF".into()), Some("#333333".into()))
        .unwrap();
    state.apply_icon_draft().unwrap();
    assert!(!state.current_profile().unwrap().slot_appearance.is_empty());

    // 旧绑定可能还没有显式成员列表：用唯一真源 `programs_of` 取回落成员。
    let member_id = astradock_gpui_prototype::config::programs_of(
        &state.current_profile().unwrap().shortcuts[0],
    )[0]
    .member_id
    .clone();
    state.remove_member(0, &member_id).unwrap();
    let profile = state.current_profile().unwrap();
    assert!(profile.shortcuts.is_empty(), "末成员删除后绑定被清空");
    assert!(!profile.slot_appearance.is_empty(), "文字外观是独立字段，保留");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn moving_a_member_updates_the_primary_projection() {
    let dir = scratch("move");
    seed_with_binding(&dir, single_binding());
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    let (_, second) = state
        .add_member(0, "第二".into(), "C:\\Apps\\second.exe".into(), "exe".into(), None)
        .unwrap();
    state.move_member(0, &second, -1).unwrap();
    let binding = &state.current_profile().unwrap().shortcuts[0];
    let members = binding.programs.as_ref().unwrap();
    assert_eq!(members[0].member_id, second, "上移后成为首成员");
    assert_eq!(binding.source, "C:\\Apps\\second.exe", "投影跟着首成员走");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn import_rejects_bad_files_without_touching_state_or_disk() {
    let dir = scratch("import-bad");
    seed_with_binding(&dir, single_binding());
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    let before_snapshot = state.snapshot().as_ref().clone();
    let before_bytes = std::fs::read(settings_path(&dir)).unwrap();

    let source = dir.join("bad.json");
    std::fs::write(&source, "{\"schemaVersion\":99}").unwrap();
    let error = state.import(&source, "20260101-000000").unwrap_err();
    assert_eq!(error.kind, EditKind::Invalid);
    assert_eq!(state.revision(), 0);
    assert_eq!(state.snapshot().as_ref(), &before_snapshot);
    assert_eq!(std::fs::read(settings_path(&dir)).unwrap(), before_bytes);
    assert!(state.last_error().is_some());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn import_of_a_valid_file_replaces_the_published_snapshot() {
    let dir = scratch("import-good");
    seed_with_binding(&dir, single_binding());
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    let incoming = serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{
            "id": "MON-Z",
            "enabled": true,
            "slotCount": 12,
            "shortcuts": [],
            "layout": { "anchor": { "x": 0.5, "y": 1.0 } },
            "params": {}
        }]
    });
    let source = dir.join("incoming.json");
    std::fs::write(&source, serde_json::to_string_pretty(&incoming).unwrap()).unwrap();
    let revision = state.import(&source, "20260102-000000").unwrap();
    assert_eq!(revision, 1);
    assert_eq!(state.snapshot().monitors.len(), 1);
    assert_eq!(state.snapshot().monitors[0].id, "MON-Z");
    assert!(state.read_only().is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn preview_import_matches_validation_without_writing() {
    let good = serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{ "id": "M", "enabled": true, "slotCount": 12, "shortcuts": [], "params": {} }]
    })
    .to_string();
    assert_eq!(preview_import(&good).unwrap().monitors.len(), 1);
    assert!(preview_import("{\"schemaVersion\":1}").is_ok(), "schema 1 也接受（legacy 单屏）");
    assert!(preview_import("{}").is_err());
}

#[test]
fn conflict_then_retry_succeeds_after_the_other_writer_settles() {
    let dir = scratch("retry");
    seed_with_binding(&dir, single_binding());
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));

    // 外部窗口改了耦合组（绑定）。
    let mut external = astradock_gpui_prototype::config::load_from_dir(&dir).settings;
    if let Some(profile) = external.profile_mut("MON-A") {
        profile.shortcuts.push(SlotBinding {
            id: "external".into(),
            slot: 6,
            name: "外部".into(),
            source: "C:\\ext.exe".into(),
            kind: "exe".into(),
            ..Default::default()
        });
    }
    astradock_gpui_prototype::config::save_to_dir(&dir, &external).unwrap();

    let error = state.append_slot().unwrap_err();
    assert_eq!(error.kind, EditKind::Conflict);
    assert!(state.last_error().is_some());
    // 重新载入（接受别人的改动）后，同一动作可以成功。
    state.reload().unwrap();
    state.append_slot().unwrap();
    assert_eq!(state.current_profile().unwrap().slot_count, 13);
    std::fs::remove_dir_all(dir).unwrap();
}
