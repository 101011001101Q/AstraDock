//! 配置 → 槽位视觉投影的定向测试。
//!
//! 重点不是"能跑"，而是钉住三件事：
//! 1. **身份 vs 显示位置** 不混用（排序后图标与数字各自正确）；
//! 2. 外观优先级（F21 文字 > 绑定 > 空）；
//! 3. 空槽**仍然存在**（不是被裁掉），且只由绑定数据判定。

use astradock_gpui_prototype::config::{MonitorProfile, SlotBinding};
use astradock_gpui_prototype::dock::profile_view::{
    display_order, first_empty_slot, is_empty_slot, slot_cells, SlotVisual,
};

fn binding(slot: u32, name: &str) -> SlotBinding {
    SlotBinding {
        id: format!("b{slot}"),
        slot,
        name: name.to_string(),
        source: format!("C:\\Apps\\{name}.exe"),
        kind: "exe".to_string(),
        ..Default::default()
    }
}

fn profile(slots: u32, bindings: Vec<SlotBinding>) -> MonitorProfile {
    MonitorProfile { slot_count: slots, shortcuts: bindings, ..Default::default() }
}

#[test]
fn empty_profile_yields_numbered_empty_slots_in_order() {
    let cells = slot_cells(&profile(3, vec![]));
    assert_eq!(cells.len(), 3);
    for (i, cell) in cells.iter().enumerate() {
        assert_eq!(cell.position, i as u32 + 1);
        assert_eq!(cell.slot_id, format!("i{}", i + 1));
        assert_eq!(cell.visual, SlotVisual::Empty { number: i as u32 + 1 });
    }
}

#[test]
fn bound_slot_shows_the_binding_not_a_number() {
    let cells = slot_cells(&profile(3, vec![binding(1, "Terminal")]));
    assert_eq!(cells[1].slot_id, "i2");
    match &cells[1].visual {
        SlotVisual::Bound { name, binding_id, .. } => {
            assert_eq!(name, "Terminal");
            assert_eq!(binding_id, "b1");
        }
        other => panic!("期望 Bound，得到 {other:?}"),
    }
    // 其余两格仍是空槽。
    assert!(matches!(cells[0].visual, SlotVisual::Empty { number: 1 }));
    assert!(matches!(cells[2].visual, SlotVisual::Empty { number: 3 }));
}

#[test]
fn display_position_drives_the_number_while_identity_drives_the_icon() {
    // 反转显示顺序：i3 → i1 → i2。绑定挂在 i1（第一个位置本来是它）。
    let mut p = profile(3, vec![binding(0, "One")]);
    p.layout.icon_order = Some(vec!["i3".into(), "i1".into(), "i2".into()]);
    let cells = slot_cells(&p);

    // 顺序按 iconOrder。
    assert_eq!(cells[0].slot_id, "i3");
    assert_eq!(cells[1].slot_id, "i1");
    assert_eq!(cells[2].slot_id, "i2");

    // 空槽数字 = 显示位置，不是身份数字。
    assert!(matches!(cells[0].visual, SlotVisual::Empty { number: 1 }));
    // 绑定跟着身份走：i1 落在显示位置 2，它仍然是 One。
    match &cells[1].visual {
        SlotVisual::Bound { name, .. } => assert_eq!(name, "One"),
        other => panic!("绑定应跟随身份 i1，得到 {other:?}"),
    }
    assert!(matches!(cells[2].visual, SlotVisual::Empty { number: 3 }));
}

#[test]
fn text_appearance_wins_over_binding_and_does_not_clear_empty_semantics() {
    let mut p = profile(2, vec![]);
    p.slot_appearance.insert(
        "i1".to_string(),
        astradock_gpui_prototype::config::SlotAppearance {
            kind: "text".to_string(),
            text: "开发".to_string(),
            foreground: "#FFFFFFFF".to_string(),
            background: "#2C2C2EFF".to_string(),
            unknown: Default::default(),
        },
    );
    let cells = slot_cells(&p);
    match &cells[0].visual {
        SlotVisual::Text { text, .. } => assert_eq!(text, "开发"),
        other => panic!("期望 Text，得到 {other:?}"),
    }
    // 文字不改变"空"语义（F21）。
    assert!(is_empty_slot(&p, "i1"));
    assert_eq!(first_empty_slot(&p).as_deref(), Some("i1"));
}

#[test]
fn appearance_beats_binding_when_both_exist() {
    let mut p = profile(1, vec![binding(0, "Hidden")]);
    p.slot_appearance.insert(
        "i1".to_string(),
        astradock_gpui_prototype::config::SlotAppearance {
            kind: "text".to_string(),
            text: "文字".to_string(),
            foreground: "#FFFFFFFF".to_string(),
            background: "#000000FF".to_string(),
            unknown: Default::default(),
        },
    );
    let cells = slot_cells(&p);
    assert!(matches!(cells[0].visual, SlotVisual::Text { .. }));
}

#[test]
fn blank_text_appearance_is_ignored_and_falls_through_to_binding() {
    let mut p = profile(1, vec![binding(0, "Real")]);
    p.slot_appearance.insert(
        "i1".to_string(),
        astradock_gpui_prototype::config::SlotAppearance {
            kind: "text".to_string(),
            text: "   ".to_string(),
            foreground: "#FFFFFFFF".to_string(),
            background: "#000000FF".to_string(),
            unknown: Default::default(),
        },
    );
    let cells = slot_cells(&p);
    assert!(matches!(cells[0].visual, SlotVisual::Bound { .. }), "空文本外观不得盖住真实绑定");
}

#[test]
fn icon_order_is_sanitized_and_backfilled() {
    let mut p = profile(4, vec![]);
    // 含越界 id、重复 id，且缺 i2/i4。
    p.layout.icon_order = Some(vec!["i3".into(), "i9".into(), "i3".into(), "".into()]);
    let order = display_order(&p);
    assert_eq!(order, vec!["i3", "i1", "i2", "i4"]);
    assert_eq!(order.len(), 4, "不得丢槽位");
}

#[test]
fn slot_count_is_respected_even_when_bindings_exceed_it() {
    let p = profile(2, vec![binding(0, "A"), binding(1, "B"), binding(2, "C")]);
    let cells = slot_cells(&p);
    assert_eq!(cells.len(), 2, "显示数量只看 slot_count");
}

#[test]
fn zero_slots_is_clamped_to_one_rather_than_empty() {
    let p = profile(0, vec![]);
    let cells = slot_cells(&p);
    assert_eq!(cells.len(), 1);
}

#[test]
fn first_empty_slot_skips_bound_slots() {
    let p = profile(4, vec![binding(0, "A"), binding(1, "B")]);
    assert_eq!(first_empty_slot(&p).as_deref(), Some("i3"));
}

#[test]
fn failed_binding_keeps_its_slot_and_reports_not_launchable() {
    // 目标失效：绑定保留，只是提示不可启动（不删除、不变成空槽）。
    let mut b = binding(0, "Gone");
    b.resolved_target = None;
    b.source = String::new();
    let p = profile(1, vec![b]);
    let cells = slot_cells(&p);
    match &cells[0].visual {
        SlotVisual::Bound { launchable_hint, .. } => {
            assert!(!launchable_hint, "无来源且无已解析目标应提示不可启动")
        }
        other => panic!("失效绑定不能变成空槽，得到 {other:?}"),
    }
}
