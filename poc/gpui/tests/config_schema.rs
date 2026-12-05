//! schema 4 往返、未知字段分层保留与宽松/严格解析的定向测试。
//!
//! 只读纯逻辑，不创建窗口、不碰真实用户配置：夹具全部是本文件里的合成 JSON。

use astradock_gpui_prototype::config::{
    canonical_rgba, effective_group_icon, first_program_group_error, is_slot_id,
    is_slot_id_in_cap, normalize_profile_slots, normalize_settings, parse, parse_group_icon,
    parse_program_members, programs_of, to_pretty, AppKind, EffectiveGroupIcon, GroupIcon,
    ProgramMode, Settings, DEFAULT_SLOT_COUNT, MAX_SLOT_COUNT, SCHEMA_VERSION,
};

/// 一份最小的合法 schema 4 夹具（一块屏、一条绑定、一个成员）。
fn fixture() -> serde_json::Value {
    serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{
            "id": "MONITOR\\DEM0001\\{GUID}\\0004",
            "enabled": true,
            "slotCount": 12,
            "shortcuts": [{
                "id": "a1b2c3d4e5f60718",
                "slot": 0,
                "name": "编辑器",
                "source": "C:\\Apps\\editor.exe",
                "kind": "exe",
                "resolvedTarget": {
                    "kind": "exe",
                    "target": "C:\\Apps\\editor.exe",
                    "args": ["--profile", "two words"],
                    "cwd": null
                },
                "programMode": "multiple",
                "programs": [
                    {
                        "memberId": "m1a2b3c4",
                        "name": "编辑器",
                        "source": "C:\\Apps\\editor.exe",
                        "kind": "exe",
                        "resolvedTarget": {
                            "kind": "exe",
                            "target": "C:\\Apps\\editor.exe",
                            "args": [],
                            "cwd": null
                        }
                    },
                    {
                        "memberId": "m5d6e7f8",
                        "name": "编辑器（调试）",
                        // 组内判重键是「目标 + 参数 + 工作目录」：同程序不同参数
                        // 是合法的不同成员，正是 F25 允许的用法。
                        "source": "C:\\Apps\\editor.exe",
                        "kind": "exe",
                        "resolvedTarget": {
                            "kind": "exe",
                            "target": "C:\\Apps\\editor.exe",
                            "args": ["--debug"],
                            "cwd": null
                        }
                    }
                ],
                "groupIcon": { "mode": "member", "memberId": "m5d6e7f8" }
            }],
            "layout": {
                "anchor": { "x": 0.25, "y": 0.75 },
                "iconOrder": ["i3", "i1", "i2"],
                "dockStyle": "orbit"
            },
            "params": { "baseSize": 0.6, "hoverSize": 0.7 },
            "sound": { "enabled": false, "volume": 50, "name": "bright" },
            "scroll": { "anchorSlotId": "i2", "offsetFraction": 0.25 },
            "slotAppearance": {
                "i3": { "kind": "text", "text": "启", "foreground": "#ffffffff", "background": "#333333ff" }
            },
            "runningIndicatorEnabled": true
        }],
        "quickSummon": { "enabled": true, "shortcut": "Ctrl+Alt+D" }
    })
}

#[test]
fn schema4_roundtrip_is_byte_stable_for_a_known_fixture() {
    let text = serde_json::to_string_pretty(&fixture()).unwrap();
    let first = parse(&text);
    assert!(!first.degraded, "fixture must parse: {:?}", first.reason);
    assert_eq!(first.settings.schema_version, SCHEMA_VERSION);
    let profile = &first.settings.monitors[0];
    assert_eq!(profile.slot_count, 12);
    assert_eq!(profile.shortcuts.len(), 1);
    assert_eq!(profile.shortcuts[0].programs.as_ref().unwrap().len(), 2);
    assert_eq!(programs_of(&profile.shortcuts[0]).len(), 2);
    assert_eq!(profile.layout.dock_style.as_deref(), Some("orbit"));
    assert_eq!(profile.scroll.as_ref().unwrap().anchor_slot_id, "i2");
    assert!(profile.running_indicator_enabled);
    assert_eq!(
        profile.slot_appearance.get("i3").map(|a| a.background.as_str()),
        Some("#333333FF")
    );
    assert_eq!(
        first.settings.quick_summon.as_ref().unwrap().shortcut.as_deref(),
        Some("Ctrl+Alt+D")
    );

    // 写回再读，必须逐字段相等（roundtrip 不依赖顺序或默认值补全）。
    let pretty = to_pretty(&first.settings);
    let second = parse(&pretty);
    assert!(!second.degraded, "roundtrip must parse: {:?}", second.reason);
    assert_eq!(first.settings, second.settings);
}

#[test]
fn unknown_fields_are_preserved_at_every_layer() {
    let mut raw = fixture();
    raw["futureRoot"] = serde_json::json!({ "a": 1 });
    raw["theme"] = serde_json::json!("dark");
    raw["monitors"][0]["futureMonitor"] = serde_json::json!(["x"]);
    raw["monitors"][0]["shortcuts"][0]["futureBinding"] = serde_json::json!(true);
    raw["monitors"][0]["shortcuts"][0]["programs"][0]["futureMember"] = serde_json::json!(7);
    raw["monitors"][0]["shortcuts"][0]["groupIcon"]["futureIconKey"] = serde_json::json!(1);
    raw["monitors"][0]["slotAppearance"]["i3"]["fontSize"] = serde_json::json!(18);
    raw["monitors"][0]["layout"]["futureLayoutKey"] = serde_json::json!("keep-me");

    let out = parse(&raw.to_string());
    assert!(!out.degraded, "must parse: {:?}", out.reason);
    assert_eq!(out.settings.unknown.get("theme"), Some(&serde_json::json!("dark")));
    assert_eq!(
        out.settings.monitors[0].unknown.get("futureMonitor"),
        Some(&serde_json::json!(["x"]))
    );
    assert_eq!(
        out.settings.monitors[0].shortcuts[0].unknown.get("futureBinding"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(
        out.settings.monitors[0].shortcuts[0].programs.as_ref().unwrap()[0]
            .unknown
            .get("futureMember"),
        Some(&serde_json::json!(7))
    );
    let icon = out.settings.monitors[0].shortcuts[0]
        .group_icon
        .known
        .as_ref()
        .unwrap();
    match icon {
        GroupIcon::Member { unknown, .. } => {
            assert_eq!(unknown.get("futureIconKey"), Some(&serde_json::json!(1)));
        }
        other => panic!("expected member icon, got {other:?}"),
    }
    assert_eq!(
        out.settings.monitors[0].slot_appearance["i3"]
            .unknown
            .get("fontSize"),
        Some(&serde_json::json!(18))
    );
    // 布局级未知字段也必须带回：基线的 Layout 没有 unknown，曾因此丢掉 dockStyle。
    assert_eq!(
        out.settings.monitors[0].layout.unknown.get("futureLayoutKey"),
        Some(&serde_json::json!("keep-me"))
    );

    // 写回后再读，未知字段仍然在（一次无关的保存不能把它们吃掉）。
    let round = parse(&to_pretty(&out.settings)).settings;
    assert_eq!(round.unknown.get("theme"), Some(&serde_json::json!("dark")));
    assert_eq!(round, out.settings);
}

#[test]
fn unknown_group_icon_value_is_kept_raw_and_does_not_degrade() {
    let mut raw = fixture();
    raw["monitors"][0]["shortcuts"][0]["groupIcon"] = serde_json::json!({ "mode": "wheel", "spokes": 8 });
    let out = parse(&raw.to_string());
    assert!(!out.degraded, "malformed groupIcon must not degrade the file");
    let binding = &out.settings.monitors[0].shortcuts[0];
    assert!(binding.group_icon.known.is_none());
    assert_eq!(
        binding.group_icon.raw,
        Some(serde_json::json!({ "mode": "wheel", "spokes": 8 }))
    );
    assert!(!out.warnings.is_empty(), "宽松丢弃必须说出来");
    let round: serde_json::Value = serde_json::from_str(&to_pretty(&out.settings)).unwrap();
    assert_eq!(
        round["monitors"][0]["shortcuts"][0]["groupIcon"],
        serde_json::json!({ "mode": "wheel", "spokes": 8 })
    );
}

#[test]
fn program_group_is_fail_closed_but_group_icon_is_tolerant() {
    for bad in [
        serde_json::json!([]),
        serde_json::json!([{ "name": "no id", "source": "a.exe" }]),
        serde_json::json!([{ "memberId": "m1", "source": "" }]),
        serde_json::json!([{ "memberId": "m1", "source": "a.exe" }, { "memberId": "m1", "source": "b.exe" }]),
        serde_json::json!([{ "memberId": "m1", "source": "a.exe", "programs": [] }]),
        serde_json::json!(42),
    ] {
        assert!(parse_program_members(&bad).is_err(), "must reject: {bad}");
    }
    assert!(parse_program_members(&serde_json::json!(null)).unwrap().is_none());
    assert!(parse_group_icon(&serde_json::json!({ "mode": "all", "memberId": "m1" })).is_none());
    assert!(parse_group_icon(&serde_json::json!({ "mode": "member" })).is_none());
    assert_eq!(
        parse_group_icon(&serde_json::json!({ "mode": "all" })),
        Some(GroupIcon::All {
            unknown: serde_json::Map::new()
        })
    );
}

#[test]
fn malformed_program_group_degrades_the_whole_file() {
    let mut raw = fixture();
    raw["monitors"][0]["shortcuts"][0]["programs"] = serde_json::json!([{ "source": "a.exe" }]);
    let out = parse(&raw.to_string());
    assert!(out.degraded);
    assert_eq!(out.settings, Settings::default());
}

#[test]
fn slot_ids_keep_the_identity_space_wider_than_the_display_cap() {
    for good in ["i1", "i9", "i20", "i21", "i99"] {
        assert!(is_slot_id(good), "{good}");
    }
    for bad in ["i0", "i01", "i100", "I1", "1", "i", ""] {
        assert!(!is_slot_id(bad), "{bad}");
    }
    assert!(is_slot_id_in_cap("i20"));
    assert!(!is_slot_id_in_cap("i21"));
}

#[test]
fn resolved_target_is_parsed_strictly_but_optional_metadata_is_tolerated() {
    let good = serde_json::json!({
        "kind": "lnk",
        "path": "C:\\Desktop\\app.lnk",
        "target": "C:\\Apps\\app.exe",
        "args": ["--a"],
        "cwd": null,
        "icon_location": ["C:\\Icons\\app.dll", -14]
    });
    assert!(matches!(
        astradock_gpui_prototype::config::parse_resolved_target_value(&good),
        Some(AppKind::Lnk { .. })
    ));
    for bad in [
        serde_json::json!({ "kind": "exe", "target": "app.exe", "args": "not-array" }),
        serde_json::json!({ "kind": "exe", "target": "app.exe", "cwd": "" }),
        serde_json::json!({ "kind": "folder", "path": "" }),
        serde_json::json!({ "kind": "url", "url": " " }),
        serde_json::json!({ "kind": "unknown", "x": 1 }),
    ] {
        assert!(
            astradock_gpui_prototype::config::parse_resolved_target_value(&bad).is_none(),
            "{bad}"
        );
    }
}

#[test]
fn colors_normalize_to_canonical_rgba() {
    assert_eq!(canonical_rgba("#333333").as_deref(), Some("#333333FF"));
    assert_eq!(canonical_rgba(" #abcdef80 ").as_deref(), Some("#ABCDEF80"));
    for bad in ["#abc", "rgb(1,2,3)", "", "333333"] {
        assert!(canonical_rgba(bad).is_none(), "{bad}");
    }
}

#[test]
fn old_binding_without_programs_falls_back_to_one_synthetic_member() {
    let mut raw = fixture();
    let binding = raw["monitors"][0]["shortcuts"][0].as_object_mut().unwrap();
    binding.remove("programs");
    binding.remove("programMode");
    let out = parse(&raw.to_string());
    assert!(!out.degraded);
    let b = &out.settings.monitors[0].shortcuts[0];
    assert!(b.programs.is_none());
    let members = programs_of(b);
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].source, "C:\\Apps\\editor.exe");
    assert_eq!(b.program_mode, None);
    assert_eq!(
        astradock_gpui_prototype::config::program_mode_of(b),
        ProgramMode::Single
    );
}

#[test]
fn effective_group_icon_respects_mode_and_missing_members() {
    let out = parse(&fixture().to_string()).settings;
    let binding = &out.monitors[0].shortcuts[0];
    assert_eq!(
        effective_group_icon(binding),
        EffectiveGroupIcon::Member("m5d6e7f8")
    );
    let mut single = binding.clone();
    single.program_mode = Some(ProgramMode::Single);
    assert_eq!(effective_group_icon(&single), EffectiveGroupIcon::Primary);
    let mut dangling = binding.clone();
    dangling.group_icon = astradock_gpui_prototype::config::GroupIconField::known(
        GroupIcon::Member {
            member_id: "gone".into(),
            unknown: serde_json::Map::new(),
        },
    );
    assert_eq!(effective_group_icon(&dangling), EffectiveGroupIcon::Primary);
}

#[test]
fn normalize_dedups_monitors_and_clamps_anchor() {
    let mut raw = fixture();
    raw["monitors"][0]["layout"]["anchor"] = serde_json::json!({ "x": 9.9, "y": -4.0 });
    let dup = raw["monitors"][0].clone();
    raw["monitors"].as_array_mut().unwrap().push(dup);
    let out = parse(&raw.to_string());
    assert!(!out.degraded);
    assert_eq!(out.settings.monitors.len(), 1, "重复 id 只留第一份");
    let anchor = out.settings.monitors[0].layout.anchor;
    assert_eq!((anchor.x, anchor.y), (1.0, 0.0));
}

#[test]
fn default_profile_uses_twelve_slots_and_cap_is_twenty() {
    assert_eq!(DEFAULT_SLOT_COUNT, 12);
    assert_eq!(MAX_SLOT_COUNT, 20);
    let settings = Settings::default();
    let profile = settings.profile_or_default("dev:\\\\.\\DISPLAY1");
    assert_eq!(profile.slot_count, 12);
    assert!(settings.profile("").is_none(), "空 id 永不匹配");
}

#[test]
fn twenty_bound_slots_are_accepted_and_reported_without_exceeding() {
    let mut raw = fixture();
    let mut items = Vec::new();
    for slot in 0..20u32 {
        let mut b = raw["monitors"][0]["shortcuts"][0].clone();
        b["id"] = serde_json::json!(format!("id{slot}"));
        b["slot"] = serde_json::json!(slot);
        items.push(b);
    }
    raw["monitors"][0]["slotCount"] = serde_json::json!(20);
    raw["monitors"][0]["shortcuts"] = serde_json::json!(items);
    let out = parse(&raw.to_string());
    assert!(!out.degraded);
    let profile = &out.settings.monitors[0];
    assert_eq!(profile.shortcuts.len(), 20);
    assert!(profile.cap_exceeded_marker.is_none());
    assert!(profile.cap_reduced_slots.is_none());
    assert!(first_program_group_error(&out.settings).is_none());
    let mut copy = profile.clone();
    normalize_profile_slots(&mut copy);
    assert_eq!(copy.shortcuts.len(), 20);
}

#[test]
fn malformed_optional_per_monitor_fields_do_not_degrade_the_whole_file() {
    // 手改坏一个声音/滚动/外观不该让全部绑定消失：这三者是宽松容错，
    // 只有程序组（启动真源）才是 fail-closed。
    let mut raw = fixture();
    raw["monitors"][0]["sound"] = serde_json::json!("loud");
    raw["monitors"][0]["scroll"] = serde_json::json!({ "anchorSlotId": "i0", "offsetFraction": 9 });
    raw["monitors"][0]["slotAppearance"] = serde_json::json!({
        "i2": { "kind": "text", "text": "", "foreground": "#fff", "background": "#000" },
        "i3": { "kind": "text", "text": "启", "foreground": "#FFFFFFFF", "background": "#333333FF" }
    });
    let out = parse(&raw.to_string());
    assert!(!out.degraded, "宽松字段坏值不得降级整份配置: {:?}", out.reason);
    let profile = &out.settings.monitors[0];
    assert!(profile.sound.is_none());
    assert!(profile.scroll.is_none());
    // i2 的 text 为空 -> 该条丢弃；原有的 i3 保留。
    assert_eq!(profile.slot_appearance.len(), 1);
    assert!(profile.slot_appearance.contains_key("i3"));
    assert_eq!(profile.shortcuts.len(), 1, "绑定不得因这些字段消失");
}

#[test]
fn sound_block_normalizes_volume_and_name() {
    let mut raw = fixture();
    raw["monitors"][0]["sound"] = serde_json::json!({ "enabled": true, "volume": 240, "name": "thunder" });
    let out = parse(&raw.to_string());
    assert!(!out.degraded);
    let sound = out.settings.monitors[0].sound.as_ref().unwrap();
    assert_eq!(sound.volume, 100.0, "音量夹到 0-100");
    assert_eq!(sound.name, "bright", "不认识的声音名回 bright");
    assert!(sound.enabled);
}

#[test]
fn scroll_offset_out_of_range_falls_back_to_zero_without_losing_the_anchor() {
    let mut raw = fixture();
    raw["monitors"][0]["scroll"] = serde_json::json!({ "anchorSlotId": "i4", "offsetFraction": 1.0 });
    let out = parse(&raw.to_string());
    assert!(!out.degraded);
    let scroll = out.settings.monitors[0].scroll.as_ref().unwrap();
    assert_eq!(scroll.anchor_slot_id, "i4");
    assert_eq!(scroll.offset_fraction, 0.0);
}

#[test]
fn desktop_layer_and_quick_summon_tolerate_hand_edited_shapes() {
    let mut raw = fixture();
    raw["monitors"][0]["layout"]["desktopLayer"] = serde_json::json!("Below_Icons");
    raw["quickSummon"] = serde_json::json!("on");
    let out = parse(&raw.to_string());
    assert!(!out.degraded);
    assert_eq!(
        out.settings.monitors[0].layout.desktop_layer,
        Some(astradock_gpui_prototype::config::DesktopLayer::BelowIcons)
    );
    assert!(
        out.settings.quick_summon.is_none(),
        "非对象 quickSummon 当没配，不写键"
    );
}

#[test]
fn dock_style_tolerates_case_and_separators_but_not_fuzzy_matches() {
    let mut raw = fixture();
    raw["monitors"][0]["layout"]["dockStyle"] = serde_json::json!("Eight-Way");
    let out = parse(&raw.to_string());
    assert_eq!(out.settings.monitors[0].layout.dock_style.as_deref(), Some("eightway"));
    raw["monitors"][0]["layout"]["dockStyle"] = serde_json::json!("orbit2");
    let out = parse(&raw.to_string());
    assert!(!out.degraded);
    assert!(out.settings.monitors[0].layout.dock_style.is_none());
}

#[test]
fn normalize_settings_is_idempotent_on_the_fixture() {
    let mut settings = parse(&fixture().to_string()).settings;
    let once = settings.clone();
    normalize_settings(&mut settings);
    assert_eq!(once, settings);
}
