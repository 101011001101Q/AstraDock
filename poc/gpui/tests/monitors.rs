//! 显示器选择与实例标识的纯逻辑测试。

use astradock_gpui_prototype::windows::desktop_layer::MonitorRect;
use astradock_gpui_prototype::windows::monitors::{
    monitor_at_point, select_targets, MonitorTarget, ScreenSelection,
};

// ---------- 显式坐标定位：以坐标所在屏为目标 ----------

#[test]
fn explicit_coordinates_target_the_monitor_that_contains_them() {
    let monitors = vec![
        monitor("DISPLAY1", 0, 2560, 144, true),
        monitor("DISPLAY2", 2560, 6400, 240, false),
    ];
    assert_eq!(monitor_at_point(1000, 800, &monitors), Some(0));
    assert_eq!(monitor_at_point(3000, 800, &monitors), Some(1));
    let negative = vec![monitor("DISPLAY3", -1920, 0, 144, false)];
    assert_eq!(monitor_at_point(-1900, 50, &negative), Some(0));
}

#[test]
fn coordinates_outside_every_monitor_have_no_target() {
    let monitors = vec![monitor("DISPLAY1", 0, 2560, 144, true)];
    assert_eq!(monitor_at_point(9999, 9999, &monitors), None);
}

fn monitor(device: &str, left: i32, right: i32, dpi: u32, primary: bool) -> MonitorTarget {
    MonitorTarget {
        device: device.to_string(),
        rect: MonitorRect {
            left,
            top: 0,
            right,
            bottom: 1080,
        },
        work: MonitorRect {
            left,
            top: 0,
            right,
            bottom: 1040,
        },
        dpi,
        primary,
    }
}

#[test]
fn primary_selection_picks_exactly_one_primary() {
    let monitors = vec![
        monitor("MON-B", 2560, 5120, 240, false),
        monitor("MON-A", 0, 2560, 144, true),
    ];
    let picked = select_targets(&monitors, ScreenSelection::Primary);
    assert_eq!(picked.len(), 1);
    assert_eq!(picked[0], 1, "must be the primary, regardless of list order");
}

#[test]
fn all_selection_returns_every_monitor_primary_first_then_left_to_right() {
    let monitors = vec![
        monitor("MON-C", 5120, 6400, 240, false),
        monitor("MON-A", 0, 2560, 144, true),
        monitor("MON-B", -1920, 0, 144, false),
    ];
    let picked = select_targets(&monitors, ScreenSelection::All);
    assert_eq!(picked.len(), 3);
    assert_eq!(picked[0], 1, "primary first");
    assert_eq!(picked[1], 2, "then negative-origin monitor");
    assert_eq!(picked[2], 0, "then the right-most");
}

#[test]
fn empty_monitor_list_selects_nothing() {
    assert!(select_targets(&[], ScreenSelection::All).is_empty());
    assert!(select_targets(&[], ScreenSelection::Primary).is_empty());
}

#[test]
fn selection_parse_defaults_to_primary() {
    assert_eq!(ScreenSelection::parse("all"), ScreenSelection::All);
    assert_eq!(ScreenSelection::parse(" ALL "), ScreenSelection::All);
    assert_eq!(ScreenSelection::parse(""), ScreenSelection::Primary);
    assert_eq!(ScreenSelection::parse("nonsense"), ScreenSelection::Primary);
}

#[test]
fn instance_id_is_stable_per_geometry_and_device() {
    let a = monitor("\\\\?\\DISPLAY1", 0, 2560, 144, true);
    let same = monitor("\\\\?\\DISPLAY1", 0, 2560, 144, true);
    let moved = monitor("\\\\?\\DISPLAY1", -2560, 0, 144, true);
    assert_eq!(a.instance_id(), same.instance_id());
    assert_ne!(
        a.instance_id(),
        moved.instance_id(),
        "same device at a new origin must be a new instance"
    );
    assert!(!a.instance_id().contains('?'), "device prefix stripped");
}

#[test]
fn scale_follows_dpi_and_falls_back_to_one() {
    let m150 = monitor("MON-A", 0, 2560, 144, true);
    let m250 = monitor("MON-B", 2560, 6400, 240, false);
    let m0 = monitor("MON-C", 6400, 8000, 0, false);
    assert!((m150.scale() - 1.5).abs() < 1e-6);
    assert!((m250.scale() - 2.5).abs() < 1e-6);
    assert!((m0.scale() - 1.0).abs() < 1e-6);
}

#[test]
fn dual_scale_targets_keep_independent_geometry() {
    let monitors = vec![
        monitor("MON-A", 0, 2560, 144, true),
        monitor("MON-B", -3840, 0, 240, false),
    ];
    let picked = select_targets(&monitors, ScreenSelection::All);
    assert_eq!(picked.len(), 2);
    let a = &monitors[picked[0]];
    let b = &monitors[picked[1]];
    assert_eq!(a.scale(), 1.5);
    assert_eq!(b.scale(), 2.5);
    // 负原点的副屏必须保留负坐标。
    assert!(b.rect.left < 0);
    assert!(b.rect.contains(-1, 500));
}
