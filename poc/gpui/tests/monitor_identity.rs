//! 显示器稳定身份的移植测试：只跑纯函数，不枚举真实显示器。
//!
//! 期望值来自 1.12.2 poc/src-tauri/src/monitor.rs 的同一批规则
//!（EDID 全串 / 型号段 / dev: 前缀 / 空 id）。

use astradock_gpui_prototype::windows::monitor_identity::{
    describe_connected, edid_model_of, find_by_id, match_monitor_id, model_match_count,
    primary_index, primary_monitor_id, resolve_target, stable_id_of, ConnectedMonitor, IdMatch,
    MonitorIdSource, TargetOutcome,
};

fn mon(id: &str, primary: bool) -> ConnectedMonitor {
    ConnectedMonitor {
        id: id.to_string(),
        id_source: MonitorIdSource::Edid,
        model: edid_model_of(id).rsplit('\\').next().unwrap_or("").to_string(),
        device: id.to_string(),
        primary,
    }
}

#[test]
fn model_segment_strips_instance_and_guid() {
    assert_eq!(
        edid_model_of("MONITOR\\DEM0001\\{4d36e96e-e325-11ce-bfc1-08002be10318}\\0004"),
        "MONITOR\\DEM0001"
    );
    // 没有实例号的形状原样返回
    assert_eq!(edid_model_of("MONITOR\\DEM0001"), "MONITOR\\DEM0001");
    // 末段不是全数字：保守不动
    assert_eq!(
        edid_model_of("MONITOR\\DEM0001\\{GUID}\\ABCD"),
        "MONITOR\\DEM0001\\{GUID}\\ABCD"
    );
}

#[test]
fn exact_id_matches_case_insensitively() {
    assert_eq!(
        match_monitor_id("MONITOR\\A\\{G}\\0001", "monitor\\a\\{g}\\0001"),
        Some(IdMatch::Exact)
    );
}

#[test]
fn model_match_only_when_full_ids_differ_but_model_matches() {
    assert_eq!(
        match_monitor_id("MONITOR\\A\\{G}\\0001", "MONITOR\\A\\{G}\\0002"),
        Some(IdMatch::Model)
    );
    assert_eq!(
        match_monitor_id("MONITOR\\A\\{G}\\0001", "MONITOR\\B\\{G}\\0001"),
        None
    );
}

#[test]
fn device_name_ids_never_model_match() {
    // dev: 前缀只做精确匹配 —— 两块虚拟屏之间毫无关联。
    assert_eq!(
        match_monitor_id("dev:\\\\.\\DISPLAY1", "dev:\\\\.\\DISPLAY2"),
        None
    );
    assert_eq!(
        match_monitor_id("dev:\\\\.\\DISPLAY1", "dev:\\\\.\\display1"),
        Some(IdMatch::Exact)
    );
    // 空 id 不匹配任何东西
    assert_eq!(match_monitor_id("", "MONITOR\\A"), None);
    assert_eq!(match_monitor_id("MONITOR\\A", ""), None);
}

#[test]
fn degenerate_model_segments_do_not_match_each_other() {
    // 两个「都拿不到 EDID」的屏都退化成空型号 / MONITOR：不能互相匹配。
    assert_eq!(match_monitor_id("MONITOR", "MONITOR"), Some(IdMatch::Exact));
    assert_eq!(match_monitor_id("MONITOR\\X", "MONITOR\\Y"), None);
}

#[test]
fn stable_id_prefers_edid_and_falls_back_to_device_with_prefix() {
    let (id, src, model) = stable_id_of("\\\\.\\DISPLAY1", Some("MONITOR\\DEM0001\\{G}\\0004"));
    assert_eq!(id, "MONITOR\\DEM0001\\{G}\\0004");
    assert_eq!(src, MonitorIdSource::Edid);
    assert_eq!(model, "DEM0001");

    let (id, src, model) = stable_id_of("\\\\.\\DISPLAY2", None);
    assert_eq!(id, "dev:\\\\.\\DISPLAY2");
    assert_eq!(src, MonitorIdSource::Device);
    assert!(model.is_empty());

    // 连设备名都没有：空 id + None（调用方按「身份未知」处理，不猜）
    let (id, src, _) = stable_id_of("   ", None);
    assert!(id.is_empty());
    assert_eq!(src, MonitorIdSource::None);
}

#[test]
fn primary_index_and_id_never_guess() {
    let list = vec![
        mon("MONITOR\\A\\{G}\\0002", false),
        mon("MONITOR\\B\\{G}\\0001", true),
    ];
    assert_eq!(primary_index(&list), Some(1));
    assert_eq!(
        primary_monitor_id(&list).as_deref(),
        Some("MONITOR\\B\\{G}\\0001")
    );

    // 空列表 → None（RDP 断开等），不回退到别的东西
    assert_eq!(primary_index(&[]), None);
    assert_eq!(primary_monitor_id(&[]), None);

    // 主屏身份未知（空 id）→ None，而不是空串
    let empty_primary = vec![ConnectedMonitor {
        id: String::new(),
        id_source: MonitorIdSource::None,
        model: String::new(),
        device: "\\\\.\\DISPLAY1".into(),
        primary: true,
    }];
    assert_eq!(primary_monitor_id(&empty_primary), None);
}

#[test]
fn resolve_primary_and_exact() {
    let list = vec![
        mon("MONITOR\\A\\{G}\\0001", true),
        mon("MONITOR\\B\\{G}\\0002", false),
    ];
    let r = resolve_target(&list, None).unwrap();
    assert_eq!(r.outcome, TargetOutcome::Primary);
    assert_eq!(r.index, 0);
    assert!(!r.ambiguous);

    let r = resolve_target(&list, Some("fixed:MONITOR\\B\\{G}\\0002")).unwrap();
    assert_eq!(
        r.outcome,
        TargetOutcome::Exact {
            id: "MONITOR\\B\\{G}\\0002".into()
        }
    );
    assert_eq!(r.index, 1);
}

#[test]
fn resolve_model_match_is_flagged_and_single_vs_ambiguous_is_distinguished() {
    // 唯一同型号：Model，但不歧义
    let single = vec![mon("MONITOR\\A\\{G}\\0001", true)];
    let r = resolve_target(&single, Some("MONITOR\\A\\{G}\\0009")).unwrap();
    assert!(matches!(r.outcome, TargetOutcome::Model { .. }));
    assert!(!r.ambiguous, "只有一块同型号时不歧义");

    // 同型号双屏：Model + ambiguous
    let twins = vec![
        mon("MONITOR\\A\\{G}\\0001", true),
        mon("MONITOR\\A\\{G}\\0002", false),
    ];
    assert_eq!(model_match_count(&twins, "MONITOR\\A\\{G}\\0009"), 2);
    let r = resolve_target(&twins, Some("MONITOR\\A\\{G}\\0009")).unwrap();
    assert!(matches!(r.outcome, TargetOutcome::Model { .. }));
    assert!(r.ambiguous, "两块同型号必须标记歧义，不得替用户猜");
}

#[test]
fn resolve_missing_id_falls_back_to_primary_without_rewriting_config() {
    let list = vec![
        mon("MONITOR\\A\\{G}\\0001", true),
        mon("MONITOR\\B\\{G}\\0002", false),
    ];
    let r = resolve_target(&list, Some("MONITOR\\Z\\{G}\\0001")).unwrap();
    match r.outcome {
        TargetOutcome::FellBack { requested, reason } => {
            assert_eq!(requested, "MONITOR\\Z\\{G}\\0001");
            assert!(!reason.is_empty());
        }
        other => panic!("expected fallback, got {other:?}"),
    }
    assert_eq!(r.index, 0, "回退主屏");
    assert!(!r.ambiguous);

    // 空列表：没有任何屏可回退 → None
    assert!(resolve_target(&[], Some("MONITOR\\A")).is_none());
}

#[test]
fn find_by_id_prefers_exact_over_model() {
    let list = vec![
        mon("MONITOR\\A\\{G}\\0002", true),
        mon("MONITOR\\A\\{G}\\0001", false),
    ];
    // 精确命中第二个（尽管第一个也能型号匹配）
    assert_eq!(
        find_by_id(&list, "MONITOR\\A\\{G}\\0001"),
        Some((1, IdMatch::Exact))
    );
    // 都不精确时退型号匹配，取第一个
    assert_eq!(
        find_by_id(&list, "MONITOR\\A\\{G}\\0009"),
        Some((0, IdMatch::Model))
    );
    assert_eq!(find_by_id(&list, ""), None);
}

#[test]
fn describe_connected_marks_role_source_instability_and_ambiguity() {
    let list = vec![
        mon("MONITOR\\A\\{G}\\0001", true),
        mon("MONITOR\\A\\{G}\\0002", false),
        ConnectedMonitor {
            id: "dev:\\\\.\\DISPLAY9".into(),
            id_source: MonitorIdSource::Device,
            model: String::new(),
            device: "\\\\.\\DISPLAY9".into(),
            primary: false,
        },
    ];
    let lines = describe_connected(&list);
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with("主屏 "), "{}", lines[0]);
    assert!(lines[1].starts_with("扩展 "));
    assert!(lines[0].contains("同型号另有 1 块"), "{}", lines[0]);
    assert!(lines[2].contains("设备名身份不稳定"), "{}", lines[2]);
}
