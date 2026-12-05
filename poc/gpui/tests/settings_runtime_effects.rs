//! Exercise the standard Dock's production calculations without creating windows.
//! The bin's profile adapter, actual reveal RECT and native input need separate probes.

use astradock_gpui_prototype::{
    config::MonitorProfile,
    dock::{
        easing::click_scale_at,
        frame::{
            base_surface_opacity, build_frame, drag_bar_surface_opacity, standard_surface_bounds,
            DockFrame, PxRect,
        },
        input::{
            drag_bar_fade_step, drag_bar_target_opacity, release, step, Gesture, PressOrigin,
            Release,
        },
        layout::{compute_hidden_offset, effective_layout_mode, normalized_to_scene, DockAnchor},
        params::{DockParams, MonitorRect, RawParams},
        region_geometry::{standard_region, MaskShape},
        state::{initial_state, tick, DockState, TickInput},
    },
    product_assets::{image_feather, numbered_ring},
};

const MONITOR: MonitorRect = MonitorRect::new(-2560, -120, 0, 1320);
const WORK: MonitorRect = MonitorRect::new(-2560, -120, 0, 1280);
const MIDDLE: DockAnchor = DockAnchor {
    norm_x: 0.5,
    norm_y: 0.5,
};
const DT: f64 = 0.016;

fn state_and_input(params: &DockParams, anchor: DockAnchor) -> (DockState, TickInput) {
    let center = normalized_to_scene(anchor.norm_x, anchor.norm_y, MONITOR);
    let layout_mode = effective_layout_mode(params, anchor);
    let state = initial_state(params, 9, center, layout_mode);
    let input = TickInput {
        dt: DT,
        target_progress: 1.0,
        hovered: None,
        center,
        layout_mode,
        hidden_offset: compute_hidden_offset(params, anchor),
        click_scales: None,
    };
    (state, input)
}

fn frame(state: &DockState) -> DockFrame {
    build_frame(
        state,
        MONITOR,
        (MONITOR.left, MONITOR.top),
        Some(WORK),
        (MONITOR.width(), MONITOR.height()),
        1,
    )
}

fn settle(params: &DockParams, mut state: DockState, input: &TickInput) -> DockState {
    for _ in 0..500 {
        let next = tick(params, &state, input);
        if next.settled {
            assert_eq!(tick(params, &next.state, input).state, next.state);
            return next.state;
        }
        state = next.state;
    }
    panic!("Dock did not settle for {input:?}");
}

fn resting_frame(raw: RawParams) -> DockFrame {
    let params = DockParams::from_raw(raw, MONITOR);
    frame(&state_and_input(&params, MIDDLE).0)
}

fn hovered_frame(raw: RawParams) -> DockFrame {
    let params = DockParams::from_raw(raw, MONITOR);
    let (state, mut input) = state_and_input(&params, MIDDLE);
    input.hovered = Some(4);
    frame(&settle(&params, state, &input))
}

#[test]
fn icon_layout_values_change_the_rendered_sizes_spacing_and_hover_push() {
    let raw = RawParams::L3;
    let resting = resting_frame(raw);
    let hovered = hovered_frame(raw);
    let width = |frame: &DockFrame, slot: usize| frame.glyphs[slot].visual.w;
    let gap = |frame: &DockFrame, first: usize, second: usize| {
        frame.glyphs[second].visual.center().0 - frame.glyphs[first].visual.center().0
    };

    let overall = RawParams {
        overall_scale: 1.25,
        ..raw
    };
    assert!(width(&resting_frame(overall), 4) > width(&resting, 4));
    assert!(width(&hovered_frame(overall), 4) > width(&hovered, 4));
    let base = RawParams {
        base_size: 0.5,
        ..raw
    };
    assert!(width(&resting_frame(base), 4) < width(&resting, 4));
    assert_eq!(width(&hovered_frame(base), 4), width(&hovered, 4));
    let hover = RawParams {
        hover_size: 1.0,
        ..raw
    };
    assert_eq!(width(&resting_frame(hover), 4), width(&resting, 4));
    assert!(width(&hovered_frame(hover), 4) > width(&hovered, 4));

    let spaced = resting_frame(RawParams {
        base_spacing: 155.0,
        ..raw
    });
    assert!(gap(&spaced, 4, 5) > gap(&resting, 4, 5));
    assert_eq!(width(&spaced, 4), width(&resting, 4));
    let pushed = hovered_frame(RawParams {
        hover_push_amount: 70.0,
        ..raw
    });
    assert!(gap(&pushed, 4, 5) > gap(&hovered, 4, 5));
    assert_eq!(gap(&pushed, 7, 8), gap(&hovered, 7, 8));
}

#[test]
fn opacity_settings_reach_glyphs_and_falloff_changes_only_neighbors() {
    let raw = RawParams::L3;
    let hover = hovered_frame(raw);
    let low_base = hovered_frame(RawParams {
        base_alpha: 0.17,
        ..raw
    });
    assert_eq!(low_base.glyphs[8].alpha, 0.17);
    assert_eq!(low_base.glyphs[4].alpha, hover.glyphs[4].alpha);
    let low_hover = hovered_frame(RawParams {
        hover_alpha: 0.72,
        ..raw
    });
    assert!((low_hover.glyphs[4].alpha - 0.72).abs() < 1e-12);
    assert_eq!(low_hover.glyphs[8].alpha, hover.glyphs[8].alpha);
    let shorter = hovered_frame(RawParams {
        alpha_effect_falloff: 2.0,
        ..raw
    });
    assert_eq!(shorter.glyphs[6].alpha, raw.base_alpha);
    assert!(shorter.glyphs[6].alpha < hover.glyphs[6].alpha);
    assert_eq!(shorter.glyphs[4].alpha, hover.glyphs[4].alpha);
}

#[test]
fn visibility_speed_and_surface_opacity_have_independent_trajectories() {
    let slow = DockParams::from_raw(
        RawParams {
            anim_speed: 4.0,
            dock_opacity_speed: 4.0,
            ..RawParams::L3
        },
        MONITOR,
    );
    let fast_motion = DockParams {
        anim_speed: 16.0,
        ..slow
    };
    let fast_opacity = DockParams {
        dock_opacity_speed: 16.0,
        ..slow
    };
    let (expanded, mut input) = state_and_input(&slow, MIDDLE);
    input.target_progress = 0.0;
    let slow_step = tick(&slow, &expanded, &input).state;
    let moving_step = tick(&fast_motion, &expanded, &input).state;
    let opacity_step = tick(&fast_opacity, &expanded, &input).state;
    assert!(moving_step.anim_progress < slow_step.anim_progress);
    assert_ne!(
        frame(&moving_step).glyphs[4].visual,
        frame(&slow_step).glyphs[4].visual
    );
    assert_eq!(slow_step.slots, opacity_step.slots);
    assert_eq!(slow_step.anim_progress, opacity_step.anim_progress);
    assert!(opacity_step.dock_opacity < slow_step.dock_opacity);
    let base = base_surface_opacity(0.6, slow_step.dock_opacity);
    assert!((base / base_surface_opacity(0.3, slow_step.dock_opacity) - 2.0).abs() < 1e-12);
    assert_ne!(base, base_surface_opacity(0.6, slow_step.anim_progress));

    let hidden = settle(&slow, expanded.clone(), &input);
    assert_eq!(hidden.dock_opacity, 0.0);
    assert_eq!(base_surface_opacity(0.6, hidden.dock_opacity), 0.0);
    assert!(!hidden.dock_interactive && frame(&hidden).is_empty());
    input.target_progress = 1.0;
    assert_eq!(settle(&slow, hidden, &input), expanded);
}

#[test]
fn hover_smoothness_changes_time_to_target_without_changing_final_frame() {
    let instant = DockParams::from_raw(
        RawParams {
            hover_smoothness: 0.0,
            ..RawParams::L3
        },
        MONITOR,
    );
    let smooth = DockParams {
        hover_smoothness: 100.0,
        ..instant
    };
    let (initial, mut input) = state_and_input(&instant, MIDDLE);
    input.hovered = Some(4);
    let direct = tick(&instant, &initial, &input);
    let easing = tick(&smooth, &initial, &input);
    assert!(direct.settled && !easing.settled);
    assert!(easing.state.slots[4].size > initial.slots[4].size);
    assert!(easing.state.slots[4].size < direct.state.slots[4].size);
    assert_eq!(settle(&smooth, easing.state, &input), direct.state);
}

#[test]
fn click_scale_and_duration_change_the_clicked_glyph_and_its_hit_in_the_same_frame() {
    let params = DockParams::from_raw(RawParams::L3, MONITOR);
    let (initial, input) = state_and_input(&params, MIDDLE);
    let at_elapsed = |scale: f64, duration: f64| {
        let mut click = input.clone();
        let mut scales = vec![1.0; initial.slots.len()];
        scales[4] = click_scale_at((0.08 / duration).min(1.0), scale);
        click.click_scales = Some(scales);
        frame(&tick(&params, &initial, &click).state)
    };
    let resting = frame(&initial);
    let active = at_elapsed(1.5, 0.16);
    let stronger = at_elapsed(1.8, 0.16);
    assert!(stronger.glyphs[4].visual.w > active.glyphs[4].visual.w);
    assert!(active.glyphs[4].visual.w > resting.glyphs[4].visual.w);
    assert_eq!(active.glyphs[3].visual, resting.glyphs[3].visual);
    assert_eq!(
        at_elapsed(1.5, 0.04).glyphs[4].visual,
        resting.glyphs[4].visual
    );
    let (x, y) = resting.glyphs[4].visual.center();
    let old_edge = y + resting.glyphs[4].hit_half_px(1.0) + 1.0;
    assert_ne!(resting.hit_index(x, old_edge), Some(4));
    assert_eq!(active.hit_index(x, old_edge), Some(4));
}

#[test]
fn mask_size_changes_the_native_contour_while_feather_changes_only_artwork() {
    let resting = resting_frame(RawParams::L3);
    let standard = standard_region(&resting, MaskShape::new(0.9, true, 0.5), None);
    let reduced = standard_region(&resting, MaskShape::new(0.6, true, 0.5), None);
    let right = |points: &[(i32, i32)]| points.iter().map(|point| point.0).max().unwrap();
    assert!(right(&standard.contours[0]) > right(&reduced.contours[0]));
    assert_eq!(standard.clip, reduced.clip);
    assert_eq!(
        standard.contours[1], reduced.contours[1],
        "standard legacy hit rect stays separate"
    );

    let mut profile = MonitorProfile::default();
    profile.params.insert("roundedMask".into(), true.into());
    profile.params.insert("cornerRadius".into(), 0.5.into());
    profile.params.insert("edgeSoftness".into(), 0.0.into());
    let plain = numbered_ring(1, image_feather(&profile)).unwrap();
    profile.params.insert("edgeSoftness".into(), 0.2.into());
    let feathered = numbered_ring(1, image_feather(&profile)).unwrap();
    assert_ne!(plain.as_bytes(0), feathered.as_bytes(0));
}

#[test]
fn drag_bar_settings_change_surface_extent_fade_and_gesture_admission() {
    let params = DockParams::from_raw(RawParams::L3, MONITOR);
    let close = standard_surface_bounds(&params, MONITOR, MIDDLE, MIDDLE, false, Some(0.0));
    let distant = standard_surface_bounds(&params, MONITOR, MIDDLE, MIDDLE, false, Some(80.0));
    assert_eq!((close.left, close.right), (distant.left, distant.right));
    assert!(distant.top < close.top && distant.bottom > close.bottom);
    let target = drag_bar_target_opacity(true, None);
    let (slow, still_fading) = drag_bar_fade_step(0.12, target, 4.0, DT);
    let (fast, _) = drag_bar_fade_step(0.12, target, 16.0, DT);
    assert!(still_fading && fast > slow && fast < target);
    assert!(drag_bar_surface_opacity(fast, 0.5) > drag_bar_surface_opacity(slow, 0.5));
    assert_eq!(drag_bar_fade_step(fast, target, 16.0, 1.0), (target, false));

    let resting = resting_frame(RawParams::L3);
    let shape = MaskShape::new(0.9, true, 0.5);
    let no_bar = standard_region(&resting, shape, None);
    let bar = Some(PxRect::new(1200, 765, 1300, 769));
    let with_bar = standard_region(&resting, shape, bar);
    assert_eq!(with_bar.contours.len(), no_bar.contours.len() + 1);
    let press = PressOrigin {
        x: 0.0,
        y: 0.0,
        half_w: 4.0,
        half_h: 4.0,
    };
    assert_eq!(
        step(Gesture::Pressed, press, 51.0, 0.0, true, false).gesture,
        Gesture::Pressed
    );
    assert_eq!(
        step(Gesture::Pressed, press, 50.0, 0.0, true, true).gesture,
        Gesture::Pressed
    );
    let moved = step(Gesture::Pressed, press, 51.0, 0.0, true, true);
    assert_eq!(
        release(moved.gesture, press, 500.0, 0.0, true),
        Release::DockMove
    );
}

#[test]
fn auto_layout_and_hidden_distance_move_real_frame_axes_on_offset_monitor() {
    let raw = RawParams {
        vertical_zone_width: 20.0,
        ..RawParams::L3
    };
    let params = DockParams::from_raw(raw, MONITOR);
    let anchor = DockAnchor {
        norm_x: 0.25,
        norm_y: 0.55,
    };
    let (horizontal, mut input) = state_and_input(&params, anchor);
    let horizontal_frame = frame(&horizontal);
    assert_eq!(horizontal_frame.glyphs[4].visual.center(), (640.0, 792.0));
    assert_eq!(horizontal_frame.glyphs[3].visual.center().1, 792.0);

    let moved_x = DockAnchor {
        norm_x: 0.375,
        ..anchor
    };
    let moved_x = frame(&state_and_input(&params, moved_x).0);
    assert_eq!(moved_x.glyphs[4].visual.center(), (960.0, 792.0));
    let moved_y = DockAnchor {
        norm_y: 0.625,
        ..anchor
    };
    let moved_y = frame(&state_and_input(&params, moved_y).0);
    assert_eq!(moved_y.glyphs[4].visual.center(), (640.0, 900.0));

    let zone = DockParams {
        vertical_zone_width: 30.0,
        ..params
    };
    let shifted = frame(&state_and_input(&zone, anchor).0);
    assert_eq!(shifted.glyphs[3].visual.center().0, 640.0);
    assert_ne!(shifted.glyphs[3].visual.center().1, 792.0);
    let manual = DockParams {
        auto_layout: false,
        layout_mode: 1,
        ..zone
    };
    assert_eq!(
        frame(&state_and_input(&manual, anchor).0).glyphs[3].visual,
        horizontal_frame.glyphs[3].visual
    );
    let manual_vertical = DockParams {
        layout_mode: 2,
        ..manual
    };
    assert_eq!(
        frame(&state_and_input(&manual_vertical, anchor).0).glyphs[3].visual,
        shifted.glyphs[3].visual
    );

    input.target_progress = 0.0;
    let hidden = frame(&settle(&params, horizontal.clone(), &input));
    let larger = DockParams {
        reveal_distance: params.reveal_distance * 2.0,
        ..params
    };
    input.hidden_offset = compute_hidden_offset(&larger, anchor);
    let farther = frame(&settle(&larger, horizontal.clone(), &input));
    assert!(farther.glyphs[4].visual.center().1 > hidden.glyphs[4].visual.center().1);
    let split = DockParams {
        horizontal_split_line: 65.0,
        ..larger
    };
    input.hidden_offset = compute_hidden_offset(&split, anchor);
    let opposite = frame(&settle(&split, horizontal, &input));
    assert!(opposite.glyphs[4].visual.center().1 < horizontal_frame.glyphs[4].visual.center().1);

    let open_only = standard_surface_bounds(&params, MONITOR, anchor, anchor, false, None);
    let auto_hide = standard_surface_bounds(&params, MONITOR, anchor, anchor, true, None);
    assert_eq!(open_only.top, auto_hide.top);
    assert!(auto_hide.bottom > open_only.bottom);
}
