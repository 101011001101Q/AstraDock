//! 布局 / 锚点 / 点击曲线的定向测试（对应现版 golden、r3-anchor-clamp、hover-priority）。

use astradock_gpui_prototype::dock::anchor::{
    clamp_anchor_to_screen, clamp_anchor_to_work_area, AnchorClamp, LayoutSpan,
};
use astradock_gpui_prototype::dock::easing::click_scale_from_elapsed;
use astradock_gpui_prototype::dock::layout::{
    compute_hidden_offset, compute_targets, effective_layout_mode, normalized_to_scene, DockAnchor,
    LayoutInput, PUSH_MAX_DISTANCE,
};
use astradock_gpui_prototype::dock::params::{DockParams, MonitorRect, RawParams};

fn fhd() -> MonitorRect {
    MonitorRect::new(0, 0, 1920, 1080)
}
fn qhd() -> MonitorRect {
    MonitorRect::new(0, 0, 2560, 1440)
}

fn params(monitor: MonitorRect) -> DockParams {
    DockParams::from_raw(RawParams::L3, monitor)
}

#[test]
fn auto_layout_is_symmetric_and_manual_mode_wins_when_disabled() {
    let p = params(fhd());
    let middle = DockAnchor { norm_x: 0.5, norm_y: 0.88 };
    assert_eq!(effective_layout_mode(&p, middle), 1);
    let left = DockAnchor { norm_x: 0.1, norm_y: 0.5 };
    let right = DockAnchor { norm_x: 0.9, norm_y: 0.5 };
    assert_eq!(effective_layout_mode(&p, left), 2);
    assert_eq!(effective_layout_mode(&p, right), 2);

    let manual = DockParams { auto_layout: false, layout_mode: 2, ..params(fhd()) };
    assert_eq!(effective_layout_mode(&manual, middle), 2);
}

#[test]
fn hidden_offset_follows_the_dock_half_and_stays_asymmetric() {
    let p = params(fhd());
    // 横排：上半屏往上藏（+dy），下半屏往下藏。
    assert_eq!(
        compute_hidden_offset(&p, DockAnchor { norm_x: 0.5, norm_y: 0.3 }),
        (0.0, p.reveal_distance)
    );
    assert_eq!(
        compute_hidden_offset(&p, DockAnchor { norm_x: 0.5, norm_y: 0.7 }),
        (0.0, -p.reveal_distance)
    );
    // 竖排：只有左带往左藏；右带仍往右（不对称只体现在判定来源）。
    assert_eq!(
        compute_hidden_offset(&p, DockAnchor { norm_x: 0.1, norm_y: 0.5 }),
        (-p.reveal_distance, 0.0)
    );
    assert_eq!(
        compute_hidden_offset(&p, DockAnchor { norm_x: 0.9, norm_y: 0.5 }),
        (p.reveal_distance, 0.0)
    );
}

#[test]
fn horizontal_layout_spacing_push_and_alpha_match_the_contract() {
    let p = params(qhd());
    let center = (0.0, 0.0);
    let input = LayoutInput::fully_shown(center);
    let out = compute_targets(&p, 12, Some(5), &input, None);

    // 间距 = baseSpacing（场景单位）；12 槽首尾对称。
    // 注意必须用**无悬停**的目标值量间距：悬停会把邻居推开，那不是间距。
    let rest = compute_targets(&p, 12, None, &input, None);
    for i in 1..12 {
        assert!(
            // 容差 1e-9：start_x 是坐标量级，乘加有 1ulp 级舍入；不是公式差异。
            (rest.slots[i].x - rest.slots[i - 1].x - p.base_spacing).abs() < 1e-9,
            "slot {i} spacing"
        );
    }
    assert!((out.slots[0].x + out.slots[11].x).abs() < 1e-9, "首尾应关于中心对称");

    // 悬停图标放大到 hoverSize，自身不被推挤。
    assert!((out.slots[5].size - 180.0 * p.hover_size).abs() < 1e-9);
    // 邻居推挤：dist=1 推 (1-1/3)=2/3，dist=2 推 1/3，dist=3 不推。
    let push = p.hover_push_amount;
    let push_of = |i: usize| -> f64 {
        let dist = i as i32 - 5;
        let abs = dist.abs();
        if dist == 0 || abs > 2 {
            0.0
        } else {
            let sign = if dist > 0 { 1.0 } else { -1.0 };
            sign * push * (1.0 - abs as f64 / 3.0)
        }
    };
    for i in 0..12 {
        let want = rest.slots[i].x + push_of(i);
        assert!((out.slots[i].x - want).abs() < 1e-9, "slot {i} x");
    }
    // dist>2 之外不受影响。
    assert!((out.slots[0].x - rest.slots[0].x).abs() < 1e-9);
    assert!((out.slots[9].x - rest.slots[9].x).abs() < 1e-9);
    // 推挤方向：左侧邻居被推左，右侧邻居被推右。
    assert!(push_of(4) < 0.0 && push_of(6) > 0.0);

    // alpha 线性衰减：dist=0 → hoveralpha，dist>=4 → basealpha。
    assert!((out.slots[5].alpha - p.hover_alpha).abs() < 1e-12);
    assert!((out.slots[0].alpha - p.base_alpha).abs() < 1e-12);
    let effect = 1.0 - 1.0 / p.alpha_effect_falloff;
    let want = p.base_alpha + (p.hover_alpha - p.base_alpha) * effect;
    assert!((out.slots[4].alpha - want).abs() < 1e-12);

    // push 截断常量自证：2 以内才推。
    assert_eq!(PUSH_MAX_DISTANCE, 2);
}

#[test]
fn vertical_layout_swaps_the_axis() {
    let p = params(qhd());
    let center = (10.0, 20.0);
    let input = LayoutInput { layout_mode: 2, ..LayoutInput::fully_shown(center) };
    let out = compute_targets(&p, 12, Some(2), &input, None);
    let rest = compute_targets(&p, 12, None, &input, None);
    for i in 1..12 {
        assert!((rest.slots[i].y - rest.slots[i - 1].y - p.base_spacing).abs() < 1e-9);
        assert!((rest.slots[i].x - center.0).abs() < 1e-12, "竖排 X 恒为锚点");
    }
    // 推挤作用在主轴（Y）上：hovered=2 时 slot1（dist=-1）被推下、slot3（dist=+1）被推上。
    assert!(out.slots[1].y < rest.slots[1].y, "dist=-1 应沿 -Y 推");
    assert!(out.slots[3].y > rest.slots[3].y, "dist=+1 应沿 +Y 推");
    assert!((out.slots[1].x - center.0).abs() < 1e-12, "推挤不得改副轴");
}

#[test]
fn anim_progress_scales_alpha_and_hidden_offset_interpolates() {
    let p = params(fhd());
    let center = (0.0, 0.0);
    let half = LayoutInput {
        anim_progress: 0.5,
        hidden_offset: (0.0, -100.0),
        layout_mode: 1,
        center,
    };
    let out = compute_targets(&p, 4, None, &half, None);
    // hide + (show - hide) * 0.5 = -50
    assert!((out.slots[0].y + 50.0).abs() < 1e-9, "got {}", out.slots[0].y);
    assert!((out.slots[0].alpha - p.base_alpha * 0.5).abs() < 1e-12);
}

#[test]
fn click_scale_is_a_triangle_peaking_at_click_anim_scale() {
    let p = params(fhd());
    let d = p.click_anim_duration;
    let (at0, done0) = click_scale_from_elapsed(0.0, d, p.click_anim_scale);
    assert!((at0 - 1.0).abs() < 1e-12);
    assert!(!done0);
    let (mid, _) = click_scale_from_elapsed(d * 1000.0 / 2.0, d, p.click_anim_scale);
    assert!((mid - p.click_anim_scale).abs() < 1e-9, "峰值必须是 clickAnimScale");
    let (end, done) = click_scale_from_elapsed(d * 1000.0, d, p.click_anim_scale);
    assert_eq!(end, 1.0);
    assert!(done);
    // 对称性
    let (q1, _) = click_scale_from_elapsed(d * 250.0, d, p.click_anim_scale);
    let (q3, _) = click_scale_from_elapsed(d * 750.0, d, p.click_anim_scale);
    assert!((q1 - q3).abs() < 1e-12);
}

#[test]
fn click_scale_multiplies_the_layout_size_once_per_frame() {
    let p = params(fhd());
    let input = LayoutInput::fully_shown((0.0, 0.0));
    let scales = [1.4; 12];
    let out = compute_targets(&p, 12, None, &input, Some(&scales));
    // 点击倍率已乘进 size；同一帧再次取 targets 不会叠加。
    let again = compute_targets(&p, 12, None, &input, Some(&scales));
    assert_eq!(out.slots, again.slots);
    assert!((out.slots[0].size - 180.0 * p.base_size * 1.4).abs() < 1e-9);
}

#[test]
fn anchor_clamp_keeps_a_vertical_twelve_slot_column_on_screen() {
    // 与 poc/tests/r3-anchor-clamp.spec.ts 同一组数：2560×1600 @1.5 → 1707×1067 CSS。
    let w = 1707.0;
    let h = 1067.0;
    let icon_max = 87.1;
    let vertical = LayoutSpan { layout_mode: 2, icon_count: 12, spacing: 81.5, anchor_padding: 0.0 };
    let r = clamp_anchor_to_screen(0.5, 0.12, vertical, icon_max, w, h);
    let half_norm = (11.0 * 81.5 + icon_max) / 2.0 / h;
    assert!((r.y - half_norm).abs() < 1e-3, "got {} want {}", r.y, half_norm);
    assert!(r.y > 0.12, "必须被夹高");

    for ny in [0.0, 0.12, 0.5, 0.88, 1.0] {
        let c = clamp_anchor_to_screen(0.5, ny, vertical, icon_max, w, h);
        let center = h * c.y;
        let first = center - 11.0 * 81.5 / 2.0 - icon_max / 2.0;
        let last = center + 11.0 * 81.5 / 2.0 + icon_max / 2.0;
        assert!(first >= -0.5, "ny={ny} first={first}");
        assert!(last <= h + 0.5, "ny={ny} last={last}");
    }

    let horizontal = LayoutSpan { layout_mode: 1, icon_count: 12, spacing: 81.5, anchor_padding: 0.0 };
    let lo = clamp_anchor_to_screen(0.5, 0.0, horizontal, icon_max, w, h);
    assert!((lo.y - icon_max / 2.0 / h).abs() < 1e-3);
    let hi = clamp_anchor_to_screen(0.5, 1.0, horizontal, icon_max, w, h);
    assert!((hi.y - (1.0 - icon_max / 2.0 / h)).abs() < 1e-3);
}

#[test]
fn anchor_clamp_degrades_to_center_when_the_column_cannot_fit() {
    let w = 1707.0;
    let h = 1067.0;
    let huge = LayoutSpan { layout_mode: 2, icon_count: 40, spacing: 100.0, anchor_padding: 0.0 };
    let r = clamp_anchor_to_screen(0.5, 0.1, huge, 87.1, w, h);
    assert_eq!(r.y, 0.5);
}

#[test]
fn anchor_uses_work_area_with_a_negative_origin_and_asymmetric_reserved_edges() {
    let monitor = MonitorRect::new(-1920, -180, 0, 900);
    let work = MonitorRect::new(-1872, -180, 0, 846);
    let span = LayoutSpan { layout_mode: 1, icon_count: 12, spacing: 90.0, anchor_padding: 12.0 };
    let result = clamp_anchor_to_work_area(AnchorClamp { x: 0.0, y: 1.0 }, span, 140.0, monitor, work);
    let x = f64::from(monitor.left) + result.x * f64::from(monitor.width());
    let y = f64::from(monitor.top) + result.y * f64::from(monitor.height());
    assert!((x - f64::from(work.left) - (11.0 * 90.0 / 2.0 + 70.0 + 12.0)).abs() < 1e-8);
    assert!((y + 70.0 + 12.0 - f64::from(work.bottom)).abs() < 1e-8);

    let intermediate = AnchorClamp { x: 0.5, y: 0.4 };
    let unchanged = clamp_anchor_to_work_area(intermediate, span, 140.0, monitor, work);
    assert!((unchanged.x - intermediate.x).abs() < 1e-8);
    assert!((unchanged.y - intermediate.y).abs() < 1e-8);
}

#[test]
fn scene_center_for_l3_anchor_on_a_4k_panel() {
    let scene = normalized_to_scene(0.5, 0.88, MonitorRect::new(0, 0, 3840, 2160));
    assert!((scene.1 + 547.2).abs() < 1e-9);
}
