//! F04 既有快捷方式目标回填：后台只产出补丁，主线程在共享 store 上复核发布。
//! 临时目录合成配置 + 现场写入的 .lnk 夹具；绝不读写真实用户配置、不启动程序。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use astradock_gpui_prototype::app_state::{backfill, AppState, EditKind};
use astradock_gpui_prototype::config::{
    binding_id_for, settings_path, synthetic_member_id, AppKind, SlotBinding,
};
use astradock_gpui_prototype::services::job::JobPoll;
use astradock_gpui_prototype::services::shortcut_runtime::{self, backfill_startup, BackfillLog};

const EXE: &str = "C:/Windows/System32/notepad.exe";
const ICON: &str = "C:/Icons/custom.png";

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "astradock-backfill-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_fixture_lnk(lnk: &Path, target: &str, args: &str, cwd: &str) {
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let owned = hr.is_ok();
    assert!(owned || hr.0 as u32 == 0x8001_0106, "COM 初始化失败");
    {
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.unwrap();
        let w = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
        unsafe { link.SetPath(PCWSTR(w(target).as_ptr())) }.unwrap();
        if !args.is_empty() {
            unsafe { link.SetArguments(PCWSTR(w(args).as_ptr())) }.unwrap();
        }
        if !cwd.is_empty() {
            unsafe { link.SetWorkingDirectory(PCWSTR(w(cwd).as_ptr())) }.unwrap();
        }
        let file: IPersistFile = link.cast().unwrap();
        unsafe { file.Save(PCWSTR(w(&lnk.display().to_string()).as_ptr()), true) }.unwrap();
    }
    if owned {
        unsafe { CoUninitialize() };
    }
}

fn seed(dir: &Path, shortcuts: serde_json::Value) {
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "schemaVersion": 4,
        "monitors": [{ "id": "MON-A", "enabled": true, "slotCount": 12, "shortcuts": shortcuts,
            "layout": { "anchor": { "x": 0.5, "y": 1.0 } }, "params": {} }]
    }))
    .unwrap();
    std::fs::write(settings_path(dir), text).unwrap();
}

fn legacy_binding(id: &str, slot: u32, source: &str, name: &str) -> serde_json::Value {
    serde_json::json!({ "id": id, "slot": slot, "name": name, "source": source, "kind": "lnk",
        "userIconOverride": ICON, "legacyNote": "keep-me",
        "groupIcon": { "mode": "all", "futureIconKey": 7 } })
}

fn exe_target() -> AppKind {
    AppKind::Exe {
        target: EXE.into(),
        args: vec!["--flag".into(), "two words".into()],
        cwd: Some("C:/Work dir".into()),
    }
}

fn fake_member(source: &str) -> astradock_gpui_prototype::config::ProgramMember {
    astradock_gpui_prototype::config::ProgramMember {
        member_id: synthetic_member_id(source),
        source: source.into(),
        kind: "lnk".into(),
        resolved_target: Some(exe_target()),
        ..Default::default()
    }
}

fn collect_legacy_targets(
    dir: &Path,
    resolve: impl FnMut(&str) -> Result<astradock_gpui_prototype::config::ProgramMember, String>,
) -> BackfillLog {
    let state = AppState::open(dir, Some("MON-A".into()));
    shortcut_runtime::collect_legacy_targets(backfill::pending_targets(state.snapshot()), resolve)
}

fn binding_at(state: &AppState, slot: u32) -> SlotBinding {
    state
        .snapshot()
        .profile("MON-A")
        .unwrap()
        .shortcuts
        .iter()
        .find(|b| b.slot == slot)
        .unwrap()
        .clone()
}

fn backfill_shared_state(dir: &Path, state: &mut AppState, calls: Arc<AtomicUsize>) {
    let source_for_resolve = state.snapshot().profile("MON-A").unwrap().shortcuts[0]
        .source
        .clone();
    let log = collect_legacy_targets(dir, |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(fake_member(&source_for_resolve))
    });
    let report = state.apply_target_patches(&log.patches).unwrap();
    assert_eq!(report, 1);
}

#[test]
fn repeated_startup_converts_once_and_preserves_identity_metadata() {
    let dir = scratch("idempotent");
    let lnk = dir.join("app.lnk");
    let source = lnk.display().to_string();
    write_fixture_lnk(&lnk, EXE, "--flag \"two words\"", "C:/Work dir");
    seed(
        &dir,
        serde_json::json!([legacy_binding(
            &binding_id_for(&source),
            0,
            &source,
            "自定义名称"
        )]),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let mut state = AppState::open(&dir, Some("MON-A".into()));
    backfill_shared_state(&dir, &mut state, calls.clone());
    let binding = binding_at(&state, 0);
    assert_eq!(binding.id, binding_id_for(&source));
    assert_eq!(binding.name, "自定义名称");
    assert_eq!(binding.slot, 0);
    assert_eq!(binding.user_icon_override.as_deref(), Some(ICON));
    assert_eq!(
        binding.unknown.get("legacyNote"),
        Some(&serde_json::json!("keep-me"))
    );
    let target = binding.resolved_target.clone().expect("真实目标已保存");
    let members = binding.programs.as_ref().unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].member_id, synthetic_member_id(&source));
    assert_eq!(members[0].resolved_target.as_ref(), Some(&target));
    let saved = binding.clone();
    // 第二次启动：已解析项不得重复解析，磁盘内容也不变。
    let mut again = AppState::open(&dir, Some("MON-A".into()));
    let log = collect_legacy_targets(&dir, |_| -> Result<_, String> {
        panic!("不应重复解析")
    });
    assert!(log.patches.is_empty());
    assert_eq!(again.apply_target_patches(&log.patches).unwrap(), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(binding_at(&again, 0), saved);
    std::fs::remove_file(&lnk).unwrap();
    let mut again = AppState::open(&dir, Some("MON-A".into()));
    let log = collect_legacy_targets(&dir, |_| -> Result<_, String> {
        panic!("原件删除后不应解析")
    });
    assert_eq!(again.apply_target_patches(&log.patches).unwrap(), 0);
    assert_eq!(binding_at(&again, 0), saved, "应用不依赖原 .lnk 存活");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dead_link_keeps_old_data_and_successful_items_are_saved_together() {
    let dir = scratch("dead-link");
    let dead = dir.join("dead.lnk");
    let dead_source = dead.display().to_string();
    write_fixture_lnk(&dead, "C:/definitely/missing/app.exe", "", "");
    let live = dir.join("live.lnk");
    let live_source = live.display().to_string();
    write_fixture_lnk(&live, EXE, "", "");
    seed(
        &dir,
        serde_json::json!([
            legacy_binding(&binding_id_for(&dead_source), 0, &dead_source, "失效"),
            legacy_binding(&binding_id_for(&live_source), 1, &live_source, "可用")
        ]),
    );
    let dead_before = binding_at(&AppState::open(&dir, Some("MON-A".into())), 0);
    let log = collect_legacy_targets(&dir, |source| {
        if source == dead_source {
            Err("快捷方式指向的目标已不存在".into())
        } else {
            Ok(fake_member(source))
        }
    });
    let mut state = AppState::open(&dir, Some("MON-A".into()));
    let report = state.apply_target_patches(&log.patches).unwrap();
    assert_eq!(report, 1);
    assert_eq!(log.failed.len(), 1);
    assert_eq!(binding_at(&state, 0), dead_before);
    assert!(binding_at(&state, 1).resolved_target.is_some());
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn custom_member_ids_and_missing_second_member_are_preserved() {
    let dir = scratch("custom-members");
    let lnk = dir.join("app.lnk");
    let source = lnk.display().to_string();
    write_fixture_lnk(&lnk, EXE, "--multi", "");
    let second_source = "C:/Apps/second.exe";
    let seeded: astradock_gpui_prototype::config::Settings = serde_json::from_value(serde_json::json!({
        "schemaVersion": 4, "monitors": [{ "id": "MON-A", "enabled": true, "slotCount": 12,
        "shortcuts": [{ "id": "stable-multi", "slot": 2, "name": "组", "source": source,
            "kind": "lnk", "programMode": "multiple",
            "programs": [
                { "memberId": "custom-first", "name": "首", "source": source, "kind": "lnk", "memberNote": "keep" },
                { "memberId": "custom-second", "name": "次", "source": second_source, "kind": "exe" }
            ] }],
        "layout": { "anchor": { "x": 0.5, "y": 1.0 } }, "params": {} }]
    })).unwrap();
    std::fs::write(
        settings_path(&dir),
        astradock_gpui_prototype::config::to_pretty(&seeded),
    )
    .unwrap();
    let log = collect_legacy_targets(&dir, |source| {
        let mut member = fake_member(source);
        member.member_id = "resolver-synthetic-id".into();
        if source == second_source {
            member.resolved_target = Some(AppKind::Exe {
                target: second_source.into(),
                args: vec![],
                cwd: None,
            });
        }
        Ok(member)
    });
    assert_eq!(log.patches.len(), 2);
    assert_eq!(log.patches[0].request.binding_id, "stable-multi");
    let mut state = AppState::open(&dir, Some("MON-A".into()));
    // 与产品入口一致：补丁在共享 store 上复核并真实 publish。
    let report = state.apply_target_patches(&log.patches).unwrap();
    assert_eq!(report, 2);
    let binding = binding_at(&state, 2);
    let members = binding.programs.as_ref().unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].member_id, "custom-first");
    assert_eq!(members[1].member_id, "custom-second");
    assert_eq!(
        members[0].unknown.get("memberNote"),
        Some(&serde_json::json!("keep"))
    );
    assert_eq!(
        members[0].resolved_target.as_ref(),
        binding.resolved_target.as_ref()
    );
    assert_eq!(
        members[1]
            .resolved_target
            .as_ref()
            .and_then(AppKind::primary_path)
            .unwrap(),
        Path::new(second_source)
    );
    assert_eq!(binding.id, "stable-multi");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn no_programs_old_projection_gets_one_stable_member() {
    let dir = scratch("no-programs");
    let lnk = dir.join("app.lnk");
    let source = lnk.display().to_string();
    write_fixture_lnk(&lnk, EXE, "", "");
    seed(
        &dir,
        serde_json::json!([legacy_binding("legacy-no-programs", 3, &source, "旧绑定")]),
    );
    let mut state = AppState::open(&dir, Some("MON-A".into()));
    let log = collect_legacy_targets(&dir, |source| Ok(fake_member(source)));
    assert_eq!(log.patches.len(), 1);
    assert_eq!(
        log.patches[0].request.member_id,
        synthetic_member_id(&source)
    );
    state.apply_target_patches(&log.patches).unwrap();
    let binding = binding_at(&state, 3);
    assert_eq!(binding.programs.as_ref().unwrap().len(), 1);
    assert_eq!(
        binding.programs.as_ref().unwrap()[0].member_id,
        synthetic_member_id(&source)
    );
    assert!(binding.resolved_target.is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_source_swap_never_writes_target_of_source_a() {
    let dir = scratch("source-swap");
    let lnk_a = dir.join("a.lnk");
    let source_a = lnk_a.display().to_string();
    write_fixture_lnk(&lnk_a, EXE, "--a", "");
    let source_b = "C:/Windows/System32/cmd.exe";
    seed(
        &dir,
        serde_json::json!([legacy_binding("stable-swap", 0, &source_a, "A")]),
    );
    let log = collect_legacy_targets(&dir, |source| Ok(fake_member(source)));
    assert_eq!(log.patches.len(), 1);
    let mut state = AppState::open(&dir, Some("MON-A".into()));
    // 补丁生成后，设置窗把来源换成 B 并真实 publish。
    // 模拟别的窗口已经把来源换成 B 并落盘，而本实例 store 还停在 A 的快照。
    let stale = state.snapshot().as_ref().clone();
    let mut current = stale.clone();
    {
        let b = &mut current.monitors[0].shortcuts[0];
        b.source = source_b.into();
        b.id = binding_id_for(source_b);
        b.kind = "exe".into();
    }
    std::fs::write(
        settings_path(&dir),
        astradock_gpui_prototype::config::to_pretty(&current),
    )
    .unwrap();
    // 背景补丁基于旧来源 A 生成；当前磁盘已是 B，三方合并必须拒绝。
    let outcome = state.apply_target_patches(&log.patches);
    assert_eq!(outcome.unwrap_err().kind, EditKind::Conflict);
    let final_binding = binding_at(&AppState::open(&dir, Some("MON-A".into())), 0);
    assert_eq!(final_binding.source, source_b);
    assert!(final_binding.resolved_target.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn production_startup_job_returns_patches_without_writing_config() {
    let dir = scratch("startup-wiring");
    let lnk = dir.join("app.lnk");
    let source = lnk.display().to_string();
    write_fixture_lnk(&lnk, EXE, "", "");
    // Existing schema-4 files can omit layout defaults and the member projection.
    std::fs::write(
        settings_path(&dir),
        serde_json::json!({
            "schemaVersion": 4,
            "monitors": [{"id":"MON-A", "enabled":true, "slotCount":12,
                "shortcuts":[{"id":"startup-id","slot":0,"name":"X","source":source,"kind":"lnk"}]}]
        })
        .to_string(),
    )
    .unwrap();
    let before = std::fs::read(settings_path(&dir)).unwrap();
    let mut state = AppState::open(&dir, Some("MON-A".into()));
    let mut job = backfill_startup(state.snapshot()).unwrap();
    job.wait();
    let log = match job.poll() {
        JobPoll::Item(log) => log,
        other => panic!("未拿到补丁：{other:?}"),
    };
    assert_eq!(log.patches.len(), 1);
    assert_eq!(log.patches[0].request.binding_id, "startup-id");
    assert_eq!(
        std::fs::read(settings_path(&dir)).unwrap(),
        before,
        "后台任务不得写配置"
    );
    state.apply_target_patches(&log.patches).unwrap();
    assert!(
        binding_at(&state, 0).resolved_target.is_some(),
        "共享 store 发布后可见"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn apply_patches_preserves_arbitrary_member_ids_and_does_not_normalize_old_values() {
    // 直接反序列化，绕开 config::parse 的归一化，确保断言针对纯补丁函数。
    let settings: astradock_gpui_prototype::config::Settings = serde_json::from_value(serde_json::json!({
        "schemaVersion": 4, "monitors": [{ "id": "M", "enabled": true, "slotCount": 12,
        "shortcuts": [{ "id": "b", "slot": 0, "name": "N", "source": "S", "kind": "custom-kind",
            "weirdField": 42, "programs": [{ "memberId": "arbitrary/custom", "name": "A", "source": "S", "kind": "weird", "x": 1 }] }],
        "layout": { "anchor": { "x": 0.5, "y": 1.0 } }, "params": {} }]
    })).unwrap();
    let original = settings.clone();
    let (patched, report) = backfill::apply_patches(
        &settings,
        &[backfill::TargetPatch {
            request: backfill::TargetRequest {
                monitor_id: "M".into(),
                binding_id: "b".into(),
                source: "S".into(),
                member_id: "arbitrary/custom".into(),
            },
            target: exe_target(),
        }],
    );
    assert_eq!(report, 1);
    let b = &patched.monitors[0].shortcuts[0];
    assert_eq!(b.kind, "custom-kind", "纯补丁不归一化既有字段");
    assert_eq!(b.unknown.get("weirdField"), Some(&serde_json::json!(42)));
    assert_eq!(
        b.programs.as_ref().unwrap()[0].member_id,
        "arbitrary/custom"
    );
    assert_eq!(b.programs.as_ref().unwrap()[0].kind, "weird");
    assert_eq!(
        b.programs.as_ref().unwrap()[0].unknown.get("x"),
        Some(&serde_json::json!(1))
    );
    let mut restored = patched.clone();
    for p in &mut restored.monitors {
        for s in &mut p.shortcuts {
            s.resolved_target = None;
            s.programs.as_mut().unwrap()[0].resolved_target = None;
        }
    }
    assert_eq!(restored, original, "回填只加真实目标");
}
