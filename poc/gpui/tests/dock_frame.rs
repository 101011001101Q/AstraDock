//! 单帧几何：绘制 / 命中 / 裁剪同源，以及 F03/F24 的可见与命中语义。
//!
//! 对应 poc/tests/glyph-regions.spec.ts、native-geometry-corrections.spec.ts、
//! hover-priority.spec.ts 的关键不变量。

use astradock_gpui_prototype::dock::frame::{
    antialias_margin_px, build_frame, generation_for, scene_to_client, DockFrame, PxRect,
    CAPTURE_RATIO,
};
use astradock_gpui_prototype::dock::params::{DockParams, MonitorRect, RawParams};
use astradock_gpui_prototype::dock::state::{initial_state, DockState, SlotState};

fn screen() -> MonitorRect {
    MonitorRect::new(0, 0, 2560, 1440)
}

fn params() -> DockParams {
    DockParams::from_raw(RawParams::L3, screen())
}

fn state_with(xs: &[(f64, f64)], size: f64) -> DockState {
    DockState {
        slots: xs
            .iter()
            .map(|(x, y)| SlotState {
                x: *x,
                y: *y,
                size,
                alpha: 1.0,
                click_scale: 1.0,
                visible: true,
            })
            .collect(),
        anim_progress: 1.0,
        dock_opacity: 1.0,
        hovered: None,
        dock_interactive: true,
    }
}

fn frame_of(state: &DockState) -> DockFrame {
    build_frame(state, screen(), (0, 0), None, (2560, 1440), generation_for(2560, 1440, 1000))
}

#[test]
fn capture_box_is_the_visible_outline_not_the_full_hit_box() {
    // 100 场景单位边长、2560×1440 → k=1，捕获框 90px，命中框 100px。
    let f = frame_of(&state_with(&[(0.0, 0.0)], 100.0));
    let g = f.glyphs[0];
    assert_eq!(g.capture.width(), 90, "捕获框必须是 0.9 × 边长");
    assert!((g.hit.edge - 100.0).abs() < 1e-12, "命中框是 1.0 × 边长");
    // 四角：命中框覆盖、捕获框不覆盖。
    let center = g.visual.center();
    assert!((center.0 - 1280.0).abs() < 1e-9 && (center.1 - 720.0).abs() < 1e-9);
    let corner_x = center.0 + 45.0;
    assert!(f.hit_index(corner_x, center.1).is_some(), "命中框内角必须命中");
    assert!(!g.capture.contains(corner_x as i32, center.1 as i32), "捕获框不覆盖四角");
}

#[test]
fn hit_test_prefers_the_later_slot_when_boxes_overlap() {
    // 两个重叠 50% 的图标：下标大者必须优先（与 hover-priority.ts 同一规则）。
    let f = frame_of(&state_with(&[(0.0, 0.0), (50.0, 0.0)], 100.0));
    let c0 = f.glyphs[0].visual.center();
    let mid_x = c0.0 + 50.0;
    assert_eq!(f.hit_index(mid_x, c0.1), Some(1));
    assert_eq!(f.hit_index(c0.0 - 10.0, c0.1), Some(0));
}

#[test]
fn gap_between_slots_hits_nothing_and_produces_no_region() {
    // 间距 110、边长 40 → 中间 70px 空隙。
    let p = params();
    let state = state_with(&[(-55.0, 0.0), (55.0, 0.0)], 40.0 * 1.0);
    let _ = p;
    let f = frame_of(&state);
    let g0 = f.glyphs[0].visual.center();
    let g1 = f.glyphs[1].visual.center();
    let mid = (g0.0 + g1.0) / 2.0;
    assert!(f.hit_index(mid, g0.1).is_none(), "空隙不得命中");
    // 区域块只覆盖两个 glyph，不合并成整带。
    assert_eq!(f.regions.len(), 2);
    assert!(!f.regions.iter().any(|r| r.contains(mid as i32, g0.1 as i32)));
}

#[test]
fn regions_are_clipped_to_the_work_area_but_the_capture_box_stays_whole() {
    // 与 native-geometry-corrections.ts 同一场景：负原点副屏、图标贴左边。
    let monitor = MonitorRect::new(-2560, 0, 0, 1440);
    let work = MonitorRect::new(-2560, 50, 0, 1400);
    let mut state = state_with(&[(-1260.0, 0.0)], 100.0);
    state.slots[0].visible = true;
    let f = build_frame(&state, monitor, (-2560, 50), Some(work), (2560, 1440), generation_for(2560, 1440, 1000));
    let g = f.glyphs[0];
    // 场景中心在显示器中心 -1260 → 窗口内 x = 1280-1260 = 20，半宽 45 → capture x=-25（完整原形）。
    assert_eq!(g.capture.left, -25);
    // 区域被裁到 work 左边界（窗口内 0）。
    assert_eq!(f.regions[0].left, 0);
    assert!(f.regions[0].width() > 0);
}

#[test]
fn empty_terminal_state_produces_no_regions_and_hits_nothing() {
    let mut state = state_with(&[(0.0, 0.0)], 100.0);
    state.slots[0].alpha = 0.0;
    state.slots[0].visible = false;
    state.anim_progress = 0.0;
    state.dock_opacity = 0.0;
    let f = frame_of(&state);
    assert!(f.regions.is_empty(), "收起终态必须没有可点区域");
    assert!(f.hit_index(1280.0, 720.0).is_none());
}

#[test]
fn antialias_margin_uses_ceil_with_a_two_pixel_floor() {
    assert_eq!(antialias_margin_px(0.0), 2);
    assert_eq!(antialias_margin_px(10.0), 2);
    assert_eq!(antialias_margin_px(100.0), 2);
    assert_eq!(antialias_margin_px(101.0), 3);
    assert_eq!(antialias_margin_px(1000.0), 20);
    assert_eq!(antialias_margin_px(f64::NAN), 2);
}

#[test]
fn draw_clip_is_capture_plus_the_aa_margin_not_the_visible_circle() {
    let f = frame_of(&state_with(&[(0.0, 0.0)], 200.0));
    let g = f.glyphs[0];
    let aa = antialias_margin_px(200.0) as f64; // k=1
    assert!((g.draw_clip.w - (g.visual.w + aa * 2.0)).abs() < 1e-9);
    // 捕获框应比视觉矩形小 10%（0.9）。
    assert!((g.capture.width() as f64 - 180.0).abs() < 1.0);
}

#[test]
fn click_scale_enlarges_capture_hit_and_visual_together() {
    let mut state = state_with(&[(0.0, 0.0)], 100.0);
    state.slots[0].click_scale = 1.4;
    let f = frame_of(&state);
    let g = f.glyphs[0];
    // frame.rs 里 clickScale 只作用一次：render_edge = size × clickScale。
    assert!((g.render_edge - 140.0).abs() < 1e-9, "不得把 clickScale 乘两次");
    assert!((g.capture.width() as f64 - 126.0).abs() < 1.0);
    assert!((g.hit.edge - 140.0).abs() < 1e-9);
}

#[test]
fn band_covers_every_visible_capture_box() {
    let f = frame_of(&state_with(&[(-300.0, 0.0), (0.0, 0.0), (300.0, 0.0)], 100.0));
    let band = f.band.expect("有可见图标就必须有带");
    for g in &f.glyphs {
        assert!(band.left <= g.capture.left, "band 必须包住左侧");
        assert!(band.right >= g.capture.right, "band 必须包住右侧");
    }
}

#[test]
fn generation_changes_with_client_size_or_scale() {
    let a = generation_for(2560, 1440, 1000);
    let b = generation_for(2560, 1440, 1500);
    let c = generation_for(2560, 1441, 1000);
    assert_ne!(a, b);
    assert_ne!(a, c);
    assert_eq!(a, generation_for(2560, 1440, 1000));
}

#[test]
fn scene_to_client_flips_y_and_subtracts_the_window_origin() {
    let m = MonitorRect::new(0, 0, 2560, 1440);
    let (x, y) = scene_to_client(0.0, 0.0, m, (0, 0));
    assert!((x - 1280.0).abs() < 1e-9 && (y - 720.0).abs() < 1e-9);
    let (x2, y2) = scene_to_client(0.0, 100.0, m, (100, 50));
    assert!((x2 - 1180.0).abs() < 1e-9, "原点平移");
    assert!((y2 - 570.0).abs() < 1e-9, "Y 向上 → 屏幕向下");
}

#[test]
fn regions_never_exceed_the_client_area() {
    let f = frame_of(&state_with(&[(-1270.0, 0.0), (1270.0, 0.0)], 100.0));
    for r in &f.regions {
        assert!(r.left >= 0 && r.top >= 0);
        assert!(r.right <= 2560 && r.bottom <= 1440);
    }
    assert_eq!(f.regions.len(), 2);
}

#[test]
fn capture_ratio_is_the_single_source_for_native_region_growth() {
    let p = params();
    let state = initial_state(&p, 12, (0.0, 0.0), 1);
    let f = build_frame(&state, screen(), (0, 0), None, (2560, 1440), generation_for(2560, 1440, 1000));
    assert_eq!(f.regions.len(), 12);
    assert_eq!(CAPTURE_RATIO, 0.9);
    for (g, r) in f.glyphs.iter().zip(f.regions.iter()) {
        assert_eq!(r, &g.capture, "无裁剪时区域必须逐值等于完整捕获框");
    }
}

#[test]
fn px_rect_helpers_are_half_open() {
    let r = PxRect::new(0, 0, 10, 10);
    assert!(r.contains(0, 0));
    assert!(r.contains(9, 9));
    assert!(!r.contains(10, 0));
    assert!(!r.contains(0, 10));
    assert_eq!(r.width(), 10);
}

#[test]
fn stable_render_surface_contains_hover_click_and_hide_endpoints() {
    use astradock_gpui_prototype::dock::frame::standard_surface_bounds;
    use astradock_gpui_prototype::dock::layout::{compute_hidden_offset, normalized_to_scene, DockAnchor};
    use astradock_gpui_prototype::dock::params::scene_to_pixel_scale;

    for monitor in [screen(), MonitorRect::new(-1920, -1080, 0, 0)] {
        for mode in [1, 2] {
            for (nx, ny) in [(0.2, 0.2), (0.5, 0.5), (0.8, 0.8)] {
                let anchor = DockAnchor { norm_x: nx, norm_y: ny };
                let scale = scene_to_pixel_scale(monitor);
                let mut params = DockParams::from_raw(RawParams::L3, monitor);
                params.auto_layout = false;
                params.layout_mode = mode;
                params.click_anim_scale = 2.0;
                let drag_bar_offset = 65.0;
                let surface = standard_surface_bounds(
                    &params, monitor, anchor, anchor, true, Some(drag_bar_offset),
                );
                assert!(surface.width() > 0 && surface.height() > 0);
                if mode == 2 {
                    assert!(surface.width() < monitor.width());
                    assert_eq!((surface.top, surface.bottom), (monitor.top, monitor.bottom));
                } else {
                    assert!(surface.height() < monitor.height());
                    assert_eq!((surface.left, surface.right), (monitor.left, monitor.right));
                }
                let (x, y) = normalized_to_scene(nx, ny, monitor);
                let (dx, dy) = compute_hidden_offset(&params, anchor);
                for progress in [0.0, 0.25, 0.5, 0.75, 1.0] {
                    let k = 1.0 - progress;
                    let edge = params.hover_render_size() * params.click_anim_scale;
                    let mut state = state_with(&[(x + dx * k, y + dy * k)], edge);
                    state.slots[0].click_scale = params.click_anim_scale;
                    let frame = build_frame(&state, monitor, (0, 0), None, (0, 0), 0);
                    let glyph = frame.glyphs[0];
                    let (cx, cy) = glyph.visual.center();
                    let half = glyph.visual.w / 2.0 + (drag_bar_offset + 4.0) * scale;
                    if mode == 2 {
                        assert!(f64::from(surface.left) <= (cx - half).max(f64::from(monitor.left)));
                        assert!(f64::from(surface.right) >= (cx + half).min(f64::from(monitor.right)));
                    } else {
                        assert!(f64::from(surface.top) <= (cy - half).max(f64::from(monitor.top)));
                        assert!(f64::from(surface.bottom) >= (cy + half).min(f64::from(monitor.bottom)));
                    }
                }
            }
        }
    }
}

#[test]
fn render_surface_does_not_reserve_hide_distance_when_the_dock_stays_open() {
    use astradock_gpui_prototype::dock::frame::standard_surface_bounds;
    use astradock_gpui_prototype::dock::layout::DockAnchor;

    let mut params = params();
    params.auto_layout = false;
    params.reveal_distance = 200.0;
    let anchor = DockAnchor { norm_x: 0.5, norm_y: 0.5 };
    let open = standard_surface_bounds(&params, screen(), anchor, anchor, false, None);
    let auto_hide = standard_surface_bounds(&params, screen(), anchor, anchor, true, None);
    assert!(open.height() < auto_hide.height());
    assert!(open.top >= auto_hide.top && open.bottom <= auto_hide.bottom);
}
