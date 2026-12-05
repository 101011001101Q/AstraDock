use astradock_gpui_prototype::{
    config::{Anchor, SlotAppearance},
    dock::params::MonitorRect,
    settings::{PreviewRenderer, PreviewSlot, PreviewSnapshot},
    styles::preview::{DockPreviewRenderer, PaintKind},
};
use std::collections::BTreeMap;

fn snapshot(style: &str, count: u32) -> PreviewSnapshot {
    PreviewSnapshot {
        monitor_id: "draft-monitor".into(),
        dock_style: style.into(),
        slot_count: count,
        vertical: false,
        anchor: Anchor { x: 0.5, y: 0.8 },
        dock_anchor: Anchor { x: 0.5, y: 0.8 },
        cluster_anchor: None,
        params: BTreeMap::new(),
        slots: (0..count)
            .rev()
            .map(|slot| PreviewSlot {
                slot,
                label: format!("Application {slot}"),
                binding_id: (slot % 2 != 0).then(|| format!("binding-{slot}")),
                appearance: None,
                program_mode: None,
                member_count: 0,
                empty: slot % 2 == 0,
                group_icon: None,
            })
            .collect(),
        display_order: (0..count).rev().collect(),
        selected_slot: count.checked_sub(1),
        read_only: true,
    }
}

fn near(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
}

#[test]
fn standard_keeps_live_spacing_and_all_ordered_slots_on_a_narrow_stage() {
    let renderer = DockPreviewRenderer::default();
    let mut draft = snapshot("original", 20);
    draft.params.extend([
        ("baseSize".into(), 0.6),
        ("baseSpacing".into(), 110.0),
        ("maskSize".into(), 0.8),
        ("basealpha".into(), 0.43),
    ]);
    let saved = draft.clone();
    let frame = renderer.frame(&draft, 150.0, 90.0);
    assert_eq!(frame.items.len(), 20);
    assert_eq!(
        frame
            .items
            .iter()
            .filter_map(|item| item.slot)
            .collect::<Vec<_>>(),
        (0..20).rev().collect::<Vec<_>>()
    );
    assert_eq!(frame.items[0].slot, Some(19));
    assert!(frame.items[0].selected);
    assert!(matches!(frame.items[0].kind, PaintKind::Application { .. }));
    assert!(matches!(frame.items[1].kind, PaintKind::Empty { number: 2 }));
    let first = &frame.items[0];
    let second = &frame.items[1];
    let pitch = second.x + second.w / 2.0 - (first.x + first.w / 2.0);
    near(first.w / pitch, 180.0 * 0.6 * 0.8 / 110.0);
    for item in &frame.items {
        near(item.opacity, 0.43);
        assert!(item.x >= 0.0 && item.x + item.w <= 150.0);
        assert!(item.y >= 0.0 && item.y + item.h <= 90.0);
    }
    assert_eq!(draft, saved);
    assert_eq!(renderer.render(&draft, 150.0).len(), 20);
}

#[test]
fn standard_uses_the_draft_anchor_for_automatic_vertical_layout() {
    let mut draft = snapshot("original", 3);
    draft.anchor.x = 0.01;
    let renderer = DockPreviewRenderer::new(|id| {
        assert_eq!(id, "draft-monitor");
        Some(MonitorRect::new(-2560, -300, 0, 1140))
    });
    let frame = renderer.frame(&draft, 120.0, 240.0);
    let centers = frame
        .items
        .iter()
        .map(|item| (item.x + item.w / 2.0, item.y + item.h / 2.0))
        .collect::<Vec<_>>();
    near(centers[0].0, centers[1].0);
    assert!(centers[0].1 > centers[1].1 && centers[1].1 > centers[2].1);
    draft.params.insert("autoLayout".into(), 0.0);
    draft.params.insert("layoutMode".into(), 1.0);
    let manual = renderer.frame(&draft, 120.0, 240.0);
    assert!(manual.items[0].x < manual.items[2].x);
}

#[test]
fn central_styles_share_runtime_ratios_and_keep_the_hub_on_top() {
    let renderer = DockPreviewRenderer::default();
    let draft = snapshot("orbit", 13);
    let cluster = renderer.frame(&draft, 400.0, 200.0);
    assert_eq!(cluster.items.len(), 8);
    assert!(matches!(
        cluster.items.last().unwrap().kind,
        PaintKind::Hub { .. }
    ));
    assert_eq!(
        cluster
            .items
            .iter()
            .filter_map(|item| item.slot)
            .collect::<Vec<_>>(),
        (6..13).rev().collect::<Vec<_>>()
    );
    let hub = cluster.items.last().unwrap();
    let unit = hub.w / 88.0;
    near(
        cluster.items[0].x + cluster.items[0].w / 2.0 - (hub.x + hub.w / 2.0),
        -29.0 * unit,
    );
    near(
        cluster.items[0].y + cluster.items[0].h / 2.0 - (hub.y + hub.h / 2.0),
        -97.0 * unit,
    );
    near(cluster.items[1].w, 48.0 * 0.9 * unit);
    let eight = renderer.frame(&snapshot("eightway", 13), 400.0, 200.0);
    assert_eq!(eight.items.len(), 9);
    let hub = eight.items.last().unwrap();
    let tile = &eight.items[1];
    near(tile.w / hub.w, 200.0 / 350.0);
    near(tile.radius / tile.w, 0.25);
    near(
        (tile.x + tile.w / 2.0 - (hub.x + hub.w / 2.0)) / tile.w,
        -330.0 / 200.0,
    );
    near(
        (tile.y + tile.h / 2.0 - (hub.y + hub.h / 2.0)) / tile.w,
        -320.0 / 200.0,
    );
    assert!(eight.items.iter().all(|item| item.rotation == 0.0));
}

#[test]
fn draft_text_stays_distinct_from_missing_app_icons_and_empty_rings() {
    let mut draft = snapshot("original", 4);
    draft.slots[0].appearance = Some(SlotAppearance {
        kind: "text".into(),
        text: "Draft".into(),
        foreground: "#123456FF".into(),
        background: "#8899AABB".into(),
        unknown: Default::default(),
    });
    draft.slots[1].appearance = draft.slots[0].appearance.clone();
    let frame = DockPreviewRenderer::default().frame(&draft, 350.0, 190.0);
    match &frame.items[0].kind {
        PaintKind::Text { appearance } => {
            assert_eq!(appearance.text, "Draft");
            assert_eq!(appearance.foreground, "#123456FF");
            assert_eq!(appearance.background, "#8899AABB");
        }
        kind => panic!("unexpected {kind:?}"),
    }
    assert!(matches!(&frame.items[1].kind, PaintKind::Text { appearance } if appearance.text == "Draft"));
    assert!(
        matches!(&frame.items[2].kind, PaintKind::Application { binding_id, fallback } if binding_id == "binding-1" && fallback == "Application 1")
    );
    assert!(matches!(frame.items[3].kind, PaintKind::Empty { number: 4 }));
}

#[test]
fn current_draft_mask_and_base_opacity_set_the_paint_values() {
    let renderer = DockPreviewRenderer::default();
    let mut draft = snapshot("original", 2);
    let before = renderer.frame(&draft, 1200.0, 400.0);
    assert!(before.items[0].radius > 0.0);
    draft.params.extend([
        ("roundedMask".into(), 0.0),
        ("maskSize".into(), 0.6),
        ("baseOpacity".into(), 0.55),
        ("basealpha".into(), 0.72),
    ]);
    let changed = renderer.frame(&draft, 1200.0, 400.0);
    assert!(matches!(changed.items[0].kind, PaintKind::DockBase));
    near(changed.items[0].opacity, 0.55);
    near(changed.items[1].radius, 0.0);
    near(changed.items[1].w / before.items[0].w, 0.6 / 0.9);
    near(changed.items[1].opacity, 0.72);
    near(changed.items[2].w, before.items[1].w);
    assert!(changed.items[2].radius > 0.0);
}

#[test]
fn hidden_draft_glyphs_preserve_their_slots_and_an_empty_center_style_keeps_its_hub() {
    let renderer = DockPreviewRenderer::default();
    let mut draft = snapshot("orbit", 3);
    draft.params.insert("basealpha".into(), 0.009);
    let canvas = renderer.frame(&draft, 260.0, 300.0);
    assert_eq!(canvas.items.len(), 4);
    assert!(canvas.items.iter().all(|item| item.opacity == 0.0));
    assert!(renderer.frame(&draft, f32::NAN, 200.0).items.is_empty());
    for kind in ["orbit", "eightway"] {
        let canvas = renderer.frame(&snapshot(kind, 0), 97.0, 64.0);
        assert_eq!(canvas.items.len(), 1);
        let hub = &canvas.items[0];
        assert!(matches!(hub.kind, PaintKind::Hub { .. }));
        near(hub.x + hub.w / 2.0, 97.0 / 2.0);
        near(hub.y + hub.h / 2.0, 64.0 / 2.0);
        assert!(hub.w > 0.0);
    }
}
