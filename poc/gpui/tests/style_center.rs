use std::f64::consts::{FRAC_PI_2, TAU};
use astradock_gpui_prototype::styles::{cluster, eightway, Glyph, Hit, Point, Shape, Slot, WorkArea};

const WORK: WorkArea = WorkArea {
    left: -1000.0,
    right: 1000.0,
    bottom: -720.0,
    top: 720.0,
};
const SLOTS: [Slot<'static>; 9] = [
    Slot {
        id: "a",
        empty: false,
    },
    Slot {
        id: "b",
        empty: true,
    },
    Slot {
        id: "c",
        empty: false,
    },
    Slot {
        id: "d",
        empty: false,
    },
    Slot {
        id: "e",
        empty: false,
    },
    Slot {
        id: "f",
        empty: false,
    },
    Slot {
        id: "g",
        empty: false,
    },
    Slot {
        id: "h",
        empty: false,
    },
    Slot {
        id: "i",
        empty: false,
    },
];

fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
}

#[test]
fn cluster_reference_ratio_and_shapes_match_under_uniform_fit() {
    let state = cluster::State::preview(SLOTS.len());
    let cfg = cluster::Config {
        base_size: 36.0,
        hover_size: 36.0,
        mask_fraction: 0.8,
        corner_ratio: 0.2,
        ..cluster::Config::default()
    };
    let frame = cluster::frame(&state, Point::ZERO, WORK, &SLOTS, cfg);
    assert_eq!(frame.slots.len(), 7);
    for (slot, (x, y, diameter)) in frame.slots.iter().zip([
        (-29.0, 97.0, 56.0),
        (82.0, 67.0, 48.0),
        (96.0, 14.0, 72.0),
        (53.0, -86.0, 60.0),
        (-63.0, -70.0, 42.0),
        (-88.0, -64.0, 20.0),
        (-93.0, 1.0, 72.0),
    ]) {
        near(slot.visual.center.x, x);
        near(slot.visual.center.y, y);
        near(slot.slot_side, diameter);
        assert_eq!(slot.visual, slot.capture);
    }
    near(frame.hub.capture.side, 88.0);
    near(frame.slots[0].visual.side, 56.0 * 0.8);
    near(frame.slots[1].visual.side, 48.0 * (328.0 / 360.0));
    assert_eq!(frame.slots[1].visual.shape, Shape::Circle);
    assert_eq!(frame.slots[1].display_index, 1);

    let tiny = WorkArea {
        left: -45.0,
        right: 45.0,
        bottom: -36.0,
        top: 36.0,
    };
    let fit = cluster::frame(
        &state,
        Point {
            x: 1000.0,
            y: 1000.0,
        },
        tiny,
        &SLOTS,
        cfg,
    );
    assert!(!fit.fits);
    let ratio = fit.hub.capture.side / 88.0;
    near(fit.slots[5].slot_side, 20.0 * ratio);
    near(
        fit.slots[5].visual.center.x - fit.hub.visual.center.x,
        -88.0 * ratio,
    );
}

#[test]
fn cluster_clock_staggers_reverses_rotates_and_pauses() {
    let count = SLOTS.len();
    let mut state = cluster::State::default();
    assert_eq!(state.phase(), cluster::Phase::Collapsed);
    state.toggle();
    state.advance(0.205, count, false, false, true);
    let partial = cluster::frame(
        &state,
        Point::ZERO,
        WORK,
        &SLOTS,
        cluster::Config::default(),
    );
    assert!(partial.slots[0].opacity > 0.0);
    assert_eq!(partial.slots[1].opacity, 0.0);
    state.toggle();
    state.advance(0.01, count, false, false, true);
    assert_eq!(state.phase(), cluster::Phase::Collapsing);
    state.toggle();
    state.advance(0.9, count, false, false, true);
    assert_eq!(state.phase(), cluster::Phase::Expanded);
    state.advance(0.79, count, false, false, true);
    near(state.rotation(), 0.0);
    state.advance(0.11, count, false, false, true);
    near(state.rotation(), TAU - TAU * 0.1 / 48.0);
    let before = state.rotation();
    state.advance(1.0, count, true, false, true);
    state.advance(1.0, count, false, true, true);
    near(state.rotation(), before);
    state.advance(1.0, count, false, false, true);
    near(state.rotation(), before - TAU / 48.0);
}

#[test]
fn cluster_gap_pauses_without_capturing_and_hub_wins_during_entrance() {
    let cfg = cluster::Config {
        base_size: 36.0,
        hover_size: 36.0,
        ..cluster::Config::default()
    };
    let preview = cluster::frame(
        &cluster::State::preview(SLOTS.len()),
        Point::ZERO,
        WORK,
        &SLOTS,
        cfg,
    );
    let gap = Point { x: 0.0, y: 55.0 };
    assert!(preview.observes(gap));
    assert_eq!(preview.hit(gap), None);
    let mut state = cluster::State::default();
    state.toggle();
    state.advance(0.2, SLOTS.len(), false, false, false);
    let frame = cluster::frame(&state, Point::ZERO, WORK, &SLOTS, cfg);
    assert_eq!(frame.hit(frame.slots[0].capture.center), Some(Hit::Hub));
}

#[test]
fn eightway_uses_independent_angle_delay_and_launch_arms_collapse() {
    let mut state = eightway::State::default();
    state.toggle();
    state.advance(1.0 / 60.0, &SLOTS, None);
    let left = state.sample(0).unwrap();
    near(left.origin.x, -55.0);
    near(left.angle.to_degrees(), -75.0);
    let upper_left = state.sample(1).unwrap();
    near(upper_left.origin.x, 0.0);
    near(upper_left.angle, -FRAC_PI_2);
    state.advance(1.0 / 60.0, &SLOTS, None);
    let upper_left = state.sample(1).unwrap();
    near(upper_left.origin.x, -55.0);
    near(upper_left.angle, -FRAC_PI_2);
    assert!(state.is_open());
    state.slot_pressed("a");
    state.advance(0.5, &SLOTS, None);
    assert!(state.is_open());
    state.application_opened();
    state.advance(0.39, &SLOTS, None);
    assert!(state.is_open());
    state.advance(0.02, &SLOTS, None);
    assert!(!state.is_open());
}

#[test]
fn eightway_fix_grid_shape_and_hover_sampling() {
    let mut state = eightway::State::preview();
    let cfg = eightway::Config::default();
    let layout = eightway::frame(&state, Point::ZERO, WORK, &SLOTS, cfg);
    assert_eq!(layout.slots.len(), 8);
    near(layout.hub.visual.side, 350.0 * (2.0 / 3.0));
    near(layout.hub.capture.side, 364.0 * (2.0 / 3.0));
    assert_eq!(
        layout.hub.visual.shape,
        Shape::RoundedSquare {
            corner_ratio: 0.25,
            screen_rotation: 0.0
        }
    );
    for (item, (x, y)) in layout.slots.iter().zip([
        (-330.0, 0.0),
        (-330.0, 320.0),
        (0.0, 320.0),
        (330.0, 320.0),
        (330.0, 0.0),
        (330.0, -320.0),
        (0.0, -320.0),
        (-330.0, -320.0),
    ]) {
        near(item.visual.center.x, x * (2.0 / 3.0));
        near(item.visual.center.y, y * (2.0 / 3.0));
        near(item.visual.side, 200.0 * (2.0 / 3.0));
    }
    let hovered = Some(Hit::Slot {
        id: "b",
        display_index: 1,
    });
    state.advance(0.05, &SLOTS, hovered);
    near(
        eightway::frame(&state, Point::ZERO, WORK, &SLOTS, cfg).slots[0]
            .visual
            .side,
        200.0 * (2.0 / 3.0),
    );
    near(
        eightway::frame(&state, Point::ZERO, WORK, &SLOTS, cfg).slots[1]
            .visual
            .side,
        200.0 * (2.0 / 3.0) * 1.05,
    );
    state.slot_pressed("b");
    state.advance(0.05, &SLOTS, hovered);
    near(
        eightway::frame(&state, Point::ZERO, WORK, &SLOTS, cfg).slots[1]
            .visual
            .side,
        200.0 * (2.0 / 3.0) * 1.025,
    );
}

#[test]
fn angled_rounded_square_rejects_rotated_corner_exteriors() {
    let glyph = Glyph {
        center: Point::ZERO,
        side: 100.0,
        shape: Shape::RoundedSquare {
            corner_ratio: 0.25,
            screen_rotation: std::f64::consts::FRAC_PI_4,
        },
    };
    assert!(glyph.contains(Point { x: 0.0, y: -58.0 }));
    assert!(!glyph.contains(Point { x: 0.0, y: -63.0 }));
    assert!(glyph.contains(Point { x: 35.0, y: -35.0 }));
}

#[test]
fn cluster_applies_standard_samples_to_revealing_glyphs_and_hub() {
    let mut state = cluster::State::default();
    state.toggle();
    state.advance(0.44, SLOTS.len(), false, false, false);
    let samples = [cluster::SlotAppearance {
        size: 45.0,
        opacity: 0.42,
        click_scale: 1.2,
    }];
    let cfg = cluster::Config {
        base_size: 36.0,
        mask_fraction: 0.8,
        corner_ratio: 0.2,
        progress: 0.75,
        sampled: &samples,
        hub_alpha: Some(0.27),
        ..cluster::Config::default()
    };
    let frame = cluster::frame(&state, Point::ZERO, WORK, &SLOTS, cfg);
    let first = frame.slots[0];
    let reveal = first.visual.center.x / -29.0;
    assert!(reveal > 1.0, "the reference cubic-bezier overshoots");
    near(first.visual.center.y, 97.0 * reveal);
    near(
        first.visual.side,
        56.0 * (0.3 + 0.7 * reveal) * 1.25 * 1.2 * 0.8,
    );
    near(first.opacity, 0.42 * 0.75);
    near(frame.hub.opacity, 0.27 * 0.75);
    assert_eq!(first.capture, first.visual);
    assert_eq!(frame.hub.capture, frame.hub.visual);
    let hidden = cluster::frame(
        &state,
        Point::ZERO,
        WORK,
        &SLOTS,
        cluster::Config {
            progress: 0.0,
            ..cfg
        },
    );
    assert_eq!(hidden.hit(Point::ZERO), None);
    assert!(!hidden.observes(Point::ZERO));
    assert_eq!(hidden.hit(first.capture.center), None);
}

#[test]
fn eightway_auto_close_countdown_survives_a_hub_toggle_and_then_settles() {
    let mut state = eightway::State::preview();
    state.application_opened();
    state.advance(0.2, &SLOTS, None);
    state.toggle();
    state.advance(0.1, &SLOTS, None);
    state.toggle();
    assert!(state.is_open());
    state.advance(0.11, &SLOTS, None);
    assert!(!state.is_open());
    assert!(state.wants_frame(&SLOTS, None));
    for _ in 0..240 {
        state.advance(1.0 / 60.0, &SLOTS, None);
    }
    assert!(!state.wants_frame(&SLOTS, None));
}

#[test]
fn eightway_hit_undoes_screen_rotation_in_the_y_up_scene() {
    let glyph = Glyph {
        center: Point::ZERO,
        side: 200.0,
        shape: Shape::RoundedSquare {
            corner_ratio: 0.25,
            screen_rotation: std::f64::consts::FRAC_PI_6,
        },
    };
    assert!(glyph.contains(Point {
        x: 60.870489570875,
        y: -90.569219381653
    }));
    assert!(!glyph.contains(Point {
        x: 60.870489570875,
        y: 90.569219381653
    }));
    assert!(!glyph.contains(Point {
        x: f64::NAN,
        y: 0.0
    }));
}

#[test]
fn eightway_starts_closing_on_the_countdown_expiry_frame() {
    let mut state = eightway::State::preview();
    state.application_opened();
    for _ in 0..23 {
        state.advance(1.0 / 60.0, &SLOTS, None);
    }
    assert!(state.is_open());
    near(state.sample(0).unwrap().origin.x, -330.0);
    state.advance(1.0 / 60.0, &SLOTS, None);
    assert!(!state.is_open());
    near(state.sample(0).unwrap().origin.x, -275.0);
}
