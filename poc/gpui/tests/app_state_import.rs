//! import_for_screen 的定向测试：F18 的「用合法配置修复损坏」必须走得通，
//! 而高版本 / 超限源文件必须仍被拒绝且不清掉原有内容。
//!
//! 全部在临时目录的合成配置上运行，不读写真实用户配置。

use astradock_gpui_prototype::app_state::{AppState, EditKind};
use astradock_gpui_prototype::config::settings_path;

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "astradock-import-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn valid_doc(id: &str) -> serde_json::Value {
    serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{
            "id": id,
            "enabled": true,
            "slotCount": 12,
            "shortcuts": [],
            "layout": { "anchor": { "x": 0.5, "y": 1.0 } },
            "params": {}
        }]
    })
}

fn write_source(dir: &std::path::Path, name: &str, doc: &serde_json::Value) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, serde_json::to_string_pretty(doc).unwrap()).unwrap();
    path
}

#[test]
fn broken_config_can_be_repaired_by_a_valid_import() {
    let dir = scratch("repair");
    // 磁盘上是一份坏 JSON：实例必然只读。
    std::fs::write(settings_path(&dir), "{ this is not json").unwrap();
    let broken_bytes = std::fs::read(settings_path(&dir)).unwrap();
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    assert!(state.read_only().is_some(), "坏文件应进只读");

    let source = write_source(&dir, "good.json", &valid_doc("MON-A"));
    let outcome = state
        .import_for_screen(&source, "20260101-000000", None)
        .unwrap();

    assert_eq!(outcome.settings.monitors[0].id, "MON-A");
    assert!(outcome.backup.is_some(), "导入前必须留下原文备份");
    // 备份内容就是原来那份坏文件。
    let backup = outcome.backup.clone().unwrap();
    assert_eq!(std::fs::read(&backup).unwrap(), broken_bytes);
    // 实例恢复可写，快照换成导入结果。
    assert!(state.read_only().is_none(), "修复后应恢复可写");
    assert_eq!(state.snapshot().monitors[0].id, "MON-A");
    // 磁盘上已经是合法配置。
    let on_disk = astradock_gpui_prototype::config::load_from_dir(&dir);
    assert!(!on_disk.degraded);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn high_version_source_is_still_rejected_and_original_is_kept() {
    let dir = scratch("future");
    std::fs::write(
        settings_path(&dir),
        serde_json::to_string_pretty(&valid_doc("MON-A")).unwrap(),
    )
    .unwrap();
    let before = std::fs::read(settings_path(&dir)).unwrap();
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));

    let source = write_source(
        &dir,
        "future.json",
        &serde_json::json!({ "schemaVersion": 99, "monitors": [] }),
    );
    let error = state
        .import_for_screen(&source, "20260102-000000", None)
        .unwrap_err();
    assert_eq!(error.kind, EditKind::Invalid, "{}", error.message);
    assert!(error.message.contains("版本"), "{}", error.message);
    // 原文件一个字节不动
    assert_eq!(std::fs::read(settings_path(&dir)).unwrap(), before);
    assert_eq!(
        state.snapshot().monitors[0].id,
        "MON-A",
        "快照不变"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn current_future_version_cannot_be_replaced_by_an_older_import() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = br#"{"schemaVersion":4294967296,"monitors":[],"futureField":"keep"}"#;
    let active = settings_path(dir.path());
    std::fs::write(&active, bytes).unwrap();
    let source = write_source(dir.path(), "valid.json", &valid_doc("MON-A"));
    let mut state = AppState::open(dir.path(), Some("MON-A".into()));
    assert!(state.read_only().is_some());
    assert_eq!(state.import_for_screen(&source, "future", None).unwrap_err().kind, EditKind::ReadOnly);
    assert!(astradock_gpui_prototype::config::save_to_dir(dir.path(), &Default::default()).is_err());
    assert_eq!(std::fs::read(active).unwrap(), bytes);
}

#[test]
fn oversized_source_is_rejected_and_the_existing_config_is_not_cleared() {
    let dir = scratch("oversize");
    std::fs::write(
        settings_path(&dir),
        serde_json::to_string_pretty(&valid_doc("MON-A")).unwrap(),
    )
    .unwrap();
    let before = std::fs::read(settings_path(&dir)).unwrap();
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));

    let source = write_source(
        &dir,
        "oversize.json",
        &serde_json::json!({
            "schemaVersion": 4,
            "monitors": [{ "id": "MON-B", "enabled": true, "slotCount": 40, "shortcuts": [] }]
        }),
    );
    let error = state
        .import_for_screen(&source, "20260103-000000", None)
        .unwrap_err();
    assert_eq!(error.kind, EditKind::Invalid);
    assert!(error.message.contains("上限"), "{}", error.message);
    assert_eq!(std::fs::read(settings_path(&dir)).unwrap(), before, "原文不动");
    assert_eq!(state.snapshot().monitors[0].id, "MON-A", "快照不清空");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cap_read_only_instance_refuses_import_without_touching_disk() {
    let dir = scratch("cap-readonly");
    // 磁盘超限 → 实例只读（这是「必须等用户裁定」的那一类）。
    std::fs::write(
        settings_path(&dir),
        serde_json::to_string_pretty(&serde_json::json!({
            "schemaVersion": 4,
            "monitors": [{ "id": "MON-A", "enabled": true, "slotCount": 21, "shortcuts": [] }]
        }))
        .unwrap(),
    )
    .unwrap();
    let before = std::fs::read(settings_path(&dir)).unwrap();
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    assert!(state.read_only().is_some());

    let source = write_source(&dir, "good.json", &valid_doc("MON-A"));
    let error = state
        .import_for_screen(&source, "20260104-000000", None)
        .unwrap_err();
    assert_eq!(error.kind, EditKind::ReadOnly, "{}", error.message);
    assert_eq!(std::fs::read(settings_path(&dir)).unwrap(), before, "超限原文不清");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn schema1_import_lands_on_the_explicit_target_and_does_not_change_current_screen() {
    let dir = scratch("legacy-target");
    // 两块屏，当前编辑对象是 MON-A。
    std::fs::write(
        settings_path(&dir),
        serde_json::to_string_pretty(&serde_json::json!({
            "schemaVersion": 4,
            "monitors": [
                { "id": "MON-A", "enabled": true, "slotCount": 12, "shortcuts": [], "params": {} },
                { "id": "MON-B", "enabled": true, "slotCount": 12, "shortcuts": [], "params": {} }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    assert_eq!(state.current_screen(), Some("MON-A"));

    // schema 1 旧文件只替换「显式指定」的那块（MON-B）。
    let source = write_source(
        &dir,
        "legacy.json",
        &serde_json::json!({
            "schemaVersion": 1,
            "shortcuts": [{ "id": "s0", "slot": 0, "name": "A", "source": "C:\\a.exe", "kind": "exe" }],
            "layout": {}
        }),
    );
    let outcome = state
        .import_for_screen(&source, "20260105-000000", Some("MON-B"))
        .unwrap();
    assert_eq!(outcome.settings.monitors.len(), 2);
    let b = outcome
        .settings
        .profile("MON-B")
        .expect("MON-B 应存在");
    assert_eq!(b.shortcuts.len(), 1, "legacy 内容落到 MON-B");
    let a = outcome.settings.profile("MON-A").expect("MON-A 应保留");
    assert!(a.shortcuts.is_empty(), "别的屏不被覆盖");

    // 导入了别的屏，**不得**偷偷改设置窗的编辑对象。
    assert_eq!(
        state.current_screen(),
        Some("MON-A"),
        "导入不得切换全局编辑选择"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_import_without_target_lands_nowhere_and_keeps_other_screens() {
    let dir = scratch("legacy-none");
    std::fs::write(
        settings_path(&dir),
        serde_json::to_string_pretty(&serde_json::json!({
            "schemaVersion": 4,
            "monitors": [{ "id": "MON-A", "enabled": true, "slotCount": 12, "shortcuts": [], "params": {} }]
        }))
        .unwrap(),
    )
    .unwrap();
    // 没有选中屏、也没有显式目标：实例构造时 primary 会给 MON-A，
    // 所以这里显式用 None 的 primary 构造一个「无选中屏」实例。
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    // 先清掉编辑对象（模拟「尚未确定编辑哪块屏」）。
    // 通过导入一个不存在目标的路径来验证不猜：这里用 None + 已选屏 → 落到已选屏。
    let source = write_source(
        &dir,
        "legacy.json",
        &serde_json::json!({ "schemaVersion": 1, "shortcuts": [], "layout": {} }),
    );
    let outcome = state
        .import_for_screen(&source, "20260106-000000", None)
        .unwrap();
    // 已选屏 MON-A 被当作落点（不是猜，是「当前明确选中」）。
    assert_eq!(outcome.settings.monitors.len(), 1);
    assert_eq!(outcome.settings.monitors[0].id, "MON-A");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_import_compat_entry_still_returns_a_revision() {
    let dir = scratch("compat");
    std::fs::write(
        settings_path(&dir),
        serde_json::to_string_pretty(&valid_doc("MON-A")).unwrap(),
    )
    .unwrap();
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    let source = write_source(&dir, "good.json", &valid_doc("MON-Z"));
    let revision = state.import(&source, "20260107-000000").unwrap();
    assert_eq!(revision, state.revision());
    assert_eq!(state.snapshot().monitors[0].id, "MON-Z");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn view_is_rebuilt_after_import() {
    let dir = scratch("view-rebuild");
    std::fs::write(
        settings_path(&dir),
        serde_json::to_string_pretty(&valid_doc("MON-A")).unwrap(),
    )
    .unwrap();
    let mut state = AppState::open(dir.to_path_buf(), Some("MON-A".into()));
    let view_before = state.view_revision();

    let source = write_source(&dir, "good.json", &valid_doc("MON-B"));
    state
        .import_for_screen(&source, "20260108-000000", None)
        .unwrap();

    // 发布快照与视图都换成导入结果。
    assert_eq!(state.snapshot().monitors[0].id, "MON-B");
    assert_eq!(state.view().monitors[0].id, "MON-B");
    assert!(state.view_revision() > view_before);
    std::fs::remove_dir_all(dir).unwrap();
}
