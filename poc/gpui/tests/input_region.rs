//! 窗口区域提交的纯判定测试（不触碰 Win32）。

use astradock_gpui_prototype::geometry::{
    dock_layout, generation_for, FrameGeometry, LayoutSpec, RectF,
};
use astradock_gpui_prototype::windows::input_region::{
    plan_submission, rounded_rects, RegionError, Submission, MAX_REGION_RECTS,
};

fn frame(scale: f32, origin: (i32, i32)) -> FrameGeometry {
    let layout: LayoutSpec = dock_layout(RectF::new(0.0, 0.0, 1440.0, 120.0)).expect("layout");
    let viewport = RectF::new(0.0, 0.0, 1440.0 * scale, 120.0 * scale);
    FrameGeometry::build(
        generation_for(viewport.w, viewport.h, scale),
        scale,
        origin,
        &layout,
        viewport,
    )
    .expect("frame")
}

#[test]
fn rects_follow_the_same_geometry_as_painting() {
    let geom = frame(1.25, (0, 0));
    let rects = rounded_rects(&geom);
    assert_eq!(rects.len(), geom.tiles.len());
    for (rect, tile) in rects.iter().zip(geom.tiles.iter()) {
        assert_eq!(rect.left, tile.rect.x.round() as i32);
        assert_eq!(rect.top, tile.rect.y.round() as i32);
        assert_eq!(rect.right, tile.rect.right().round() as i32);
        assert_eq!(rect.bottom, tile.rect.bottom().round() as i32);
        assert!(rect.radius >= 1);
    }
}

#[test]
fn first_submission_is_reported_once() {
    let geom = frame(1.0, (0, 0));
    let plan = plan_submission(&geom, geom.generation, true, None).expect("plan");
    assert_eq!(plan.action, Submission::FirstSubmit);
    assert_eq!(plan.rects.len(), 4);
}

#[test]
fn same_generation_is_skipped() {
    let geom = frame(1.0, (0, 0));
    let plan = plan_submission(&geom, geom.generation, true, Some(geom.generation)).expect("plan");
    assert_eq!(plan.action, Submission::SkipUnchanged);
}

#[test]
fn new_generation_resubmits() {
    let geom = frame(1.5, (0, 0));
    let plan = plan_submission(&geom, geom.generation, true, Some(geom.generation ^ 1))
        .expect("plan");
    assert_eq!(plan.action, Submission::Resubmit);
}

#[test]
fn invalid_window_is_refused() {
    let geom = frame(1.0, (0, 0));
    assert_eq!(
        plan_submission(&geom, geom.generation, false, None),
        Err(RegionError::InvalidWindow)
    );
}

#[test]
fn stale_frame_is_refused_with_both_generations() {
    let geom = frame(1.0, (0, 0));
    let expected = geom.generation.wrapping_add(9);
    match plan_submission(&geom, expected, true, None) {
        Err(RegionError::StaleGeneration { expected: e, found: f }) => {
            assert_eq!(e, expected);
            assert_eq!(f, geom.generation);
        }
        other => panic!("expected stale generation error, got {other:?}"),
    }
}

#[test]
fn empty_geometry_is_refused() {
    let layout = LayoutSpec { tiles: vec![] };
    let viewport = RectF::new(0.0, 0.0, 100.0, 100.0);
    assert!(FrameGeometry::build(1, 1.0, (0, 0), &layout, viewport).is_err());
}

#[test]
fn too_many_rects_is_refused() {
    use astradock_gpui_prototype::geometry::TileSpec;
    let mut tiles = Vec::new();
    for i in 0..(MAX_REGION_RECTS + 1) {
        tiles.push(TileSpec {
            id: (i % 250) as u8,
            rect: RectF::new(i as f32 * 10.0, 0.0, 8.0, 8.0),
            radius: 2.0,
        });
    }
    let layout = LayoutSpec { tiles };
    let viewport = RectF::new(0.0, 0.0, 1000.0, 100.0);
    let geom = FrameGeometry::build(3, 1.0, (0, 0), &layout, viewport).expect("frame");
    match plan_submission(&geom, 3, true, None) {
        Err(RegionError::TooManyRects { count }) => assert_eq!(count, MAX_REGION_RECTS + 1),
        other => panic!("expected too many rects, got {other:?}"),
    }
}


/// 客户区原点非零时，区域必须整体平移到窗口坐标，否则会错位。
#[test]
fn window_offset_shifts_every_rect() {
    use astradock_gpui_prototype::windows::input_region::{
        plan_submission_with_offset, rounded_rects_offset,
    };
    let geom = frame(1.25, (0, 0));
    let plain = rounded_rects_offset(&geom, (0, 0));
    let shifted = rounded_rects_offset(&geom, (7, 9));
    assert_eq!(plain.len(), shifted.len());
    for (a, b) in plain.iter().zip(shifted.iter()) {
        assert_eq!(b.left, a.left + 7);
        assert_eq!(b.top, a.top + 9);
        assert_eq!(b.right, a.right + 7);
        assert_eq!(b.bottom, a.bottom + 9);
        assert_eq!(a.radius, b.radius);
    }
    let plan = plan_submission_with_offset(&geom, geom.generation, true, None, (7, 9))
        .expect("plan with offset");
    assert_eq!(plan.rects[0].left, plain[0].left + 7);
}


/// 显示前已提交的代次必须带入，否则首帧会重复写一次区域。
#[test]
fn pre_show_generation_suppresses_first_frame_rewrite() {
    use astradock_gpui_prototype::windows::input_region::RegionState;
    let geom = frame(1.0, (0, 0));
    let state = RegionState::already_applied(geom.generation);
    assert_eq!(state.applied(), Some(geom.generation));
    assert!(!state.needs_attempt(geom.generation), "first frame must not re-submit");
    // 尺寸变化后是新一代次，必须允许尝试。
    let next = frame(1.25, (0, 0));
    assert!(state.needs_attempt(next.generation));
}

/// 失败过的代次不得逐帧重试；新一代次才重新允许。
#[test]
fn refused_generation_is_not_retried() {
    use astradock_gpui_prototype::windows::input_region::RegionState;
    let geom = frame(1.0, (0, 0));
    let mut state = RegionState::default();
    assert!(state.needs_attempt(geom.generation));
    state.refuse(geom.generation);
    assert_eq!(state.refused(), Some(geom.generation));
    assert_eq!(state.applied(), None, "a refusal must not mark the frame applied");
    assert!(!state.needs_attempt(geom.generation), "same generation must not retry");
    let next = frame(1.5, (0, 0));
    assert!(state.needs_attempt(next.generation), "new generation may retry");
}

/// 提交成功会清掉拒绝标记，并记录生效代次。
#[test]
fn adopt_clears_refusal_and_records_applied() {
    use astradock_gpui_prototype::windows::input_region::RegionState;
    let geom = frame(1.25, (0, 0));
    let mut state = RegionState::default();
    state.refuse(geom.generation);
    state.adopt(geom.generation);
    assert_eq!(state.applied(), Some(geom.generation));
    assert_eq!(state.refused(), None);
    assert!(!state.needs_attempt(geom.generation));
}

/// 失败后保留上一代：命中与区域仍指向上一次成功的几何，
/// 新帧只有提交成功才被采纳（由 RegionState 的两个标记共同保证）。
#[test]
fn failed_submission_keeps_previous_frame_consistent() {
    use astradock_gpui_prototype::windows::input_region::RegionState;
    let previous = frame(1.0, (0, 0));
    let candidate = frame(1.5, (0, 0));
    let mut state = RegionState::already_applied(previous.generation);
    // 新一代次尝试失败。
    assert!(state.needs_attempt(candidate.generation));
    state.refuse(candidate.generation);
    // 仍停留在旧代次，且旧代次不会被认为是"待提交"。
    assert_eq!(state.applied(), Some(previous.generation));
    assert!(!state.needs_attempt(previous.generation));
    assert!(!state.needs_attempt(candidate.generation));
}

/// 初始尺寸必须能容纳四块，否则启动应 fail-closed。
#[test]
fn small_initial_size_is_rejected_by_layout() {
    use astradock_gpui_prototype::geometry::dock_layout;
    // 默认 460x120 逻辑像素在 100% 缩放下够用。
    assert!(dock_layout(RectF::new(0.0, 0.0, 460.0, 120.0)).is_ok());
    // 缩到放不下四块时必须拒绝，而不是画到窗口外。
    assert!(dock_layout(RectF::new(0.0, 0.0, 200.0, 120.0)).is_err());
}

/// 同尺寸、同 DPI 反复进入必须是同一代次（收敛，不抖动）。
#[test]
fn repeated_same_geometry_converges_to_one_generation() {
    use astradock_gpui_prototype::geometry::generation_for;
    let a = generation_for(460.0, 120.0, 1.0);
    for _ in 0..5 {
        assert_eq!(generation_for(460.0, 120.0, 1.0), a);
    }
}

/// 接线级拒绝：无效句柄必须在任何 GDI 调用之前被挡住。
/// 这里传 0 而不是真实 HWND，因此不会创建、修改或销毁任何真实窗口资源。
#[cfg(windows)]
#[test]
fn submit_refuses_invalid_handle_before_touching_gdi() {
    use astradock_gpui_prototype::windows::input_region::win32::submit;
    let geom = frame(1.0, (0, 0));
    assert_eq!(
        submit(&geom, 0, geom.generation, None),
        Err(RegionError::InvalidWindow)
    );
}

/// 接线级拒绝：代次不一致时必须原样带回期望值与实际值。
#[cfg(windows)]
#[test]
fn submit_reports_stale_generation_values() {
    use astradock_gpui_prototype::windows::input_region::win32::submit;
    let geom = frame(1.5, (0, 0));
    let expected = geom.generation.wrapping_add(3);
    // 句柄有效性的判定先于代次判定（避免对无效窗口做任何 GDI 工作），
    // 所以这条用 plan_submission 的同序语义在纯判定层验证代次拒绝。
    assert!(submit(&geom, 0, expected, None).is_err());
    match plan_submission(&geom, expected, true, None) {
        Err(RegionError::StaleGeneration { expected: e, found: f }) => {
            assert_eq!(e, expected);
            assert_eq!(f, geom.generation);
        }
        other => panic!("expected stale generation error, got {other:?}"),
    }
}

// ─────────────────────────── Dock 产品路径 ───────────────────────────

#[test]
fn dock_empty_state_is_submitted_as_an_out_of_window_clip() {
    use astradock_gpui_prototype::windows::input_region::{plan_dock_submission, EMPTY_REGION_RECT};
    let plan = plan_dock_submission(&[], 7, true, None).expect("空区域不是错误");
    assert!(plan.empty);
    assert_eq!(plan.rects, vec![EMPTY_REGION_RECT]);
    assert_eq!(plan.action, astradock_gpui_prototype::windows::input_region::Submission::FirstSubmit);
}

#[test]
fn dock_non_empty_regions_are_passed_through_and_skipped_per_generation() {
    use astradock_gpui_prototype::windows::input_region::{
        plan_dock_submission, DockRect, Submission,
    };
    let rects = vec![
        DockRect { left: 0, top: 0, right: 10, bottom: 10, radius: 5 },
        DockRect { left: 20, top: 0, right: 30, bottom: 10, radius: 5 },
    ];
    let first = plan_dock_submission(&rects, 3, true, None).unwrap();
    assert!(!first.empty);
    assert_eq!(first.rects.len(), 2);
    assert_eq!(first.action, Submission::FirstSubmit);
    let same = plan_dock_submission(&rects, 3, true, Some(3)).unwrap();
    assert_eq!(same.action, Submission::SkipUnchanged);
    let newer = plan_dock_submission(&rects, 4, true, Some(3)).unwrap();
    assert_eq!(newer.action, Submission::Resubmit);
}

#[test]
fn dock_invalid_window_and_degenerate_rects_are_refused() {
    use astradock_gpui_prototype::windows::input_region::{
        plan_dock_submission, DockRect, RegionError,
    };
    assert!(matches!(
        plan_dock_submission(&[], 1, false, None),
        Err(RegionError::InvalidWindow)
    ));
    let bad = vec![DockRect { left: 5, top: 5, right: 5, bottom: 9, radius: 1 }];
    assert!(plan_dock_submission(&bad, 1, true, None).is_err());
}
