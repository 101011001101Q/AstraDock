//! 标准样式原生区域的纯几何回归：非 0.9 遮罩、自定义圆角、贴边截断、150%/250% DPI。
//!
//! 这些用例都**不开窗口、不碰 Win32**：输入是 `DockFrame`，输出是轮廓点集与裁剪矩形。
//! 它们钉住的是那类"只有实机才看得见"的错，例如区域用固定 0.9 而绘制用配置值。

use astradock_gpui_prototype::dock::frame::{
    antialias_margin_px, DockFrame, GlyphFrame, HitRect, PxRect, RectF,
};
use astradock_gpui_prototype::dock::params::MonitorRect;
use astradock_gpui_prototype::dock::region_geometry::{
    capsule_contour, clip_for, glyph_contour, rounded_rect_contour, standard_region, MaskShape,
};

/// 一块 2560×1600 的屏（与实机一致）。
fn monitor() -> MonitorRect {
    MonitorRect::new(0, 0, 2560, 1600)
}

/// 造一帧：一个边长 `edge` 物理像素、中心在 `(cx, cy)` 的可见槽位。
fn frame_with(edge: f64, cx: f64, cy: f64, bounds: PxRect) -> DockFrame {
    let visual = RectF::new(cx - edge / 2.0, cy - edge / 2.0, edge, edge);
    let aa = f64::from(antialias_margin_px(edge));
    let glyph = GlyphFrame {
        cx: 0.0,
        cy: 0.0,
        edge,
        render_edge: edge,
        alpha: 1.0,
        visual,
        draw_clip: RectF::new(visual.x - aa, visual.y - aa, visual.w + aa * 2.0, visual.h + aa * 2.0),
        hit: HitRect { cx: 0.0, cy: 0.0, edge },
        capture: PxRect::new(
            (cx - edge * 0.45).floor() as i32,
            (cy - edge * 0.45).floor() as i32,
            (cx + edge * 0.45).ceil() as i32,
            (cy + edge * 0.45).ceil() as i32,
        ),
        bounds,
        visible: true,
    };
    DockFrame {
        generation: 1,
        client: (2560, 1600),
        monitor: monitor(),
        glyphs: vec![glyph],
        regions: Vec::new(),
        band: None,
    }
}

fn full_bounds() -> PxRect {
    PxRect::new(0, 0, 2560, 1600)
}

/// 轮廓的包围盒（右/下取 exclusive，与 PxRect 语义一致）。
fn bbox(points: &[(i32, i32)]) -> PxRect {
    let mut left = i32::MAX;
    let mut top = i32::MAX;
    let mut right = i32::MIN;
    let mut bottom = i32::MIN;
    for &(x, y) in points {
        left = left.min(x);
        top = top.min(y);
        right = right.max(x);
        bottom = bottom.max(y);
    }
    PxRect::new(left, top, right, bottom)
}

#[test]
fn mask_size_drives_the_contour_side_not_a_fixed_ratio() {
    let frame = frame_with(100.0, 500.0, 500.0, full_bounds());
    // mask 0.5 → 边长 50（AA 余量 2px 向外，所以量到的是 54 宽）。
    let tight = MaskShape::new(0.5, true, 0.5);
    let wide = MaskShape::new(1.0, true, 0.5);
    let tight_box = bbox(&glyph_contour(&frame.glyphs[0], tight));
    let wide_box = bbox(&glyph_contour(&frame.glyphs[0], wide));
    assert_eq!(tight.fraction, 0.5);
    assert_eq!(wide.fraction, 1.0);
    assert!(
        wide_box.width() - tight_box.width() >= 45,
        "遮罩 1.0 与 0.5 的轮廓宽度必须明显不同，实际 {} vs {}",
        wide_box.width(),
        tight_box.width()
    );
    assert_eq!(
        tight_box.width(),
        54,
        "0.5 遮罩 + 2px AA → 50 + 2*2 = 54 宽（AA 余量按可见圆算，不按整格）"
    );
}

#[test]
fn corner_radius_changes_the_shape_from_circle_to_square() {
    let frame = frame_with(100.0, 500.0, 500.0, full_bounds());
    let circle = MaskShape::new(0.9, true, 0.5);
    let square = MaskShape::new(0.9, false, 0.5);
    let circle_pts = glyph_contour(&frame.glyphs[0], circle);
    let square_pts = glyph_contour(&frame.glyphs[0], square);
    assert_eq!(square.corner_ratio, 0.0, "关闭圆角遮罩必须得到 0 圆角");
    assert!(
        circle_pts.len() > square_pts.len(),
        "圆的轮廓点应多于方角：{} vs {}",
        circle_pts.len(),
        square_pts.len()
    );
    // 方角不是"零半径"：轮廓要向外扩 AA 余量，外扩后的方角会带上半径 = padding
    // 的微小圆角（这是正确的偏移几何，不是 bug）。所以判据是"点数远少于圆"，
    // 而不是"点数极少"。
    assert!(
        square_pts.len() <= 16,
        "方角轮廓只应有点数很少的小圆角，实际 {}",
        square_pts.len()
    );
    let square_box = bbox(&square_pts);
    let circle_box = bbox(&circle_pts);
    assert_eq!(
        square_box.width(),
        circle_box.width(),
        "圆角比例不改变外接尺寸，只改变形状"
    );
}

#[test]
fn custom_corner_radius_sits_between_square_and_circle() {
    let frame = frame_with(120.0, 600.0, 600.0, full_bounds());
    let none = glyph_contour(&frame.glyphs[0], MaskShape::new(0.9, true, 0.0));
    let mid = glyph_contour(&frame.glyphs[0], MaskShape::new(0.9, true, 0.2));
    let full = glyph_contour(&frame.glyphs[0], MaskShape::new(0.9, true, 0.5));
    assert!(
        none.len() < mid.len() && mid.len() < full.len(),
        "点数应随圆角单调增加：{} / {} / {}",
        none.len(),
        mid.len(),
        full.len()
    );
}

#[test]
fn work_area_clip_trims_the_complete_outline_without_eating_a_corner() {
    // 槽位中心贴到左边界时：完整轮廓有一半在工作区外，裁剪矩形必须把它切掉。
    let bounds = PxRect::new(0, 0, 2560, 1600);
    let frame = frame_with(120.0, 30.0, 800.0, bounds);
    let shape = MaskShape::new(0.9, true, 0.5);
    let region = standard_region(&frame, shape, None);
    assert_eq!(region.clip, bounds, "裁剪矩形必须是工作区 ∩ 客户区");
    // 完整轮廓本身仍然越界（说明"先生成再求交"，而不是先裁后画圆）。
    let contour = &region.contours[0];
    let raw = bbox(contour);
    assert!(raw.left < 0, "完整轮廓应越出左边界，实际 left={}", raw.left);
}

#[test]
fn clip_falls_back_to_the_client_when_there_are_no_glyphs() {
    let mut frame = frame_with(100.0, 500.0, 500.0, full_bounds());
    frame.glyphs.clear();
    assert_eq!(clip_for(&frame), PxRect::new(0, 0, 2560, 1600));
}

#[test]
fn region_is_empty_when_nothing_is_visible() {
    let mut frame = frame_with(100.0, 500.0, 500.0, full_bounds());
    frame.glyphs[0].visible = false;
    let region = standard_region(&frame, MaskShape::DEFAULT, None);
    assert!(region.contours.is_empty(), "无可见槽位时不应产出任何轮廓");
}

#[test]
fn drag_bar_is_always_clickable_so_it_enters_the_region() {
    let frame = frame_with(100.0, 500.0, 500.0, full_bounds());
    let bar = PxRect::new(400, 560, 600, 564);
    let without = standard_region(&frame, MaskShape::DEFAULT, None);
    let with = standard_region(&frame, MaskShape::DEFAULT, Some(bar));
    assert_eq!(with.contours.len(), without.contours.len() + 1);
    // 拖拽条轮廓应正好覆盖它自己（胶囊端点在矩形内）。
    let bar_box = bbox(with.contours.last().unwrap());
    assert!(bar_box.left >= bar.left - 1 && bar_box.right <= bar.right + 1);
    assert!(bar_box.top >= bar.top - 1 && bar_box.bottom <= bar.bottom + 1);
}

#[test]
fn native_region_includes_rectangular_hit_corners_even_with_a_small_round_mask() {
    let frame = frame_with(100.0, 500.0, 500.0, full_bounds());
    let region = standard_region(&frame, MaskShape::new(0.5, true, 0.5), None);
    let paint = bbox(&region.contours[0]);
    let hit = bbox(&region.contours[1]);
    assert!(hit.width() > paint.width());
    assert_eq!(frame.hit_index(f64::from(hit.left), f64::from(hit.top)), Some(0));
    assert_eq!(frame.hit_index(f64::from(hit.left - 1), f64::from(hit.top)), None);
}

#[test]
fn base_band_stays_outside_interactive_region() {
    let mut frame = frame_with(100.0, 500.0, 500.0, full_bounds());
    frame.band = Some(PxRect::new(380, 470, 620, 530));
    let with_band = standard_region(&frame, MaskShape::DEFAULT, None);
    frame.band = None;
    assert_eq!(with_band, standard_region(&frame, MaskShape::DEFAULT, None));
}

#[test]
fn dpi_150_and_250_scale_the_outline_with_the_cell() {
    // 150%: 96 逻辑像素的格子 ≈ 144 物理像素；250% ≈ 240。轮廓随 visual.w 缩放。
    for (edge, expect) in [(144.0_f64, 128.0_f64), (240.0, 214.0)] {
        let frame = frame_with(edge, 800.0, 800.0, full_bounds());
        let shape = MaskShape::new(0.9, true, 0.5);
        let box_ = bbox(&glyph_contour(&frame.glyphs[0], shape));
        // 0.9 × edge 再加两侧 AA（144 → 2px，240 → 5px）。
        let aa = f64::from(antialias_margin_px(edge * 0.9));
        let expected = (edge * 0.9 + aa * 2.0).round();
        assert!(
            (box_.width() as f64 - expected).abs() <= 2.0,
            "edge={edge} 期望约 {expected}，实际 {}（期望值约 {expect}）",
            box_.width()
        );
    }
}

#[test]
fn degenerate_inputs_never_panic_or_produce_invalid_polygons() {
    // 非法/极端输入一律返回空或退化轮廓，绝不 panic。
    assert!(rounded_rect_contour(f64::NAN, 0.0, 10.0, 10.0, 1.0, 0.0).is_empty());
    assert!(rounded_rect_contour(0.0, 0.0, 0.0, 0.0, 1.0, 0.0).is_empty());
    assert!(capsule_contour(PxRect::new(5, 5, 5, 5)).is_empty());
    let shape = MaskShape::new(f64::NAN, true, f64::NAN);
    assert_eq!(shape.fraction, 0.9);
    assert_eq!(shape.corner_ratio, 0.5);
    // mask 越界被夹取。
    assert_eq!(MaskShape::new(5.0, true, 0.5).fraction, 1.0);
    assert_eq!(MaskShape::new(0.01, true, 0.5).fraction, 0.5);
    assert_eq!(MaskShape::new(0.9, true, 9.0).corner_ratio, 0.5);
}

#[test]
fn contour_points_are_unique_and_closed_ring() {
    let frame = frame_with(100.0, 500.0, 500.0, full_bounds());
    let points = glyph_contour(&frame.glyphs[0], MaskShape::DEFAULT);
    assert!(points.len() >= 3);
    for pair in points.windows(2) {
        assert_ne!(pair[0], pair[1], "相邻点不应重复（Windows 需要闭合环）");
    }
    assert_ne!(points.first(), points.last(), "首尾不应重复");
}
