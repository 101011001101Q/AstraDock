//! 设置页纯逻辑的定向测试（不创建窗口、不碰真实配置）。
//!
//! 覆盖：参数表与现版 params.ts 的一致性、F15/F16 归一、字号与范围校验、
//! 会话 dirty/保存/失败回执、切屏隔离、槽位删除重映射、成员编辑、热键解析。

use astradock_gpui_prototype::config::{
    normalize_settings, Anchor, MonitorProfile, ProgramMode, Settings, SlotAppearance, SlotBinding,
    MAX_PROGRAMS_PER_GROUP, MAX_SLOT_COUNT, SCHEMA_VERSION,
};
use astradock_gpui_prototype::config::{GroupIcon, GroupIconField, ProgramMember, SoundSettings};
use astradock_gpui_prototype::settings::{
    model::SettingsHost,
    model::{ConfigSource, GroupIconChoice, SettingsSession},
    params::{self, Page, ParamValue},
    shortcuts,
};

#[test]
fn saving_one_icon_preserves_other_drafts_without_writing_them() {
    let directory = tempfile::tempdir().unwrap();
    let profile = MonitorProfile { id: "screen-a".into(), enabled: true, ..Default::default() };
    let settings = Settings { monitors: vec![profile], ..Default::default() };
    let source = astradock_gpui_prototype::settings::DirectoryConfigSource::new(
        directory.path(), Some("screen-a".into()),
    );
    source.save(&settings).unwrap();
    let mut session = SettingsSession::open(&source, &[], Some("screen-a"), None);
    session.set_param("baseSize", ParamValue::Number(0.75)).unwrap();
    session.set_slot_text_appearance(0, "保存", "#FFFFFF", "#333333").unwrap();
    session.set_slot_text_appearance(1, "草稿", "#FFFFFF", "#333333").unwrap();
    session.save_slot_icon(0, &source).unwrap();
    let saved = source.load().settings;
    let saved = saved.profile("screen-a").unwrap();
    assert_eq!(saved.slot_appearance["i1"].text, "保存");
    assert!(!saved.slot_appearance.contains_key("i2"));
    assert!(!saved.params.contains_key("baseSize"));
    assert_eq!(session.profile().slot_appearance["i2"].text, "草稿");
    assert!(session.dirty());
}

#[test]
fn saving_one_binding_preserves_other_drafts_without_writing_them() {
    let directory = tempfile::tempdir().unwrap();
    let mut profile = MonitorProfile { id: "screen-a".into(), ..Default::default() };
    profile.shortcuts = (0..2).map(|slot| SlotBinding {
        slot,
        id: format!("id-{slot}"),
        name: format!("name-{slot}"),
        source: format!(r"C:\app-{slot}.exe"),
        ..Default::default()
    }).collect();
    let settings = Settings { monitors: vec![profile], ..Default::default() };
    let source = astradock_gpui_prototype::settings::DirectoryConfigSource::new(
        directory.path(), Some("screen-a".into()),
    );
    source.save(&settings).unwrap();
    let mut session = SettingsSession::open(&source, &[], Some("screen-a"), None);
    session.rename_slot(0, "Saved").unwrap();
    session.rename_slot(1, "Draft").unwrap();
    session.set_param("baseSize", ParamValue::Number(0.75)).unwrap();

    session.save_slot_binding(0, &source).unwrap();

    let saved = source.load().settings;
    let saved = saved.profile("screen-a").unwrap();
    assert_eq!(saved.shortcuts[0].name, "Saved");
    assert_eq!(saved.shortcuts[1].name, "name-1");
    assert!(!saved.params.contains_key("baseSize"));
    assert_eq!(session.profile().shortcuts[1].name, "Draft");
    assert!(session.dirty());
}

#[test]
fn monitor_refresh_keeps_a_dirty_screen_and_refreshes_other_screens() {
    let first = MonitorProfile { id: "screen-a".into(), enabled: true, ..Default::default() };
    let second = MonitorProfile { id: "screen-b".into(), enabled: false, ..Default::default() };
    let mut settings = Settings { monitors: vec![first, second], ..Default::default() };
    let mut session = SettingsSession::from_settings(settings.clone(), "screen-a", None);
    session.set_param("baseSize", ParamValue::Number(0.75)).unwrap();
    settings.monitors[0].params.insert("baseSize".into(), serde_json::json!(0.95));
    settings.monitors[1].enabled = true;
    let new_source = astradock_gpui_prototype::config::parse(&serde_json::to_string(&settings).unwrap());

    assert!(!session.refresh_external_settings(new_source));
    assert_eq!(session.profile().params["baseSize"].as_f64(), Some(0.75));
    assert!(session.all_monitors()[1].enabled);
    assert!(session.dirty());
    assert_eq!(session.monitor_id(), "screen-a");
}

#[test]
fn discarding_screen_changes_keeps_the_latest_committed_hotkey() {
    let profile = MonitorProfile { id: "screen-a".into(), ..Default::default() };
    let mut settings = Settings {
        monitors: vec![profile],
        quick_summon: Some(astradock_gpui_prototype::config::QuickSummonSettings {
            enabled: true,
            shortcut: Some("Ctrl+Alt+F9".into()),
        }),
        ..Default::default()
    };
    let mut session = SettingsSession::from_settings(settings.clone(), "screen-a", None);
    session.set_param("baseSize", ParamValue::Number(0.75)).unwrap();
    settings.quick_summon = None;
    let outcome = astradock_gpui_prototype::config::parse(
        &serde_json::to_string(&settings).unwrap(),
    );
    session.refresh_external_settings(outcome);
    session.discard();
    assert!(session.raw_settings().quick_summon.is_none());
    assert!(session.hotkey_draft().is_empty());
    assert!(!session.dirty());
}

#[test]
fn capacity_warning_counts_bindings_without_counting_empty_slots() {
    let mut settings = Settings {
        monitors: vec![MonitorProfile {
            id: "screen-a".into(),
            slot_count: 21,
            shortcuts: vec![
                SlotBinding { slot: 0, ..Default::default() },
                SlotBinding {
                    id: "late".into(),
                    slot: 20,
                    source: r"C:\fixtures\late.exe".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    normalize_settings(&mut settings);
    let marker = settings.monitors[0].cap_exceeded_marker.as_ref().unwrap();
    assert_eq!(marker.original_slot_count, 21);
    assert_eq!(marker.original_binding_count, 1);
}

/// 只关心「有没有发请求」的宿主替身。
///
/// fixtures.rs 不在本批次可写范围，所以这里本地实现：必需方法给最小
/// 实现，新增的 preview_sound / set_editor_monitor 覆盖为记录。
#[derive(Default)]
struct ProbeHost {
    calls: Vec<String>,
}

impl ProbeHost {
    fn called(&self, prefix: &str) -> bool {
        self.calls.iter().any(|c| c.starts_with(prefix))
    }
}

impl SettingsHost for ProbeHost {
    fn resolve_shortcut(
        &mut self,
        source: &str,
    ) -> Result<astradock_gpui_prototype::config::ProgramMember, String> {
        self.calls.push(format!("resolve_shortcut:{source}"));
        Ok(astradock_gpui_prototype::config::ProgramMember {
            member_id: astradock_gpui_prototype::config::synthetic_member_id(source),
            name: source.to_string(),
            source: source.to_string(),
            kind: "exe".to_string(),
            resolved_target: None,
            unknown: Default::default(),
        })
    }

    fn request_launch(&mut self, _binding_id: &str) -> Result<(), String> {
        Ok(())
    }

    fn reveal_in_explorer(&mut self, _binding_id: &str) -> Result<(), String> {
        Ok(())
    }

    fn request_icon(
        &mut self,
        binding_id: &str,
        _scope: astradock_gpui_prototype::settings::IconScope,
    ) -> Result<astradock_gpui_prototype::settings::IconHandle, String> {
        Ok(astradock_gpui_prototype::settings::IconHandle(
            binding_id.to_string(),
        ))
    }

    fn pick_icon_file(&mut self) -> Result<Option<std::path::PathBuf>, String> {
        Ok(None)
    }

    fn autostart_state(
        &mut self,
    ) -> Result<astradock_gpui_prototype::settings::AutostartState, String> {
        Ok(astradock_gpui_prototype::settings::AutostartState::Disabled)
    }

    fn set_autostart(
        &mut self,
        _enabled: bool,
    ) -> Result<astradock_gpui_prototype::settings::AutostartState, String> {
        Ok(astradock_gpui_prototype::settings::AutostartState::Disabled)
    }

    fn hotkey_state(&mut self) -> astradock_gpui_prototype::settings::HotkeyState {
        astradock_gpui_prototype::settings::HotkeyState::Unregistered
    }

    fn request_hotkey(
        &mut self,
        _hotkey: Option<&astradock_gpui_prototype::settings::Hotkey>,
    ) -> Result<astradock_gpui_prototype::settings::HotkeyState, String> {
        Ok(astradock_gpui_prototype::settings::HotkeyState::Unregistered)
    }

    fn pick_import_file(&mut self) -> Result<Option<std::path::PathBuf>, String> {
        Ok(None)
    }

    fn pick_export_file(&mut self, _suggested: &str) -> Result<Option<std::path::PathBuf>, String> {
        Ok(None)
    }

    fn preview_snapshot(
        &mut self,
        _snapshot: &astradock_gpui_prototype::settings::PreviewSnapshot,
    ) -> Result<(), String> {
        Ok(())
    }

    fn preview_sound(&mut self, sound: &SoundSettings) -> Result<(), String> {
        self.calls.push(format!("preview_sound:{}", sound.name));
        Ok(())
    }

    fn set_editor_monitor(&mut self, monitor_id: &str) {
        self.calls.push(format!("set_editor_monitor:{monitor_id}"));
    }
}

fn profile(id: &str) -> MonitorProfile {
    MonitorProfile {
        id: id.to_string(),
        enabled: true,
        slot_count: 12,
        ..Default::default()
    }
}

fn settings_with(monitors: Vec<MonitorProfile>) -> Settings {
    let mut settings = Settings {
        schema_version: SCHEMA_VERSION,
        monitors,
        quick_summon: None,
        unknown: Default::default(),
    };
    normalize_settings(&mut settings);
    settings
}

/// 内存配置来源：不写盘，可注入失败。
struct MemorySource {
    settings: std::cell::RefCell<Settings>,
    fail: bool,
    saves: std::cell::Cell<u32>,
}

impl MemorySource {
    fn new(settings: Settings) -> Self {
        Self {
            settings: std::cell::RefCell::new(settings),
            fail: false,
            saves: std::cell::Cell::new(0),
        }
    }

    fn failing(settings: Settings) -> Self {
        Self {
            settings: std::cell::RefCell::new(settings),
            fail: true,
            saves: std::cell::Cell::new(0),
        }
    }
}

impl ConfigSource for MemorySource {
    fn load(&self) -> astradock_gpui_prototype::config::LoadOutcome {
        astradock_gpui_prototype::config::LoadOutcome {
            settings: self.settings.borrow().clone(),
            degraded: false,
            reason: None,
            backup: None,
            cap_backup: None,
            cap_exceeded: None,
            warnings: Vec::new(),
        }
    }

    fn save(&self, settings: &Settings) -> Result<(), String> {
        self.saves.set(self.saves.get() + 1);
        if self.fail {
            return Err("磁盘只读（测试注入）".to_string());
        }
        *self.settings.borrow_mut() = settings.clone();
        Ok(())
    }

    fn location(&self) -> String {
        "memory://test".to_string()
    }
}

/* ----------------------------- 参数表 ----------------------------- */

#[test]
fn param_table_matches_legacy_ranges() {
    // 现版 poc/src/settings/params.ts 的 range/step/默认值抽样对照。
    let cases = [
        ("overallScale", 0.2, 2.5, 0.05, 1.0),
        ("baseSize", 0.1, 2.0, 0.01, 0.6),
        ("hoverSize", 0.1, 3.0, 0.01, 0.7),
        ("baseSpacing", 50.0, 300.0, 1.0, 110.0),
        ("basealpha", 0.0, 1.0, 0.01, 0.32),
        ("clickAnimDuration", 0.05, 0.5, 0.01, 0.15),
        ("dragBarOffset", 0.0, 150.0, 1.0, 20.0),
        ("cornerRadius", 0.0, 1.0, 0.05, 0.5),
    ];
    for (key, min, max, step, default) in cases {
        let spec = params::spec(key).unwrap_or_else(|| panic!("missing {key}"));
        match spec.kind {
            params::ParamKind::Number {
                min: got_min,
                max: got_max,
                step: got_step,
                integer,
            } => {
                assert_eq!((got_min, got_max, got_step), (min, max, step), "{key}");
                assert!(!integer, "{key} 不应是整数项");
            }
            params::ParamKind::Bool => panic!("{key} 应为数值"),
        }
        assert_eq!(spec.default.as_number(), Some(default), "{key} 默认值");
    }
}

#[test]
fn bool_defaults_match_user_current_preset() {
    // user-current.json 的 params：autoHideDock=false、enableDock=true、autoLayout=true 等。
    let expect = [
        ("enableDock", true),
        ("autoHideDock", false),
        ("enableDragSwap", true),
        ("enableDockDrag", false),
        ("autoLayout", true),
        ("roundedMask", true),
    ];
    for (key, value) in expect {
        let spec = params::spec(key).unwrap_or_else(|| panic!("missing {key}"));
        assert_eq!(spec.default.as_bool(), Some(value), "{key}");
    }
}

#[test]
fn every_legacy_param_has_a_page_and_group() {
    for spec in params::PARAMS {
        match spec.page {
            params::ParamPage::Appearance => assert!(
                spec.appearance_group.is_some() || spec.key == "enableDebug",
                "{} 缺少外观分组",
                spec.key
            ),
            params::ParamPage::Behavior => {
                assert!(spec.behavior_group.is_some(), "{} 缺少行为分组", spec.key)
            }
            params::ParamPage::Advanced => {}
        }
    }
    assert!(params::PARAMS.len() >= 30, "参数表不应少于现版 29 项扩展");
    assert!(!params::appearance_group(params::AppearanceGroup::Mask)
        .count()
        .eq(&0));
    assert!(!params::behavior_group(params::BehaviorGroup::Drag)
        .count()
        .eq(&0));
}

#[test]
fn hover_smoothness_follows_f15_not_original_coercion() {
    use serde_json::json;
    // 缺省 → 30，不是 0
    assert_eq!(params::normalize_hover_smoothness(None), 30.0);
    assert_eq!(params::normalize_hover_smoothness(Some(&json!("60"))), 30.0);
    assert_eq!(params::normalize_hover_smoothness(Some(&json!(null))), 30.0);
    assert_eq!(
        params::normalize_hover_smoothness(Some(&json!(f64::NAN))),
        30.0
    );
    assert_eq!(
        params::normalize_hover_smoothness(Some(&json!(f64::INFINITY))),
        30.0
    );
    // 越界夹取并取整
    assert_eq!(params::normalize_hover_smoothness(Some(&json!(150))), 100.0);
    assert_eq!(params::normalize_hover_smoothness(Some(&json!(-5))), 0.0);
    assert_eq!(params::normalize_hover_smoothness(Some(&json!(42.6))), 43.0);
    // 显式 50 必须保留（原版曲线对拍点）
    assert_eq!(params::normalize_hover_smoothness(Some(&json!(50))), 50.0);
}

#[test]
fn shortcut_drop_follows_f16_fail_closed() {
    use serde_json::json;
    assert!(params::normalize_enable_shortcut_drop(None));
    assert!(params::normalize_enable_shortcut_drop(Some(&json!(true))));
    assert!(!params::normalize_enable_shortcut_drop(Some(&json!(false))));
    // 非法值必须 fail-closed
    for bad in [json!("true"), json!(1), json!(null), json!({})] {
        assert!(!params::normalize_enable_shortcut_drop(Some(&bad)), "{bad}");
    }
}

#[test]
fn original_numbers_coerce_and_align() {
    use serde_json::json;
    let base = params::spec("baseSize").unwrap();
    assert_eq!(
        params::coerce_original_number(Some(&json!(0.333)), base),
        0.33
    );
    assert_eq!(params::coerce_original_number(Some(&json!(9.0)), base), 2.0);
    assert_eq!(
        params::coerce_original_number(Some(&json!(-1.0)), base),
        0.1
    );
    assert_eq!(params::coerce_original_number(Some(&json!("x")), base), 0.6);
    let smooth = params::spec("hoverSmoothness").unwrap();
    // 整数项必须取整
    assert_eq!(
        params::coerce_original_number(Some(&json!(37.6)), smooth),
        38.0
    );
}

#[test]
fn write_validation_rejects_out_of_range_and_unknown() {
    assert!(params::coerce_for_write("baseSize", ParamValue::Number(99.0)).is_err());
    assert!(params::coerce_for_write("baseSize", ParamValue::Number(f64::NAN)).is_err());
    assert!(params::coerce_for_write("enableDock", ParamValue::Number(1.0)).is_err());
    assert!(params::coerce_for_write("enableDock", ParamValue::Bool(true)).is_ok());
    assert!(params::coerce_for_write("noSuchKey", ParamValue::Bool(true)).is_err());
    assert!(params::coerce_for_write("hoverSmoothness", ParamValue::Number(50.5)).is_err());
}

/* ----------------------------- 会话 ----------------------------- */

#[test]
fn session_loads_first_monitor_and_starts_clean() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), profile("MON-B")]));
    let session =
        SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), Some("test"));
    assert_eq!(session.monitor_id(), "MON-A");
    assert!(!session.dirty());
    assert_eq!(session.profile().slot_count, 12);
    assert_eq!(session.fixture_label(), Some("test"));
    assert_eq!(session.config_location(), "memory://test");
}

#[test]
fn editing_params_marks_dirty_and_save_clears_it() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session
        .set_param("baseSize", ParamValue::Number(0.8))
        .unwrap();
    assert!(session.dirty());
    let receipt = session.save(&source).unwrap();
    assert_eq!(receipt.monitor_id, "MON-A");
    assert!(!session.dirty());
    assert!(session.last_saved().is_some());
    assert!(session.last_error().is_none());
    assert_eq!(source.saves.get(), 1);
}

#[test]
fn save_failure_keeps_draft_and_reports_error() {
    let source = MemorySource::failing(settings_with(vec![profile("MON-A")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session
        .set_param("baseSize", ParamValue::Number(0.9))
        .unwrap();
    let error = session.save(&source).unwrap_err();
    assert!(error.contains("磁盘只读"), "{error}");
    assert!(session.dirty(), "保存失败后草稿必须保留");
    assert!(session.last_saved().is_none());
    assert!(session
        .last_error()
        .unwrap_or_default()
        .contains("保存失败"));
    assert_eq!(
        session.profile().params.get("baseSize"),
        Some(&serde_json::json!(0.9))
    );
}

#[test]
fn only_current_monitor_is_written_back() {
    let mut other = profile("MON-B");
    other
        .params
        .insert("baseSize".to_string(), serde_json::json!(0.42));
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), other]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session
        .set_param("baseSize", ParamValue::Number(0.7))
        .unwrap();
    session.save(&source).unwrap();
    let saved = source.settings.borrow().clone();
    let b = saved.profile("MON-B").unwrap();
    assert_eq!(
        b.params.get("baseSize"),
        Some(&serde_json::json!(0.42)),
        "其他屏的参数不能被当前屏的保存覆盖"
    );
}

#[test]
fn switching_monitor_is_blocked_while_dirty() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), profile("MON-B")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session
        .set_param("baseSize", ParamValue::Number(0.5))
        .unwrap();
    let error = session.select_monitor("MON-B").unwrap_err();
    assert!(error.contains("未保存"), "{error}");
    assert_eq!(session.monitor_id(), "MON-A");
    session.discard();
    session.select_monitor("MON-B").unwrap();
    assert_eq!(session.monitor_id(), "MON-B");
}

#[test]
fn unknown_monitor_is_not_created() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    assert!(session.select_monitor("MON-Z").is_err());
    assert_eq!(session.all_monitors().len(), 1);
}

#[test]
fn reset_only_touches_current_monitor() {
    let mut other = profile("MON-B");
    other.slot_count = 7;
    let mut current = profile("MON-A");
    current.slot_count = 15;
    let source = MemorySource::new(settings_with(vec![current, other]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session.reset_current_monitor().unwrap();
    assert_eq!(session.profile().slot_count, 12);
    assert_eq!(
        session.raw_settings().profile("MON-B").unwrap().slot_count,
        7,
        "恢复默认不得改动其他屏"
    );
}

#[test]
fn cap_exceeded_monitor_is_read_only() {
    // F18a：只有「会丢绑定」的超限才进入只读待裁定（绑定数 > 20 或 slot 越界）；
    // 单纯的 slotCount 声明过大只是「已收拢」告知，不阻断编辑。
    let mut over = profile("MON-A");
    over.slot_count = 25;
    for slot in 0..25u32 {
        over.shortcuts.push(SlotBinding {
            id: format!("b{slot}"),
            slot,
            name: format!("app{slot}"),
            source: format!("https://example/{slot}/"),
            kind: "url".into(),
            ..Default::default()
        });
    }
    let source = MemorySource::new(settings_with(vec![over]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    assert!(session.read_only_reason().is_some());
    let error = session
        .set_param("baseSize", ParamValue::Number(0.5))
        .unwrap_err();
    assert!(error.contains("只读"), "{error}");
    assert!(session.save(&source).is_err());
    assert_eq!(source.saves.get(), 0);
}

#[test]
fn oversized_slot_count_without_lost_bindings_stays_editable() {
    let mut reduced = profile("MON-A");
    reduced.slot_count = 25;
    let source = MemorySource::new(settings_with(vec![reduced]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    assert!(session.read_only_reason().is_none());
    session
        .set_param("baseSize", ParamValue::Number(0.5))
        .unwrap();
}

/* ----------------------------- 槽位 ----------------------------- */

#[test]
fn add_slot_respects_cap() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    let slot = session.add_empty_slot().unwrap();
    assert_eq!(slot, 12);
    assert_eq!(session.profile().slot_count, 13);
    for _ in 13..MAX_SLOT_COUNT {
        session.add_empty_slot().unwrap();
    }
    assert_eq!(session.profile().slot_count, MAX_SLOT_COUNT);
    assert!(session.add_empty_slot().is_err());
}

#[test]
fn delete_slot_remaps_appearance_and_anchor() {
    let mut p = profile("MON-A");
    p.shortcuts.push(SlotBinding {
        id: "b1".into(),
        slot: 1,
        name: "一".into(),
        source: "https://a/".into(),
        kind: "url".into(),
        ..Default::default()
    });
    p.shortcuts.push(SlotBinding {
        id: "b3".into(),
        slot: 3,
        name: "三".into(),
        source: "https://c/".into(),
        kind: "url".into(),
        ..Default::default()
    });
    p.slot_appearance.insert(
        "i1".into(),
        SlotAppearance {
            kind: "text".into(),
            text: "一".into(),
            foreground: "#FFFFFFFF".into(),
            background: "#000000FF".into(),
            unknown: Default::default(),
        },
    );
    p.slot_appearance.insert(
        "i2".into(),
        SlotAppearance {
            kind: "text".into(),
            text: "二".into(),
            foreground: "#FFFFFFFF".into(),
            background: "#000000FF".into(),
            unknown: Default::default(),
        },
    );
    p.slot_appearance.insert(
        "i4".into(),
        SlotAppearance {
            kind: "text".into(),
            text: "四".into(),
            foreground: "#FFFFFFFF".into(),
            background: "#000000FF".into(),
            unknown: Default::default(),
        },
    );
    p.scroll = Some(astradock_gpui_prototype::config::ScrollState {
        anchor_slot_id: "i4".into(),
        offset_fraction: 0.0,
    });
    let source = MemorySource::new(settings_with(vec![p]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session.delete_slot(1).unwrap();
    let after = session.profile();
    assert_eq!(after.slot_count, 11);
    // 原 i2（删除目标）移除；原 i1 保持不变；原 i4 前移成 i3
    assert_eq!(after.slot_appearance.get("i1").unwrap().text, "一");
    assert!(after.slot_appearance.get("i2").is_none());
    assert_eq!(after.slot_appearance.get("i3").unwrap().text, "四");
    assert!(after.slot_appearance.get("i4").is_none());
    // 被删槽位上的绑定随之移除；其后的绑定 slot 前移
    assert!(after.shortcuts.iter().all(|b| b.id != "b1"));
    assert_eq!(
        after.shortcuts.iter().find(|b| b.id == "b3").unwrap().slot,
        2
    );
    // 滚动锚点重映射
    assert_eq!(after.scroll.as_ref().unwrap().anchor_slot_id, "i3");
}

#[test]
fn delete_last_slot_is_rejected() {
    let mut p = profile("MON-A");
    p.slot_count = 1;
    let source = MemorySource::new(settings_with(vec![p]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    assert!(session.delete_slot(0).is_err());
}

#[test]
fn move_slot_keeps_appearance_with_identity() {
    let mut p = profile("MON-A");
    p.layout.icon_order = Some(vec!["i2".into(), "i1".into(), "i3".into()]);
    p.slot_appearance.insert(
        "i1".into(),
        SlotAppearance {
            kind: "text".into(),
            text: "甲".into(),
            foreground: "#FFFFFFFF".into(),
            background: "#000000FF".into(),
            unknown: Default::default(),
        },
    );
    let source = MemorySource::new(settings_with(vec![p]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session.move_slot(1, 2).unwrap();
    let after = session.profile();
    assert_eq!(&session.display_order()[..3], &[1, 2, 0]);
    assert_eq!(after.slot_appearance.get("i1").unwrap().text, "甲");
    assert_eq!(session.selected_slot(), Some(0));
}

#[test]
fn unbind_keeps_text_appearance() {
    let mut p = profile("MON-A");
    p.shortcuts.push(SlotBinding {
        id: "b".into(),
        slot: 0,
        name: "应用".into(),
        source: "https://example/".into(),
        kind: "url".into(),
        ..Default::default()
    });
    p.slot_appearance.insert(
        "i1".into(),
        SlotAppearance {
            kind: "text".into(),
            text: "文字".into(),
            foreground: "#FFFFFFFF".into(),
            background: "#000000FF".into(),
            unknown: Default::default(),
        },
    );
    let source = MemorySource::new(settings_with(vec![p]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session.unbind_slot(0).unwrap();
    let after = session.profile();
    assert!(after.shortcuts.iter().all(|b| b.source.is_empty()));
    assert_eq!(after.slot_appearance.get("i1").unwrap().text, "文字");
}

/* ----------------------------- 成员 ----------------------------- */

#[test]
fn member_operations_reject_duplicates_and_follow_mode() {
    use astradock_gpui_prototype::settings::fixtures::RecordingHost;
    let mut p = profile("MON-A");
    p.shortcuts.push(SlotBinding {
        id: "b".into(),
        slot: 0,
        name: "组".into(),
        source: "https://a/".into(),
        kind: "url".into(),
        programs: Some(vec![]),
        ..Default::default()
    });
    let source = MemorySource::new(settings_with(vec![p]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    let mut host = RecordingHost::new();
    // 旧绑定没有 programs 时回落成单成员
    session.set_program_mode(0, ProgramMode::Multiple).unwrap();
    assert_eq!(
        session.profile().shortcuts[0]
            .programs
            .as_ref()
            .unwrap()
            .len(),
        1
    );
    session.add_member(0, "https://b/", &mut host).unwrap();
    assert_eq!(
        session.profile().shortcuts[0].program_mode,
        Some(ProgramMode::Multiple)
    );
    // 同一目标重复拒绝
    assert!(session.add_member(0, "https://b/", &mut host).is_err());
    // 成员上限
    for index in 2..MAX_PROGRAMS_PER_GROUP {
        session
            .add_member(0, &format!("https://x{index}/"), &mut host)
            .unwrap();
    }
    assert!(session
        .add_member(0, "https://overflow/", &mut host)
        .is_err());
    assert!(host.called("resolve_shortcut"));
}

#[test]
fn removing_last_member_clears_binding() {
    let mut p = profile("MON-A");
    p.shortcuts.push(SlotBinding {
        id: "b".into(),
        slot: 0,
        name: "单".into(),
        source: "https://a/".into(),
        kind: "url".into(),
        ..Default::default()
    });
    let source = MemorySource::new(settings_with(vec![p]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    let member_id = session.profile().shortcuts[0]
        .programs
        .as_ref()
        .map(|m| m[0].member_id.clone())
        .unwrap_or_else(|| "".to_string());
    // programs 为 None 时按回落成员的身份删除
    let fallback = astradock_gpui_prototype::config::programs_of(&session.profile().shortcuts[0]);
    let id = if member_id.is_empty() {
        fallback[0].member_id.clone()
    } else {
        member_id
    };
    session.remove_member(0, &id).unwrap();
    let after = session.profile();
    let binding = after.shortcuts.iter().find(|b| b.slot == 0).unwrap();
    assert!(binding.source.is_empty());
    assert!(binding.programs.is_none());
}

/* ----------------------------- 隔离夹具文件读写 ----------------------------- */

#[test]
fn fixture_roundtrip_writes_real_file_in_isolated_dir() {
    use astradock_gpui_prototype::settings::fixtures::{
        fixture_settings, materialize_fixture, FixtureConfigSource,
    };

    let dir =
        std::env::temp_dir().join(format!("astradock-settings-fixture-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = materialize_fixture(&dir).expect("夹具落地");
    assert!(path.exists(), "settings.json 必须被真实写出");

    let source = FixtureConfigSource::new(dir.clone(), "unit");
    assert!(source.location().starts_with("fixture:"));

    let mut session = SettingsSession::open(
        &source,
        &["MON-A".to_string(), "MON-B".to_string()],
        Some("MON-A"),
        Some("unit"),
    );
    assert_eq!(session.monitor_id(), "MON-A");
    assert!(!session.dirty());
    // 夹具的 3 成员组必须被读出来
    let group = session
        .profile()
        .shortcuts
        .iter()
        .find(|b| b.id == "b-notepad")
        .cloned()
        .expect("夹具里的多程序组");
    assert_eq!(group.programs.as_ref().map(|p| p.len()), Some(3));

    session
        .set_param("baseSize", ParamValue::Number(0.75))
        .unwrap();
    let receipt = session.save(&source).unwrap();
    assert!(receipt.location.starts_with("fixture:"));

    // 重新打开：改动必须已经落盘
    let reopened =
        SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), Some("unit"));
    assert_eq!(
        reopened.profile().params.get("baseSize"),
        Some(&serde_json::json!(0.75))
    );

    // 夹具配置不该出现"未初始化"的惊喜：schema 版本仍是 4
    assert_eq!(
        reopened.raw_settings().schema_version,
        astradock_gpui_prototype::config::SCHEMA_VERSION
    );
    // 三块屏都还在（切屏不会丢其他屏）
    assert_eq!(reopened.raw_settings().monitors.len(), 3);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = fixture_settings();
}

#[test]
fn save_only_touches_current_monitor_on_disk() {
    use astradock_gpui_prototype::settings::fixtures::{materialize_fixture, FixtureConfigSource};

    let dir = std::env::temp_dir().join(format!(
        "astradock-settings-isolation-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    materialize_fixture(&dir).expect("夹具落地");
    let source = FixtureConfigSource::new(dir.clone(), "isolation");
    let mut session = SettingsSession::open(
        &source,
        &["MON-A".to_string()],
        Some("MON-A"),
        Some("isolation"),
    );
    session
        .set_param("baseSize", ParamValue::Number(0.66))
        .unwrap();
    session.save(&source).unwrap();

    let reopened = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    let b = reopened.raw_settings().profile("MON-B").unwrap();
    assert_eq!(b.shortcuts.len(), 1, "其他屏的绑定不能被当前屏保存覆盖");
    assert!(b.params.is_empty(), "其他屏的参数不能被当前屏保存覆盖");
    let _ = std::fs::remove_dir_all(&dir);
}

/* ---------------- 预览：显示顺序 / 标志簇锚点 / 文字空槽 ---------------- */

fn session_with(profile: MonitorProfile) -> (SettingsSession, MemorySource) {
    let source = MemorySource::new(settings_with(vec![profile]));
    let session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    (session, source)
}

#[test]
fn preview_follows_icon_order_and_keeps_stable_slot_ids() {
    let mut p = profile("MON-A");
    p.shortcuts.push(SlotBinding {
        id: "a".into(),
        slot: 0,
        name: "甲".into(),
        source: "https://a/".into(),
        kind: "url".into(),
        ..Default::default()
    });
    p.shortcuts.push(SlotBinding {
        id: "b".into(),
        slot: 2,
        name: "乙".into(),
        source: "https://b/".into(),
        kind: "url".into(),
        ..Default::default()
    });
    p.layout.icon_order = Some(vec!["i3".into(), "i1".into()]);
    let (session, _src) = session_with(p);
    let snapshot = session.build_preview();

    // i3 排第一、i1 第二，其余槽位按槽位号补在后面 —— 12 个槽位一个不少。
    assert_eq!(snapshot.slots.len(), 12);
    assert_eq!(snapshot.slots[0].slot, 2, "显示第一位是 i3（稳定下标 2）");
    assert_eq!(snapshot.slots[0].binding_id.as_deref(), Some("b"));
    assert_eq!(snapshot.slots[1].slot, 0);
    assert_eq!(snapshot.slots[1].binding_id.as_deref(), Some("a"));
    // 未列入 iconOrder 的槽位按升序补齐，且不重复。
    let order: Vec<u32> = snapshot.display_order.clone();
    assert_eq!(order[0], 2);
    assert_eq!(order[1], 0);
    let mut sorted = order.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), 12, "显示顺序必须覆盖全部槽位且不重复");
    assert_eq!(session.display_order(), order, "公开方法与快照同源");
}

#[test]
fn preview_cluster_style_uses_cluster_anchor() {
    let mut p = profile("MON-A");
    p.layout.anchor = Anchor { x: 0.1, y: 0.9 };
    p.layout.cluster_anchor = Some(Anchor { x: 0.25, y: 0.75 });
    let (mut session, _src) = session_with(p);

    session.set_dock_style("orbit").unwrap();
    let snapshot = session.build_preview();
    assert_eq!(snapshot.dock_style, "orbit");
    assert_eq!(
        snapshot.anchor,
        Anchor { x: 0.25, y: 0.75 },
        "标志簇必须用 clusterAnchor"
    );
    assert_eq!(
        snapshot.dock_anchor,
        Anchor { x: 0.1, y: 0.9 },
        "标准样式的位置仍要能读到"
    );

    session.set_dock_style("original").unwrap();
    let snapshot = session.build_preview();
    assert_eq!(
        snapshot.anchor,
        Anchor { x: 0.1, y: 0.9 },
        "标准样式用 layout.anchor"
    );
}

#[test]
fn preview_cluster_without_explicit_anchor_is_screen_center() {
    let mut p = profile("MON-A");
    p.layout.anchor = Anchor { x: 0.0, y: 1.0 };
    let (mut session, _src) = session_with(p);
    session.set_dock_style("orbit").unwrap();
    let snapshot = session.build_preview();
    assert_eq!(snapshot.cluster_anchor, None, "没配过就是 None");
    assert_eq!(snapshot.anchor, Anchor { x: 0.5, y: 0.5 }, "按屏幕中央");
}

#[test]
fn preview_shows_text_on_empty_slot() {
    let mut p = profile("MON-A");
    // 空槽 + 文字外观：Dock 上是一个真实图标，预览不能画成数字圆环。
    p.slot_appearance.insert(
        "i2".into(),
        SlotAppearance {
            kind: "text".into(),
            text: "网页".into(),
            foreground: "#FFFFFFFF".into(),
            background: "#333333FF".into(),
            unknown: Default::default(),
        },
    );
    let (session, _src) = session_with(p);
    let snapshot = session.build_preview();
    let slot = snapshot.slots.iter().find(|s| s.slot == 1).unwrap();
    assert_eq!(slot.label, "网页", "文字外观优先于占位名");
    assert!(slot.empty, "仍然是没有绑定的空槽");
    assert!(slot.binding_id.is_none());
    assert!(slot.appearance.is_some());
}

/* -------------------------- F25 图标来源选择 -------------------------- */

#[test]
fn group_icon_requires_member_of_this_binding() {
    let mut p = profile("MON-A");
    p.shortcuts.push(SlotBinding {
        id: "g".into(),
        slot: 0,
        name: "组".into(),
        source: "https://a/".into(),
        kind: "url".into(),
        program_mode: Some(ProgramMode::Multiple),
        programs: Some(vec![
            ProgramMember {
                member_id: "m1".into(),
                name: "一".into(),
                source: "https://a/".into(),
                kind: "url".into(),
                resolved_target: None,
                unknown: Default::default(),
            },
            ProgramMember {
                member_id: "m2".into(),
                name: "二".into(),
                source: "https://b/".into(),
                kind: "url".into(),
                resolved_target: None,
                unknown: Default::default(),
            },
        ]),
        ..Default::default()
    });
    let (mut session, _src) = session_with(p);
    assert_eq!(session.group_icon_of(0), GroupIconChoice::Primary);

    session
        .set_group_icon(
            0,
            GroupIconChoice::Member {
                member_id: "m2".into(),
            },
        )
        .unwrap();
    assert_eq!(
        session.group_icon_of(0),
        GroupIconChoice::Member {
            member_id: "m2".into()
        }
    );
    // 组外/不存在的成员一律拒绝。
    assert!(session
        .set_group_icon(
            0,
            GroupIconChoice::Member {
                member_id: "nope".into()
            }
        )
        .is_err());
    assert!(session
        .set_group_icon(
            0,
            GroupIconChoice::Member {
                member_id: "".into()
            }
        )
        .is_err());

    session.set_group_icon(0, GroupIconChoice::All).unwrap();
    assert_eq!(session.group_icon_of(0), GroupIconChoice::All);
    session.set_group_icon(0, GroupIconChoice::Primary).unwrap();
    assert_eq!(session.group_icon_of(0), GroupIconChoice::Primary);
}

#[test]
fn group_icon_preserves_unknown_fields_and_survives_mode_switch() {
    let mut p = profile("MON-A");
    let mut unknown = serde_json::Map::new();
    unknown.insert("futureKey".into(), serde_json::json!("keep-me"));
    p.shortcuts.push(SlotBinding {
        id: "g".into(),
        slot: 0,
        name: "组".into(),
        source: "https://a/".into(),
        kind: "url".into(),
        program_mode: Some(ProgramMode::Multiple),
        programs: Some(vec![ProgramMember {
            member_id: "m1".into(),
            name: "一".into(),
            source: "https://a/".into(),
            kind: "url".into(),
            resolved_target: None,
            unknown: Default::default(),
        }]),
        group_icon: GroupIconField {
            known: Some(GroupIcon::Member {
                member_id: "m1".into(),
                unknown,
            }),
            raw: None,
        },
        ..Default::default()
    });
    let (mut session, _src) = session_with(p);

    // 切到单程序再切回来：已存选择不被重置。
    session.set_program_mode(0, ProgramMode::Single).unwrap();
    assert_eq!(
        session.group_icon_of(0),
        GroupIconChoice::Member {
            member_id: "m1".into()
        },
        "模式切换不得清除图标来源选择"
    );
    session.set_program_mode(0, ProgramMode::Multiple).unwrap();

    // 换成 All：原未知字段继续跟着走。
    session.set_group_icon(0, GroupIconChoice::All).unwrap();
    let binding = session.profile().shortcuts[0].clone();
    match binding.group_icon.known.as_ref() {
        Some(GroupIcon::All { unknown }) => {
            assert_eq!(
                unknown.get("futureKey").and_then(|v| v.as_str()),
                Some("keep-me"),
                "未知字段必须原样保留"
            );
        }
        other => panic!("期望 All，得到 {other:?}"),
    }
}

#[test]
fn removing_selected_member_falls_back_to_primary() {
    let mut p = profile("MON-A");
    p.shortcuts.push(SlotBinding {
        id: "g".into(),
        slot: 0,
        name: "组".into(),
        source: "https://a/".into(),
        kind: "url".into(),
        program_mode: Some(ProgramMode::Multiple),
        programs: Some(vec![
            ProgramMember {
                member_id: "m1".into(),
                name: "一".into(),
                source: "https://a/".into(),
                kind: "url".into(),
                resolved_target: None,
                unknown: Default::default(),
            },
            ProgramMember {
                member_id: "m2".into(),
                name: "二".into(),
                source: "https://b/".into(),
                kind: "url".into(),
                resolved_target: None,
                unknown: Default::default(),
            },
        ]),
        group_icon: GroupIconField {
            known: Some(GroupIcon::Member {
                member_id: "m2".into(),
                unknown: Default::default(),
            }),
            raw: None,
        },
        ..Default::default()
    });
    let (mut session, _src) = session_with(p);

    // 删掉**别的**成员：已选来源保留。
    session.remove_member(0, "m1").unwrap();
    assert_eq!(
        session.group_icon_of(0),
        GroupIconChoice::Member {
            member_id: "m2".into()
        }
    );
    // 删掉已选成员本身：回落到首成员。
    session.remove_member(0, "m2").unwrap();
    assert_eq!(session.group_icon_of(0), GroupIconChoice::Primary);
}

/* ------------------------------ F11 音效 ------------------------------ */

#[test]
fn sound_defaults_match_product_values() {
    let p = profile("MON-A");
    let (mut session, _src) = session_with(p);
    let sound = session.sound();
    assert!(!sound.enabled, "缺省关闭");
    assert_eq!(sound.volume, 50.0);
    assert_eq!(sound.name, "bright");
    // 没配过时**不写盘**：落盘仍是 None（稀疏存储）。
    assert!(session.profile().sound.is_none());
}

#[test]
fn sound_setter_validates_and_persists() {
    let p = profile("MON-A");
    let (mut session, _src) = session_with(p);

    session
        .set_sound(SoundSettings {
            enabled: true,
            volume: 33.4,
            name: "soft".into(),
        })
        .unwrap();
    let sound = session.sound();
    assert!(sound.enabled);
    assert_eq!(sound.volume, 33.0, "音量取整并夹到 0–100");
    assert_eq!(sound.name, "soft");
    assert!(session.profile().sound.is_some(), "改过就要落盘");

    // 越界夹取。
    session
        .set_sound(SoundSettings {
            enabled: true,
            volume: 250.0,
            name: "deep".into(),
        })
        .unwrap();
    assert_eq!(session.sound().volume, 100.0);

    // 未知音色直接拒绝（不静默改成 bright）。
    let err = session
        .set_sound(SoundSettings {
            enabled: true,
            volume: 10.0,
            name: "loud".into(),
        })
        .unwrap_err();
    assert!(err.contains("bright"), "{err}");
    assert_eq!(session.sound().name, "deep", "拒绝后保持上一次有效值");

    // 恢复默认 = 删键。
    session.reset_sound().unwrap();
    assert!(session.profile().sound.is_none());
    assert_eq!(session.sound(), SoundSettings::default());
}

#[test]
fn preview_sound_only_requests_and_never_writes() {
    let p = profile("MON-A");
    let (mut session, source) = session_with(p);
    let mut host = ProbeHost::default();
    session.preview_sound(&mut host).unwrap();
    assert!(host.called("preview_sound"), "必须走宿主请求");
    assert!(session.profile().sound.is_none(), "试听不得写配置");
    assert_eq!(source.saves.get(), 0, "试听不得触发保存");
    assert!(session.last_error().is_none(), "试听失败不应污染页脚");
}

/* ------------------------ F07 编辑对象上报 ------------------------ */

#[test]
fn editor_monitor_is_reported_without_cross_monitor_reads() {
    let mut other = profile("MON-B");
    other.slot_count = 6;
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), other]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    let mut host = ProbeHost::default();
    session.report_editor_monitor(&mut host);
    assert!(host.called("set_editor_monitor:MON-A"), "开启时上报当前屏");

    session.select_monitor("MON-B").unwrap();
    session.report_editor_monitor(&mut host);
    assert!(host.called("set_editor_monitor:MON-B"), "换屏后重新上报");
    // 模型自己的预览只取当前屏，不会跨屏取 MON-A 的 12 槽。
    assert_eq!(session.build_preview().slot_count, 6);
}

/* ----------------------------- 颜色与热键 ----------------------------- */

#[test]
fn text_appearance_validates_colors() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session
        .set_slot_text_appearance(0, "你好", "#fff", "#333")
        .unwrap();
    let appearance = session
        .profile()
        .slot_appearance
        .get("i1")
        .cloned()
        .unwrap();
    assert_eq!(appearance.foreground, "#FFFFFFFF");
    assert_eq!(appearance.background, "#333333FF");
    assert!(session
        .set_slot_text_appearance(0, "x", "nope", "#333")
        .is_err());
    // F21 的输入语法确实被接受
    session
        .set_slot_text_appearance(0, "x", "rgb(1,2,3)", "hsl(120, 50%, 40%)")
        .unwrap();
    let appearance = session
        .profile()
        .slot_appearance
        .get("i1")
        .cloned()
        .unwrap();
    assert_eq!(appearance.foreground, "#010203FF");
    assert!(session
        .set_slot_text_appearance(0, "   ", "#fff", "#333")
        .is_err());
}

#[test]
fn hotkey_parser_matches_documented_grammar() {
    let hotkey = shortcuts::parse_hotkey("ctrl+alt+d").unwrap();
    assert_eq!(hotkey.canonical(), "Ctrl+Alt+D");
    assert!(shortcuts::parse_hotkey("D").is_err(), "裸键必须拒绝");
    assert!(shortcuts::parse_hotkey("Ctrl+Ctrl+D").is_err());
    assert!(shortcuts::parse_hotkey("Ctrl+Alt").is_err());
    assert!(shortcuts::parse_hotkey("Ctrl+Alt+F5").is_ok());
    assert!(shortcuts::parse_hotkey("Ctrl+Alt+Nope").is_err());
    assert_eq!(
        shortcuts::normalize_hotkey_text(" win + shift + space ").unwrap(),
        "Shift+Win+Space"
    );
}

#[test]
fn summon_only_persists_after_registration() {
    use astradock_gpui_prototype::settings::fixtures::RecordingHost;
    let source = MemorySource::new(settings_with(vec![profile("MON-A")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    let mut host = RecordingHost::new();
    session.set_hotkey_draft("Ctrl+Alt+D");
    session.apply_summon(true, &mut host).unwrap();
    assert!(host.called("request_hotkey"));
    let quick = session.raw_settings().quick_summon.clone().unwrap();
    assert!(quick.enabled);
    assert_eq!(quick.shortcut.as_deref(), Some("Ctrl+Alt+D"));
    // 冲突时不写配置
    let mut failing = RecordingHost::new();
    failing.fail("request_hotkey", "已被其他程序占用");
    let before = session.raw_settings().quick_summon.clone();
    assert!(session.apply_summon(true, &mut failing).is_err());
    assert_eq!(session.raw_settings().quick_summon, before);
    assert!(session.apply_summon(false, &mut failing).is_err());
    assert_eq!(session.raw_settings().quick_summon, before);

    session.apply_summon(false, &mut host).unwrap();
    assert_eq!(session.hotkey_state(), &astradock_gpui_prototype::settings::HotkeyState::Unregistered);
    let quick = session.raw_settings().quick_summon.as_ref().unwrap();
    assert!(!quick.enabled);
    assert!(quick.shortcut.is_none());
    assert!(session.hotkey_draft().is_empty());
}

#[test]
fn autostart_failure_keeps_real_state() {
    use astradock_gpui_prototype::settings::fixtures::RecordingHost;
    let source = MemorySource::new(settings_with(vec![profile("MON-A")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    let mut host = RecordingHost::new();
    session.refresh_host_state(&mut host);
    session.request_autostart(true, &mut host).unwrap();
    assert!(session.autostart().is_enabled());
    // 查询也失败时保留上一次确认过的状态，绝不显示没发生过的切换。
    let mut failing = RecordingHost::new();
    failing.fail("set_autostart", "拒绝访问注册表");
    failing.fail("autostart_state", "查询注册表失败");
    assert!(session.request_autostart(false, &mut failing).is_err());
    assert!(session.autostart().is_enabled(), "失败必须保留真实状态");
    assert!(session
        .last_error()
        .unwrap_or_default()
        .contains("开机自启"));
}

#[test]
fn preview_snapshot_reflects_draft_without_writing() {
    use astradock_gpui_prototype::settings::fixtures::RecordingHost;
    let source = MemorySource::new(settings_with(vec![profile("MON-A")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    let mut host = RecordingHost::new();
    session
        .set_param("baseSize", ParamValue::Number(0.95))
        .unwrap();
    let snapshot = session.preview(&mut host).unwrap();
    assert_eq!(snapshot.monitor_id, "MON-A");
    assert_eq!(snapshot.dock_style, "original");
    assert!(snapshot.read_only);
    assert_eq!(snapshot.slots.len(), 12);
    assert_eq!(snapshot.params.get("baseSize"), Some(&0.95));
    assert!(host.called("preview_snapshot"));
    assert_eq!(source.saves.get(), 0, "预览绝不能写配置");
}

#[test]
fn pages_and_groups_are_stable() {
    assert_eq!(Page::ALL.len(), 5);
    assert_eq!(Page::Appearance.title(), "外观");
    assert_eq!(session_parameter_page_count(Page::Appearance) > 10, true);
    assert_eq!(session_parameter_page_count(Page::Behavior) > 10, true);
}

fn session_parameter_page_count(page: Page) -> usize {
    SettingsSession::parameter_specs(page).len()
}

/* ------------------------- F07 概览逐屏选择 ------------------------- */

#[test]
fn overview_can_toggle_each_screen_independently_without_switching_editor() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), profile("MON-B")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);

    session.set_monitor_enabled_and_save("MON-A", false, &source).unwrap();
    assert_eq!(session.monitor_id(), "MON-A", "启停不能切换编辑对象");
    session.set_monitor_enabled_and_save("MON-B", false, &source).unwrap();
    assert_eq!(session.monitor_id(), "MON-A", "启停另一屏也不能切换编辑对象");

    let saved = source.settings.borrow().clone();
    assert!(!saved.profile("MON-A").unwrap().enabled);
    assert!(!saved.profile("MON-B").unwrap().enabled);
    assert_eq!(source.saves.get(), 2, "每次明确启停各写一次");
}

#[test]
fn selecting_a_screen_from_overview_does_not_write_or_leave_navigation() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), profile("MON-B")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session.navigate(Page::Shortcuts);

    session.select_monitor("MON-B").unwrap();

    assert_eq!(source.saves.get(), 0, "仅选择编辑对象不应写盘");
    assert_eq!(session.monitor_id(), "MON-B");
    assert_eq!(session.navigation().page, Page::Shortcuts, "选屏保持当前导航");
}

#[test]
fn toggling_another_screen_preserves_current_screen_draft() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), profile("MON-B")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session.set_param("baseSize", ParamValue::Number(0.77)).unwrap();
    session.set_draft("slot-text", "草稿");

    session.set_monitor_enabled_and_save("MON-B", false, &source).unwrap();

    assert_eq!(session.monitor_id(), "MON-A", "不能切换到被启停的屏");
    assert_eq!(session.profile().params.get("baseSize"), Some(&serde_json::json!(0.77)));
    assert_eq!(session.draft("slot-text"), Some("草稿"));
    let saved = source.settings.borrow().clone();
    assert!(!saved.profile("MON-B").unwrap().enabled, "目标 enabled 必须落盘");
    assert_eq!(
        saved.profile("MON-A").unwrap().params.get("baseSize"),
        None,
        "另一屏的草稿不能随启停被写盘"
    );
}

#[test]
fn new_connected_screen_defaults_off_with_twelve_slots_and_enable_commits_once() {
    let mut unconfigured = profile("MON-NEW");
    unconfigured.enabled = false;
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), unconfigured]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);

    let target = session.all_monitors().iter().find(|m| m.id == "MON-NEW").unwrap();
    assert!(!target.enabled);
    assert_eq!(target.slot_count, 12);
    assert_eq!(source.saves.get(), 0, "默认占位不能写盘");

    session.set_monitor_enabled_and_save("MON-NEW", true, &source).unwrap();
    let saved = source.settings.borrow().clone();
    assert!(saved.profile("MON-NEW").unwrap().enabled);
    assert_eq!(saved.profile("MON-NEW").unwrap().slot_count, 12);
    assert_eq!(source.saves.get(), 1, "启用新屏只走一次提交");
}

#[test]
fn clean_editor_keeps_concurrent_update_of_editor_screen() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), profile("MON-B")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    assert!(!session.dirty());
    // 另一窗口并发更新了当前编辑屏：本地没有草稿，不应把旧 profile 覆盖回去。
    {
        let mut committed = source.settings.borrow_mut();
        committed.profile_mut("MON-A").unwrap().slot_count = 7;
    }

    session.set_monitor_enabled_and_save("MON-B", false, &source).unwrap();

    let saved = source.settings.borrow().clone();
    assert_eq!(saved.profile("MON-A").unwrap().slot_count, 7,
        "clean 编辑屏不得遮住并发更新");
    assert_eq!(session.profile().slot_count, 7,
        "clean 编辑屏应采用提交结果并更新基线");
    assert!(!session.dirty());
}

#[test]
fn no_op_toggle_syncs_memory_and_baseline_without_writing() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), profile("MON-B")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session.set_param("baseSize", ParamValue::Number(0.55)).unwrap();
    {
        let mut committed = source.settings.borrow_mut();
        committed.profile_mut("MON-B").unwrap().enabled = false;
    }

    session.set_monitor_enabled_and_save("MON-B", false, &source).unwrap();

    assert_eq!(source.saves.get(), 0, "已等于请求值时不应写盘");
    assert!(!session.all_monitors().iter().find(|m| m.id == "MON-B").unwrap().enabled,
        "no-op 也要同步内存");
    assert_eq!(session.profile().params.get("baseSize"), Some(&serde_json::json!(0.55)),
        "no-op 时当前屏草稿必须保留");
}

#[test]
fn toggling_editor_screen_keeps_its_unrelated_draft() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), profile("MON-B")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session.set_param("baseSize", ParamValue::Number(0.66)).unwrap();
    session.set_draft("slot-text", "编辑屏草稿");

    session.set_monitor_enabled_and_save("MON-A", false, &source).unwrap();

    let saved = source.settings.borrow().clone();
    assert!(!saved.profile("MON-A").unwrap().enabled, "当前屏 enabled 必须落盘");
    assert_eq!(saved.profile("MON-A").unwrap().params.get("baseSize"), None,
        "无关草稿不能随启停写盘");
    assert_eq!(session.profile().params.get("baseSize"), Some(&serde_json::json!(0.66)),
        "当前屏草稿必须保留");
    assert_eq!(session.draft("slot-text"), Some("编辑屏草稿"));
    assert_eq!(session.last_saved().map(|r| r.monitor_id.as_str()), Some("MON-A"),
        "回执应指向真正修改的屏");
}

#[test]
fn toggling_any_screen_keeps_the_persisted_hotkey() {
    use astradock_gpui_prototype::settings::fixtures::RecordingHost;
    let source = MemorySource::new(settings_with(vec![profile("MON-A"), profile("MON-B")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    let mut host = RecordingHost::new();
    session.set_hotkey_draft("Ctrl+Alt+D");
    session.apply_summon(true, &mut host).unwrap();
    // 相当于真实宿主在登记成功时提交的全局配置。
    let registered = session.raw_settings().quick_summon.clone();
    assert!(registered.is_some());
    source.settings.borrow_mut().quick_summon = registered.clone();

    session.set_monitor_enabled_and_save("MON-B", false, &source).unwrap();

    assert_eq!(session.raw_settings().quick_summon, registered);
    assert_eq!(source.settings.borrow().quick_summon, registered);
    assert!(!session.dirty(), "原子登记成功后不应仍显示待保存");
}

#[test]
fn failed_toggle_rolls_back_and_reports_real_reason() {
    let source = MemorySource::failing(settings_with(vec![profile("MON-A"), profile("MON-B")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session.set_param("baseSize", ParamValue::Number(0.6)).unwrap();

    let error = session.set_monitor_enabled_and_save("MON-B", false, &source).unwrap_err();
    assert!(error.contains("磁盘只读"), "{error}");
    assert!(session.last_error().unwrap_or_default().contains("磁盘只读"));
    assert!(session.all_monitors().iter().find(|m| m.id == "MON-B").unwrap().enabled,
        "失败后目标屏必须保持原状");
    assert_eq!(session.profile().params.get("baseSize"), Some(&serde_json::json!(0.6)),
        "失败后当前屏草稿必须保留");
    assert_eq!(source.saves.get(), 1, "失败的那次提交不能算成功");
}

#[test]
fn anchor_preset_writes_both_anchor_and_percent_params() {
    let source = MemorySource::new(settings_with(vec![profile("MON-A")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session.set_anchor_preset(0, 2).unwrap();
    let profile = session.profile();
    assert_eq!(profile.layout.anchor, Anchor { x: 0.0, y: 1.0 });
    assert_eq!(
        profile.params.get("defaultPositionX"),
        Some(&serde_json::json!(0.0))
    );
    assert_eq!(
        profile.params.get("defaultPositionY"),
        Some(&serde_json::json!(0.0))
    );
}

#[test]
fn position_sliders_and_reset_move_the_current_dock_anchor() {
    let mut first = profile("MON-A");
    first.layout.anchor = Anchor { x: 0.2, y: 0.25 };
    let other = profile("MON-B");
    let source = MemorySource::new(settings_with(vec![first, other.clone()]));
    let mut session = SettingsSession::open(&source, &["MON-A".into(), "MON-B".into()], Some("MON-A"), None);
    assert_eq!(session.build_preview().params["defaultPositionY"], 75.);
    session.set_param("defaultPositionX", ParamValue::Number(80.)).unwrap();
    assert_eq!(session.build_preview().dock_anchor, Anchor { x: 0.8, y: 0.25 });
    session.set_param("defaultPositionY", ParamValue::Number(25.)).unwrap();
    assert_eq!(session.build_preview().dock_anchor, Anchor { x: 0.8, y: 0.75 });
    session.reset_param("defaultPositionY").unwrap();
    assert_eq!(session.build_preview().dock_anchor, Anchor { x: 0.8, y: 0.88 });
    session.save(&source).unwrap();
    let saved = source.load().settings;
    assert_eq!(saved.profile("MON-A").unwrap().layout.anchor, Anchor { x: 0.8, y: 0.88 });
    assert_eq!(saved.profile("MON-B"), Some(&other));
}

#[test]
fn legacy_position_params_restore_default_anchor_without_moving_a_gpui_dock() {
    let raw = r#"{"schemaVersion":4,"monitors":[
        {"id":"MON-A","params":{"defaultPositionY":75}},
        {"id":"MON-B","params":{"defaultPositionY":75},"layout":{"anchor":{"x":0.2,"y":0.6}}},
        {"id":"MON-C","params":{"defaultPositionY":85},"layout":{"anchor":{"x":0.5,"y":1}}},
        {"id":"MON-D","params":{"defaultPositionX":50,"defaultPositionY":100},"layout":{"anchor":{"x":0.5,"y":1}}}
    ]}"#;
    let parsed = astradock_gpui_prototype::config::parse(raw);
    assert!(!parsed.degraded);
    let expected = [
        ("MON-A", Anchor { x: 0.5, y: 0.25 }),
        ("MON-B", Anchor { x: 0.2, y: 0.6 }),
        ("MON-C", Anchor { x: 0.5, y: 0.15 }),
        ("MON-D", Anchor::default()),
    ];
    let imported = astradock_gpui_prototype::config::validate_import_text(raw).unwrap();
    let (imported, _) = imported.apply_to(&Settings::default(), None);
    for (id, anchor) in expected {
        for settings in [&parsed.settings, &imported] {
            let actual = settings.profile(id).unwrap().layout.anchor;
            assert!((actual.x - anchor.x).abs() < 1e-9 && (actual.y - anchor.y).abs() < 1e-9,
                "{id}: expected {anchor:?}, got {actual:?}");
        }
    }
}

#[test]
fn autostart_distinguishes_read_failure_and_a_different_registration() {
    use astradock_gpui_prototype::settings::{fixtures::RecordingHost, AutostartState};

    let source = MemorySource::new(settings_with(vec![profile("MON-A")]));
    let mut session = SettingsSession::open(&source, &["MON-A".to_owned()], Some("MON-A"), None);
    let mut failing = RecordingHost::new();
    failing.fail("autostart_state", "读取失败");
    session.refresh_host_state(&mut failing);
    assert_eq!(session.autostart(), &AutostartState::Unknown { detail: "读取失败".into() });
    assert!(!session.autostart().is_enabled());
    assert!(!AutostartState::Mismatched { target: "Old.exe".into() }.is_enabled());

    session.refresh_autostart(&mut RecordingHost::new());
    assert_eq!(session.autostart(), &AutostartState::Disabled);
}
