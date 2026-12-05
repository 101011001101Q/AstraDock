//! 桌面层的纯逻辑测试：模式解析、失败清理、回读判据、实例隔离、
//! 双缩放坐标。全部不创建窗口。

use astradock_gpui_prototype::windows::desktop_layer::{
    cleanup_plan, dpi_pair, verify_readback, CleanupStep, DesktopLayerMode, InstanceRegistry,
    ModeArg, MonitorRect, MountFailure, MountReadback, Registration,
};

fn readback_ok(mode: DesktopLayerMode) -> MountReadback {
    MountReadback {
        parent: 0x100,
        progman: 0x100,
        defview: 0x200,
        dock_is_above_icons: mode.dock_above_icons(),
        topmost: false,
        visible: true,
        style: 0x4000_0000,
        ex_style: 0x0000_0080,
    }
}

#[test]
fn mode_spellings_resolve_to_above_icons_or_no_mount() {
    for raw in ["aboveIcons", "above_icons", " ABOVE "] {
        assert_eq!(
            DesktopLayerMode::parse_cli(raw),
            ModeArg::Mount(DesktopLayerMode::AboveIcons),
            "{raw} should mount above icons"
        );
    }
    for raw in ["none", "", " off ", "0"] {
        assert_eq!(DesktopLayerMode::parse_cli(raw), ModeArg::NoMount, "{raw} should not mount");
    }
}

#[test]
fn removed_below_icons_is_an_invalid_mode_not_a_fallback() {
    // 开发者验收后 belowIcons 不再需要：显式传入必须报错，不能悄悄变成普通顶层。
    for raw in ["belowIcons", "below_icons", "below", " BELOWICONS "] {
        assert!(
            matches!(DesktopLayerMode::parse_cli(raw), ModeArg::Invalid(_)),
            "{raw} must be rejected"
        );
    }
}

#[test]
fn readback_accepts_correct_mount() {
    let snapshot = readback_ok(DesktopLayerMode::AboveIcons);
    assert_eq!(verify_readback(DesktopLayerMode::AboveIcons, 0x100, &snapshot, true), Ok(()));
}

#[test]
fn readback_rejects_wrong_parent() {
    let mut snapshot = readback_ok(DesktopLayerMode::AboveIcons);
    snapshot.parent = 0x999;
    assert_eq!(
        verify_readback(DesktopLayerMode::AboveIcons, 0x100, &snapshot, true),
        Err(MountFailure::WrongParent)
    );
}

#[test]
fn readback_rejects_inverted_order() {
    // 唯一模式要求 dock 在 DefView 之上；回读为"在下方"必须判失败。
    let mut snapshot = readback_ok(DesktopLayerMode::AboveIcons);
    snapshot.dock_is_above_icons = false;
    assert_eq!(
        verify_readback(DesktopLayerMode::AboveIcons, 0x100, &snapshot, true),
        Err(MountFailure::OrderUnverified)
    );
}

#[test]
fn readback_rejects_residual_topmost() {
    let mut snapshot = readback_ok(DesktopLayerMode::AboveIcons);
    snapshot.topmost = true;
    assert_eq!(
        verify_readback(DesktopLayerMode::AboveIcons, 0x100, &snapshot, true),
        Err(MountFailure::TopmostResidual)
    );
}

#[test]
fn readback_rejects_invisible_when_visible_was_expected() {
    let mut snapshot = readback_ok(DesktopLayerMode::AboveIcons);
    snapshot.visible = false;
    assert_eq!(
        verify_readback(DesktopLayerMode::AboveIcons, 0x100, &snapshot, true),
        Err(MountFailure::NotVisible)
    );
    // 明确要求隐藏时不因不可见判失败。
    assert_eq!(
        verify_readback(DesktopLayerMode::AboveIcons, 0x100, &snapshot, false),
        Ok(())
    );
}

#[test]
fn cleanup_detaches_before_restoring_styles() {
    let steps = cleanup_plan(true, true);
    let detach = steps.iter().position(|s| *s == CleanupStep::DetachParent).unwrap();
    let style = steps.iter().position(|s| *s == CleanupStep::RestoreStyle).unwrap();
    let ex = steps.iter().position(|s| *s == CleanupStep::RestoreExStyle).unwrap();
    assert!(detach < style, "must detach before restoring style");
    assert!(style < ex);
    assert_eq!(steps.last(), Some(&CleanupStep::RefuseShow));
}

#[test]
fn cleanup_never_shows_the_window_on_failure() {
    for mounted in [false, true] {
        for styles in [false, true] {
            let steps = cleanup_plan(mounted, styles);
            assert!(steps.contains(&CleanupStep::RefuseShow));
            assert_eq!(steps.last(), Some(&CleanupStep::RefuseShow));
        }
    }
}

#[test]
fn cleanup_without_mount_skips_detach() {
    let steps = cleanup_plan(false, true);
    assert!(!steps.contains(&CleanupStep::DetachParent));
    assert!(steps.contains(&CleanupStep::RestoreStyle));
}

#[test]
fn cleanup_when_styles_untouched_only_refuses_show() {
    let steps = cleanup_plan(false, false);
    assert_eq!(steps, vec![CleanupStep::RefuseShow]);
}

#[test]
fn failure_classification_drives_cleanup_and_retry() {
    assert!(MountFailure::ParentRejected { code: 5 }.requires_detach() == false);
    assert!(MountFailure::WrongParent.requires_detach());
    assert!(MountFailure::OrderUnverified.requires_detach());
    assert!(MountFailure::TopmostResidual.requires_detach());
    assert!(MountFailure::NotVisible.requires_detach());
    assert!(MountFailure::NoProgman.is_environmental());
    assert!(MountFailure::NoDefView.is_environmental());
    assert!(!MountFailure::OrderUnverified.is_environmental());
    assert!(!MountFailure::InvalidWindow.is_environmental());
}

#[test]
fn registry_isolates_instances_and_rejects_replaced_windows() {
    let mut registry = InstanceRegistry::default();
    assert_eq!(registry.record("monitor-A", 0x1000, 1), Registration::First);
    assert_eq!(registry.record("monitor-B", 0x2000, 1), Registration::First);
    assert_eq!(registry.record("monitor-A", 0x1000, 1), Registration::Unchanged);

    assert!(registry.is_current("monitor-A", 0x1000, 1));
    assert!(registry.is_current("monitor-B", 0x2000, 1));
    // 跨实例串号必须被拒绝。
    assert!(!registry.is_current("monitor-A", 0x2000, 1));

    // 同一块屏换窗口：旧句柄立即失效。
    assert_eq!(registry.record("monitor-A", 0x1001, 2), Registration::Replaced);
    assert!(!registry.is_current("monitor-A", 0x1000, 1), "old hwnd must be stale");
    assert!(registry.is_current("monitor-A", 0x1001, 2));
    assert!(registry.is_current("monitor-B", 0x2000, 1), "other instance unaffected");

    // 代次不同即使句柄相同也算失效。
    assert!(!registry.is_current("monitor-A", 0x1001, 3));
    assert_eq!(registry.len(), 2);
}

#[test]
fn registry_lists_sorted_instance_names() {
    let mut registry = InstanceRegistry::default();
    registry.record("monitor-B", 1, 1);
    registry.record("monitor-A", 2, 1);
    assert_eq!(registry.instances(), vec!["monitor-A", "monitor-B"]);
    assert_eq!(registry.current_hwnd("monitor-A"), Some(2));
    assert_eq!(registry.current_hwnd("monitor-Z"), None);
}


/// 挂载后子窗口继承 Progman 的 DPI 时，几何比例必须仍取 GPUI 的渲染比例。
/// 实测：250% 屏的窗口挂载后声明 144，但 GPUI 仍按 2.5 渲染且物理像素自洽。
#[test]
fn post_mount_scale_prefers_gpui_over_inherited_window_dpi() {
    use astradock_gpui_prototype::windows::desktop_layer::scale_after_mount;
    let (scale, inherited) = scale_after_mount(2.5, 144).expect("usable");
    assert!((scale - 2.5).abs() < 1e-6, "must keep GPUI scale, got {scale}");
    assert!(inherited, "144 vs 2.5 means DPI was inherited from Progman");
}

/// 未继承时两者一致，同样以 GPUI 为准。
#[test]
fn post_mount_scale_matches_when_not_inherited() {
    use astradock_gpui_prototype::windows::desktop_layer::scale_after_mount;
    let (scale, inherited) = scale_after_mount(1.5, 144).expect("usable");
    assert!((scale - 1.5).abs() < 1e-6);
    assert!(!inherited);
}

/// 非法输入不得被当成可用的比例。
#[test]
fn post_mount_scale_rejects_invalid_inputs() {
    use astradock_gpui_prototype::windows::desktop_layer::scale_after_mount;
    assert!(scale_after_mount(0.0, 144).is_err());
    assert!(scale_after_mount(f32::NAN, 144).is_err());
    assert!(scale_after_mount(1.5, 0).is_err());
}

#[test]
fn negative_origin_monitor_contains_points_correctly() {
    // 副屏在主屏左侧：left 为负。
    let left_monitor = MonitorRect {
        left: -1920,
        top: -200,
        right: 0,
        bottom: 880,
    };
    assert_eq!(left_monitor.width(), 1920);
    assert_eq!(left_monitor.height(), 1080);
    assert!(left_monitor.contains(-1920, -200));
    assert!(left_monitor.contains(-1, 879));
    assert!(!left_monitor.contains(0, 0), "right edge is exclusive");
    assert!(!left_monitor.contains(1, 0), "belongs to the other monitor");
}

#[test]
fn centering_inside_a_negative_origin_monitor() {
    let left_monitor = MonitorRect {
        left: -1920,
        top: -200,
        right: 0,
        bottom: 880,
    };
    let (x, y) = left_monitor.center_in(690, 180);
    assert_eq!(x, -1920 + (1920 - 690) / 2);
    assert_eq!(y, -200 + (1080 - 180) / 2);
    assert!(left_monitor.contains(x, y));
}

#[test]
fn dual_scale_monitors_keep_their_own_dpi() {
    // 主屏 150%，副屏 250%。
    let primary = MonitorRect {
        left: 0,
        top: 0,
        right: 2560,
        bottom: 1440,
    };
    let secondary = MonitorRect {
        left: 2560,
        top: 0,
        right: 2560 + 3840,
        bottom: 2160,
    };
    assert_ne!(primary.width(), secondary.width());
    // 同一个窗口尺寸在两块屏上的逻辑尺寸不同，这正是必须按屏记录 DPI 的理由。
    let (w1, m1, same1) = dpi_pair(144, 144);
    let (w2, m2, same2) = dpi_pair(240, 240);
    assert!(same1 && same2);
    assert_ne!(w1, w2);
    assert_ne!(m1, m2);
    // 子窗口继承父窗口 DPI 时允许二者不同，不因此判失败。
    let (_, _, same3) = dpi_pair(144, 240);
    assert!(!same3);
}
