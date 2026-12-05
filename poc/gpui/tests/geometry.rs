//! 几何与命中的方向性测试。只读纯几何，不创建窗口。

use astradock_gpui_prototype::geometry::{
    dock_layout, fits_window, generation_for, needs_replan, placement_plan, plan_scale,
    should_commit_geometry, size_retry_allowed, FrameGeometry, LayoutSpec,
    PointF, RectF, TileSpec, TILE_COUNT,
};


// ---------- 二次缩放回归：DPICHANGED 把已计划尺寸又乘了一遍 ----------

#[test]
fn stable_dpi_size_mismatch_from_a_fresh_dpi_transition_must_retry() {
    // 真机证据（release/gpui-desktop-prototype-1dd48b4/gpui-prototype.log）：
    // 计划 690x180（已按目标 144 算对），但第一次 SetWindowPos 才触发
    // 240 -> 144 的 WM_DPICHANGED，系统把 690x180 又乘 0.6 得 414x108。
    // 落位后 settled=144、planned=144，旧的 needs_replan 判 false，于是
    // 明明只是尺寸被二次缩放却被当成 drift 退出。
    assert!(!needs_replan(1.5, 1.5));
    assert!(size_retry_allowed((690, 180), (414, 108), 240, 144, 144, false));
}

#[test]
fn reverse_direction_144_to_240_also_qualifies() {
    assert!(size_retry_allowed((1150, 300), (690, 180), 144, 240, 240, false));
}

#[test]
fn size_retry_is_refused_without_a_dpi_transition() {
    // 没有 DPI 转换就只是真的定位失败：不允许拿重试掩盖。
    assert!(!size_retry_allowed((690, 180), (414, 108), 144, 144, 144, false));
}

#[test]
fn size_retry_is_refused_when_already_used() {
    assert!(!size_retry_allowed((690, 180), (414, 108), 240, 144, 144, true));
}

#[test]
fn matching_size_never_needs_a_retry() {
    assert!(!size_retry_allowed((690, 180), (690, 180), 240, 144, 144, false));
    assert!(!size_retry_allowed((690, 180), (689, 179), 240, 144, 144, false));
}

#[test]
fn size_retry_requires_the_planned_scale_to_match_the_settled_one() {
    // 计划比例与落位比例不一致时走原有 needs_replan 路径，避免两套纠偏叠加。
    assert!(!size_retry_allowed((690, 180), (414, 108), 240, 144, 120, false));
}

// ---------- 启动定位：以目标显示器 DPI 为准，不用窗口当前 DPI ----------

#[test]
fn planning_from_the_stale_window_dpi_is_what_broke_the_250_to_150_start() {
    // 真机证据（release/gpui-desktop-prototype-0060bc0/gpui-prototype.log）：
    // creation=240（在 250% 屏上创建），目标 DISPLAY1 是 144。
    // 旧代码用 GetDpiForWindow 的 240 算出 1150x300，Windows 实际只给 690x180，
    // 于是把正确的 690x180 判成 placement drift 并退出。
    let wrong = placement_plan(460.0, 120.0, 2.5).expect("old scale is valid");
    assert_eq!((wrong.physical_w, wrong.physical_h), (1150, 300));

    let scale = plan_scale(144, 240).expect("monitor dpi is authoritative");
    assert_eq!(scale, 1.5);
    let right = placement_plan(460.0, 120.0, scale).expect("plan");
    assert_eq!((right.physical_w, right.physical_h), (690, 180));
}

#[test]
fn plan_scale_prefers_the_monitor_and_falls_back_only_when_it_is_unknown() {
    assert_eq!(plan_scale(144, 240).unwrap(), 1.5);
    assert_eq!(plan_scale(144, 144).unwrap(), 1.5);
    assert_eq!(plan_scale(240, 144).unwrap(), 2.5);
    assert_eq!(plan_scale(0, 240).unwrap(), 2.5);
    assert!(plan_scale(0, 0).is_err());
}

#[test]
fn one_bounded_correction_is_allowed_when_the_final_dpi_differs() {
    assert!(needs_replan(1.5, 2.0));
    assert!(needs_replan(2.5, 1.5));
    assert!(!needs_replan(1.5, 1.5));
    assert!(!needs_replan(1.5, 1.500_001));
    assert!(!needs_replan(1.5, 1.4999));
}

#[test]
fn corrected_plan_uses_the_newly_resolved_dpi() {
    let corrected = placement_plan(460.0, 120.0, 1.5).expect("plan");
    assert_eq!((corrected.physical_w, corrected.physical_h), (690, 180));
}

// ---------- 客户区不可能大于窗口（迁移中间态的提交闸门） ----------

#[test]
fn migration_always_blocks_commit_even_for_a_locally_consistent_frame() {
    // 缺陷现场：1917x500 窗口 / 1885x481 客户区，两者自洽，但仍是过渡帧。
    assert!(!should_commit_geometry(true, 1885.0, 481.0, (3905, 883, 5822, 1383)));
    // 稳定帧也要等到迁移结束。
    assert!(!should_commit_geometry(true, 1128.0, 287.0, (3905, 883, 5055, 1183)));
}

#[test]
fn settled_frame_with_sane_client_commits() {
    assert!(should_commit_geometry(false, 1128.0, 287.0, (3905, 883, 5055, 1183)));
    assert!(should_commit_geometry(false, 668.0, 167.0, (935, 682, 1625, 862)));
}

#[test]
fn settled_frame_whose_client_exceeds_the_window_is_refused() {
    // 冻结标记来晚时的兜底：客户区大过窗口一律不提交。
    assert!(!should_commit_geometry(false, 1885.0, 481.0, (3905, 883, 5055, 1183)));
}

#[test]
fn normal_client_fits_its_window() {
    // 真机 250% 屏的稳定值：窗口 1150x300，客户区 1128x287。
    assert!(fits_window(1128.0, 287.0, (3905, 883, 5055, 1183)));
    // 真机 150% 屏：窗口 690x180，客户区 668x167。
    assert!(fits_window(668.0, 167.0, (935, 682, 1625, 862)));
}

#[test]
fn overshoot_client_is_rejected_even_when_window_grew_with_it() {
    // 实测缺陷：摘出桌面层后 Windows 把窗口与客户区一起放大成
    // 1917x500 / 1885x481。客户区仍然"小于窗口"，但它不是可用布局，
    // 必须由冻结标记拦下；这里验证尺寸不变式本身能识别越界的另一半：
    // 客户区大于稳定窗口时必须拒绝。
    assert!(!fits_window(1885.0, 481.0, (3905, 883, 5055, 1183)));
    assert!(!fits_window(1917.0, 500.0, (3905, 883, 5055, 1183)));
}

#[test]
fn degenerate_client_sizes_are_rejected() {
    assert!(!fits_window(0.0, 287.0, (0, 0, 100, 100)));
    assert!(!fits_window(1128.0, 0.0, (0, 0, 100, 100)));
    assert!(!fits_window(-5.0, 287.0, (0, 0, 100, 100)));
    assert!(!fits_window(f32::NAN, 287.0, (0, 0, 100, 100)));
    assert!(!fits_window(f32::INFINITY, 287.0, (0, 0, 100, 100)));
}

fn layout_1440x120() -> LayoutSpec {
    dock_layout(RectF::new(0.0, 0.0, 1440.0, 120.0)).expect("layout should fit")
}

fn frame_scale(scale: f32, origin: (i32, i32)) -> FrameGeometry {
    let layout = layout_1440x120();
    let viewport = RectF::new(0.0, 0.0, 1440.0 * scale, 120.0 * scale);
    FrameGeometry::build(
        generation_for(viewport.w, viewport.h, scale),
        scale,
        origin,
        &layout,
        viewport,
    )
    .expect("frame should build")
}

#[test]
fn layout_produces_four_square_tiles_with_gaps() {
    let layout = layout_1440x120();
    assert_eq!(layout.tiles.len(), TILE_COUNT);
    for pair in layout.tiles.windows(2) {
        let left = pair[0].rect;
        let right = pair[1].rect;
        assert!(left.right() < right.x, "tiles must not touch: {left:?} {right:?}");
        assert!((left.w - left.h).abs() < 1e-4, "tiles must be square");
    }
    assert_eq!(
        layout.tiles.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
}

#[test]
fn layout_rejects_viewport_too_small() {
    assert!(dock_layout(RectF::new(0.0, 0.0, 120.0, 120.0)).is_err());
    assert!(dock_layout(RectF::new(0.0, 0.0, 0.0, 0.0)).is_err());
}

#[test]
fn rounded_corner_outside_the_curve_does_not_hit() {
    let frame = frame_scale(1.0, (0, 0));
    let tile = *frame.tile(1).expect("tile 1");
    let corner = PointF::new(tile.rect.x + 1.0, tile.rect.y + 1.0);
    assert!(
        !tile.contains(corner),
        "corner point {corner:?} must fall outside the rounded shape (tile {tile:?})"
    );
}

#[test]
fn rounded_corner_inside_the_curve_hits() {
    let frame = frame_scale(1.0, (0, 0));
    let tile = *frame.tile(1).expect("tile 1");
    let inside = PointF::new(tile.rect.x + tile.radius, tile.rect.y + 1.0);
    assert!(
        tile.contains(inside),
        "point {inside:?} on the cap should hit (tile {tile:?})"
    );
    assert!(tile.contains(PointF::new(
        tile.rect.x + tile.rect.w * 0.5,
        tile.rect.y + tile.rect.h * 0.5
    )));
}

#[test]
fn gap_between_tiles_hits_nothing() {
    let frame = frame_scale(1.0, (0, 0));
    let first = *frame.tile(1).expect("tile 1");
    let second = *frame.tile(2).expect("tile 2");
    let gap_x = (first.rect.right() + second.rect.x) * 0.5;
    let mid_y = first.rect.y + first.rect.h * 0.5;
    assert_eq!(
        frame.hit_test(PointF::new(gap_x, mid_y)),
        None,
        "the gap between tile 1 and 2 must not be part of any tile"
    );
}

#[test]
fn later_tile_wins_when_tiles_overlap() {
    let layout = LayoutSpec {
        tiles: vec![
            TileSpec {
                id: 1,
                rect: RectF::new(0.0, 0.0, 100.0, 100.0),
                radius: 10.0,
            },
            TileSpec {
                id: 2,
                rect: RectF::new(50.0, 0.0, 100.0, 100.0),
                radius: 10.0,
            },
        ],
    };
    let frame = FrameGeometry::build(7, 1.0, (0, 0), &layout, RectF::new(0.0, 0.0, 200.0, 100.0))
        .expect("frame");
    assert_eq!(frame.hit_test(PointF::new(75.0, 50.0)), Some(2));
    assert_eq!(frame.hit_test(PointF::new(10.0, 50.0)), Some(1));
}

#[test]
fn scale_125_applies_to_geometry_and_hit_test() {
    let frame = frame_scale(1.25, (0, 0));
    let tile = *frame.tile(4).expect("tile 4");
    let layout = layout_1440x120();
    let logical = layout.tiles[3].rect;
    assert!((tile.rect.w - logical.w * 1.25).abs() < 0.01);
    assert!((tile.rect.x - logical.x * 1.25).abs() < 0.01);
    assert_eq!(
        frame.hit_test(PointF::new(tile.rect.x + 2.0, tile.rect.y + 2.0)),
        None,
        "2px into the corner is outside the rounded shape at 1.25x"
    );
    assert_eq!(
        frame.hit_test(PointF::new(
            tile.rect.x + tile.rect.w * 0.5,
            tile.rect.y + tile.rect.h * 0.5
        )),
        Some(4)
    );
}

#[test]
fn scale_150_keeps_radius_proportional() {
    let frame = frame_scale(1.5, (0, 0));
    let layout = layout_1440x120();
    for (physical, logical) in frame.tiles.iter().zip(layout.tiles.iter()) {
        assert!((physical.radius - logical.radius * 1.5).abs() < 0.01);
        assert!((physical.rect.w - logical.rect.w * 1.5).abs() < 0.01);
    }
}

#[test]
fn non_zero_and_negative_screen_origin_is_subtracted() {
    let frame = frame_scale(1.0, (-1920, -200));
    assert_eq!(
        frame.screen_to_window(PointF::new(-1920.0, -200.0)),
        PointF::new(0.0, 0.0)
    );
    let tile = *frame.tile(1).expect("tile 1");
    let screen_point = PointF::new(
        tile.rect.x + tile.rect.w * 0.5 - 1920.0,
        tile.rect.y + tile.rect.h * 0.5 - 200.0,
    );
    let window_point = frame.screen_to_window(screen_point);
    assert_eq!(frame.hit_test(window_point), Some(1));
}

#[test]
fn generation_changes_with_size_and_scale() {
    let a = generation_for(1440.0, 120.0, 1.0);
    let b = generation_for(1440.0, 120.0, 1.25);
    let c = generation_for(1800.0, 150.0, 1.25);
    assert_ne!(a, b, "DPI change must change generation");
    assert_ne!(b, c, "size change must change generation");
    assert_eq!(a, generation_for(1440.0, 120.0, 1.0));
}

#[test]
fn stale_generation_is_rejected() {
    let frame = frame_scale(1.0, (0, 0));
    assert!(frame.ensure_generation(frame.generation).is_ok());
    let err = frame.ensure_generation(frame.generation.wrapping_add(1));
    assert!(err.is_err(), "old frame must not be accepted by a new window");
}



/// 回归：250% 显示器创建、落到 150% 目的屏时，必须用目的屏 DPI 规划尺寸。
/// 实测日志里失败版本请求了 1150x300（460x120 @ 2.5），Windows 只给 690x180。
#[test]
fn placement_uses_destination_scale_not_creation_scale() {
    use astradock_gpui_prototype::geometry::{effective_scale, placement_plan};

    let creation_dpi = 240u32; // 250%
    let destination_dpi = 144u32; // 150%

    let scale = effective_scale(creation_dpi, destination_dpi).expect("usable scale");
    assert!((scale - 1.5).abs() < 1e-6, "must use destination scale, got {scale}");

    let plan = placement_plan(460.0, 120.0, scale).expect("plan");
    assert_eq!((plan.physical_w, plan.physical_h), (690, 180));

    // 错误路径（沿用创建屏 2.5）会得到 1150x300 —— 明确断言它不再是结果。
    let wrong = placement_plan(460.0, 120.0, 2.5).expect("plan");
    assert_ne!((plan.physical_w, plan.physical_h), (wrong.physical_w, wrong.physical_h));
    assert_eq!((wrong.physical_w, wrong.physical_h), (1150, 300));
}

/// 目标屏 DPI 无效（0）时不得猜一个比例。
#[test]
fn placement_rejects_zero_destination_dpi() {
    use astradock_gpui_prototype::geometry::effective_scale;
    assert!(effective_scale(240, 0).is_err());
}

/// 定位后几何换算必须与目的屏比例一致：690x180 客户区 @1.5 -> 460x120 逻辑。
#[test]
fn geometry_after_placement_matches_destination_scale() {
    use astradock_gpui_prototype::geometry::{dock_layout, viewport_matches, FrameGeometry, RectF};

    let scale = 1.5f32;
    let client_w = 690.0f32;
    let client_h = 180.0f32;
    let logical_w = client_w / scale;
    let logical_h = client_h / scale;
    assert!((logical_w - 460.0).abs() < 0.01);
    assert!((logical_h - 120.0).abs() < 0.01);

    let layout = dock_layout(RectF::new(0.0, 0.0, logical_w, logical_h)).expect("layout");
    let frame = FrameGeometry::build(
        42,
        scale,
        (160, 160),
        &layout,
        RectF::new(0.0, 0.0, client_w, client_h),
    )
    .expect("frame");
    // 四块都在客户区内。
    for tile in &frame.tiles {
        assert!(tile.rect.right() <= client_w + 0.5);
        assert!(tile.rect.bottom() <= client_h + 0.5);
    }
    assert!(viewport_matches(logical_w, logical_h, scale, client_w, client_h));
}

/// GPUI 缓存视口与真实客户区一致时才允许显示。
#[test]
fn viewport_match_accepts_consistent_cache() {
    use astradock_gpui_prototype::geometry::viewport_matches;
    // 460x120 @150% -> 690x180 物理客户区。
    assert!(viewport_matches(460.0, 120.0, 1.5, 690.0, 180.0));
    // 允许一个像素的取整差。
    assert!(viewport_matches(460.0, 120.0, 1.5, 691.0, 180.0));
}

/// 缓存陈旧（平台尺寸更新丢失）时必须拒绝，否则会用错几何去裁剪。
#[test]
fn viewport_match_rejects_stale_cache() {
    use astradock_gpui_prototype::geometry::viewport_matches;
    // 客户区已经是 690x180，但 GPUI 还停在 460x120@100%。
    assert!(!viewport_matches(460.0, 120.0, 1.0, 690.0, 180.0));
    // 逻辑尺寸还是旧的，但物理客户区已经是新 DPI 下的值。
    assert!(!viewport_matches(460.0, 120.0, 1.0, 690.0, 180.0));
}

/// 非法输入一律拒绝，不允许 NaN / 0 混进比较。
#[test]
fn viewport_match_rejects_invalid_numbers() {
    use astradock_gpui_prototype::geometry::viewport_matches;
    assert!(!viewport_matches(0.0, 120.0, 1.0, 460.0, 120.0));
    assert!(!viewport_matches(460.0, 120.0, 0.0, 460.0, 120.0));
    assert!(!viewport_matches(460.0, 120.0, f32::NAN, 460.0, 120.0));
    assert!(!viewport_matches(460.0, 120.0, 1.0, 0.0, 120.0));
    assert!(!viewport_matches(f32::INFINITY, 120.0, 1.0, 460.0, 120.0));
}

#[test]
fn invalid_scale_is_rejected() {
    let layout = layout_1440x120();
    let viewport = RectF::new(0.0, 0.0, 1440.0, 120.0);
    assert!(FrameGeometry::build(1, 0.0, (0, 0), &layout, viewport).is_err());
    assert!(FrameGeometry::build(1, -1.0, (0, 0), &layout, viewport).is_err());
    assert!(FrameGeometry::build(1, f32::NAN, (0, 0), &layout, viewport).is_err());
}
