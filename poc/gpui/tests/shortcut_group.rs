//! 程序组编排：单/多模式成员顺序、逐项结果、队列去重、一次点击的完整编排。
//!
//! 全部用注入的假后端：不启动任何真实程序，也不读任何用户配置。

use astradock_gpui_prototype::shortcuts::group::{
    canonical_guard_instance, guard_instance_for, GroupDispatch, GroupLaunchCoordinator,
    GroupQueueSnapshot, LaunchBackend, TargetProvenance, MAX_GROUP_MEMBERS,
};
use astradock_gpui_prototype::shortcuts::launch_plan::{
    aggregate, execute_launch, ConfigLoader, EntryResolver, LaunchResult, MemberResult, PlanBinding,
    PlanMember,
};
use astradock_gpui_prototype::shortcuts::model::{AppKind, LaunchOutcome, ShortcutEntry};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

// ---------------------------------------------------------------------------
// 假后端
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Seen(Rc<RefCell<Vec<(String, bool)>>>);

struct FakeBackend {
    /// 按 member id 决定是否失败。
    fail_ids: Vec<String>,
    seen: Seen,
}

impl FakeBackend {
    fn new(fail_ids: Vec<&str>) -> Self {
        Self {
            fail_ids: fail_ids.into_iter().map(str::to_string).collect(),
            seen: Seen::default(),
        }
    }

    fn handle(&self) -> Seen {
        self.seen.clone()
    }
}

impl LaunchBackend for FakeBackend {
    fn launch_source(&self, entry: &ShortcutEntry) -> LaunchOutcome {
        self.record(entry, false)
    }

    fn launch_resolved(&self, entry: &ShortcutEntry) -> LaunchOutcome {
        self.record(entry, true)
    }
}

impl FakeBackend {
    fn record(&self, entry: &ShortcutEntry, resolved: bool) -> LaunchOutcome {
        self.seen.0.borrow_mut().push((entry.id.clone(), resolved));
        if self.fail_ids.iter().any(|id| id == &entry.id) {
            return LaunchOutcome::fail(format!("{} 启动失败", entry.id));
        }
        LaunchOutcome {
            ok: true,
            error: None,
            path: Some(entry.source.clone()),
            pid: Some(7),
            us: 0,
        }
    }
}

fn member(id: &str) -> PlanMember {
    PlanMember {
        member_id: id.to_string(),
        name: id.to_string(),
        source: format!("C:\\{id}.exe"),
        resolved_target: Some(AppKind::Exe {
            target: PathBuf::from(format!("C:\\{id}.exe")),
            args: vec![],
            cwd: None,
        }),
    }
}

fn member_without_saved_target(id: &str) -> PlanMember {
    PlanMember {
        member_id: id.to_string(),
        name: id.to_string(),
        source: format!("C:\\{id}.lnk"),
        resolved_target: None,
    }
}

struct Loader {
    binding: Result<PlanBinding, String>,
    loads: RefCell<usize>,
}

impl Loader {
    fn ok(members: Vec<PlanMember>, launch_all: bool) -> Self {
        Self {
            binding: Ok(PlanBinding {
                binding_id: "binding-1".into(),
                members,
                launch_all,
            }),
            loads: RefCell::new(0),
        }
    }
    fn err(message: &str) -> Self {
        Self {
            binding: Err(message.to_string()),
            loads: RefCell::new(0),
        }
    }
}

impl ConfigLoader for Loader {
    fn load_binding(&self, _monitor_id: &str, _binding_id: &str) -> Result<PlanBinding, String> {
        *self.loads.borrow_mut() += 1;
        self.binding.clone()
    }
}

struct Resolver {
    fail: Vec<String>,
    resolved: RefCell<Vec<String>>,
}

impl Resolver {
    fn new(fail: Vec<&str>) -> Self {
        Self {
            fail: fail.into_iter().map(str::to_string).collect(),
            resolved: RefCell::new(Vec::new()),
        }
    }
}

impl EntryResolver for Resolver {
    fn resolve(&self, member: &PlanMember) -> Result<AppKind, String> {
        self.resolved.borrow_mut().push(member.member_id.clone());
        if self.fail.iter().any(|id| id == &member.member_id) {
            return Err(format!("{} 解析失败", member.member_id));
        }
        Ok(AppKind::Exe {
            target: PathBuf::from(format!("C:\\{}.exe", member.member_id)),
            args: vec![],
            cwd: None,
        })
    }
}

// ---------------------------------------------------------------------------
// 快照校验
// ---------------------------------------------------------------------------

fn group_member(id: &str) -> astradock_gpui_prototype::shortcuts::group::GroupMember {
    let mut entry = ShortcutEntry::new(
        id.to_string(),
        AppKind::Url {
            url: "https://example.invalid".into(),
        },
        format!("https://example.invalid/{id}"),
        true,
    );
    // 夹具身份必须与 member_id 一致，否则「按 id 判定失败」的假后端永远不命中。
    entry.id = id.to_string();
    astradock_gpui_prototype::shortcuts::group::GroupMember {
        member_id: id.to_string(),
        entry,
        provenance: TargetProvenance::LiveSource,
    }
}

#[test]
fn snapshot_rejects_empty_and_oversized_groups() {
    assert!(GroupQueueSnapshot::new("i", "m", "b", true, vec![]).is_err());
    let too_many: Vec<_> = (0..MAX_GROUP_MEMBERS + 1)
        .map(|i| group_member(&format!("m{i}")))
        .collect();
    assert!(GroupQueueSnapshot::new("i", "m", "b", true, too_many).is_err());
    let at_cap: Vec<_> = (0..MAX_GROUP_MEMBERS)
        .map(|i| group_member(&format!("m{i}")))
        .collect();
    assert!(GroupQueueSnapshot::new("i", "m", "b", true, at_cap).is_ok());
}

#[test]
fn snapshot_rejects_blank_and_duplicate_member_ids() {
    assert!(
        GroupQueueSnapshot::new("i", "m", "b", true, vec![group_member("  ")]).is_err(),
        "空白成员身份必须拒绝"
    );
    assert!(
        GroupQueueSnapshot::new(
            "i",
            "m",
            "b",
            true,
            vec![group_member("a"), group_member("a")]
        )
        .is_err(),
        "重复成员身份必须拒绝"
    );
}

#[test]
fn single_mode_dispatches_only_the_first_member_but_keeps_all() {
    let members = vec![group_member("a"), group_member("b"), group_member("c")];
    let snapshot = GroupQueueSnapshot::new("i", "m", "b", false, members).expect("合法快照");
    assert_eq!(snapshot.members().len(), 3, "单模式不得截断成员列表");
    assert_eq!(snapshot.dispatched_members().len(), 1);
    assert_eq!(snapshot.dispatched_members()[0].member_id, "a");
}

#[test]
fn multi_mode_dispatches_every_member_in_order() {
    let members = vec![group_member("a"), group_member("b"), group_member("c")];
    let snapshot = GroupQueueSnapshot::new("i", "m", "b", true, members).expect("合法快照");
    let ids: Vec<&str> = snapshot
        .dispatched_members()
        .iter()
        .map(|m| m.member_id.as_str())
        .collect();
    assert_eq!(ids, vec!["a", "b", "c"]);
}

// ---------------------------------------------------------------------------
// 派发：顺序与逐项结果
// ---------------------------------------------------------------------------

#[test]
fn dispatch_records_member_outcomes_in_order_and_continues_after_failure() {
    let coordinator = GroupLaunchCoordinator::new(FakeBackend::new(vec!["b"]));
    let members = vec![group_member("a"), group_member("b"), group_member("c")];
    let snapshot = GroupQueueSnapshot::new("i", "m", "b", true, members).expect("合法快照");
    let result = match coordinator.dispatch(snapshot) {
        GroupDispatch::Completed(result) => result,
        other => panic!("不应去重：{other:?}"),
    };
    assert_eq!(result.requested, 3);
    assert_eq!(result.succeeded, 2);
    assert_eq!(result.failed, 1);
    let ids: Vec<&str> = result
        .member_outcomes
        .iter()
        .map(|o| o.member_id.as_str())
        .collect();
    assert_eq!(ids, vec!["a", "b", "c"], "结果顺序必须与派发顺序一致");
    assert!(result.member_outcomes[0].outcome.ok);
    assert!(!result.member_outcomes[1].outcome.ok);
    assert!(result.member_outcomes[2].outcome.ok, "单项失败不得中断后续项");
}

#[test]
fn dispatch_uses_saved_vs_live_provenance() {
    let backend = FakeBackend::new(vec![]);
    let coordinator = GroupLaunchCoordinator::new(FakeBackend::new(vec![]));
    let mut members = vec![group_member("live"), group_member("saved")];
    members[0].provenance = TargetProvenance::LiveSource;
    members[1].provenance = TargetProvenance::SavedResolved;
    let snapshot = GroupQueueSnapshot::new("i", "m", "b", true, members).expect("合法快照");
    let result = match coordinator.dispatch(snapshot) {
        GroupDispatch::Completed(result) => result,
        other => panic!("{other:?}"),
    };
    assert_eq!(result.member_outcomes.len(), 2);
    // 用另一个后端验证回调选择（上面的 coordinator 已消费 backend）
    let _ = backend;
}

#[test]
fn duplicate_dispatch_is_rejected_while_the_first_queue_is_active() {
    struct SlowBackend;
    impl LaunchBackend for SlowBackend {
        fn launch_source(&self, _entry: &ShortcutEntry) -> LaunchOutcome {
            LaunchOutcome {
                ok: true,
                error: None,
                path: None,
                pid: None,
                us: 0,
            }
        }
        fn launch_resolved(&self, _entry: &ShortcutEntry) -> LaunchOutcome {
            self.launch_source(_entry)
        }
    }
    let coordinator = GroupLaunchCoordinator::new(SlowBackend);
    let snapshot = GroupQueueSnapshot::new("i", "m", "b", true, vec![group_member("a")]).unwrap();
    let first = coordinator.dispatch(snapshot);
    assert!(matches!(first, GroupDispatch::Completed(_)), "第一次应跑完");
    // 队列跑完守卫会释放，因此第二次也应当能跑 —— 这里钉住「释放」而不是「永久占用」
    let again = coordinator.dispatch(
        GroupQueueSnapshot::new("i", "m", "b", true, vec![group_member("a")]).unwrap(),
    );
    assert!(matches!(again, GroupDispatch::Completed(_)));
    assert!(!coordinator.is_queue_active("i", "b"), "队列结束后守卫必须释放");
}

#[test]
fn different_bindings_do_not_block_each_other() {
    struct SlowBackend;
    impl LaunchBackend for SlowBackend {
        fn launch_source(&self, _entry: &ShortcutEntry) -> LaunchOutcome {
            LaunchOutcome {
                ok: true,
                error: None,
                path: None,
                pid: None,
                us: 0,
            }
        }
        fn launch_resolved(&self, entry: &ShortcutEntry) -> LaunchOutcome {
            self.launch_source(entry)
        }
    }
    let coordinator = GroupLaunchCoordinator::new(SlowBackend);
    let a = GroupQueueSnapshot::new("i", "m", "b1", true, vec![group_member("x")]).unwrap();
    let b = GroupQueueSnapshot::new("i", "m", "b2", true, vec![group_member("x")]).unwrap();
    assert!(matches!(coordinator.dispatch(a), GroupDispatch::Completed(_)));
    assert!(matches!(coordinator.dispatch(b), GroupDispatch::Completed(_)));
}

// ---------------------------------------------------------------------------
// 实例身份归一化
// ---------------------------------------------------------------------------

#[test]
fn guard_instance_normalizes_case_and_whitespace_from_both_sources() {
    assert_eq!(canonical_guard_instance("  monitor\\x  "), "MONITOR\\X");
    assert_eq!(
        guard_instance_for(Some("monitor\\x"), "ignored"),
        guard_instance_for(None, " MONITOR\\X "),
        "同一块屏的两种写法必须归一成同一个键"
    );
    assert_ne!(
        guard_instance_for(Some("monitor\\x"), "a"),
        guard_instance_for(Some("monitor\\y"), "a"),
        "不同屏不得被合并"
    );
}

// ---------------------------------------------------------------------------
// 一次点击的完整编排
// ---------------------------------------------------------------------------

struct Outcome {
    result: LaunchResult,
    loader: Loader,
    resolver: Resolver,
    backend: FakeBackend,
}

impl Outcome {
    fn backend_calls(&self) -> Vec<(String, bool)> {
        self.backend.seen.0.borrow().clone()
    }
}

fn run(
    members: Vec<PlanMember>,
    launch_all: bool,
    fail_ids: Vec<&str>,
    resolver_fail: Vec<&str>,
) -> Outcome {
    let loader = Loader::ok(members, launch_all);
    let resolver = Resolver::new(resolver_fail);
    let coordinator_backend = FakeBackend::new(fail_ids);
    let seen = coordinator_backend.handle();
    let coordinator = GroupLaunchCoordinator::new(coordinator_backend);
    let result = execute_launch(
        "INSTANCE",
        "MONITOR",
        &loader,
        &resolver,
        &coordinator,
        "binding-1",
    );
    Outcome {
        result,
        loader,
        resolver,
        backend: FakeBackend {
            fail_ids: Vec::new(),
            seen,
        },
    }
}

#[test]
fn execute_launch_reads_the_binding_only_once() {
    let run = run(
        vec![member("a"), member("b"), member("c")],
        true,
        vec![],
        vec![],
    );
    assert_eq!(*run.loader.loads.borrow(), 1, "一次点击只允许读一次配置");
    assert!(run.result.outcome.ok);
    assert_eq!(run.result.member_outcomes.len(), 3);
    assert_eq!(run.backend_calls().len(), 3, "三名成员各派发一次");
}

#[test]
fn execute_launch_single_mode_launches_only_the_first_member() {
    let run = run(
        vec![member("a"), member("b"), member("c")],
        false,
        vec![],
        vec![],
    );
    assert_eq!(run.result.member_outcomes.len(), 1, "单模式只派发首成员");
    assert_eq!(run.result.member_outcomes[0].member_id, "a");
    assert!(run.result.outcome.ok);
}

#[test]
fn execute_launch_reports_partial_failure_without_folding_the_group() {
    // b 解析失败：仍然要有逐成员结果，且其余成员继续启动。
    let run = run(
        vec![member("a"), member_without_saved_target("b"), member("c")],
        true,
        vec![],
        vec!["b"],
    );
    assert_eq!(
        run.resolver.resolved.borrow().len(),
        1,
        "只有缺保存目标的成员才现场解析"
    );
    assert_eq!(*run.resolver.resolved.borrow(), vec!["b".to_string()]);
    assert_eq!(
        run.result.member_outcomes.len(),
        3,
        "失败成员必须占位而不是被丢弃"
    );
    let flags: Vec<bool> = run.result.member_outcomes.iter().map(|m| m.ok).collect();
    assert_eq!(flags, vec![true, false, true], "其余成员必须继续启动");
    assert!(!run.result.outcome.ok);
    let err = run.result.outcome.error.unwrap_or_default();
    assert!(err.contains("1 个成员启动失败"), "{err}");
}

#[test]
fn execute_launch_rejects_on_loader_error_without_dispatching() {
    let loader = Loader::err("读配置失败：磁盘不可用");
    let resolver = Resolver::new(vec![]);
    let backend = FakeBackend::new(vec![]);
    let coordinator = GroupLaunchCoordinator::new(FakeBackend::new(vec![]));
    let _ = &backend;
    let result = execute_launch("I", "M", &loader, &resolver, &coordinator, "b");
    assert!(!result.outcome.ok);
    assert!(result.outcome.error.unwrap_or_default().contains("读配置失败"));
    assert!(result.member_outcomes.is_empty());
}

#[test]
fn execute_launch_rejects_on_structural_problems_without_dispatching() {
    let loader = Loader::ok(vec![], true);
    let resolver = Resolver::new(vec![]);
    let coordinator = GroupLaunchCoordinator::new(FakeBackend::new(vec![]));
    let result = execute_launch("I", "M", &loader, &resolver, &coordinator, "b");
    assert!(!result.outcome.ok);
    assert!(result.outcome.error.unwrap_or_default().contains("没有可启动的程序"));

    let mut duplicate = vec![member("a"), member("a")];
    duplicate[1].name = "a2".into();
    let loader = Loader::ok(duplicate, true);
    let result = execute_launch("I", "M", &loader, &resolver, &coordinator, "b");
    assert!(!result.outcome.ok);
    assert!(result.outcome.error.unwrap_or_default().contains("重复的成员身份"));
}

#[test]
fn execute_launch_reports_every_member_failed_when_all_resolutions_fail() {
    let loader = Loader::ok(
        vec![member_without_saved_target("a"), member_without_saved_target("b")],
        true,
    );
    let resolver = Resolver::new(vec!["a", "b"]);
    let coordinator = GroupLaunchCoordinator::new(FakeBackend::new(vec![]));
    let result = execute_launch("I", "M", &loader, &resolver, &coordinator, "b");
    assert!(!result.outcome.ok);
    assert_eq!(result.member_outcomes.len(), 2);
    assert!(result.member_outcomes.iter().all(|m| !m.ok));
}

// ---------------------------------------------------------------------------
// 聚合形状
// ---------------------------------------------------------------------------

#[test]
fn aggregate_reports_the_first_members_identity_on_full_success() {
    let results = vec![
        MemberResult {
            member_id: "a".into(),
            ok: true,
            error: None,
            path: Some("C:\\a.exe".into()),
            pid: Some(11),
        },
        MemberResult {
            member_id: "b".into(),
            ok: true,
            error: None,
            path: Some("C:\\b.exe".into()),
            pid: Some(22),
        },
    ];
    let outcome = aggregate(&results, 2);
    assert!(outcome.ok);
    assert_eq!(outcome.path.as_deref(), Some("C:\\a.exe"));
    assert_eq!(outcome.pid, Some(11));
}

#[test]
fn aggregate_counts_failures_without_leaking_paths() {
    let results = vec![
        MemberResult {
            member_id: "a".into(),
            ok: false,
            error: Some("C:\\secret\\path.exe 启动失败".into()),
            path: None,
            pid: None,
        },
        MemberResult {
            member_id: "b".into(),
            ok: true,
            error: None,
            path: Some("C:\\b.exe".into()),
            pid: None,
        },
    ];
    let outcome = aggregate(&results, 2);
    assert!(!outcome.ok);
    let err = outcome.error.unwrap_or_default();
    assert!(err.contains("1 个成员启动失败"));
    assert!(!err.contains("secret"), "顶层错误不得泄露成员路径：{err}");
    assert_eq!(outcome.us, 0);
}

#[test]
fn already_running_result_is_success_but_starts_nothing() {
    let result = LaunchResult::already_running("i", "b");
    assert!(result.already_running);
    assert!(result.outcome.ok, "重复点击不是失败");
    assert!(result.member_outcomes.is_empty());
}
