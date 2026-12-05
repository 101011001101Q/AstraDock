//! 共享快照的限频策略、失败语义，以及托盘错误文案与接入常量。
//!
//! 全部使用内存后端：不枚举真实进程。

use astradock_gpui_prototype::services::harness::{entry, FakeClock, FakeProcessBackend};
use astradock_gpui_prototype::services::process_snapshot::{
    basename_of_image_path, NoopBackend, ProcessSnapshot, ProcessSnapshotBackend, SharedSnapshot,
    SnapshotQuery, SnapshotResult, SNAPSHOT_MIN_INTERVAL_MS,
};
use astradock_gpui_prototype::services::tray_win32::{IconSource, TrayError};
use astradock_gpui_prototype::services::REQUIRED_WINDOWS_FEATURES;

#[test]
fn first_query_enumerates_and_caches() {
    let backend = FakeProcessBackend::with_entries(vec![entry(4, r"C:\Apps\alpha.exe")]);
    let probe = backend.clone();
    let clock = FakeClock::new(100);
    let mut shared = SharedSnapshot::new(backend, clock.clone());

    assert_eq!(shared.next_due_ms(), None, "从未枚举时随时可枚举");
    match shared.query(&["alpha.exe".to_string()]) {
        SnapshotQuery::Enumerated(snapshot) => {
            assert_eq!(snapshot.entries.len(), 1);
            assert_eq!(snapshot.entries[0].pid, 4);
        }
        other => panic!("首次必须是 Enumerated：{other:?}"),
    }
    assert_eq!(probe.calls(), 1);
    assert_eq!(shared.next_due_ms(), Some(100 + SNAPSHOT_MIN_INTERVAL_MS));
    assert!(shared.last().is_some());
}

#[test]
fn same_candidates_inside_the_window_reuse_the_cache() {
    let backend = FakeProcessBackend::with_entries(vec![entry(4, r"C:\Apps\alpha.exe")]);
    let probe = backend.clone();
    let clock = FakeClock::new(0);
    let mut shared = SharedSnapshot::new(backend, clock.clone());
    let wanted = vec!["alpha.exe".to_string()];

    assert!(matches!(shared.query(&wanted), SnapshotQuery::Enumerated(_)));
    clock.advance(SNAPSHOT_MIN_INTERVAL_MS - 1);
    // 候选顺序不同、带重复也算同一集合（内部排序去重）。契约要求调用方
    // 传入的 basename 已小写（wanted_basenames 负责这一步）。
    let reordered = vec!["alpha.exe".to_string(), "alpha.exe".to_string()];
    match shared.query(&reordered) {
        SnapshotQuery::Reused(snapshot) => assert_eq!(snapshot.entries.len(), 1),
        other => panic!("窗口内同集合应复用：{other:?}"),
    }
    assert_eq!(probe.calls(), 1, "复用不得触发枚举");
}

#[test]
fn different_candidates_inside_the_window_are_rate_limited() {
    let clock = FakeClock::new(0);
    let backend = FakeProcessBackend::new();
    let probe = backend.clone();
    let mut shared = SharedSnapshot::new(backend, clock.clone());
    assert!(matches!(
        shared.query(&["alpha.exe".to_string()]),
        SnapshotQuery::Enumerated(_)
    ));
    assert_eq!(
        shared.query(&["beta.exe".to_string()]),
        SnapshotQuery::RateLimited,
        "候选变了也不能提前枚举"
    );
    assert_eq!(probe.calls(), 1);

    clock.advance(SNAPSHOT_MIN_INTERVAL_MS);
    assert!(matches!(
        shared.query(&["beta.exe".to_string()]),
        SnapshotQuery::Enumerated(_)
    ));
    assert_eq!(probe.calls(), 2);
}

#[test]
fn invalidate_forces_the_next_query_to_enumerate() {
    let clock = FakeClock::new(0);
    let backend = FakeProcessBackend::new();
    let probe = backend.clone();
    let mut shared = SharedSnapshot::new(backend, clock);
    assert!(matches!(
        shared.query(&["alpha.exe".to_string()]),
        SnapshotQuery::Enumerated(_)
    ));
    shared.invalidate();
    assert!(shared.last().is_none());
    assert_eq!(shared.next_due_ms(), None);
    assert!(matches!(
        shared.query(&["alpha.exe".to_string()]),
        SnapshotQuery::Enumerated(_)
    ));
    assert_eq!(probe.calls(), 2, "作废后必须重新枚举");
}

#[test]
fn failure_is_reported_and_not_cached() {
    let clock = FakeClock::new(0);
    let backend = FakeProcessBackend::new();
    backend.set_failing(true);
    let probe = backend.clone();
    let mut shared = SharedSnapshot::new(backend, clock.clone());
    match shared.query(&["alpha.exe".to_string()]) {
        SnapshotQuery::Failed(failure) => {
            assert!(failure.code.describe().contains("快照"));
        }
        other => panic!("失败必须显式上报：{other:?}"),
    }
    assert!(shared.last().is_none(), "失败结果不得当成可用快照");
    assert_eq!(shared.next_due_ms(), None, "失败不占用限频窗口");

    probe.set_failing(false);
    clock.advance(SNAPSHOT_MIN_INTERVAL_MS);
    assert!(shared.query(&["alpha.exe".to_string()]).snapshot().is_some());
}

#[test]
fn empty_wanted_list_still_returns_an_empty_snapshot() {
    let mut shared = SharedSnapshot::new(NoopBackend, FakeClock::new(0));
    match shared.query(&[]) {
        SnapshotQuery::Enumerated(snapshot) => assert!(snapshot.entries.is_empty()),
        other => panic!("空候选应给出空快照：{other:?}"),
    }
}

#[test]
fn basename_of_image_path_rejects_non_executables() {
    assert_eq!(
        basename_of_image_path(r"C:\Apps\Alpha.EXE"),
        Some("alpha.exe".to_string())
    );
    assert_eq!(basename_of_image_path(r"C:\Apps\readme.txt"), None);
    assert_eq!(basename_of_image_path("alpha.exe"), None);
}

#[test]
fn backend_contract_only_receives_wanted_basenames() {
    // 假后端按契约过滤：这里断言"不发全量进程信息"这条边界在测试替身上也成立。
    let backend = FakeProcessBackend::with_entries(vec![
        entry(1, r"C:\Apps\alpha.exe"),
        entry(2, r"C:\Apps\unrelated.exe"),
    ]);
    let mut backend = backend;
    let result = backend.snapshot(&["alpha.exe".to_string()]);
    match result {
        SnapshotResult::Ok(ProcessSnapshot { entries }) => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].basename, "alpha.exe");
        }
        other => panic!("应成功：{other:?}"),
    }
    assert_eq!(backend.last_wanted(), vec!["alpha.exe".to_string()]);
}

#[test]
fn access_denied_message_names_the_fix_not_just_the_code() {
    let text = TrayError::AddFailed(5).describe();
    assert!(text.contains("icacls"), "必须给出修法：{text}");
    assert!(text.contains("不是程序缺陷"), "必须排除误判：{text}");
}

#[test]
fn unknown_tray_error_code_still_names_the_code() {
    assert!(TrayError::AddFailed(1234).describe().contains("1234"));
    assert!(TrayError::SetVersionFailed(7).describe().contains("可观测"));
    assert!(TrayError::CreateWindow(6).describe().contains("6"));
    assert!(TrayError::RegisterClass(1410).describe().contains("1410"));
}

#[test]
fn icon_source_distinguishes_provided_from_fallback() {
    assert_ne!(IconSource::Provided, IconSource::SystemDefault);
}

#[test]
fn required_feature_list_covers_every_module() {
    for feature in [
        "Win32_Foundation",
        "Win32_System_Registry",
        "Win32_System_Diagnostics_ToolHelp",
        "Win32_UI_Shell",
        "Win32_UI_WindowsAndMessaging",
    ] {
        assert!(
            REQUIRED_WINDOWS_FEATURES.contains(&feature),
            "缺少 feature：{feature}"
        );
    }
    // 不得包含未经 spec 授权的图形栈扩展：本目录不画任何东西。
    for forbidden in ["Win32_Graphics_Direct3D", "Win32_Graphics_Direct2D"] {
        assert!(!REQUIRED_WINDOWS_FEATURES.contains(&forbidden));
    }
}
