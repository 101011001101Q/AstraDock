//! schema 1/2/3 -> 4 迁移与「20 上限不得静默丢绑定」的定向测试。
//!
//! 夹具全部是合成的旧版文档，不读取用户真实配置。

use astradock_gpui_prototype::config::{
    detect_cap_exceeded_raw, migrate, migration_happened, parse_with_primary, programs_of,
    to_pretty, ProgramMode, SCHEMA_VERSION,
};

/// v1 文档：扁平 shortcuts + layout.monitor。
fn v1_document(monitor: serde_json::Value) -> String {
    serde_json::json!({
        "schemaVersion": 1,
        "shortcuts": [
            { "id": "s0", "slot": 3, "name": "A", "source": "C:\\AppA\\a.lnk", "kind": "lnk" },
            { "id": "s1", "slot": 0, "name": "B", "source": "C:\\AppB\\b.exe", "kind": "exe" }
        ],
        "layout": { "anchor": { "x": 0.25, "y": 0.75 }, "iconOrder": ["i3", "i1", "i2"], "monitor": monitor },
        "params": { "baseSize": 0.6, "independent": 42 },
        "sound": { "enabled": true, "volume": 30, "name": "soft" },
        "futureRoot": { "keep": true }
    })
    .to_string()
}

#[test]
fn v1_primary_migrates_into_one_enabled_profile_with_identity_order() {
    let out = parse_with_primary(&v1_document(serde_json::json!({ "mode": "primary" })), Some("MON-A"));
    assert!(!out.degraded, "v1 必须可迁移: {:?}", out.reason);
    assert_eq!(out.settings.schema_version, SCHEMA_VERSION);
    assert_eq!(out.settings.monitors.len(), 1);
    let profile = &out.settings.monitors[0];
    assert_eq!(profile.id, "MON-A");
    assert!(profile.enabled);
    // 槽位身份按**数组下标**落定：s0 -> 0, s1 -> 1（不是原来的 3/0）。
    assert_eq!(profile.shortcuts.len(), 2);
    assert_eq!(profile.shortcuts[0].id, "s0");
    assert_eq!(profile.shortcuts[0].slot, 0);
    assert_eq!(profile.shortcuts[1].slot, 1);
    // 旧绑定在 v4 里必须各带一名成员（启动真源）。
    for binding in &profile.shortcuts {
        assert_eq!(programs_of(binding).len(), 1);
        assert_eq!(binding.program_mode, None);
        assert_eq!(
            astradock_gpui_prototype::config::program_mode_of(binding),
            ProgramMode::Single
        );
    }
    assert_eq!(profile.layout.icon_order.as_deref(), Some(&["i3".to_string(), "i1".into(), "i2".into()][..]));
    assert_eq!(profile.params.get("independent"), Some(&serde_json::json!(42)));
    assert_eq!(profile.sound.as_ref().map(|s| s.volume), Some(30.0));
    // 根上的未知字段不能因迁移而丢。
    assert_eq!(out.settings.unknown.get("futureRoot"), Some(&serde_json::json!({ "keep": true })));
    // monitor 已被翻译成 profile.id，不再留在 layout 里。
    assert!(profile.layout.monitor.is_none());
}

#[test]
fn v1_fixed_monitor_keeps_the_target_including_offline() {
    let out = parse_with_primary(
        &v1_document(serde_json::json!({ "mode": "fixed", "id": "MON-OFFLINE" })),
        Some("MON-PRIMARY"),
    );
    assert!(!out.degraded);
    assert_eq!(out.settings.monitors[0].id, "MON-OFFLINE");
}

#[test]
fn v1_without_layout_does_not_produce_a_blank_id_when_primary_is_known() {
    // v0 文档没有 layout 键；缺失必须等价于「跟随主屏」，否则 Dock 直接消失。
    let text = serde_json::json!({
        "schemaVersion": 1,
        "shortcuts": [],
        "params": {}
    })
    .to_string();
    let out = parse_with_primary(&text, Some("MON-PRIMARY"));
    assert!(!out.degraded);
    assert_eq!(out.settings.monitors[0].id, "MON-PRIMARY");
    assert_eq!(out.settings.monitors[0].slot_count, 12);
}

#[test]
fn v1_bad_shortcuts_shape_is_passed_through_and_degrades_without_rewrite() {
    let text = serde_json::json!({
        "schemaVersion": 1,
        "shortcuts": "not-an-array",
        "layout": {}
    })
    .to_string();
    let out = parse_with_primary(&text, Some("MON-A"));
    assert!(out.degraded, "坏形状必须降级而不是被改写成 0 条绑定");
    assert!(out.reason.unwrap().contains("字段结构不符"));
}

#[test]
fn v2_and_v3_migrate_without_inventing_fields() {
    let v2 = serde_json::json!({
        "schemaVersion": 2,
        "monitors": [{
            "id": "MON-A",
            "enabled": true,
            "slotCount": 12,
            "shortcuts": [{ "id": "s0", "slot": 0, "name": "A", "source": "C:\\a.exe", "kind": "exe" }]
        }]
    })
    .to_string();
    let out = parse_with_primary(&v2, None);
    assert!(!out.degraded, "v2 must migrate: {:?}", out.reason);
    let profile = &out.settings.monitors[0];
    // v2->v3 与 v3->v4 都只写版本号 + 补成员；没有凭空生成 scroll / appearance。
    assert!(profile.scroll.is_none());
    assert!(profile.slot_appearance.is_empty());
    assert!(!profile.running_indicator_enabled);
    assert!(out.settings.quick_summon.is_none());
    assert_eq!(programs_of(&profile.shortcuts[0]).len(), 1);

    let v3 = serde_json::json!({
        "schemaVersion": 3,
        "monitors": [{
            "id": "MON-A",
            "slotCount": 12,
            "shortcuts": [{ "id": "s0", "slot": 0, "name": "A", "source": "C:\\a.exe", "kind": "exe" }],
            "scroll": { "anchorSlotId": "i3", "offsetFraction": 0.5 },
            "slotAppearance": { "i1": { "kind": "text", "text": "X", "foreground": "#fff", "background": "#333333" } }
        }]
    })
    .to_string();
    let out3 = parse_with_primary(&v3, None);
    assert!(!out3.degraded, "v3 must migrate: {:?}", out3.reason);
    let profile3 = &out3.settings.monitors[0];
    assert_eq!(profile3.scroll.as_ref().unwrap().anchor_slot_id, "i3");
    // 3 位 HEX 不是落盘形状：该条外观被丢弃（宽松），但其他字段不受影响。
    assert!(profile3.slot_appearance.is_empty());
}

#[test]
fn v4_backfill_of_members_is_idempotent() {
    let mut raw: serde_json::Value = serde_json::json!({
        "schemaVersion": 3,
        "monitors": [{
            "id": "MON-A",
            "slotCount": 12,
            "shortcuts": [{
                "id": "s0", "slot": 0, "name": "A", "source": "C:\\a.exe", "kind": "exe",
                "resolvedTarget": { "kind": "exe", "target": "C:\\a.exe", "args": [], "cwd": null }
            }]
        }]
    });
    let once = migrate(raw.clone(), 3, None);
    let twice = migrate(once.clone(), 3, None);
    assert_eq!(once, twice, "迁移必须幂等");
    let member = &once["monitors"][0]["shortcuts"][0]["programs"][0];
    assert!(member["memberId"].as_str().unwrap().starts_with('m'));
    assert_eq!(member["source"], serde_json::json!("C:\\a.exe"));
    // 首成员的启动载荷从绑定上搬过来。
    assert_eq!(member["resolvedTarget"]["target"], serde_json::json!("C:\\a.exe"));
    // programMode 不写（缺省就是单程序）。
    assert!(once["monitors"][0]["shortcuts"][0].get("programMode").is_none());
    raw["schemaVersion"] = serde_json::json!(3);
}

#[test]
fn migration_happened_only_for_older_versions() {
    assert!(migration_happened(r#"{"schemaVersion":1}"#));
    assert!(migration_happened(r#"{"schemaVersion":3}"#));
    assert!(!migration_happened(r#"{"schemaVersion":4}"#));
    assert!(!migration_happened(r#"{"schemaVersion":5}"#));
    assert!(!migration_happened("broken json"));
    assert!(!migration_happened(r#"{}"#), "缺失按 0 处理，算需要迁移");
}

#[test]
fn future_schema_is_read_only_and_uses_defaults() {
    let text = serde_json::json!({ "schemaVersion": 99, "monitors": [], "theme": "dark" }).to_string();
    let out = parse_with_primary(&text, None);
    assert!(out.degraded);
    assert!(out.reason.as_deref().unwrap().contains("高于本程序支持"));
    assert!(out.is_read_only());
}

#[test]
fn twenty_one_bindings_are_marked_exceeded_and_never_truncated() {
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
    let text = serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{
            "id": "MON-A",
            "slotCount": 21,
            "shortcuts": items
        }]
    })
    .to_string();
    let out = parse_with_primary(&text, None);
    assert!(!out.degraded, "超限不是坏文件：{:?}", out.reason);
    let profile = &out.settings.monitors[0];
    // 第 21 条不得被裁掉（spec F18a）。
    assert_eq!(profile.shortcuts.len(), 21);
    let marker = profile.cap_exceeded_marker.as_ref().expect("must be marked");
    assert_eq!(marker.original_slot_count, 21);
    assert_eq!(marker.original_binding_count, 21);
    assert_eq!(marker.limit, 20);
    // 落盘序列化绝不写 marker。
    let pretty = to_pretty(&out.settings);
    assert!(!pretty.contains("capExceededMarker"));
    assert!(!pretty.contains("capReducedSlots"));
    // 原文扫描必须先于改写看到 21 槽 21 绑定。
    let detected = detect_cap_exceeded_raw(&text).expect("raw scan must see it");
    assert_eq!(detected.original_slot_count, 21);
    assert_eq!(detected.original_binding_count, 21);
}

#[test]
fn forty_declared_slots_with_few_bindings_is_reported_as_reduced_not_exceeded() {
    let text = serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{
            "id": "MON-A",
            "slotCount": 40,
            "shortcuts": [
                { "id": "a", "slot": 0, "name": "A", "source": "C:\\a.exe", "kind": "exe" }
            ]
        }]
    })
    .to_string();
    let out = parse_with_primary(&text, None);
    assert!(!out.degraded);
    let profile = &out.settings.monitors[0];
    assert_eq!(profile.slot_count, 20);
    assert_eq!(profile.shortcuts.len(), 1);
    assert!(profile.cap_exceeded_marker.is_none());
    assert_eq!(
        profile.cap_reduced_slots.as_ref().unwrap().original_slot_count,
        40
    );
}

#[test]
fn out_of_range_slot_index_marks_exceeded_instead_of_dropping_the_binding() {
    let text = serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{
            "id": "MON-A",
            "slotCount": 20,
            "shortcuts": [
                { "id": "a", "slot": 25, "name": "A", "source": "C:\\a.exe", "kind": "exe" }
            ]
        }]
    })
    .to_string();
    let out = parse_with_primary(&text, None);
    assert!(!out.degraded);
    let profile = &out.settings.monitors[0];
    assert_eq!(profile.shortcuts.len(), 1, "越界绑定也要保留");
    assert!(profile.cap_exceeded_marker.is_some());
}

#[test]
fn v3_to_v4_keeps_scroll_anchor_identity_beyond_cap_only_as_data() {
    let text = serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{
            "id": "MON-A",
            "slotCount": 20,
            "shortcuts": [],
            "scroll": { "anchorSlotId": "i37", "offsetFraction": 0.5 },
            "slotAppearance": {
                "i37": { "kind": "text", "text": "远", "foreground": "#FFFFFFFF", "background": "#333333FF" }
            }
        }]
    })
    .to_string();
    let out = parse_with_primary(&text, None);
    assert!(!out.degraded);
    let profile = &out.settings.monitors[0];
    // 超出上限的滚动锚点按既有语义丢弃（滚动回退），但外观键是数据层身份，保留。
    assert!(profile.scroll.is_none());
    assert!(profile.slot_appearance.contains_key("i37"));
}
