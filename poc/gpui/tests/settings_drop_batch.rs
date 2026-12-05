//! F16 v1.27 拖入批处理的定向事务测试（无窗口、隔离临时配置）。
//!
//! 左栏：一条可见空槽优先，其余按显示顺序填空槽；空槽不足整批不写。
//! 右栏：整批加入当前所选槽位，空槽直接建组，已有首成员/顺序/外观保留，
//! 自动切到多程序模式；解析/重复/冲突/写盘失败整批不写。

use astradock_gpui_prototype::config::{
    ProgramMode, Settings, SlotBinding, MAX_PROGRAMS_PER_GROUP,
};
use astradock_gpui_prototype::settings::fixtures::RecordingHost;
use astradock_gpui_prototype::settings::{
    model::{ConfigSource, SettingsSession},
    DirectoryConfigSource,
};
use std::collections::BTreeMap;

fn session(slot_count: u32, bound: &[u32]) -> (tempfile::TempDir, DirectoryConfigSource, SettingsSession) {
    let directory = tempfile::tempdir().unwrap();
    let mut profile = astradock_gpui_prototype::config::MonitorProfile {
        id: "drop-batch".into(),
        enabled: true,
        slot_count,
        ..Default::default()
    };
    for slot in bound {
        profile.shortcuts.push(SlotBinding {
            id: format!("existing-{slot}"),
            slot: *slot,
            name: format!("Existing {slot}"),
            source: format!(r"C:\existing-{slot}.exe"),
            ..Default::default()
        });
    }
    let source = DirectoryConfigSource::new(directory.path(), Some("drop-batch".into()));
    source.save(&Settings { monitors: vec![profile], ..Default::default() }).unwrap();
    let session = SettingsSession::open(&source, &[], Some("drop-batch"), None);
    (directory, source, session)
}

fn saved(source: &DirectoryConfigSource) -> astradock_gpui_prototype::config::MonitorProfile {
    source.load().settings.profile("drop-batch").cloned().unwrap()
}

#[test]
fn left_batch_binds_one_program_per_empty_slot_in_display_order() {
    let (_dir, source, mut session) = session(4, &[1]);
    let mut host = RecordingHost::new();
    let order = session.display_order();
    let empties: Vec<u32> = order.iter().copied().filter(|slot| *slot != 1).collect();
    let assignments: Vec<(u32, String)> = empties
        .iter()
        .enumerate()
        .map(|(i, slot)| (*slot, format!(r"C:\dropped-{i}.exe")))
        .collect();
    session.bind_dropped_slots(&assignments, &mut host, &source).unwrap();
    let profile = saved(&source);
    assert_eq!(profile.shortcuts.len(), 4);
    for (slot, path) in &assignments {
        let binding = profile.shortcuts.iter().find(|b| b.slot == *slot).unwrap();
        assert_eq!(&binding.source, path);
        assert_eq!(binding.programs.as_ref().unwrap().len(), 1);
    }
    assert!(profile.shortcuts.iter().all(|b| b.program_mode != Some(ProgramMode::Multiple)));
}

#[test]
fn left_batch_without_enough_empty_slots_writes_nothing() {
    let (_dir, source, mut session) = session(3, &[0, 2]);
    let before = source.load().settings;
    let mut host = RecordingHost::new();
    let error = session
        .bind_dropped_slots(
            &[(1, r"C:\a.exe".into()), (2, r"C:\b.exe".into())],
            &mut host,
            &source,
        )
        .unwrap_err();
    assert!(error.contains("已有绑定"), "{error}");
    assert_eq!(source.load().settings, before);
    assert_eq!(session.profile().shortcuts, before.profile("drop-batch").unwrap().shortcuts);
}

#[test]
fn left_batch_rejects_duplicates_inside_the_same_batch() {
    let (_dir, source, mut session) = session(3, &[]);
    let before = source.load().settings;
    let mut host = RecordingHost::new();
    let error = session
        .bind_dropped_slots(
            &[(0, r"C:\same.exe".into()), (1, r"C:\same.exe".into())],
            &mut host,
            &source,
        )
        .unwrap_err();
    assert!(error.contains("重复目标"), "{error}");
    assert_eq!(source.load().settings, before);
}

/// 写盘必失败的来源：验证整批回滚，且磁盘一个字节都不变。
struct FailingSource {
    inner: DirectoryConfigSource,
    fail: std::cell::Cell<bool>,
}

impl ConfigSource for FailingSource {
    fn load(&self) -> astradock_gpui_prototype::config::LoadOutcome {
        self.inner.load()
    }

    fn save(&self, settings: &Settings) -> Result<(), String> {
        if self.fail.get() {
            return Err("磁盘不可写（测试）".into());
        }
        self.inner.save(settings)
    }

    fn location(&self) -> String {
        self.inner.location()
    }
}

#[test]
fn left_batch_rolls_back_every_slot_when_saving_fails() {
    let directory = tempfile::tempdir().unwrap();
    let inner = DirectoryConfigSource::new(directory.path(), Some("drop-batch".into()));
    let mut profile = astradock_gpui_prototype::config::MonitorProfile {
        id: "drop-batch".into(),
        enabled: true,
        slot_count: 3,
        ..Default::default()
    };
    profile.shortcuts.push(SlotBinding { slot: 0, id: "old-0".into(), name: "Old".into(), source: r"C:\old.exe".into(), ..Default::default() });
    inner.save(&Settings { monitors: vec![profile], ..Default::default() }).unwrap();
    let before = inner.load().settings;
    let source = FailingSource { inner, fail: std::cell::Cell::new(true) };
    let mut session = SettingsSession::open(&source, &[], Some("drop-batch"), None);
    let mut host = RecordingHost::new();
    let error = session
        .bind_dropped_slots(
            &[(1, r"C:\ok-1.exe".into()), (2, r"C:\ok-2.exe".into())],
            &mut host,
            &source,
        )
        .unwrap_err();
    assert!(error.contains("磁盘不可写"), "{error}");
    assert_eq!(source.inner.load().settings, before);
    assert_eq!(session.profile(), before.profile("drop-batch").unwrap().clone());
}

#[test]
fn right_batch_adds_every_source_to_the_selected_slot() {
    let (_dir, source, mut session) = session(3, &[0]);
    let mut host = RecordingHost::new();
    session
        .add_dropped_members(0, &[r"C:\b.exe".into(), r"C:\c.exe".into()], &mut host, &source)
        .unwrap();
    let profile = saved(&source);
    let binding = profile.shortcuts.iter().find(|b| b.slot == 0).unwrap();
    let members = binding.programs.as_ref().unwrap();
    assert_eq!(members.len(), 3);
    assert_eq!(members[0].source, r"C:\existing-0.exe");
    assert_eq!(members[1].source, r"C:\b.exe");
    assert_eq!(members[2].source, r"C:\c.exe");
    assert_eq!(binding.program_mode, Some(ProgramMode::Multiple));
}

#[test]
fn right_batch_on_an_empty_slot_creates_a_group() {
    let (_dir, source, mut session) = session(3, &[]);
    let mut host = RecordingHost::new();
    session
        .add_dropped_members(1, &[r"C:\first.exe".into(), r"C:\second.exe".into()], &mut host, &source)
        .unwrap();
    let profile = saved(&source);
    let binding = profile.shortcuts.iter().find(|b| b.slot == 1).unwrap();
    assert_eq!(binding.program_mode, Some(ProgramMode::Multiple));
    assert_eq!(binding.source, r"C:\first.exe");
    assert_eq!(binding.programs.as_ref().unwrap().len(), 2);
}

#[test]
fn right_batch_rejects_group_duplicates_without_writing() {
    let (_dir, source, mut session) = session(3, &[0]);
    let mut host = RecordingHost::new();
    session
        .add_dropped_members(0, &[r"C:\new.exe".into()], &mut host, &source)
        .unwrap();
    let before = source.load().settings;
    let error = session
        .add_dropped_members(0, &[r"C:\another.exe".into(), r"C:\new.exe".into()], &mut host, &source)
        .unwrap_err();
    assert!(error.contains("组内已有同一目标"), "{error}");
    assert_eq!(source.load().settings, before);
}

#[test]
fn right_batch_keeps_icon_choice_and_member_order() {
    let (_dir, source, mut session) = session(2, &[0]);
    let mut host = RecordingHost::new();
    session.set_program_mode(0, ProgramMode::Multiple).unwrap();
    session.add_member(0, r"C:\second.exe".into(), &mut host).unwrap();
    session.save_slot_bindings(&[0], &source).unwrap();
    let before = saved(&source);
    session
        .add_dropped_members(0, &[r"C:\third.exe".into()], &mut host, &source)
        .unwrap();
    let after = saved(&source);
    let before_members = before.shortcuts[0].programs.clone().unwrap();
    let after_members = after.shortcuts[0].programs.clone().unwrap();
    assert_eq!(after_members[..before_members.len()].to_vec(), before_members);
    assert_eq!(after.shortcuts[0].group_icon, before.shortcuts[0].group_icon);
}

#[test]
fn right_batch_enforces_the_group_limit_without_writing() {
    let (_dir, source, mut session) = session(2, &[0]);
    let mut host = RecordingHost::new();
    let existing: Vec<String> = (1..MAX_PROGRAMS_PER_GROUP)
        .map(|i| format!(r"C:\member-{i}.exe"))
        .collect();
    session
        .add_dropped_members(0, &existing, &mut host, &source)
        .unwrap();
    assert_eq!(
        saved(&source).shortcuts[0].programs.as_ref().unwrap().len(),
        MAX_PROGRAMS_PER_GROUP
    );
    let before = source.load().settings;
    let error = session
        .add_dropped_members(0, &[r"C:\overflow.exe".into()], &mut host, &source)
        .unwrap_err();
    assert!(error.contains("每组最多"), "{error}");
    assert_eq!(source.load().settings, before);
}

#[test]
fn left_batch_reports_resolution_failures_and_writes_nothing() {
    let (_dir, source, mut session) = session(3, &[]);
    let mut host = RecordingHost::new();
    host.fail("resolve_shortcut", "目标已损坏");
    let before = source.load().settings;
    let error = session
        .bind_dropped_slots(&[(0, r"C:\broken.exe".into())], &mut host, &source)
        .unwrap_err();
    assert!(error.contains("目标已损坏"), "{error}");
    assert_eq!(source.load().settings, before);
}

#[test]
fn batch_drop_does_not_touch_other_unsaved_drafts() {
    let (_dir, source, mut session) = session(3, &[]);
    let mut host = RecordingHost::new();
    session
        .set_param("baseSize", astradock_gpui_prototype::settings::params::ParamValue::Number(0.75))
        .unwrap();
    session
        .add_dropped_members(0, &[r"C:\a.exe".into()], &mut host, &source)
        .unwrap();
    let profile = saved(&source);
    assert!(!profile.params.contains_key("baseSize"));
    assert!(session.profile().params.contains_key("baseSize"));
    let _ = BTreeMap::<String, String>::new();
}
/// F25：同一个程序可以作为两个不同组的首成员。binding.id 必须唯一，
/// 两个组都能保存、重载并分别识别（Dock 按 binding.id 启动/查图）。
#[test]
fn the_same_program_can_lead_two_groups_with_distinct_binding_ids() {
    let (_dir, source, mut session) = session(4, &[]);
    let mut host = RecordingHost::new();
    let shared = r"C:\shared.exe";
    session.add_dropped_members(0, &[shared.to_string()], &mut host, &source).unwrap();
    session.add_dropped_members(2, &[shared.to_string()], &mut host, &source).unwrap();
    let profile = saved(&source);

    let first = profile.shortcuts.iter().find(|b| b.slot == 0).expect("group 0 missing");
    let second = profile.shortcuts.iter().find(|b| b.slot == 2).expect("group 2 missing");
    assert!(!first.id.is_empty() && !second.id.is_empty(), "both groups need a persistent id");
    assert_ne!(first.id, second.id, "two groups leading with the same program must not share a binding id");
    assert_eq!(first.programs.as_ref().unwrap()[0].source, shared);
    assert_eq!(second.programs.as_ref().unwrap()[0].source, shared);
    // 重新打开同一份配置：两个 id 仍然各自唯一且稳定。
    let reopened = SettingsSession::open(&source, &[], Some("drop-batch"), None);
    let profile = reopened.profile();
    let ids: Vec<&str> = profile
        .shortcuts
        .iter()
        .filter(|b| !b.source.trim().is_empty())
        .map(|b| b.id.as_str())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    assert!(ids.contains(&first.id.as_str()) && ids.contains(&second.id.as_str()));
}

/// 组内判重沿用 member_key_of：同一解析目标 + 参数 + 工作目录，即使来源写法
/// 不同（大小写/斜杠）也必须拒绝；不同组的同一程序不受影响（上一条已覆盖）。
#[test]
fn group_dedupe_uses_the_shared_member_key() {
    let (_dir, source, mut session) = session(3, &[0]);
    let mut host = RecordingHost::new();
    session.add_dropped_members(0, &[r"C:\Tools\App.exe".to_string()], &mut host, &source).unwrap();
    let before = source.load().settings;
    let error = session
        .add_dropped_members(0, &[r"c:/tools/APP.EXE".to_string()], &mut host, &source)
        .unwrap_err();
    assert!(error.contains("组内已有同一目标"), "{error}");
    assert_eq!(source.load().settings, before);
}
