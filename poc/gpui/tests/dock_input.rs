//! 手势状态机测试：两条阈值分离（F09 矩形 / F10 严格 >50）、松手语义、取消。

use astradock_gpui_prototype::dock::input::{
    cancel, edge_drag_offset, move_item, release, step, Gesture, PressOrigin, Release, DOCK_DRAG_THRESHOLD,
};

fn origin() -> PressOrigin {
    PressOrigin { x: 0.0, y: 0.0, half_w: 4.0, half_h: 4.0 }
}

#[test]
fn edge_scroll_uses_dpi_falloff_and_stops_at_content_ends() {
    let viewport = (0.0, 500.0);
    let content = (-140.0, 640.0);
    let advance = |offset, pointer, dt| edge_drag_offset(offset, content, viewport, pointer, 2.0, 100.0, dt);
    assert_eq!(advance(0.0, 500.0, 0.1), -60.0);
    assert_eq!(advance(0.0, 476.0, 0.1), -30.0);
    assert_eq!(advance(-60.0, 452.0, 0.1), -60.0);
    assert_eq!(advance(-130.0, 520.0, 0.1), -140.0);
    assert_eq!(advance(-140.0, 520.0, 0.1), -140.0);
    assert_eq!(advance(130.0, -20.0, 0.1), 140.0);
    assert_eq!(edge_drag_offset(0.0, (10.0, 490.0), viewport, 500.0, 2.0, 100.0, 0.1), 0.0);
}

#[test]
fn small_movement_stays_pressed_and_releases_as_click() {
    let o = origin();
    let s = step(Gesture::Pressed, o, 2.0, 2.0, false, true);
    assert_eq!(s.gesture, Gesture::Pressed);
    assert!(!s.just_entered_drag);
    assert_eq!(release(s.gesture, o, 2.0, 2.0, false), Release::Click);
}

#[test]
fn leaving_the_drag_rectangle_starts_icon_reorder() {
    let o = origin();
    let s = step(Gesture::Pressed, o, 5.0, 0.0, false, true);
    assert_eq!(s.gesture, Gesture::IconDrag);
    assert!(s.just_entered_drag, "必须给出进入沿，否则松手会误启动");
    assert_eq!(release(s.gesture, o, 5.0, 0.0, false), Release::Reorder);
}

#[test]
fn rectangle_boundary_is_inclusive() {
    let o = origin();
    assert_eq!(step(Gesture::Pressed, o, 4.0, 4.0, false, true).gesture, Gesture::Pressed);
    assert_eq!(step(Gesture::Pressed, o, 4.01, 0.0, false, true).gesture, Gesture::IconDrag);
}

#[test]
fn dock_drag_needs_strictly_more_than_fifty_scene_units() {
    let o = PressOrigin { x: 0.0, y: 0.0, half_w: 1.0, half_h: 1.0 };
    // 恰好 50：不移动（严格大于）。
    assert_eq!(
        step(Gesture::Pressed, o, DOCK_DRAG_THRESHOLD, 0.0, true, true).gesture,
        Gesture::Pressed
    );
    // 50.5：进入整体拖动。
    let s = step(Gesture::Pressed, o, DOCK_DRAG_THRESHOLD + 0.5, 0.0, true, true);
    assert_eq!(s.gesture, Gesture::DockDrag);
    assert_eq!(release(s.gesture, o, 51.0, 0.0, true), Release::DockMove);
}

#[test]
fn bar_press_never_starts_icon_reorder() {
    let o = origin();
    // 越出矩形但在条上、且 disable 整体拖动：保持 Pressed，不排序。
    let s = step(Gesture::Pressed, o, 20.0, 0.0, true, false);
    assert_eq!(s.gesture, Gesture::Pressed);
    assert_eq!(release(s.gesture, o, 20.0, 0.0, true), Release::Cancelled);
}

#[test]
fn disable_dock_drag_keeps_the_dock_still() {
    let o = origin();
    let s = step(Gesture::Pressed, o, 200.0, 0.0, true, false);
    assert_eq!(s.gesture, Gesture::Pressed, "关闭整体拖动后即便走很远也不移动");
}

#[test]
fn gesture_is_sticky_once_drag_started() {
    let o = origin();
    // 已进入 IconDrag：即使回到矩形内也不退回 Pressed。
    let s = step(Gesture::IconDrag, o, 0.0, 0.0, false, true);
    assert_eq!(s.gesture, Gesture::IconDrag);
    assert!(!s.just_entered_drag);
}

#[test]
fn cancel_never_reports_click_or_move() {
    assert_eq!(cancel(), Release::Cancelled);
}

#[test]
fn move_item_reorders_by_identity_without_losing_entries() {
    let order = vec!["i1".to_string(), "i2".into(), "i3".into(), "i4".into()];
    assert_eq!(move_item(&order, 0, 2), vec!["i2", "i3", "i1", "i4"]);
    assert_eq!(move_item(&order, 3, 0), vec!["i4", "i1", "i2", "i3"]);
    // 越界 from：原样返回。
    assert_eq!(move_item(&order, 9, 0), order);
    // 越界 to：夹到尾部。
    assert_eq!(move_item(&order, 0, 99), vec!["i2", "i3", "i4", "i1"]);
    // 单项：不 panic。
    assert_eq!(move_item(&["i1".to_string()], 0, 5), vec!["i1"]);
    assert_eq!(move_item(&[], 0, 0), Vec::<String>::new());
}
