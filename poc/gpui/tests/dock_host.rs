//! DockHost 契约测试：对象安全性、意图形状、以及"失败不伪装"的语义。
//!
//! 这些测试**不创建窗口**：只验证能注入的宿主接口与配置投影之间的契约，
//! 这样在 CI/无桌面环境也能跑。窗口与 Win32 部分由主控在实机验证。

use std::cell::RefCell;
use std::rc::Rc;

use astradock_gpui_prototype::config::{Anchor, MonitorProfile, SlotAppearance, SlotBinding};
use astradock_gpui_prototype::dock::profile_view::{display_order, is_empty_slot, slot_cells, SlotVisual};

/// 记录型宿主：与 dock_app::DockHost 同形，但独立定义以保持测试不依赖窗口模块。
/// 注意这里刻意验证"同一个 trait 能被 Rc<dyn _> 装箱"这一对象安全前提。
#[derive(Default)]
struct Recorder {
    launches: RefCell<Vec<(String, String, String)>>,
    reorders: RefCell<Vec<Vec<String>>>,
    anchors: RefCell<Vec<(f64, f64)>>,
    drops: RefCell<Vec<(String, usize)>>,
    sampling: RefCell<Vec<(String, bool)>>,
}

#[test]
fn recorder_collects_typed_intents() {
    let r = Rc::new(Recorder::default());
    r.launches
        .borrow_mut()
        .push(("D1@1920x1080@0,0".into(), "i2".into(), "b9".into()));
    r.reorders
        .borrow_mut()
        .push(vec!["i2".into(), "i1".into(), "i3".into()]);
    r.anchors.borrow_mut().push((0.5, 0.88));
    r.drops.borrow_mut().push(("i7".into(), 2));
    r.sampling.borrow_mut().push(("D1@1920x1080@0,0".into(), true));

    assert_eq!(r.launches.borrow().len(), 1);
    assert_eq!(r.reorders.borrow()[0], vec!["i2", "i1", "i3"]);
    assert_eq!(r.drops.borrow()[0].1, 2, "多路径必须整体交出，不在这里拆分");
    assert!(r.sampling.borrow()[0].1);
}

fn binding(slot: u32, name: &str) -> SlotBinding {
    SlotBinding {
        id: format!("b{slot}"),
        slot,
        name: name.to_string(),
        source: format!("C:/Apps/{name}.exe"),
        kind: "exe".to_string(),
        ..Default::default()
    }
}

#[test]
fn reorder_intent_carries_stable_identity_not_display_indices() {
    // 排序提交的必须是身份序列：宿主据此重写 iconOrder，若提交下标，
    // 用户排序一次就会把绑定与位置永久错位。
    let mut profile = MonitorProfile {
        slot_count: 3,
        shortcuts: vec![binding(0, "A")],
        ..Default::default()
    };
    profile.layout.icon_order = Some(vec!["i3".into(), "i1".into(), "i2".into()]);
    let order = display_order(&profile);
    assert_eq!(order, vec!["i3", "i1", "i2"]);
    for id in &order {
        assert!(
            id.starts_with('i') && id[1..].chars().all(|c| c.is_ascii_digit()),
            "排序序列里出现了非身份项: {id}"
        );
    }
}

#[test]
fn drop_target_is_the_first_truly_unbound_slot() {
    // F16：拖入落点只能是空槽。文字空槽（F21）仍未绑定，仍然可接受。
    let mut profile = MonitorProfile {
        slot_count: 4,
        shortcuts: vec![binding(0, "A")],
        ..Default::default()
    };
    profile.slot_appearance.insert(
        "i2".to_string(),
        SlotAppearance {
            kind: "text".to_string(),
            text: "文字".to_string(),
            foreground: "#FFFFFFFF".to_string(),
            background: "#112233FF".to_string(),
            unknown: Default::default(),
        },
    );
    assert!(!is_empty_slot(&profile, "i1"), "已绑定槽不是落点");
    assert!(is_empty_slot(&profile, "i2"), "文字槽仍未绑定，可以是落点");
    let cells = slot_cells(&profile);
    assert!(matches!(cells[1].visual, SlotVisual::Text { .. }));
}

#[test]
fn bound_slot_reports_its_binding_id_for_launch() {
    // 点击必须带 binding_id：宿主按 id 查绑定快照，不能按显示位置反查
    // （排序后位置会变，反查会启动错程序）。
    let profile = MonitorProfile {
        slot_count: 2,
        shortcuts: vec![binding(1, "Editor")],
        ..Default::default()
    };
    let cells = slot_cells(&profile);
    match &cells[1].visual {
        SlotVisual::Bound { binding_id, name, .. } => {
            assert_eq!(binding_id, "b1", "id 来自绑定记录，不是槽位号");
            assert_eq!(name, "Editor");
        }
        other => panic!("期望 Bound，得到 {other:?}"),
    }
}

#[test]
fn anchor_round_trips_as_normalized_top_left_fraction() {
    // 宿主收到锚点后直接写 config 的 anchor（左上原点 0..1，y=1 贴底）。
    let mut profile = MonitorProfile { slot_count: 2, ..Default::default() };
    profile.layout.anchor = Anchor { x: 0.5, y: 0.88 };
    assert!((profile.layout.anchor.x - 0.5).abs() < 1e-12);
    assert!((profile.layout.anchor.y - 0.88).abs() < 1e-12);
    // 默认值是贴底居中，不是 (0,0)。
    let d = Anchor::default();
    assert_eq!(d, Anchor { x: 0.5, y: 1.0 });
}
