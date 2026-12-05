//! 三方合并规则的定向测试：逐条对照 1.12.2 `settings_merge.rs` 的已验收语义。
//!
//! 夹具全部合成；不读写任何真实配置。

use astradock_gpui_prototype::app_state::{check_shortcut_conflicts, merge, merge_for_save};

fn base_doc() -> serde_json::Value {
    serde_json::json!({
        "schemaVersion": 4,
        "monitors": [
            {
                "id": "MON-A",
                "enabled": true,
                "slotCount": 12,
                "shortcuts": [],
                "layout": { "anchor": { "x": 0.5, "y": 1.0 } },
                "params": { "baseSize": 0.6 }
            },
            {
                "id": "MON-B",
                "enabled": true,
                "slotCount": 12,
                "shortcuts": [],
                "layout": { "anchor": { "x": 0.2, "y": 0.2 } },
                "params": {}
            }
        ]
    })
}

fn with_param(mut doc: serde_json::Value, monitor: &str, key: &str, value: serde_json::Value) -> serde_json::Value {
    if let Some(monitors) = doc.get_mut("monitors").and_then(|m| m.as_array_mut()) {
        for profile in monitors {
            if profile.get("id").and_then(|v| v.as_str()) == Some(monitor) {
                profile["params"][key] = value.clone();
            }
        }
    }
    doc
}

#[test]
fn unchanged_candidate_yields_current_verbatim() {
    let base = base_doc();
    let next = base.clone();
    let mut current = base.clone();
    current["monitors"][1]["params"]["external"] = serde_json::json!(7);
    assert_eq!(merge(&base, &next, &current), current);
}

#[test]
fn position_merge_keeps_legacy_percentages_with_the_winning_axis() {
    let base = base_doc();
    let mut draft = with_param(base.clone(), "MON-A", "defaultPositionX", serde_json::json!(50.0));
    draft["monitors"][0]["layout"]["anchor"]["y"] = serde_json::json!(0.25);
    draft["monitors"][0]["params"]["defaultPositionY"] = serde_json::json!(75.0);
    let mut current = with_param(base.clone(), "MON-A", "defaultPositionX", serde_json::json!(70.0));
    current["monitors"][0]["layout"]["anchor"]["x"] = serde_json::json!(0.7);
    current["monitors"][1]["params"]["baseSize"] = serde_json::json!(0.4);

    let result = merge_for_save(&base, &draft, &current).unwrap();
    assert_eq!(result["monitors"][0]["layout"]["anchor"], serde_json::json!({"x": 0.7,"y": 0.25}));
    assert_eq!(result["monitors"][0]["params"]["defaultPositionX"], 70.0);
    assert_eq!(result["monitors"][0]["params"]["defaultPositionY"], 75.0);
    assert_eq!(result["monitors"][1], current["monitors"][1]);
}

#[test]
fn per_monitor_edits_do_not_overwrite_each_other() {
    let base = base_doc();
    // 本窗口只改 A 屏；磁盘上别人只改 B 屏。
    let next = with_param(base.clone(), "MON-A", "baseSize", serde_json::json!(0.3));
    let current = with_param(base.clone(), "MON-B", "baseSize", serde_json::json!(0.9));
    let merged = merge(&base, &next, &current);
    let a = merged["monitors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == serde_json::json!("MON-A"))
        .unwrap();
    let b = merged["monitors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == serde_json::json!("MON-B"))
        .unwrap();
    assert_eq!(a["params"]["baseSize"], serde_json::json!(0.3));
    assert_eq!(b["params"]["baseSize"], serde_json::json!(0.9), "别人的改动必须保住");
}

#[test]
fn monitor_order_follows_current_and_new_profiles_append() {
    let base = base_doc();
    let mut next = base.clone();
    next["monitors"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "id": "MON-NEW",
            "enabled": true,
            "slotCount": 12,
            "shortcuts": [],
            "layout": { "anchor": { "x": 0.1, "y": 0.1 } },
            "params": {}
        }));
    let mut current = base.clone();
    // 磁盘把 B 排到了 A 前面。
    current["monitors"] = serde_json::json!([
        current["monitors"][1].clone(),
        current["monitors"][0].clone()
    ]);
    let merged = merge(&base, &next, &current);
    let ids: Vec<&str> = merged["monitors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids[0], "MON-B", "顺序以磁盘为准");
    assert_eq!(ids[1], "MON-A");
    assert_eq!(ids[2], "MON-NEW", "新屏追加到末尾");
}

#[test]
fn scroll_is_atomic_but_slot_appearance_merges_per_slot() {
    let mut base = base_doc();
    base["monitors"][0]["scroll"] = serde_json::json!({ "anchorSlotId": "i1", "offsetFraction": 0.0 });
    base["monitors"][0]["slotAppearance"] = serde_json::json!({});
    let mut next = base.clone();
    next["monitors"][0]["scroll"] = serde_json::json!({ "anchorSlotId": "i5", "offsetFraction": 0.5 });
    next["monitors"][0]["slotAppearance"]["i1"] =
        serde_json::json!({ "kind": "text", "text": "一", "foreground": "#FFFFFFFF", "background": "#333333FF" });
    let mut current = base.clone();
    current["monitors"][0]["scroll"] = serde_json::json!({ "anchorSlotId": "i9", "offsetFraction": 0.9 });
    current["monitors"][0]["slotAppearance"]["i2"] =
        serde_json::json!({ "kind": "text", "text": "二", "foreground": "#FFFFFFFF", "background": "#000000FF" });

    let merged = merge(&base, &next, &current);
    // 滚动整条以本次为准（不取 A 的锚点 + B 的偏移）。
    assert_eq!(merged["monitors"][0]["scroll"]["anchorSlotId"], serde_json::json!("i5"));
    assert_eq!(merged["monitors"][0]["scroll"]["offsetFraction"], serde_json::json!(0.5));
    // 外观按槽位身份逐键合并：两边不同槽位都要在。
    assert_eq!(merged["monitors"][0]["slotAppearance"]["i1"]["text"], serde_json::json!("一"));
    assert_eq!(merged["monitors"][0]["slotAppearance"]["i2"]["text"], serde_json::json!("二"));
}

#[test]
fn stale_coupled_shortcut_edit_is_rejected() {
    let base = base_doc();
    let mut next = base.clone();
    next["monitors"][0]["shortcuts"] = serde_json::json!([{ "id": "mine", "slot": 0 }]);
    let mut current = base.clone();
    current["monitors"][0]["shortcuts"] = serde_json::json!([{ "id": "theirs", "slot": 0 }]);
    let error = check_shortcut_conflicts(&base, &next, &current).unwrap_err();
    assert!(error.contains("快捷方式"), "{error}");
    // merge_for_save 同样拒绝（先判冲突，再合并）。
    let error = merge_for_save(&base, &next, &current).unwrap_err();
    assert!(error.contains("快捷方式"), "{error}");
}

#[test]
fn independent_param_edit_merges_even_when_shortcuts_differ_in_base_and_next() {
    let base = base_doc();
    // 本窗口只改参数（没动绑定）：不该被别人的绑定改动挡住。
    let next = with_param(base.clone(), "MON-A", "hoverSize", serde_json::json!(0.8));
    let mut current = base.clone();
    current["monitors"][0]["shortcuts"] = serde_json::json!([{ "id": "theirs", "slot": 0 }]);
    check_shortcut_conflicts(&base, &next, &current).unwrap();
    let merged = merge_for_save(&base, &next, &current).unwrap();
    assert_eq!(merged["monitors"][0]["params"]["hoverSize"], serde_json::json!(0.8));
    assert_eq!(
        merged["monitors"][0]["shortcuts"][0]["id"],
        serde_json::json!("theirs"),
        "别人的绑定改动保留"
    );
}

#[test]
fn malformed_monitor_identity_is_refused_rather_than_whole_array_replaced() {
    let base = base_doc();
    let mut next = base.clone();
    next["monitors"][0]["params"]["baseSize"] = serde_json::json!(0.4);
    let mut current = base.clone();
    current["monitors"][0]["id"] = serde_json::json!("");
    current["monitors"][1]["id"] = serde_json::json!("");
    let error = merge_for_save(&base, &next, &current).unwrap_err();
    assert!(error.contains("身份"), "{error}");
}

#[test]
fn appearance_contradicting_a_changed_slot_count_is_a_conflict() {
    let mut base = base_doc();
    base["monitors"][0]["slotCount"] = serde_json::json!(20);
    // 本窗口设了 i18 的文字；别人把槽位缩到 12 —— 那条文字再也渲染不到。
    let mut next = base.clone();
    next["monitors"][0]["slotAppearance"] = serde_json::json!({
        "i18": { "kind": "text", "text": "远", "foreground": "#FFFFFFFF", "background": "#333333FF" }
    });
    let mut current = base.clone();
    current["monitors"][0]["slotCount"] = serde_json::json!(12);
    let error = check_shortcut_conflicts(&base, &next, &current).unwrap_err();
    assert!(error.contains("互相矛盾"), "{error}");
}

#[test]
fn deletion_loses_to_modification() {
    let base = base_doc();
    let mut next = base.clone();
    // 本窗口删掉 B 屏。
    next["monitors"] = serde_json::json!([base["monitors"][0].clone()]);
    let mut current = base.clone();
    // 磁盘上 B 被改过 → 修改胜出，保留磁盘版本。
    current["monitors"][1]["params"]["edited"] = serde_json::json!(true);
    let merged = merge(&base, &next, &current);
    assert_eq!(merged["monitors"].as_array().unwrap().len(), 2);
    assert_eq!(
        merged["monitors"][1]["params"]["edited"],
        serde_json::json!(true)
    );
}
