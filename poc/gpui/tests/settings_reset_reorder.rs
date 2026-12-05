//! F13c 两种重置与 F17b 拖动排序的定向测试。
//!
//! 全部走纯逻辑与内存来源：不建窗口、不碰真实配置。

use astradock_gpui_prototype::config::{
    normalize_settings, MonitorProfile, Settings, SlotAppearance, SlotBinding, SCHEMA_VERSION,
};
use astradock_gpui_prototype::settings::params::ParamValue;
use astradock_gpui_prototype::settings::reorder::{
    decide, insert_index, press_allowed, target_index, DragDecision, DragPhase, PointerKind,
    PressContext, ReorderGesture, DRAG_THRESHOLD_PX, HOLD_MS,
};
use astradock_gpui_prototype::settings::reset::{
    apply_reset_area, apply_reset_count, plan_reset_count, summarize_reset_area, PRESERVED_FIELDS,
};
use astradock_gpui_prototype::settings::SettingsSession;

fn bound(slot: u32, name: &str) -> SlotBinding {
    SlotBinding {
        id: format!("b{slot}"),
        slot,
        name: name.to_string(),
        source: format!("https://example/{slot}/"),
        kind: "url".to_string(),
        ..Default::default()
    }
}

fn profile_with(slot_count: u32, bindings: &[(u32, &str)]) -> MonitorProfile {
    let mut profile = MonitorProfile {
        id: "MON-A".to_string(),
        enabled: true,
        slot_count,
        ..Default::default()
    };
    for (slot, name) in bindings {
        profile.shortcuts.push(bound(*slot, name));
    }
    profile
}

/* ------------------------- F13c：仅重置图标数量 ------------------------- */

#[test]
fn reset_count_prefers_empty_slots_before_bindings() {
    // 15 槽，11 个空、4 个绑定：从尾部删空槽就能降到 12，绑定一个都不能少。
    let profile = profile_with(15, &[(0, "A"), (3, "B"), (7, "C"), (11, "D")]);
    let plan = plan_reset_count(&profile, 12);
    assert_eq!(plan.target_count, 12);
    assert!(plan.removed_bindings.is_empty(), "空槽够删时不得删绑定");
    assert_eq!(plan.removed_empty_slots, 3);
    assert_eq!(plan.kept_bindings, 4);
    assert!(!plan.requires_confirm, "只删空槽不需要确认");

    let next = apply_reset_count(&profile, &plan);
    assert_eq!(next.slot_count, 12);
    let names: Vec<String> = next
        .shortcuts
        .iter()
        .filter(|b| !b.source.trim().is_empty())
        .map(|b| b.name.clone())
        .collect();
    assert_eq!(names, vec!["A", "B", "C", "D"], "四个绑定必须全部保留");
}

#[test]
fn reset_count_lists_removed_bindings_when_not_enough_empty() {
    // 15 槽全绑定：必须删 3 条，并且逐个列出名字。
    let bindings: Vec<(u32, &str)> = (0..15u32)
        .map(|slot| {
            (
                slot,
                [
                    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O",
                ][slot as usize],
            )
        })
        .collect();
    let profile = profile_with(15, &bindings);
    let plan = plan_reset_count(&profile, 12);
    assert!(plan.requires_confirm);
    assert_eq!(plan.removed_empty_slots, 0);
    assert_eq!(plan.removed_bindings.len(), 3);
    // 从显示尾部（槽位号 14、13、12）开始删。
    assert_eq!(
        plan.removed_bindings
            .iter()
            .map(|b| b.slot)
            .collect::<Vec<_>>(),
        vec![14, 13, 12]
    );
    let message = plan.confirm_message();
    for name in ["M", "N", "O"] {
        assert!(message.contains(name), "确认文案必须列出 {name}: {message}");
    }
}

#[test]
fn reset_count_uses_display_order_not_slot_numbers() {
    // iconOrder 把 i15 排到显示最前：尾部是 i14 而不是 i15。
    let bindings: Vec<(u32, &str)> = (0..15u32)
        .map(|slot| {
            (
                slot,
                [
                    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O",
                ][slot as usize],
            )
        })
        .collect();
    let mut profile = profile_with(15, &bindings);
    profile.layout.icon_order = Some(
        (0..15u32)
            .map(|slot| {
                if slot == 14 {
                    "i15".to_string()
                } else {
                    format!("i{}", slot + 1)
                }
            })
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect(),
    );
    let plan = plan_reset_count(&profile, 12);
    // 显示顺序被反转后，尾部是原 i1（"A"）而不是 i15。
    let removed: Vec<String> = plan
        .removed_bindings
        .iter()
        .map(|b| b.name.clone())
        .collect();
    assert_eq!(removed, vec!["A", "B", "C"], "尾部必须按显示顺序算");
}

#[test]
fn reset_count_adds_empty_slots_when_below_target() {
    let profile = profile_with(5, &[(0, "A")]);
    let plan = plan_reset_count(&profile, 12);
    assert_eq!(plan.added_empty_slots, 7);
    assert!(plan.removed_bindings.is_empty());
    let next = apply_reset_count(&profile, &plan);
    assert_eq!(next.slot_count, 12);
    assert_eq!(
        next.shortcuts
            .iter()
            .filter(|b| !b.source.trim().is_empty())
            .count(),
        1
    );
    // 12 个槽位都要有落盘的绑定条目（空槽也要占位，F17「空槽数字由显示位置决定」）。
    assert_eq!(next.shortcuts.len(), 12);
}

#[test]
fn reset_count_remaps_appearance_and_scroll_anchor() {
    let mut profile = profile_with(15, &[(0, "A"), (14, "B")]);
    profile.slot_appearance.insert(
        "i1".to_string(),
        SlotAppearance {
            kind: "text".to_string(),
            text: "甲".to_string(),
            foreground: "#FFFFFFFF".to_string(),
            background: "#000000FF".to_string(),
            unknown: Default::default(),
        },
    );
    profile.slot_appearance.insert(
        "i15".to_string(),
        SlotAppearance {
            kind: "text".to_string(),
            text: "乙".to_string(),
            foreground: "#FFFFFFFF".to_string(),
            background: "#000000FF".to_string(),
            unknown: Default::default(),
        },
    );
    profile.scroll = Some(astradock_gpui_prototype::config::ScrollState {
        anchor_slot_id: "i15".to_string(),
        offset_fraction: 0.25,
    });

    // 15 槽只有 2 个绑定：从显示尾部删掉 13/12/11 三个空槽即可，
    // 槽位 14（乙）与槽位 0（甲）都保住 —— 这才是「优先删空槽」的效果。
    let plan = plan_reset_count(&profile, 12);
    assert!(plan.removed_bindings.is_empty());
    let next = apply_reset_count(&profile, &plan);
    assert_eq!(next.slot_count, 12);
    // 甲保持在 i1；乙从 i15 前移成 i12，身份与外观的对应关系不错位。
    assert_eq!(next.slot_appearance.get("i1").unwrap().text, "甲");
    assert_eq!(next.slot_appearance.get("i12").unwrap().text, "乙");
    assert!(next.slot_appearance.get("i15").is_none());
    // 滚动锚点跟着身份一起搬家，而不是悬空或指向别的槽。
    assert_eq!(next.scroll.as_ref().unwrap().anchor_slot_id, "i12");
}

/* ---------------------- F13c：重置整个快捷方式区 ---------------------- */

#[test]
fn reset_area_clears_only_shortcut_area() {
    let mut profile = profile_with(8, &[(0, "A"), (1, "B")]);
    profile
        .params
        .insert("baseSize".to_string(), serde_json::json!(0.9));
    profile.running_indicator_enabled = true;
    profile.layout.anchor = astradock_gpui_prototype::config::Anchor { x: 0.25, y: 0.75 };
    profile.enabled = true;
    profile.slot_appearance.insert(
        "i1".to_string(),
        SlotAppearance {
            kind: "text".to_string(),
            text: "甲".to_string(),
            foreground: "#FFFFFFFF".to_string(),
            background: "#000000FF".to_string(),
            unknown: Default::default(),
        },
    );
    profile.layout.icon_order = Some(vec!["i2".to_string(), "i1".to_string()]);

    let summary = summarize_reset_area(&profile, 12);
    assert_eq!(summary.cleared_bindings, 2);
    assert_eq!(summary.cleared_appearances, 1);

    let next = apply_reset_area(&profile, 12);
    assert_eq!(next.slot_count, 12);
    assert!(next.shortcuts.iter().all(|b| b.source.trim().is_empty()));
    assert!(next.slot_appearance.is_empty());
    assert!(next.layout.icon_order.is_none());
    // 保留项：一个都不能动。
    assert_eq!(next.params.get("baseSize"), Some(&serde_json::json!(0.9)));
    assert_eq!(next.layout.anchor.x, 0.25);
    assert_eq!(next.layout.anchor.y, 0.75);
    assert!(next.enabled);
    assert!(next.running_indicator_enabled);
}

#[test]
fn preserved_field_list_is_documented() {
    // 清单本身是被测试钉住的契约：改动它会在这里看见。
    assert_eq!(
        PRESERVED_FIELDS,
        &[
            "params",
            "anchor",
            "enabled",
            "sound",
            "runningIndicatorEnabled",
            "otherMonitors"
        ]
    );
}

/* ----------------------------- F17b 手势 ----------------------------- */

fn press_ctx(can_start: bool, on_control: bool) -> PressContext {
    PressContext {
        primary_left: true,
        can_start,
        on_control,
    }
}

#[test]
fn press_is_rejected_for_controls_and_read_only() {
    assert!(!press_allowed(press_ctx(true, true)), "行内控件上不得起拖");
    assert!(
        !press_allowed(press_ctx(false, false)),
        "只读/保存中不得起拖"
    );
    assert!(press_allowed(press_ctx(true, false)));
}

#[test]
fn mouse_starts_after_threshold_and_touch_cancels() {
    let mut mouse = ReorderGesture::new();
    assert!(mouse.press(
        2,
        PointerKind::Mouse,
        press_ctx(true, false),
        (100.0, 100.0)
    ));
    // 阈值内：继续等。
    assert_eq!(
        decide(mouse.phase(), (103.0, 100.0), 0, true),
        DragDecision::Wait
    );
    // 超过阈值：鼠标立刻起拖。
    let started = mouse.moved((100.0 + DRAG_THRESHOLD_PX + 1.0, 100.0), 0, true, 3);
    assert!(started);
    assert!(mouse.is_dragging());

    let mut touch = ReorderGesture::new();
    assert!(touch.press(
        2,
        PointerKind::Touch,
        press_ctx(true, false),
        (100.0, 100.0)
    ));
    // 触屏越过阈值 = 用户想滚动，取消而不是起拖。
    assert_eq!(
        decide(
            touch.phase(),
            (100.0 + DRAG_THRESHOLD_PX + 1.0, 100.0),
            0,
            true
        ),
        DragDecision::Cancel
    );
    assert!(!touch.moved((110.0, 100.0), 0, true, 3));
    assert_eq!(touch.phase(), &DragPhase::Idle);
}

#[test]
fn long_press_starts_drag_for_both_pointer_kinds() {
    for kind in [PointerKind::Mouse, PointerKind::Touch] {
        let mut gesture = ReorderGesture::new();
        assert!(gesture.press(1, kind, press_ctx(true, false), (50.0, 50.0)));
        gesture.tick(HOLD_MS);
        assert_eq!(
            decide(gesture.phase(), (50.0, 50.0), HOLD_MS, true),
            DragDecision::Start
        );
        assert!(gesture.moved((50.0, 50.0), HOLD_MS, true, 1));
        assert!(gesture.is_dragging(), "{kind:?} 长按必须能起拖");
    }
}

#[test]
fn cancel_never_commits() {
    let mut gesture = ReorderGesture::new();
    gesture.press(0, PointerKind::Mouse, press_ctx(true, false), (0.0, 0.0));
    gesture.moved((20.0, 0.0), 0, true, 2);
    assert!(gesture.is_dragging());
    gesture.cancel();
    assert_eq!(gesture.phase(), &DragPhase::Idle);
    assert!(gesture.drop_and_take(5).is_none(), "取消后松手不得提交");
}

#[test]
fn drop_commits_once() {
    let mut gesture = ReorderGesture::new();
    gesture.press(0, PointerKind::Mouse, press_ctx(true, false), (0.0, 0.0));
    gesture.moved((20.0, 0.0), 0, true, 3);
    gesture.update_insert(3);
    assert_eq!(gesture.drop_and_take(5), Some((0, 2)));
    assert!(gesture.drop_and_take(5).is_none(), "一次手势只提交一次");
}

#[test]
fn target_index_accounts_for_removal_shift() {
    // 向下拖：插入到 3 之前 = 移动后下标 2。
    assert_eq!(target_index(0, 3, 5), Some(2));
    // 向上拖：插入到 1 之前 = 下标 1。
    assert_eq!(target_index(4, 1, 5), Some(1));
    // 原地：不提交。
    assert_eq!(target_index(2, 2, 5), None);
    assert_eq!(target_index(2, 3, 5), None);
}

#[test]
fn insert_index_clamps_to_row_bounds() {
    let row = 40.0;
    let gap = 4.0;
    assert_eq!(insert_index(row, gap, 5, -10.0), 0);
    assert_eq!(insert_index(row, gap, 5, 0.0), 0);
    assert_eq!(insert_index(row, gap, 5, 41.0), 1);
    assert_eq!(insert_index(row, gap, 5, 10_000.0), 5);
}

/* -------------------------- 会话层：排序提交 -------------------------- */

struct MemorySource {
    settings: std::cell::RefCell<Settings>,
    fail_save: bool,
    committed: std::cell::Cell<u32>,
}

impl MemorySource {
    fn new(settings: Settings) -> Self {
        Self {
            settings: std::cell::RefCell::new(settings),
            fail_save: false,
            committed: std::cell::Cell::new(0),
        }
    }

    fn failing(settings: Settings) -> Self {
        Self {
            settings: std::cell::RefCell::new(settings),
            fail_save: true,
            committed: std::cell::Cell::new(0),
        }
    }
}

impl astradock_gpui_prototype::settings::ConfigSource for MemorySource {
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
        if self.fail_save {
            return Err("磁盘只读（测试注入）".to_string());
        }
        *self.settings.borrow_mut() = settings.clone();
        Ok(())
    }

    fn location(&self) -> String {
        "memory://test".to_string()
    }

    fn save_edit(&self, baseline: &Settings, candidate: &Settings) -> Result<Settings, String> {
        // 生产事务会返回「实际落盘」的配置；这里模拟它合并了别的窗口的变更：
        // 把 baseline 里其他屏的内容保留在结果里。
        self.save(candidate)?;
        self.committed.set(self.committed.get() + 1);
        let mut merged = candidate.clone();
        for monitor in &baseline.monitors {
            if monitor.id
                != candidate
                    .monitors
                    .first()
                    .map(|m| m.id.clone())
                    .unwrap_or_default()
            {
                if let Some(slot) = merged.monitors.iter_mut().find(|m| m.id == monitor.id) {
                    *slot = monitor.clone();
                }
            }
        }
        Ok(merged)
    }
}

fn settings_of(profile: MonitorProfile) -> Settings {
    let mut settings = Settings {
        schema_version: SCHEMA_VERSION,
        monitors: vec![profile],
        quick_summon: None,
        unknown: Default::default(),
    };
    normalize_settings(&mut settings);
    settings
}

#[test]
fn apply_drop_commits_order_without_moving_bindings_or_appearance() {
    let mut profile = profile_with(4, &[(0, "A"), (1, "B"), (2, "C")]);
    profile.slot_appearance.insert(
        "i1".to_string(),
        SlotAppearance {
            kind: "text".to_string(),
            text: "甲".to_string(),
            foreground: "#FFFFFFFF".to_string(),
            background: "#000000FF".to_string(),
            unknown: Default::default(),
        },
    );
    let source = MemorySource::new(settings_of(profile));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session.set_param("baseSize", astradock_gpui_prototype::settings::params::ParamValue::Number(0.75)).unwrap();
    let changed = session.apply_drop(0, 2, Some(&source)).unwrap();
    assert!(changed);
    let after = session.profile();
    // A 移到原 C 的位置（下标 2），B/C 依次前移。
    let names: Vec<String> = after
        .shortcuts
        .iter()
        .filter(|b| !b.source.trim().is_empty())
        .map(|b| b.name.clone())
        .collect();
    assert_eq!(session.display_order(), vec![1, 2, 0, 3]);
    assert_eq!(names, vec!["A", "B", "C"]);
    assert_eq!(after.slot_appearance.get("i1").unwrap().text, "甲");
    let saved = astradock_gpui_prototype::settings::ConfigSource::load(&source).settings;
    assert!(!saved.monitors[0].params.contains_key("baseSize"));
    assert_eq!(source.committed.get(), 1, "拖动必须立刻落盘一次");
    assert!(session.dirty());
}

#[test]
fn apply_drop_rolls_back_when_save_fails() {
    let profile = profile_with(4, &[(0, "A"), (1, "B"), (2, "C")]);
    let source = MemorySource::failing(settings_of(profile));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    let err = session.apply_drop(0, 2, Some(&source)).unwrap_err();
    assert!(err.contains("只读"), "{err}");
    let names: Vec<String> = session
        .profile()
        .shortcuts
        .iter()
        .filter(|b| !b.source.trim().is_empty())
        .map(|b| b.name.clone())
        .collect();
    assert_eq!(names, vec!["A", "B", "C"], "保存失败必须回滚到提交前顺序");
}

#[test]
fn apply_drop_without_source_stays_in_memory() {
    let profile = profile_with(3, &[(0, "A"), (1, "B")]);
    let source = MemorySource::new(settings_of(profile));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    assert!(session.apply_drop(0, 1, None).unwrap());
    assert_eq!(source.committed.get(), 0, "没有来源时不得写盘");
    assert!(session.dirty());
}

#[test]
fn resetting_icon_area_preserves_parameter_drafts_and_rolls_back_on_write_error() {
    use astradock_gpui_prototype::settings::{ConfigSource, params::ParamValue};

    let profile = profile_with(3, &[(0, "A"), (1, "B")]);
    let initial = settings_of(profile);
    let source = MemorySource::failing(initial.clone());
    let mut session = SettingsSession::open(&source, &[], Some("MON-A"), None);
    session.select_slot(Some(1));
    session.set_param("baseSize", ParamValue::Number(0.75)).unwrap();
    let before = session.profile();

    assert!(session.reset_icon_area(Some(&source)).is_err());
    assert_eq!(session.profile(), before);
    assert_eq!(session.selected_slot(), Some(1));
    assert_eq!(source.load().settings, initial);

    let source = MemorySource::new(initial);
    session.reset_icon_area(Some(&source)).unwrap();
    let saved = source.load().settings;
    assert_eq!(saved.monitors[0].slot_count, 12);
    assert!(saved.monitors[0].shortcuts.iter().all(|binding| binding.source.is_empty()));
    assert!(!saved.monitors[0].params.contains_key("baseSize"));
    assert_eq!(session.profile().params["baseSize"].as_f64(), Some(0.75));
    assert!(session.dirty());
}

/* ---------------- 导入事务 / 快捷方式浏览（新增接线面） ---------------- */

/// 支持导入事务的来源：模拟主控的「备份 + 原子替换」。
struct TransactionalSource {
    settings: std::cell::RefCell<Settings>,
    imported: std::cell::Cell<u32>,
    fail_import: bool,
}

impl astradock_gpui_prototype::settings::ConfigSource for TransactionalSource {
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
        *self.settings.borrow_mut() = settings.clone();
        Ok(())
    }

    fn location(&self) -> String {
        "memory://tx".to_string()
    }

    fn import_transaction(
        &self,
        text: &str,
        target_monitor: Option<&str>,
    ) -> Option<Result<Settings, String>> {
        self.imported.set(self.imported.get() + 1);
        if self.fail_import {
            return Some(Err("备份失败".to_string()));
        }
        let payload = match astradock_gpui_prototype::config::validate_import_text(text) {
            Ok(payload) => payload,
            Err(e) => return Some(Err(e.message())),
        };
        let (settings, _) = payload.apply_to(&self.settings.borrow(), target_monitor);
        let mut settings = settings;
        normalize_settings(&mut settings);
        *self.settings.borrow_mut() = settings.clone();
        Some(Ok(settings))
    }
}

fn import_file(text: &str) -> tempfile::NamedTempFile {
    let file = tempfile::Builder::new().prefix("astradock-settings-import-")
        .suffix(".json").tempfile().expect("create import fixture");
    std::fs::write(file.path(), text).expect("write import fixture");
    file
}

#[test]
fn reset_confirmation_rejects_changed_bindings_and_screen_selection() {
    let bindings: Vec<_> = (0..15).map(|slot| (slot, "App")).collect();
    let mut settings = settings_of(profile_with(15, &bindings));
    let mut second = profile_with(15, &bindings);
    second.id = "MON-B".into();
    settings.monitors.push(second);
    let source = TransactionalSource {
        settings: std::cell::RefCell::new(settings),
        imported: std::cell::Cell::new(0),
        fail_import: false,
    };
    let mut session = SettingsSession::open(
        &source,
        &["MON-A".into(), "MON-B".into()],
        Some("MON-A"),
        None,
    );
    let confirmed = session.profile();
    assert!(plan_reset_count(&confirmed, 12).requires_confirm);
    assert!(session.reset_confirmation_is_current(&confirmed, &source));
    source.settings.borrow_mut().monitors[0]
        .params.insert("baseSize".into(), serde_json::json!(0.9));
    assert!(session.reset_confirmation_is_current(&confirmed, &source));
    source.settings.borrow_mut().monitors[0].shortcuts[14].name = "Renamed".into();
    assert!(!session.reset_confirmation_is_current(&confirmed, &source));
    source.settings.borrow_mut().monitors[0].shortcuts[14].name = "App".into();
    session.select_monitor("MON-B").unwrap();
    assert!(!session.reset_confirmation_is_current(&confirmed, &source));
}

#[test]
fn export_writes_saved_settings_and_keeps_the_editor_draft() {
    use astradock_gpui_prototype::settings::fixtures::RecordingHost;

    let source = TransactionalSource {
        settings: std::cell::RefCell::new(settings_of(profile_with(12, &[(0, "App")]))),
        imported: std::cell::Cell::new(0),
        fail_import: false,
    };
    let mut session = SettingsSession::open(&source, &["MON-A".into()], Some("MON-A"), None);
    session.set_param("baseSize", ParamValue::Number(0.9)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("export.json");
    let mut host = RecordingHost::new();
    host.export_pick = Some(path.clone());
    let receipt = session.export_to(&mut host, &source).unwrap();
    let expected = astradock_gpui_prototype::config::to_pretty(&source.settings.borrow());
    assert_eq!(std::fs::read_to_string(path).unwrap(), expected);
    assert_eq!(receipt.bytes, expected.len());
    assert!(session.dirty());
}

#[test]
fn import_uses_source_transaction_and_refreshes_baseline() {
    use astradock_gpui_prototype::settings::fixtures::RecordingHost;
    use astradock_gpui_prototype::settings::ConfigSource;

    let source = TransactionalSource {
        settings: std::cell::RefCell::new(settings_of(profile_with(4, &[(0, "A")]))),
        imported: std::cell::Cell::new(0),
        fail_import: false,
    };
    // 导出当前配置，再把它当导入源。
    let path = import_file(&astradock_gpui_prototype::config::to_pretty(
        &source.settings.borrow(),
    ));
    let mut host = RecordingHost::new();
    host.import_pick = Some(path.path().to_path_buf());

    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session
        .set_param("baseSize", ParamValue::Number(0.9))
        .unwrap();
    assert!(session.dirty(), "导入前先有一处未保存修改");

    session.import_from(&mut host, &source).unwrap();
    assert_eq!(source.imported.get(), 1, "必须走来源的事务入口");
    assert!(
        !session.dirty(),
        "导入是事务提交：导入后基线必须刷新到已落盘状态"
    );
}

#[test]
fn import_transaction_failure_changes_nothing() {
    use astradock_gpui_prototype::settings::fixtures::RecordingHost;

    let source = TransactionalSource {
        settings: std::cell::RefCell::new(settings_of(profile_with(4, &[(0, "A")]))),
        imported: std::cell::Cell::new(0),
        fail_import: true,
    };
    let path = import_file(&astradock_gpui_prototype::config::to_pretty(
        &source.settings.borrow(),
    ));
    let mut host = RecordingHost::new();
    host.import_pick = Some(path.path().to_path_buf());

    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    session
        .set_param("baseSize", ParamValue::Number(0.7))
        .unwrap();
    let before = session.raw_settings().clone();
    let err = session.import_from(&mut host, &source).unwrap_err();
    assert!(err.contains("备份失败"), "{err}");
    assert_eq!(
        session.raw_settings().clone(),
        before,
        "事务失败不得改动内存中的配置"
    );
    assert!(session.last_error().is_some());
}

#[test]
fn shortcut_browse_returns_host_path_or_none() {
    use astradock_gpui_prototype::settings::fixtures::RecordingHost;

    let profile = profile_with(4, &[]);
    let source = MemorySource::new(settings_of(profile));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);

    // 宿主未提供浏览器 -> Ok(None)，手动输入路径保留。
    let mut empty = RecordingHost::new();
    assert_eq!(session.browse_shortcut_file(&mut empty).unwrap(), None);
    assert_eq!(session.browse_shortcut_folder(&mut empty).unwrap(), None);
    assert!(empty.called("pick_shortcut_file"));

    // 宿主提供路径 -> 原样回传（设置窗口不自己拼路径）。
    let mut host = RecordingHost::new();
    host.shortcut_pick = Some(r"C:\Windows\System32\notepad.exe".to_string());
    host.folder_pick = Some(r"C:\Windows".to_string());
    assert_eq!(
        session.browse_shortcut_file(&mut host).unwrap().as_deref(),
        Some(r"C:\Windows\System32\notepad.exe")
    );
    assert_eq!(
        session
            .browse_shortcut_folder(&mut host)
            .unwrap()
            .as_deref(),
        Some(r"C:\Windows")
    );
}

#[test]
fn save_edit_default_returns_candidate_and_keeps_fixture_behavior() {
    use astradock_gpui_prototype::settings::ConfigSource;

    let profile = profile_with(4, &[(0, "A")]);
    let source = MemorySource::new(settings_of(profile));
    let baseline = source.load().settings;
    let mut candidate = baseline.clone();
    candidate.monitors[0]
        .params
        .insert("baseSize".to_string(), serde_json::json!(0.5));
    let committed = source.save_edit(&baseline, &candidate).unwrap();
    assert_eq!(
        committed, candidate,
        "默认实现必须回 candidate，既有夹具行为不变"
    );
}

#[test]
fn session_reset_count_and_area_are_atomic() {
    let profile = profile_with(15, &[(0, "A"), (1, "B"), (2, "C")]);
    let source = MemorySource::new(settings_of(profile));
    let mut session = SettingsSession::open(&source, &["MON-A".to_string()], Some("MON-A"), None);
    let plan = session.apply_reset_icon_count().unwrap();
    assert_eq!(plan.kept_bindings, 3);
    assert_eq!(session.profile().slot_count, 12);
    assert!(session.selected_slot().is_none());

    let summary = session.apply_reset_icon_area().unwrap();
    assert_eq!(summary.cleared_bindings, 3);
    assert_eq!(session.profile().slot_count, 12);
    assert!(session
        .profile()
        .shortcuts
        .iter()
        .all(|b| b.source.trim().is_empty()));
}

#[test]
fn settings_refuse_oversized_import_before_dispatching_a_transaction() {
    use astradock_gpui_prototype::config::import::MAX_IMPORT_BYTES;
    use astradock_gpui_prototype::settings::fixtures::RecordingHost;

    let source = TransactionalSource {
        settings: std::cell::RefCell::new(settings_of(profile_with(4, &[(0, "A")]))),
        imported: std::cell::Cell::new(0),
        fail_import: false,
    };
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("selected.json");
    std::fs::File::create(&file).unwrap().set_len(MAX_IMPORT_BYTES + 1).unwrap();
    let mut host = RecordingHost::new();
    host.import_pick = Some(file);
    let mut session = SettingsSession::open(&source, &["MON-A".to_owned()], Some("MON-A"), None);
    let before = session.raw_settings().clone();

    let error = session.import_from(&mut host, &source).unwrap_err();
    assert!(error.contains("16 MiB"), "{error}");
    assert_eq!(source.imported.get(), 0);
    assert_eq!(session.raw_settings(), &before);
}
