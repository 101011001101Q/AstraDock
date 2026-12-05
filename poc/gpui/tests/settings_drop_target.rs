//! F16：设置窗口拖入的落点判定与原子绑定事务（无窗口、隔离配置）。

use std::path::PathBuf;
use std::sync::Arc;

use astradock_gpui_prototype::config::{
    LoadOutcome, MonitorProfile, ProgramMode, Settings,
};
use astradock_gpui_prototype::settings::drop_target::{
    hit_test, is_current, resolve, validate, DropReject, DropState, DropZone, DropZoneKind,
};
use astradock_gpui_prototype::settings::fixtures::RecordingHost;
use astradock_gpui_prototype::settings::{
    ConfigSource, DirectoryConfigSource, Page, SettingsSession,
};
use gpui::{point, px, size, Bounds};

const MONITOR: &str = "drop-fixture";

fn zone(kind: DropZoneKind, slot: u32, x: f32, y: f32, w: f32, h: f32) -> DropZone {
    DropZone {
        kind,
        slot,
        bounds: Bounds {
            origin: point(px(x), px(y)),
            size: size(px(w), px(h)),
        },
    }
}

fn state() -> DropState {
    DropState {
        page: Page::Shortcuts,
        monitor_id: MONITOR.to_string(),
        epoch: 7,
        read_only: false,
        saving: false,
        drop_enabled: true,
        slot_count: 3,
        occupied: vec![1],
    }
}

fn zones() -> Vec<DropZone> {
    vec![
        zone(DropZoneKind::Row, 0, 0., 0., 300., 42.),
        zone(DropZoneKind::Row, 1, 0., 42., 300., 42.),
        zone(DropZoneKind::BindingCard, 2, 320., 0., 420., 240.),
    ]
}

#[test]
fn empty_row_and_binding_card_padding_are_targets() {
    let state = state();
    let row = resolve(point(px(10.), px(10.)), &zones(), &[], &state).unwrap();
    assert_eq!(row.slot, 0);
    // 路径输入/卡片留白都在卡片区域内，不要求正好点在控件上。
    let card_padding = resolve(point(px(730.), px(230.)), &zones(), &[], &state).unwrap();
    assert_eq!(card_padding.slot, 2);
    assert_eq!(hit_test(point(px(730.), px(230.)), &zones()).unwrap().kind, DropZoneKind::BindingCard);
}

#[test]
fn floating_action_blocker_wins_over_an_overlapping_row_or_card() {
    // 窄窗单列/滚动时，正文槽位可以滚到右下悬浮按钮下面；按钮容器
    // 的真实 bounds 必须无条件排除，不能把松手绑到看不见的槽位上。
    let state = state();
    let blocker = Bounds {
        origin: point(px(600.), px(600.)),
        size: size(px(160.), px(48.)),
    };
    let zones = vec![zone(DropZoneKind::BindingCard, 0, 560., 580., 320., 120.)];
    let under_button = point(px(660.), px(620.));
    assert!(hit_test(under_button, &zones).is_some());
    assert_eq!(
        resolve(under_button, &zones, &[blocker], &state).unwrap_err(),
        DropReject::NotOnTarget
    );
    // 同一张卡片上、按钮之外的留白仍可接收。
    let outside = point(px(570.), px(590.));
    assert!(resolve(outside, &zones, &[blocker], &state).is_ok());
}

#[test]
fn gaps_and_other_pages_are_rejected() {
    let state = state();
    assert_eq!(
        resolve(point(px(310.), px(10.)), &zones(), &[], &state).unwrap_err(),
        DropReject::NotOnTarget
    );
    let overview = DropState { page: Page::Overview, ..state };
    assert_eq!(
        resolve(point(px(10.), px(10.)), &zones(), &[], &overview).unwrap_err(),
        DropReject::WrongPage
    );
}

#[test]
fn occupied_disabled_read_only_saving_and_missing_slots_are_rejected() {
    let base = state();
    assert_eq!(validate(1, &base).unwrap_err(), DropReject::SlotOccupied);
    assert_eq!(validate(9, &base).unwrap_err(), DropReject::SlotMissing);
    assert_eq!(
        validate(0, &DropState { drop_enabled: false, ..base.clone() }).unwrap_err(),
        DropReject::Disabled
    );
    assert_eq!(
        validate(0, &DropState { read_only: true, ..base.clone() }).unwrap_err(),
        DropReject::ReadOnly
    );
    assert_eq!(
        validate(0, &DropState { saving: true, ..base.clone() }).unwrap_err(),
        DropReject::Saving
    );
    assert_eq!(validate(0, &base), Ok(()));
}

#[test]
fn ticket_carries_monitor_and_epoch_so_stale_drops_can_be_refused() {
    let state = state();
    let ticket = resolve(point(px(10.), px(10.)), &zones(), &[], &state).unwrap();
    assert_eq!(ticket.slot, 0);
    assert_eq!(ticket.monitor_id, MONITOR);
    assert_eq!(ticket.epoch, 7);
    assert!(is_current(&ticket, &state));
    assert!(!is_current(&ticket, &DropState { epoch: 8, ..state.clone() }));
    assert!(!is_current(&ticket, &DropState { monitor_id: "other".into(), ..state }));
}

fn fixture() -> (tempfile::TempDir, Arc<DirectoryConfigSource>) {
    let dir = tempfile::tempdir().unwrap();
    let source = Arc::new(DirectoryConfigSource::new(dir.path(), Some(MONITOR.into())));
    source
        .save(&Settings {
            monitors: vec![MonitorProfile {
                id: MONITOR.into(),
                enabled: true,
                slot_count: 2,
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    (dir, source)
}

fn open(source: &dyn ConfigSource) -> SettingsSession {
    SettingsSession::open(source, &[MONITOR.to_string()], Some(MONITOR), None)
}

fn target(dir: &tempfile::TempDir, name: &str) -> String {
    let path: PathBuf = dir.path().join(name);
    std::fs::write(&path, b"placeholder").unwrap();
    path.to_string_lossy().to_string()
}

#[test]
fn drop_binds_empty_slot_and_persists_one_transaction() {
    let (dir, source) = fixture();
    let mut session = open(source.as_ref());
    let mut host = RecordingHost::new();
    let path = target(&dir, "DeepSeek Harness.lnk");

    session.bind_dropped_slot(0, &path, &mut host, source.as_ref()).unwrap();

    let saved = source.load().settings;
    let profile = saved.profile(MONITOR).unwrap();
    let binding = profile.shortcuts.iter().find(|binding| binding.slot == 0).unwrap();
    assert_eq!(binding.source, path);
    assert_eq!(binding.program_mode, Some(ProgramMode::Single));
    assert_eq!(binding.name, "DeepSeek Harness");
    assert!(!session.dirty());
    assert!(host.called("resolve_shortcut"));
}

#[test]
fn duplicate_or_occupied_targets_are_refused_without_writing() {
    let (dir, source) = fixture();
    let mut session = open(source.as_ref());
    let mut host = RecordingHost::new();
    let first = target(&dir, "first.url");
    let second = target(&dir, "second.url");

    session.bind_dropped_slot(0, &first, &mut host, source.as_ref()).unwrap();
    let duplicate = session.bind_dropped_slot(1, &first, &mut host, source.as_ref());
    assert!(duplicate.unwrap_err().contains("已绑定在别处"));
    let occupied = session.bind_dropped_slot(0, &second, &mut host, source.as_ref());
    assert!(occupied.unwrap_err().contains("已有绑定"));

    let profile = source.load().settings.profile(MONITOR).cloned().unwrap();
    assert_eq!(profile.shortcuts.len(), 1);
    assert_eq!(profile.shortcuts[0].slot, 0);
}

struct FailingSave(DirectoryConfigSource);

impl ConfigSource for FailingSave {
    fn load(&self) -> LoadOutcome {
        self.0.load()
    }
    fn save(&self, settings: &Settings) -> Result<(), String> {
        self.0.save(settings)
    }
    fn location(&self) -> String {
        self.0.location()
    }
    fn save_edit(&self, _baseline: &Settings, _candidate: &Settings) -> Result<Settings, String> {
        Err("disk full".into())
    }
}

struct DegradedSource(DirectoryConfigSource);

impl ConfigSource for DegradedSource {
    fn load(&self) -> LoadOutcome {
        let mut outcome = self.0.load();
        outcome.degraded = true;
        outcome.reason = Some("测试只读".into());
        outcome
    }
    fn save(&self, settings: &Settings) -> Result<(), String> {
        self.0.save(settings)
    }
    fn location(&self) -> String {
        self.0.location()
    }
}

#[test]
fn save_failure_rolls_back_memory_and_keeps_disk_unchanged() {
    let (dir, source) = fixture();
    let failing = FailingSave(DirectoryConfigSource::new(dir.path(), Some(MONITOR.into())));
    let mut session = open(&failing);
    let mut host = RecordingHost::new();
    let path = target(&dir, "fail.url");

    let error = session
        .bind_dropped_slot(0, &path, &mut host, &failing)
        .unwrap_err();
    assert!(error.contains("disk full"));
    assert!(session.profile().shortcuts.is_empty(), "memory draft must roll back");
    assert!(session.last_error().is_some_and(|message| message.contains("保存槽位失败")));
    let disk = source.load().settings;
    assert!(disk.profile(MONITOR).unwrap().shortcuts.is_empty());
}

#[test]
fn parse_failure_and_read_only_leave_the_profile_untouched() {
    let (dir, source) = fixture();
    let mut session = open(source.as_ref());
    let mut host = RecordingHost::new();
    host.fail("resolve_shortcut", "无法解析");
    let path = target(&dir, "broken.lnk");
    let error = session.bind_dropped_slot(0, &path, &mut host, source.as_ref()).unwrap_err();
    assert!(error.contains("无法解析"));
    assert!(session.profile().shortcuts.is_empty());

    let read_only = DegradedSource(DirectoryConfigSource::new(dir.path(), Some(MONITOR.into())));
    let mut readonly_session = open(&read_only);
    let error = readonly_session
        .bind_dropped_slot(0, &path, &mut host, &read_only)
        .unwrap_err();
    assert!(error.contains("只读"));
    assert!(readonly_session.profile().shortcuts.is_empty());
}

#[cfg(windows)]
#[test]
fn ole_filter_accepts_single_supported_targets_only() {
    use astradock_gpui_prototype::windows::product_drop::is_supported_source;
    let dir = tempfile::tempdir().unwrap();
    let url = dir.path().join("a.url");
    std::fs::write(&url, b"x").unwrap();
    let text = dir.path().join("a.txt");
    std::fs::write(&text, b"x").unwrap();
    assert!(is_supported_source(dir.path()));
    assert!(is_supported_source(&url));
    assert!(!is_supported_source(&text));
    assert!(!is_supported_source(std::path::Path::new("relative.url")));
}
