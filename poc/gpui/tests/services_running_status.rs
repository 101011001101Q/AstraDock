//! F26 运行状态：判定优先级、限频、作废与"关闭后停止采样"。
//!
//! 后端是合成进程表：不枚举真实进程、不读用户进程路径。

use astradock_gpui_prototype::services::harness::{
    entry, entry_unreadable, FakeClock, FakeProcessBackend,
};
use astradock_gpui_prototype::services::process_snapshot::{
    is_supported_executable_path, normalize_image_path, wanted_basenames,
    SNAPSHOT_MIN_INTERVAL_MS,
};
use astradock_gpui_prototype::services::running_status::{
    DemandUpdate, GroupDemand, MemberDemand, PollOutcome, RunningStatus, RunningStatusSampler,
    SamplerCommand, SamplerEvent, TargetSpec, UnsupportedTarget,
};
use std::time::Duration;

fn member(id: &str, path: &str) -> MemberDemand {
    MemberDemand {
        member_id: id.to_string(),
        target: TargetSpec::Executable {
            image_path: path.to_string(),
        },
    }
}

fn unsupported_member(id: &str, kind: UnsupportedTarget) -> MemberDemand {
    MemberDemand {
        member_id: id.to_string(),
        target: TargetSpec::Unsupported { kind },
    }
}

fn group(monitor: &str, binding: &str, generation: u64, members: Vec<MemberDemand>) -> GroupDemand {
    GroupDemand {
        monitor_id: monitor.to_string(),
        binding_id: binding.to_string(),
        generation,
        enabled: true,
        visible: true,
        members,
    }
}

#[test]
fn path_normalization_is_case_and_separator_insensitive() {
    assert_eq!(
        normalize_image_path("c:/Apps/Alpha.EXE"),
        normalize_image_path(r"C:\apps\alpha.exe")
    );
    assert_eq!(
        normalize_image_path(r"\\?\C:\Apps\a.exe"),
        normalize_image_path(r"C:\Apps\a.exe")
    );
    assert_eq!(
        normalize_image_path(r"\\?\UNC\server\share\a.exe"),
        normalize_image_path(r"\\server\share\a.exe")
    );
    // 折叠重复分隔符与尾部反斜杠
    assert_eq!(
        normalize_image_path(r"C:\Apps\\Sub\\a.exe\"),
        normalize_image_path(r"C:\Apps\Sub\a.exe")
    );
}

#[test]
fn executable_path_support_matrix() {
    for ok in [
        r"C:\a.exe",
        r"\\server\share\a.EXE",
        r"\\?\C:\x\a.exe",
        "C:/x/a.exe",
    ] {
        assert!(is_supported_executable_path(ok), "应支持：{ok}");
    }
    for bad in [
        "",
        "a.exe",
        r"Apps\a.exe",
        r"C:\a.txt",
        r"C:\folder\",
        "https://example.com/a.exe",
        r"C:\Program Files\App\.exe",
    ] {
        assert!(!is_supported_executable_path(bad), "不应支持：{bad}");
    }
}

#[test]
fn wanted_basenames_dedup_and_skip_unsupported() {
    let wanted = wanted_basenames([
        r"C:\Apps\Alpha.exe",
        r"D:\Other\ALPHA.EXE",
        r"C:\Apps\Beta.exe",
        "relative.exe",
        "https://example.com/gamma.exe",
    ]);
    assert_eq!(wanted, vec!["alpha.exe".to_string(), "beta.exe".to_string()]);
}

#[test]
fn same_exe_in_another_directory_is_not_running() {
    let backend = FakeProcessBackend::with_entries(vec![entry(7, r"D:\Portable\alpha.exe")]);
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        backend,
        FakeClock::new(0),
    );
    service.update_demands(vec![group("m1", "b1", 1, vec![member("p1", r"C:\Apps\alpha.exe")])]);
    let outcome = service.poll();
    assert!(matches!(outcome, PollOutcome::Enumerated { groups: 1, .. }));
    assert_eq!(
        service.status("m1", "b1").map(|s| s.status),
        Some(RunningStatus::NotRunning),
        "同名不同目录不能算运行"
    );
}

#[test]
fn exact_path_is_running_and_lights_up() {
    let backend = FakeProcessBackend::with_entries(vec![entry(7, "c:/apps/Alpha.EXE")]);
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        backend,
        FakeClock::new(0),
    );
    service.update_demands(vec![group("m1", "b1", 1, vec![member("p1", r"C:\Apps\alpha.exe")])]);
    service.poll();
    let snapshot = service.status("m1", "b1").expect("应有结论");
    assert_eq!(snapshot.generation, 1);
    assert_eq!(snapshot.status, RunningStatus::Running);
    assert!(snapshot.status.lights_up());
}

#[test]
fn unreadable_candidate_is_unknown_not_not_running() {
    let backend = FakeProcessBackend::with_entries(vec![entry_unreadable(7, "alpha.exe")]);
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        backend,
        FakeClock::new(0),
    );
    service.update_demands(vec![group("m1", "b1", 1, vec![member("p1", r"C:\Apps\alpha.exe")])]);
    service.poll();
    let status = service.status("m1", "b1").unwrap().status;
    assert_eq!(status, RunningStatus::Unknown);
    assert!(!status.lights_up(), "无法确认不得点亮");
}

#[test]
fn group_status_priority_is_running_then_unknown_then_not_running() {
    let backend = FakeProcessBackend::with_entries(vec![entry(7, r"C:\Apps\alpha.exe")]);
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        backend,
        FakeClock::new(0),
    );
    service.update_demands(vec![group(
        "m1",
        "b1",
        1,
        vec![
            member("p1", r"C:\Apps\alpha.exe"),
            unsupported_member("p2", UnsupportedTarget::Url),
            member("p3", r"C:\Apps\beta.exe"),
        ],
    )]);
    service.poll();
    assert_eq!(
        service.status("m1", "b1").unwrap().status,
        RunningStatus::Running,
        "任一成员明确运行即点亮"
    );

    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        FakeProcessBackend::new(),
        FakeClock::new(0),
    );
    service.update_demands(vec![group(
        "m1",
        "b1",
        1,
        vec![
            unsupported_member("p1", UnsupportedTarget::Uwp),
            member("p2", r"C:\Apps\beta.exe"),
        ],
    )]);
    service.poll();
    assert_eq!(
        service.status("m1", "b1").unwrap().status,
        RunningStatus::Unknown,
        "有无法确认的成员就不能显示为未运行"
    );
}

#[test]
fn unsupported_only_group_needs_no_snapshot_at_all() {
    let backend = FakeProcessBackend::new();
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        backend,
        FakeClock::new(0),
    );
    service.update_demands(vec![group(
        "m1",
        "b1",
        1,
        vec![unsupported_member("p1", UnsupportedTarget::Folder)],
    )]);
    let outcome = service.poll();
    assert_eq!(outcome, PollOutcome::Idle, "没有可执行候选时不该枚举");
    assert_eq!(service.status("m1", "b1").unwrap().status, RunningStatus::Unknown);
    assert_eq!(service.next_wake_ms(), None, "没有候选就不排期");
}

#[test]
fn snapshot_is_shared_and_rate_limited_to_one_per_second() {
    let backend = FakeProcessBackend::with_entries(vec![entry(7, r"C:\Apps\alpha.exe")]);
    let clock = FakeClock::new(0);
    let backend_probe = backend.clone();
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        backend,
        clock.clone(),
    );
    service.update_demands(vec![
        group("m1", "b1", 1, vec![member("p1", r"C:\Apps\alpha.exe")]),
        group("m2", "b2", 1, vec![member("p1", r"C:\Apps\alpha.exe")]),
    ]);

    assert!(matches!(service.poll(), PollOutcome::Enumerated { groups: 2, candidates: 1 }));
    assert_eq!(backend_probe.calls(), 1, "两个绑定共享一次枚举");

    // 同一时刻再 poll：复用缓存，不再枚举。
    assert!(matches!(service.poll(), PollOutcome::Enumerated { .. }));
    assert_eq!(backend_probe.calls(), 1);

    clock.advance(SNAPSHOT_MIN_INTERVAL_MS - 1);
    assert!(matches!(service.poll(), PollOutcome::Enumerated { .. }));
    assert_eq!(backend_probe.calls(), 1, "窗口内不得重复枚举");

    clock.advance(1);
    assert!(matches!(service.poll(), PollOutcome::Enumerated { .. }));
    assert_eq!(backend_probe.calls(), 2, "满 1000ms 后允许下一次");
}

#[test]
fn changing_candidates_inside_the_window_is_rate_limited_not_forced() {
    let backend = FakeProcessBackend::new();
    let clock = FakeClock::new(0);
    let probe = backend.clone();
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        backend,
        clock.clone(),
    );
    service.update_demands(vec![group("m1", "b1", 1, vec![member("p1", r"C:\Apps\alpha.exe")])]);
    service.poll();
    assert_eq!(probe.calls(), 1);

    // 新绑定出现（候选集合变化）但在限频窗口内：必须等，不能提前枚举。
    service.update_demands(vec![
        group("m1", "b1", 1, vec![member("p1", r"C:\Apps\alpha.exe")]),
        group("m1", "b2", 1, vec![member("p2", r"C:\Apps\beta.exe")]),
    ]);
    assert_eq!(service.poll(), PollOutcome::RateLimited);
    assert_eq!(probe.calls(), 1);
    assert_eq!(service.next_wake_ms(), Some(SNAPSHOT_MIN_INTERVAL_MS));
}

#[test]
fn disabled_or_hidden_demands_stop_sampling_and_drop_results() {
    let backend = FakeProcessBackend::with_entries(vec![entry(7, r"C:\Apps\alpha.exe")]);
    let probe = backend.clone();
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        backend,
        FakeClock::new(0),
    );
    service.update_demands(vec![group("m1", "b1", 1, vec![member("p1", r"C:\Apps\alpha.exe")])]);
    service.poll();
    assert_eq!(service.status("m1", "b1").unwrap().status, RunningStatus::Running);

    let mut hidden = group("m1", "b1", 1, vec![member("p1", r"C:\Apps\alpha.exe")]);
    hidden.visible = false;
    let update = service.update_demands(vec![hidden]);
    assert_eq!(update, DemandUpdate::Applied { total: 1, purged: 1 });
    assert_eq!(service.status("m1", "b1"), None, "隐藏后旧结论必须作废");
    assert_eq!(service.poll(), PollOutcome::Idle);
    assert_eq!(service.next_wake_ms(), None, "关闭后不得安排后续采样");
    assert_eq!(probe.calls(), 1, "关闭后不得再枚举");
}

#[test]
fn generation_change_purges_only_the_changed_group() {
    let backend = FakeProcessBackend::with_entries(vec![entry(7, r"C:\Apps\alpha.exe")]);
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        backend,
        FakeClock::new(0),
    );
    service.update_demands(vec![
        group("m1", "b1", 1, vec![member("p1", r"C:\Apps\alpha.exe")]),
        group("m2", "b2", 1, vec![member("p2", r"C:\Apps\missing.exe")]),
    ]);
    service.poll();
    assert_eq!(service.status("m1", "b1").unwrap().generation, 1);

    let update = service.update_demands(vec![
        group("m1", "b1", 2, vec![member("p1", r"C:\Apps\alpha.exe")]),
        group("m2", "b2", 1, vec![member("p2", r"C:\Apps\missing.exe")]),
    ]);
    assert_eq!(update, DemandUpdate::Applied { total: 2, purged: 1 });
    assert_eq!(service.status("m1", "b1"), None, "代次变了必须作废旧结论");
    assert!(
        service.status("m2", "b2").is_some(),
        "其他屏不受影响"
    );
}

#[test]
fn member_target_change_purges_without_generation_bump() {
    let backend = FakeProcessBackend::new();
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        backend,
        FakeClock::new(0),
    );
    service.update_demands(vec![group("m1", "b1", 1, vec![member("p1", r"C:\Apps\alpha.exe")])]);
    service.poll();
    let update = service.update_demands(vec![group(
        "m1",
        "b1",
        1,
        vec![member("p1", r"C:\Apps\beta.exe")],
    )]);
    assert_eq!(update, DemandUpdate::Applied { total: 1, purged: 1 });
}

#[test]
fn snapshot_failure_marks_every_candidate_unknown() {
    let backend = FakeProcessBackend::new();
    backend.set_failing(true);
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        backend,
        FakeClock::new(0),
    );
    service.update_demands(vec![group("m1", "b1", 1, vec![member("p1", r"C:\Apps\alpha.exe")])]);
    service.poll();
    assert_eq!(
        service.status("m1", "b1").unwrap().status,
        RunningStatus::Unknown,
        "快照失败不能冒充未运行"
    );
}

#[test]
fn empty_member_group_is_plain_not_running() {
    let mut service = astradock_gpui_prototype::services::running_status::RunningStatusService::new(
        FakeProcessBackend::new(),
        FakeClock::new(0),
    );
    service.update_demands(vec![group("m1", "b1", 1, vec![])]);
    service.poll();
    assert_eq!(
        service.status("m1", "b1").unwrap().status,
        RunningStatus::NotRunning
    );
}

#[test]
fn sampler_thread_updates_and_shuts_down_cleanly() {
    let backend = FakeProcessBackend::with_entries(vec![entry(7, r"C:\Apps\alpha.exe")]);
    let mut sampler = RunningStatusSampler::start(backend, FakeClock::new(0));
    assert!(sampler.is_running());

    assert!(sampler.send(SamplerCommand::Update(vec![group(
        "m1",
        "b1",
        1,
        vec![member("p1", r"C:\Apps\alpha.exe")]
    )])));
    let update = sampler.recv_timeout(Duration::from_secs(2)).expect("应回传需求结果");
    assert!(matches!(
        update,
        SamplerEvent::Demands(DemandUpdate::Applied { total: 1, .. })
    ));

    assert!(sampler.send(SamplerCommand::Poll));
    let polled = sampler.recv_timeout(Duration::from_secs(2)).expect("应回传采样结果");
    assert!(matches!(
        polled,
        SamplerEvent::Polled { outcome: PollOutcome::Enumerated { .. }, statuses }
        if statuses.get(&("m1".into(), "b1".into())).is_some_and(|entry|
            entry.status == RunningStatus::Running && entry.generation == 1)
    ));

    sampler.shutdown();
    assert!(!sampler.is_running(), "shutdown 后线程必须结束");
    // 幂等：再次 shutdown 不 panic。
    sampler.shutdown();
}
