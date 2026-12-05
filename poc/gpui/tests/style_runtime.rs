use astradock_gpui_prototype::{
    config::{Anchor, MonitorProfile, SlotBinding},
    dock::{frame::PxRect, params::MonitorRect},
    styles::{
        runtime::{Activation, CenterPlacement, CenterRuntime, CenterStyle, PhysicalGlyph},
        Hit, Point, Shape,
    },
};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_6};

fn profile(style: &str) -> MonitorProfile {
    let mut profile = MonitorProfile {
        id: "screen".into(),
        enabled: true,
        slot_count: 12,
        shortcuts: vec![SlotBinding {
            id: "app".into(),
            source: "C:/app.exe".into(),
            slot: 8,
            ..Default::default()
        }],
        ..Default::default()
    };
    profile.layout.dock_style = Some(style.into());
    profile.layout.icon_order = Some(vec!["i9".into(), "i12".into(), "i9".into(), "i21".into()]);
    profile
}

fn placement() -> CenterPlacement {
    CenterPlacement {
        monitor: MonitorRect::new(-3200, -1440, -640, 0),
        work: MonitorRect::new(-3180, -1410, -680, -80),
        client_origin: (-3200, -1440),
        client_size: (2560, 1440),
        generation: 70,
    }
}

fn present(runtime: &mut CenterRuntime, placement: CenterPlacement) {
    let frame = runtime.prepare_frame(placement, 1.0).unwrap();
    assert!(runtime.accept_frame(frame));
}

fn tick(runtime: &mut CenterRuntime, frames: usize) {
    for _ in 0..frames {
        runtime.advance(1.0 / 60.0);
        present(runtime, placement());
    }
}

fn toggle(runtime: &mut CenterRuntime) {
    let screen = runtime.presented().unwrap().hub.visual.center;
    let cursor = placement().client_to_screen(screen);
    assert!(matches!(runtime.press(cursor), Some(Hit::Hub)));
    assert_eq!(runtime.release(Some(cursor), true), Some(Activation::Hub));
}

#[test]
fn profile_projects_stable_ids_and_accepted_frames_keep_monitor_geometry() {
    let cfg = profile("orbit");
    let mut runtime = CenterRuntime::default();
    assert_eq!(runtime.sync_profile(&cfg), Some(CenterStyle::Cluster));
    tick(&mut runtime, 30);
    assert_eq!(runtime.presented().unwrap().slots.len(), 7);
    assert_eq!(runtime.presented().unwrap().visible_slots().count(), 0);
    toggle(&mut runtime);
    tick(&mut runtime, 60);
    let frame = runtime.presented().unwrap();
    assert_eq!(frame.generation, 70);
    assert_eq!(frame.region.clip, PxRect::new(20, 30, 2520, 1360));
    assert_eq!(
        frame
            .slots
            .iter()
            .map(|slot| slot.id.as_str())
            .collect::<Vec<_>>(),
        ["i9", "i12", "i1", "i2", "i3", "i4", "i5"]
    );
    assert_eq!(frame.slots[0].binding_id.as_deref(), Some("app"));
    assert!(frame.slots[1].binding_id.is_none());
    let p = placement().client_to_screen(frame.slots[0].capture.center);
    assert!(matches!(
        frame.hit_screen(p),
        Some(Hit::Slot {
            id: "i9",
            display_index: 0
        })
    ));
    assert!(frame.region.contours.len() >= 7);
    assert_eq!(cfg.layout.icon_order.unwrap()[0], "i9");
}

#[test]
fn failed_or_stale_region_attempt_does_not_replace_hit_geometry() {
    let mut runtime = CenterRuntime::default();
    runtime.sync_profile(&profile("eightway"));
    present(&mut runtime, placement());
    let accepted = runtime.presented().unwrap().clone();
    toggle(&mut runtime);
    runtime.advance(1.0 / 60.0);
    let mut moved = placement();
    moved.generation += 1;
    moved.client_origin.0 += 50;
    let rejected = runtime.prepare_frame(moved, 1.0).unwrap();
    assert_eq!(runtime.presented(), Some(&accepted));
    let latest = runtime.prepare_frame(moved, 1.0).unwrap();
    assert_eq!(
        runtime.submit_frame::<()>(rejected, |_| panic!("stale region reached platform")),
        Ok(false)
    );
    assert_eq!(runtime.presented(), Some(&accepted));
    assert_eq!(
        runtime.submit_frame(latest, |_| Err("window region refused")),
        Err("window region refused")
    );
    assert_eq!(runtime.presented(), Some(&accepted));
    let retry = runtime.prepare_frame(moved, 1.0).unwrap();
    assert_eq!(runtime.submit_frame(retry, |_| Ok::<_, ()>(())), Ok(true));
    assert_eq!(runtime.presented().unwrap().generation, 71);
}

#[test]
fn center_geometry_respects_work_bounds_dpi_and_true_f29_quarter_rotation() {
    let base = PhysicalGlyph {
        center: Point::new(200.0, 300.0),
        side: 200.0,
        shape: Shape::RoundedSquare {
            corner_ratio: 0.25,
            screen_rotation: FRAC_PI_6,
        },
    };
    assert!(base.contains(Point::new(260.870489570875, 390.569219381653)));
    assert!(!base.contains(Point::new(260.870489570875, 209.430780618347)));
    assert!(base.contour().len() > 12);
    for quarter in -3..=3 {
        let glyph = PhysicalGlyph {
            shape: Shape::RoundedSquare {
                corner_ratio: 0.25,
                screen_rotation: quarter as f64 * FRAC_PI_2,
            },
            ..base
        };
        assert!(glyph.contains(Point::new(290.0, 300.0)));
        assert!(!glyph.contains(Point::new(295.0, 395.0)));
    }

    let mut runtime = CenterRuntime::default();
    let mut config = profile("eightway");
    config.layout.cluster_anchor = Some(Anchor { x: 0.0, y: 0.0 });
    runtime.sync_profile(&config);
    let frame = runtime.prepare_frame(placement(), 1.0).unwrap();
    assert!(frame.hub.visual.center.x > 20.0 && frame.hub.visual.center.y > 30.0);
    let smaller = CenterPlacement {
        monitor: MonitorRect::new(-1280, -720, 0, 0),
        work: MonitorRect::new(-1280, -720, 0, 0),
        client_origin: (-1280, -720),
        client_size: (1280, 720),
        generation: 71,
    };
    let second = runtime.prepare_frame(smaller, 1.0).unwrap();
    assert_eq!(frame.hub.visual.side, 2.0 * second.hub.visual.side);
}

#[test]
fn f29_closes_only_for_committed_launch_and_f27_restores_the_current_target() {
    let mut runtime = CenterRuntime::default();
    let cfg = profile("eightway");
    runtime.sync_profile(&cfg);
    present(&mut runtime, placement());
    assert!(!runtime.is_open());
    runtime.set_summoned(true);
    tick(&mut runtime, 70);
    assert!(runtime.is_open());
    runtime.set_summoned(false);
    assert!(!runtime.is_open());
    tick(&mut runtime, 70);
    toggle(&mut runtime);
    tick(&mut runtime, 70);
    let slot = placement().client_to_screen(runtime.presented().unwrap().slots[0].capture.center);
    assert!(matches!(
        runtime.press(slot),
        Some(Hit::Slot { id: "i9", .. })
    ));
    let Some(Activation::Launch(request)) = runtime.release(Some(slot), true) else {
        panic!("binding was lost");
    };
    assert_eq!(request.binding_id, "app");
    tick(&mut runtime, 25);
    assert!(runtime.is_open());
    assert!(runtime.launch_accepted(&request));
    tick(&mut runtime, 23);
    assert!(runtime.is_open());
    tick(&mut runtime, 1);
    assert!(!runtime.is_open());
    runtime.sync_profile(&profile("orbit"));
    assert!(!runtime.launch_accepted(&request));
}

#[test]
fn cluster_observation_and_hold_pause_without_capturing_the_gap() {
    let mut runtime = CenterRuntime::default();
    runtime.sync_profile(&profile("orbit"));
    tick(&mut runtime, 30);
    toggle(&mut runtime);
    runtime.set_pointer(None);
    tick(&mut runtime, 130);
    let slot_before = runtime.presented().unwrap().slots[0].visual;
    let hub = runtime.presented().unwrap().hub.capture;
    let gap =
        placement().client_to_screen(Point::new(hub.center.x, hub.center.y - hub.side * 0.65));
    assert!(runtime.presented().unwrap().observes_screen(gap));
    assert_eq!(runtime.presented().unwrap().hit_screen(gap), None);
    runtime.set_pointer(Some(gap));
    tick(&mut runtime, 60);
    assert_eq!(runtime.presented().unwrap().slots[0].visual, slot_before);

    runtime.set_held(true);
    runtime.set_pointer(None);
    tick(&mut runtime, 60);
    assert_eq!(runtime.presented().unwrap().slots[0].visual, slot_before);
    runtime.set_held(false);
    tick(&mut runtime, 60);
    assert_ne!(
        runtime.presented().unwrap().slots[0].visual.center,
        slot_before.center
    );
}

#[test]
fn temporary_drag_anchor_and_config_switch_do_not_publish_stale_hits() {
    let mut runtime = CenterRuntime::default();
    let mut first = profile("eightway");
    first
        .params
        .insert("enableDockDrag".into(), serde_json::json!(true));
    runtime.sync_profile(&first);
    present(&mut runtime, placement());
    let cursor = placement().client_to_screen(runtime.presented().unwrap().hub.visual.center);
    assert!(runtime.draggable());
    let saved = runtime.anchor().unwrap();
    assert_eq!(
        runtime.set_drag_anchor(Anchor { x: 0.7, y: 0.3 }),
        Some(Anchor { x: 0.7, y: 0.3 }),
    );
    let moved = runtime.prepare_frame(placement(), 1.0).unwrap();
    assert_ne!(
        moved.hub.visual.center,
        runtime.presented().unwrap().hub.visual.center
    );
    assert!(first.layout.cluster_anchor.is_none());
    runtime.sync_profile(&first);
    assert_eq!(runtime.anchor(), Some(saved));
    assert_eq!(runtime.press(cursor), None);
    assert!(!runtime.accept_frame(moved));
    present(&mut runtime, placement());
    assert!(matches!(runtime.press(cursor), Some(Hit::Hub)));
    assert_eq!(runtime.release(Some(cursor), false), None);

    first.enabled = false;
    runtime.sync_profile(&first);
    present(&mut runtime, placement());
    assert!(runtime.presented().unwrap().region.contours.is_empty());
    assert_eq!(runtime.press(cursor), None);
}
