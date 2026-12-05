//! 配置目录读写、备份、失败安全与导入/导出守卫的定向测试。
//!
//! 所有目录都在 `std::env::temp_dir()` 下按用例名单独创建：不读写真实
//! `%APPDATA%` 配置，也不依赖本机已存在的任何用户文件。

use astradock_gpui_prototype::config::{
    classify_disk_state, export_to_path, import_from_path, import_guard_note, load_from_dir,
    parse, recover_settings_from_import, save_to_dir, settings_path, to_pretty,
    validate_import_text, write_bytes_atomic, DiskState, ImportStage, SCHEMA_VERSION, Settings,
};

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "astradock-config-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn valid_settings() -> Settings {
    parse(
        &serde_json::json!({
            "schemaVersion": 4,
            "monitors": [{
                "id": "MON-A",
                "enabled": true,
                "slotCount": 12,
                "shortcuts": [{
                    "id": "s0", "slot": 0, "name": "A", "source": "C:\\a.exe", "kind": "exe"
                }]
            }],
            "quickSummon": { "enabled": false, "shortcut": null }
        })
        .to_string(),
    )
    .settings
}

#[test]
fn save_then_load_roundtrips_and_writes_settings_json() {
    let dir = scratch("roundtrip");
    let settings = valid_settings();
    save_to_dir(&dir, &settings).unwrap();
    assert!(settings_path(&dir).exists());
    let out = load_from_dir(&dir);
    assert!(!out.degraded, "{:?}", out.reason);
    assert!(!out.is_read_only());
    assert_eq!(out.settings, settings);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_file_loads_defaults_without_degrading() {
    let dir = scratch("missing");
    let out = load_from_dir(&dir);
    assert!(!out.degraded);
    assert_eq!(out.settings, Settings::default());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn empty_file_loads_defaults_without_backup() {
    let dir = scratch("empty");
    std::fs::write(settings_path(&dir), "   \n").unwrap();
    let out = load_from_dir(&dir);
    assert!(!out.degraded);
    assert!(out.backup.is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn broken_json_degrades_backs_up_and_keeps_the_original_bytes() {
    let dir = scratch("broken");
    let path = settings_path(&dir);
    let broken = "{ this is not json";
    std::fs::write(&path, broken).unwrap();
    let out = load_from_dir(&dir);
    assert!(out.degraded);
    assert!(out.is_read_only());
    let backup = out.backup.expect("坏文件必须备份");
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), broken);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), broken, "原文件不得改动");
    // 保存守卫必须拒绝覆盖坏文件（只能走受控导入恢复）。
    let err = save_to_dir(&dir, &valid_settings()).unwrap_err();
    assert!(err.contains("无法解析"), "{err}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn future_schema_never_rewrites_the_file() {
    let dir = scratch("future");
    let path = settings_path(&dir);
    let text = serde_json::json!({ "schemaVersion": 99, "monitors": [] }).to_string();
    std::fs::write(&path, &text).unwrap();
    let out = load_from_dir(&dir);
    assert!(out.degraded);
    assert!(out.is_read_only());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn migration_backs_up_the_old_file_before_writing_the_new_one() {
    let dir = scratch("migrate");
    let path = settings_path(&dir);
    let old = serde_json::json!({
        "schemaVersion": 1,
        "shortcuts": [{ "id": "s0", "slot": 0, "name": "A", "source": "C:\\a.exe", "kind": "exe" }],
        "layout": {}
    })
    .to_string();
    std::fs::write(&path, &old).unwrap();
    let out = load_from_dir(&dir);
    assert!(!out.degraded, "{:?}", out.reason);
    let backup = out.backup.expect("迁移必须先备份");
    assert!(backup.ends_with("settings.pre-v4.json"));
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), old);
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(written["schemaVersion"], serde_json::json!(SCHEMA_VERSION));
    assert_eq!(written["monitors"][0]["shortcuts"][0]["programs"][0]["source"], serde_json::json!("C:\\a.exe"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn oversized_file_is_backed_up_read_only_and_never_silently_truncated() {
    let dir = scratch("cap");
    let path = settings_path(&dir);
    let mut items = Vec::new();
    for slot in 0..21u32 {
        items.push(serde_json::json!({
            "id": format!("id{slot}"),
            "slot": slot,
            "name": format!("App {slot}"),
            "source": format!("C:\\Apps\\app{slot}.exe"),
            "kind": "exe"
        }));
    }
    let oversized = serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{ "id": "MON-A", "slotCount": 21, "shortcuts": items.clone() }]
    })
    .to_string();
    std::fs::write(&path, &oversized).unwrap();

    let out = load_from_dir(&dir);
    assert!(!out.degraded);
    assert!(out.is_read_only());
    let info = out.cap_exceeded.expect("超限事实");
    assert_eq!(info.original_slot_count, 21);
    let backup = out.cap_backup.expect("超限原文必须备份");
    assert!(backup.ends_with("settings.pre-cap.json"));
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), oversized);
    assert_eq!(out.settings.monitors[0].shortcuts.len(), 21, "内存里也不裁");
    // 原文件一个字节不动、也不迁移落盘。
    assert_eq!(std::fs::read_to_string(&path).unwrap(), oversized);
    // 保存守卫拒绝。
    let err = save_to_dir(&dir, &out.settings).unwrap_err();
    assert!(err.contains("超出上限 20") || err.contains("超出上限"), "{err}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cap_backup_is_not_overwritten_by_a_different_original() {
    let dir = scratch("cap-reuse");
    let path = settings_path(&dir);
    let first = serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{ "id": "MON-A", "slotCount": 25, "shortcuts": [] }]
    })
    .to_string();
    std::fs::write(&path, &first).unwrap();
    let out1 = load_from_dir(&dir);
    assert!(out1.cap_backup.is_some());
    let second = serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{ "id": "MON-B", "slotCount": 30, "shortcuts": [] }]
    })
    .to_string();
    std::fs::write(&path, &second).unwrap();
    let out2 = load_from_dir(&dir);
    // 备份里是 A 的原文：不能宣称「B 已备份」，但超限事实与只读保护照旧。
    assert!(out2.cap_backup.is_none());
    assert!(out2.cap_exceeded.is_some());
    assert_eq!(
        std::fs::read_to_string(dir.join("settings.pre-cap.json")).unwrap(),
        first
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn write_bytes_atomic_fails_closed_when_the_target_is_a_directory() {
    let dir = scratch("atomic-fail");
    // 目标是目录时替换必然失败：不得留下半截文件，也不得删掉原目录。
    let target = dir.join("blocked.json");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("keep.txt"), "old").unwrap();
    let err = write_bytes_atomic(&target, b"{\"new\":true}").unwrap_err();
    assert!(!err.is_empty());
    assert!(target.is_dir(), "原目录必须原样保留");
    assert_eq!(std::fs::read_to_string(target.join("keep.txt")).unwrap(), "old");
    // 临时文件必须被清理（否则每失败一次就多一个 .tmp 垃圾）。
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn concurrent_writers_never_produce_a_stitched_or_torn_file() {
    // 两个写入者反复交替写同一目标：每次落盘都必须是**某一次完整写入**的内容，
    // 不能出现拼接、截断或半截 JSON。旧实现用固定 settings.json.tmp，
    // 第二个 File::create 会截断第一个正在写的临时文件 —— 这条测试就是那次的回归。
    let dir = scratch("concurrent");
    let path = settings_path(&dir);
    let payload_a = format!("{{\"writer\":\"a\",\"pad\":\"{}\"}}", "a".repeat(4096));
    let payload_b = format!("{{\"writer\":\"b\",\"pad\":\"{}\"}}", "b".repeat(4096));
    write_bytes_atomic(&path, payload_a.as_bytes()).unwrap();

    // 两个线程交替写：成功方必然是完整内容；在 Windows 上同时替换同一目标时，
    // 其中一方可能被系统拒绝（`拒绝访问`）—— 那是失败而不是损坏，
    // 目标必须保持另一方的完整内容。
    let worker = |order: (String, String)| {
        let target = path.clone();
        move || {
            let (first, second) = order;
            let mut ok = 0usize;
            for _ in 0..40 {
                for payload in [&first, &second] {
                    match write_bytes_atomic(&target, payload.as_bytes()) {
                        Ok(()) => ok += 1,
                        Err(e) => assert!(
                            e.contains("原文件保持不变"),
                            "失败必须说明原文件未动：{e}"
                        ),
                    }
                }
            }
            ok
        }
    };
    let (ka, kb) = std::thread::scope(|s| {
        let ha = s.spawn(worker((payload_a.clone(), payload_b.clone())));
        let hb = s.spawn(worker((payload_b.clone(), payload_a.clone())));
        (ha.join().unwrap(), hb.join().unwrap())
    });
    assert!(ka + kb > 0, "至少要有一方成功写入");

    let final_text = std::fs::read_to_string(&path).unwrap();
    assert!(
        final_text == payload_a || final_text == payload_b,
        "落盘内容必须是完整的一次写入（实际长度 {}，开头 {:?}）",
        final_text.len(),
        &final_text[..final_text.len().min(16)]
    );
    // 目录里不得留下任何临时文件（唯一命名 + RAII 清理）。
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n != "settings.json")
        .collect();
    assert!(leftovers.is_empty(), "临时文件残留：{leftovers:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn temporary_names_are_unique_so_two_writers_do_not_share_a_file() {
    // 直接观察命名：同一目录连续创建两个临时文件，名字必须不同。
    // 这条不依赖线程调度，是对「固定 settings.json.tmp」最直接的回归。
    let dir = scratch("unique-tmp");
    let first = tempfile::Builder::new()
        .prefix(".settings.json")
        .suffix(".tmp")
        .tempfile_in(&dir)
        .unwrap();
    let second = tempfile::Builder::new()
        .prefix(".settings.json")
        .suffix(".tmp")
        .tempfile_in(&dir)
        .unwrap();
    assert_ne!(first.path(), second.path());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_write_leaves_no_temporary_file_behind() {
    // 目标是目录时 persist 必然失败：原目录保持完好，且不留临时文件。
    let dir = scratch("no-leftover");
    let target = dir.join("blocked.json");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("keep.txt"), "old").unwrap();
    let err = write_bytes_atomic(&target, b"{\"new\":true}").unwrap_err();
    assert!(!err.is_empty());
    assert!(target.is_dir());
    assert_eq!(std::fs::read_to_string(target.join("keep.txt")).unwrap(), "old");
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n != "blocked.json")
        .collect();
    assert!(leftovers.is_empty(), "失败路径不得留下临时文件：{leftovers:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn disk_state_classifies_healthy_oversized_unreadable_separately() {
    let dir = scratch("state");
    assert_eq!(classify_disk_state(&dir), DiskState::Healthy);
    std::fs::write(settings_path(&dir), "not json").unwrap();
    assert!(matches!(classify_disk_state(&dir), DiskState::Unreadable(_)));
    std::fs::write(
        settings_path(&dir),
        serde_json::json!({ "schemaVersion": 4, "monitors": [{ "id": "M", "slotCount": 30, "shortcuts": [] }] })
            .to_string(),
    )
    .unwrap();
    assert!(matches!(classify_disk_state(&dir), DiskState::Oversized(_)));
    assert!(import_guard_note(&dir).is_some());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn import_rejects_missing_future_and_oversized_documents_without_touching_disk() {
    let dir = scratch("import-reject");
    let current = valid_settings();
    save_to_dir(&dir, &current).unwrap();
    let before = std::fs::read(settings_path(&dir)).unwrap();

    for (text, stage) in [
        ("{\"monitors\":[]}".to_string(), ImportStage::Version),
        ("{\"schemaVersion\":99,\"monitors\":[]}".to_string(), ImportStage::Version),
        (
            serde_json::json!({ "schemaVersion": 4, "monitors": [{ "id": "M", "slotCount": 40, "shortcuts": [] }] })
                .to_string(),
            ImportStage::Shape,
        ),
        ("not json".to_string(), ImportStage::Parse),
    ] {
        let err = validate_import_text(&text).unwrap_err();
        assert_eq!(err.stage, stage, "{}", err.message());
    }

    let source = dir.join("incoming.json");
    std::fs::write(&source, "{\"schemaVersion\":99}").unwrap();
    let err = import_from_path(&dir, &source, "20260101-000000", None).unwrap_err();
    assert_eq!(err.stage, ImportStage::Version);
    assert_eq!(std::fs::read(settings_path(&dir)).unwrap(), before);
    // 导入前备份仍然存在（备份是回退点，不是成功才留）。
    assert!(dir.join("settings.backup-20260101-000000.json").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn import_full_replaces_the_file_and_reports_a_summary() {
    let dir = scratch("import-full");
    save_to_dir(&dir, &valid_settings()).unwrap();
    let incoming_text = serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{
            "id": "MON-B",
            "enabled": true,
            "slotCount": 12,
            "shortcuts": [
                { "id": "x0", "slot": 0, "name": "X", "source": "C:\\x.exe", "kind": "exe" },
                { "id": "x1", "slot": 1, "name": "Y", "source": "C:\\y.exe", "kind": "exe" }
            ]
        }]
    })
    .to_string();
    let source = dir.join("incoming.json");
    std::fs::write(&source, &incoming_text).unwrap();
    let out = import_from_path(&dir, &source, "20260102-000000", None).unwrap();
    assert_eq!(out.summary.shortcuts, 2);
    assert_eq!(out.summary.monitors, 1);
    assert!(out.backup.is_some());
    let reloaded = load_from_dir(&dir);
    assert!(!reloaded.degraded);
    assert_eq!(reloaded.settings.monitors[0].id, "MON-B");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_import_only_replaces_the_target_monitor() {
    let dir = scratch("import-legacy");
    let two_monitors = parse(
        &serde_json::json!({
            "schemaVersion": 4,
            "monitors": [
                { "id": "MON-A", "enabled": true, "slotCount": 12, "shortcuts": [] },
                { "id": "MON-B", "enabled": true, "slotCount": 12, "shortcuts": [] }
            ]
        })
        .to_string(),
    )
    .settings;
    save_to_dir(&dir, &two_monitors).unwrap();
    let legacy = serde_json::json!({
        "schemaVersion": 1,
        "shortcuts": [{ "id": "s0", "slot": 0, "name": "A", "source": "C:\\a.exe", "kind": "exe" }],
        "layout": {}
    })
    .to_string();
    let source = dir.join("legacy.json");
    std::fs::write(&source, &legacy).unwrap();
    import_from_path(&dir, &source, "20260103-000000", Some("MON-B")).unwrap();
    let reloaded = load_from_dir(&dir).settings;
    assert_eq!(reloaded.monitors.len(), 2);
    assert_eq!(reloaded.monitors[0].id, "MON-A");
    assert!(reloaded.monitors[0].shortcuts.is_empty(), "别的屏不得被清空或覆盖");
    assert_eq!(reloaded.monitors[1].id, "MON-B");
    assert_eq!(reloaded.monitors[1].shortcuts.len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn export_writes_pretty_json_that_parses_back() {
    let dir = scratch("export");
    let settings = valid_settings();
    let out = dir.join("exported.json");
    export_to_path(&out, &settings).unwrap();
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("\n  \"schemaVersion\""));
    let reparsed = parse(&text);
    assert!(!reparsed.degraded);
    assert_eq!(reparsed.settings, settings);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn recover_from_import_requires_the_baseline_bytes_to_be_unchanged() {
    let dir = scratch("recover");
    let path = settings_path(&dir);
    std::fs::write(&path, "{ broken").unwrap();
    let baseline = std::fs::read(&path).unwrap();
    let backup = dir.join("settings.backup-x.json");
    std::fs::copy(&path, &backup).unwrap();

    // 基线变了 -> 必须先拒。
    std::fs::write(&path, "{ broken again").unwrap();
    let err = recover_settings_from_import(&dir, &valid_settings(), &baseline, &backup).unwrap_err();
    assert!(err.contains("并发写入") || err.contains("基准") || err.contains("已被修改"), "{err}");

    // 基线一致且备份内容一致 -> 允许替换。
    std::fs::write(&path, "{ broken").unwrap();
    std::fs::copy(&path, &backup).unwrap();
    recover_settings_from_import(&dir, &valid_settings(), &baseline, &backup).unwrap();
    let out = load_from_dir(&dir);
    assert!(!out.degraded);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pretty_output_never_contains_runtime_markers() {
    let settings = valid_settings();
    let text = to_pretty(&settings);
    assert!(!text.contains("capExceededMarker"));
    assert!(!text.contains("capReducedSlots"));
    assert!(!text.contains("CapExceeded"));
}

#[test]
fn write_bytes_atomic_creates_missing_parent_directories() {
    let dir = scratch("atomic-nested");
    let target = dir.join("nested").join("deeper").join("settings.json");
    write_bytes_atomic(&target, b"{\"ok\":true}").unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"ok\":true}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn import_reader_bounds_the_file_before_parsing_and_preserves_utf8() {
    use astradock_gpui_prototype::config::import::{read_import_file, MAX_IMPORT_BYTES};

    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("settings.json");
    let file = std::fs::File::create(&input).unwrap();
    file.set_len(MAX_IMPORT_BYTES + 1).unwrap();
    drop(file);
    let refusal = read_import_file(&input).unwrap_err();
    assert!(refusal.message().contains("16 MiB"));
    assert!(!refusal.message().contains("UTF-8"));

    let valid = r#"{"schemaVersion":4,"monitors":[],"备注":"群星之屿"}"#;
    std::fs::write(&input, valid.as_bytes()).unwrap();
    assert_eq!(read_import_file(&input).unwrap(), valid);

    std::fs::write(&input, [0xff, 0xfe, 0x00, 0x00]).unwrap();
    assert!(read_import_file(&input).unwrap_err().message().contains("UTF-8"));
}
