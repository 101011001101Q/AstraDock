//! F18a 裁定通道（config::cap_resolve）的定向测试。
//!
//! 全部目录都在 std::env::temp_dir() 下按用例名单独创建：不读写真实 %APPDATA%，
//! 也不依赖本机已存在的任何用户文件。每个用例只断言自己关心的那一层，失败信息
//! 一律把真实值打出来。

use astradock_gpui_prototype::config::cap_resolve::{
    apply_in_dir, baseline_of, check_healthy_base, inspect_dir, preview_in_dir, restore_in_dir,
    stamp_of_unix_secs, validate_backup_name, verify_backup, CapApplyRequest, CapError,
    CapRestoreRequest, FIXED_BACKUP_NAME, MAX_LISTED_SLOTS, PRE_CAP_PREFIX, PRE_RESTORE_PREFIX,
};
use astradock_gpui_prototype::config::{settings_path, MAX_SLOT_COUNT, SCHEMA_VERSION};
use serde_json::{json, Value};

/* ── 夹具 ─────────────────────────────────────────────────────────────── */

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "astradock-cap-resolve-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn binding(id: &str, slot: u32) -> Value {
    json!({
        "id": id,
        "slot": slot,
        "name": format!("应用{}", slot + 1),
        "source": format!("C:\\Apps\\app{}.exe", slot + 1),
        "kind": "exe",
    })
}

fn bindings(count: usize) -> Vec<Value> {
    (0..count)
        .map(|slot| binding(&format!("b{}", slot + 1), slot as u32))
        .collect()
}

fn screen(id: &str, declared: u32, shortcuts: Vec<Value>) -> Value {
    json!({
        "id": id,
        "enabled": true,
        "slotCount": declared,
        "shortcuts": shortcuts,
    })
}

/// 第二块屏：故意带着本版本不认识的字段、程序组成员、图标覆盖。
/// 「其余屏逐字段不动」这条断言靠它才有意义。
fn other_screen() -> Value {
    json!({
        "id": "MONITOR\\OTHER\\{0000-0002}\\0002",
        "enabled": true,
        "slotCount": 12,
        "futureMonitorField": {"keep": [1, 2, 3], "nested": {"deep": true}},
        "params": {"iconSize": 48},
        "shortcuts": [{
            "id": "other-1",
            "slot": 0,
            "name": "别的屏",
            "source": "C:\\Other\\x.exe",
            "kind": "exe",
            "userIconOverride": "C:\\Icons\\override.png",
            "futureBindingField": "keep-me",
            "programMode": "multiple",
            "programs": [
                {"memberId": "m1", "name": "A", "source": "C:\\Other\\a.exe", "kind": "exe"},
                {"memberId": "m2", "name": "B", "source": "C:\\Other\\b.exe", "kind": "exe"}
            ]
        }],
    })
}

fn doc(monitors: Vec<Value>) -> Value {
    json!({"schemaVersion": SCHEMA_VERSION, "monitors": monitors})
}

/// 写盘并返回写进去的原始字节（后续所有「磁盘一字未动」都拿它比）。
fn write_doc(dir: &std::path::Path, value: &Value) -> Vec<u8> {
    let text = serde_json::to_string_pretty(value).unwrap();
    std::fs::write(settings_path(dir), text.as_bytes()).unwrap();
    text.into_bytes()
}

fn disk_bytes(dir: &std::path::Path) -> Vec<u8> {
    std::fs::read(settings_path(dir)).unwrap()
}

/// 目录里当前有几份「前缀-*.json」（判断「有没有多出备份」）。
fn backup_count(dir: &std::path::Path, prefix: &str) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{prefix}-"))
        })
        .count()
}

fn inspect(dir: &std::path::Path) -> astradock_gpui_prototype::config::cap_resolve::CapInspect {
    inspect_dir(dir).unwrap()
}

/// 从快照里按界面的算法取出「未被 keep 保留的绑定 id」。
fn dropped_ids_of(
    insight: &astradock_gpui_prototype::config::cap_resolve::CapInspect,
    screen_index: usize,
    keep: &[usize],
) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for slot in &insight.screens[screen_index].slots {
        if keep.contains(&slot.index) {
            continue;
        }
        if let Some(binding) = &slot.binding {
            ids.push(binding.id.clone());
        }
    }
    ids.sort();
    ids
}

/* ── 1. 40 槽 35 绑定：inspect 形状与快照稳定性 ───────────────────────── */

#[test]
fn inspect_reports_every_position_and_keeps_baseline_stable() {
    let dir = scratch("inspect-40-35");
    let bytes = write_doc(&dir, &doc(vec![screen("MON-A", 40, bindings(35)), other_screen()]));

    let first = inspect(&dir);
    assert!(first.applicable, "reason={:?}", first.reason);
    assert_eq!(first.limit, MAX_SLOT_COUNT);
    assert_eq!(first.schema_version, SCHEMA_VERSION);
    assert_eq!(first.config_path, settings_path(&dir).display().to_string());
    assert_eq!(first.baseline, baseline_of(&bytes));
    assert!(first.can_apply());
    assert_eq!(first.screens.len(), 2);
    assert_eq!(first.screens[1].monitor_id, "MONITOR\\OTHER\\{0000-0002}\\0002");

    let target = &first.screens[0];
    assert_eq!(target.declared_slot_count, 40);
    assert_eq!(target.binding_count, 35);
    assert_eq!(target.max_slot, 34);
    assert!(target.over_capacity);
    assert_eq!(target.slots.len(), 40, "覆盖 0..max(declared, maxSlot+1, 绑定数)");
    for (index, slot) in target.slots.iter().enumerate() {
        assert_eq!(slot.index, index);
        assert_eq!(slot.slot_id, format!("i{}", index + 1));
        assert!(!slot.duplicate);
    }
    let bound = target.slots.iter().filter(|s| s.binding.is_some()).count();
    assert_eq!(bound, 35, "35 条绑定一条不少");
    assert_eq!(target.slots[0].binding.as_ref().unwrap().id, "b1");
    assert_eq!(target.slots[34].binding.as_ref().unwrap().id, "b35");
    assert_eq!(target.slots[34].binding.as_ref().unwrap().program_count, 1);
    assert!(target.slots[35].binding.is_none(), "i36 是空槽");

    assert_eq!(first.over_capacity_screens(), vec![0]);
    let note = first.read_only_note().unwrap();
    assert!(note.contains("超出当前上限 20"), "实际：{note}");
    assert!(note.contains("确认裁定前会先备份原文件"), "实际：{note}");
    assert!(!note.contains("已保留原配置备份"), "实际：{note}");

    // 基线只依赖字节：同一份文件两次调用必须相同。
    assert_eq!(first.baseline, inspect(&dir).baseline);
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 2. 正常 12 槽配置：不适用 ─────────────────────────────────────────── */

#[test]
fn inspect_is_not_applicable_for_a_normal_config() {
    let dir = scratch("normal-12");
    write_doc(&dir, &doc(vec![screen("MON-A", 12, bindings(3))]));

    let value = inspect(&dir);
    assert!(!value.applicable);
    assert_eq!(value.baseline, "");
    assert!(!value.can_apply());
    let reason = value.reason.clone().unwrap();
    assert!(reason.contains("没有任何屏超出上限 20"), "实际：{reason}");
    assert_eq!(value.screens.len(), 1);
    assert!(value.restore_usable);
    assert!(value.restore_reason.is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 3. 未来版本 / 旧版本 / 坏 JSON：不适用，写入拒绝且磁盘不变 ─────── */

#[test]
fn future_schema_is_rejected_without_touching_disk() {
    let dir = scratch("schema-5");
    let mut value = doc(vec![screen("MON-A", 40, bindings(35))]);
    value["schemaVersion"] = json!(SCHEMA_VERSION + 1);
    let before = write_doc(&dir, &value);

    let insight = inspect(&dir);
    assert!(!insight.applicable);
    assert!(insight.reason.as_deref().unwrap().contains("高于本程序支持的 4"));
    assert_eq!(insight.baseline, "");

    let request = CapApplyRequest::confirmed(0, (0..20).collect(), vec![], "v1:0:0000000000000000");
    let error = apply_in_dir(&dir, &request).unwrap_err();
    assert!(
        matches!(&error, CapError::NotApplicable(image) if image.contains("高于本程序支持的")),
        "实际：{error}"
    );
    assert_eq!(disk_bytes(&dir), before, "磁盘必须一字未改");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_per_screen_schemas_can_be_reduced_without_touching_original_before_confirmation() {
    for version in [2, 3] {
        let dir = scratch("old-per-screen");
        let mut value = doc(vec![screen("MON-A", 40, bindings(35)), other_screen()]);
        value["schemaVersion"] = json!(version);
        let before = write_doc(&dir, &value);

        let insight = inspect(&dir);
        assert!(insight.can_apply(), "{:?}", insight.reason);
        assert_eq!(insight.schema_version, version);
        let keep: Vec<_> = (0..19).chain([34]).collect();
        let dropped = dropped_ids_of(&insight, 0, &keep);
        let request = CapApplyRequest::confirmed(0, keep, dropped, insight.baseline);
        let preview = preview_in_dir(&dir, &request).unwrap();
        assert_eq!(preview.slot_count, 20);
        assert_eq!(disk_bytes(&dir), before);
        assert_eq!(backup_count(&dir, PRE_CAP_PREFIX), 0);

        let result = apply_in_dir(&dir, &request).unwrap();
        assert_eq!(std::fs::read(&result.backup_path).unwrap(), before);
        let after: Value = serde_json::from_slice(&disk_bytes(&dir)).unwrap();
        assert_eq!(after["schemaVersion"], SCHEMA_VERSION);
        assert_eq!(after["monitors"][0]["shortcuts"][19]["id"], "b35");
        assert_eq!(after["monitors"][1]["futureMonitorField"], value["monitors"][1]["futureMonitorField"]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn legacy_flat_capacity_preserves_original_bytes_and_migrates_the_confirmed_slots() {
    use astradock_gpui_prototype::config::{load_from_dir_with_primary, cap_resolve};
    let dir = scratch("old-flat");
    let before = write_doc(&dir, &json!({
        "schemaVersion": 1,
        "slotCount": 24,
        "shortcuts": bindings(21),
        "slotAppearance": { "i21": { "kind": "text", "text": "保留" } },
        "scroll": { "anchorSlotId": "i21" }
    }));

    let initial = load_from_dir_with_primary(&dir, Some("MON-PRIMARY"));
    assert!(initial.is_read_only());
    assert_eq!(std::fs::read(initial.cap_backup.unwrap()).unwrap(), before);
    assert_eq!(disk_bytes(&dir), before);

    let snapshot = cap_resolve::inspect_dir_with_primary(&dir, Some("MON-PRIMARY")).unwrap();
    assert!(snapshot.can_apply(), "{:?}", snapshot.reason);
    assert_eq!(snapshot.screens[0].monitor_id, "MON-PRIMARY");
    assert_eq!(snapshot.screens[0].declared_slot_count, 24);
    assert_eq!(snapshot.screens[0].slots[20].binding.as_ref().unwrap().id, "b21");
    let keep: Vec<_> = (0..19).chain([20]).collect();
    let request = CapApplyRequest::confirmed(
        0, keep.clone(), dropped_ids_of(&snapshot, 0, &keep), snapshot.baseline,
    );
    assert!(cap_resolve::apply_in_dir_with_primary(&dir, &request, Some("OTHER")).is_err());
    assert_eq!(disk_bytes(&dir), before);
    let preview = cap_resolve::preview_in_dir_with_primary(&dir, &request, Some("MON-PRIMARY")).unwrap();
    assert_eq!(preview.slot_count, 20);
    assert_eq!(disk_bytes(&dir), before);

    let result = cap_resolve::apply_in_dir_with_primary(&dir, &request, Some("MON-PRIMARY")).unwrap();
    assert_eq!(std::fs::read(&result.backup_path).unwrap(), before);
    let after: Value = serde_json::from_slice(&disk_bytes(&dir)).unwrap();
    assert_eq!(after["schemaVersion"], SCHEMA_VERSION);
    assert_eq!(after["monitors"][0]["id"], "MON-PRIMARY");
    assert_eq!(after["monitors"][0]["shortcuts"][19]["id"], "b21");
    assert_eq!(after["monitors"][0]["slotAppearance"]["i20"]["text"], "保留");
    assert_eq!(after["monitors"][0]["scroll"]["anchorSlotId"], "i20");

    let backup_name = std::path::Path::new(&result.backup_path).file_name().unwrap().to_str().unwrap();
    restore_in_dir(&dir, &CapRestoreRequest::confirmed(backup_name)).unwrap();
    assert_eq!(disk_bytes(&dir), before);
    assert!(load_from_dir_with_primary(&dir, Some("MON-PRIMARY")).is_read_only());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn broken_json_is_rejected_without_touching_disk() {
    let dir = scratch("bad-json");
    let broken = br#"{"schemaVersion":4,"monitors":[{"id":"MON-A","#.to_vec();
    std::fs::write(settings_path(&dir), &broken).unwrap();

    let insight = inspect(&dir);
    assert!(!insight.applicable);
    assert!(insight.reason.as_deref().unwrap().contains("无法解析"));
    assert!(!insight.restore_usable);

    let request = CapApplyRequest::confirmed(0, vec![0], vec![], "v1:0:0000000000000000");
    assert!(apply_in_dir(&dir, &request).is_err());
    assert_eq!(disk_bytes(&dir), broken, "磁盘必须一字未改");
    assert_eq!(backup_count(&dir, PRE_CAP_PREFIX), 0);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_config_is_inapplicable_and_never_creates_a_file() {
    let dir = scratch("missing");
    let insight = inspect(&dir);
    assert!(!insight.applicable);
    assert!(insight.reason.as_deref().unwrap().contains("不存在"));
    assert!(!insight.restore_usable);

    let error = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, vec![0], vec![], "v1:0:0000000000000000"),
    )
    .unwrap_err();
    assert!(matches!(error, CapError::NotApplicable(_)), "实际：{error}");
    assert!(!settings_path(&dir).exists(), "不得因裁定而创建配置文件");
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 4. 40 槽 15 绑定：槽位超限但装得下 ──────────────────────────────── */

#[test]
fn declared_overflow_with_fitting_bindings_applies_without_dropping_any() {
    let dir = scratch("40-15");
    let original = write_doc(&dir, &doc(vec![screen("MON-A", 40, bindings(15))]));

    let insight = inspect(&dir);
    assert!(insight.applicable);
    assert!(insight.screens[0].over_capacity);
    assert_eq!(insight.screens[0].slots.len(), 40);

    let keep: Vec<usize> = (0..20).collect();
    let dropped = dropped_ids_of(&insight, 0, &keep);
    assert!(dropped.is_empty(), "15 条绑定都在 keep 里，实际放弃 {dropped:?}");

    let result = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, dropped, insight.baseline.clone()),
    )
    .unwrap();
    assert!(result.ok);
    assert_eq!(result.kept, 20);
    assert_eq!(result.dropped_bindings, 0);
    assert_eq!(result.slot_count, 20);
    assert_eq!(result.remaining_over_capacity, 0);
    assert_eq!(result.baseline_after, baseline_of(&disk_bytes(&dir)));

    let after: Value = serde_json::from_slice(&disk_bytes(&dir)).unwrap();
    let profile = &after["monitors"][0];
    assert_eq!(profile["slotCount"], json!(20));
    assert_eq!(profile["shortcuts"].as_array().unwrap().len(), 15, "15 条绑定必须全保留");
    let slots: Vec<u64> = profile["shortcuts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["slot"].as_u64().unwrap())
        .collect();
    assert_eq!(slots, (0..15).collect::<Vec<u64>>(), "keep 里 15..19 是空槽，不产生绑定条目");

    // 备份字节 == 原始字节
    let backup = std::path::Path::new(&result.backup_path);
    assert_eq!(std::fs::read(backup).unwrap(), original, "备份必须是原文逐字节副本");
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 5. 40/35 → 保留 20 条绑定：重映射 + 其余屏不动 ─────────────────── */

#[test]
fn apply_remaps_kept_positions_and_preserves_other_screens() {
    let dir = scratch("apply-remap");
    let mut target = screen("MON-A", 40, bindings(35));
    target["shortcuts"][5]["futureBindingField"] = json!("keep-me");
    target["shortcuts"][5]["userIconOverride"] = json!("C:\\Icons\\six.png");
    target["slotAppearance"] = json!({
        "i1": {"kind": "text", "text": "一", "foreground": "#FFFFFFFF", "background": "#000000FF"},
        "i6": {"kind": "text", "text": "六", "foreground": "#FFFFFFFF", "background": "#000000FF"},
        "i17": {"kind": "text", "text": "十七", "foreground": "#FFFFFFFF", "background": "#000000FF"},
        "i21": {"kind": "text", "text": "越界", "foreground": "#FFFFFFFF", "background": "#000000FF"},
    });
    target["layout"] = json!({"anchor": {"x": 0.5, "y": 0.98}, "iconOrder": ["i6", "i1", "i21"]});
    target["scroll"] = json!({"anchorSlotId": "i6", "offsetFraction": 0.25});
    // 派生键不该出现在文件里；即使有，裁定后必须被删掉。
    target["capExceededMarker"] = json!({"originalSlotCount": 40, "originalBindingCount": 35, "limit": 20});
    target["capReducedSlots"] = json!({"originalSlotCount": 40, "limit": 20});

    let original = write_doc(&dir, &doc(vec![target, other_screen()]));
    let before_doc: Value = serde_json::from_slice(&original).unwrap();

    let insight = inspect(&dir);
    assert!(insight.applicable);
    // 置换：先把 slot5 提到最前，再是 0..4、6..19。验证「按 keep 原顺序 remap」。
    let keep: Vec<usize> = vec![5, 0, 1, 2, 3, 4].into_iter().chain(6..20).collect();
    let dropped = dropped_ids_of(&insight, 0, &keep);
    assert_eq!(dropped.len(), 15, "保留 20 条（slot 0..19），放弃 slot 20..34 的 15 条");

    let preview = preview_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep.clone(), dropped.clone(), insight.baseline.clone()),
    )
    .unwrap();
    assert_eq!(preview.slot_count, 20);
    assert_eq!(preview.kept_bindings, 20);
    assert_eq!(preview.dropped_bindings.len(), 15);
    assert_eq!(preview.dropped_empty, 5);
    assert_eq!(preview.remaining_over_capacity, 0);
    assert_eq!(preview.screen_index, 0);
    assert_eq!(preview.screens_after.len(), 2);
    assert_eq!(
        disk_bytes(&dir),
        original,
        "预览不得写盘：磁盘必须与预览前逐字节相同"
    );

    let result = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, dropped, insight.baseline.clone()),
    )
    .unwrap();
    assert!(result.ok);
    assert_eq!(result.kept, 20);
    assert_eq!(result.dropped_bindings, 15);
    assert_eq!(result.dropped_empty, 5);
    assert_eq!(result.slot_count, 20);
    assert_eq!(result.remaining_over_capacity, 0);

    let backup = std::path::Path::new(&result.backup_path);
    assert_eq!(std::fs::read(backup).unwrap(), original);

    let after: Value = serde_json::from_slice(&disk_bytes(&dir)).unwrap();
    let profile = &after["monitors"][0];
    let shortcuts = profile["shortcuts"].as_array().unwrap();
    assert_eq!(shortcuts.len(), 20);
    assert_eq!(profile["slotCount"], json!(20));
    let mut slots: Vec<u64> = shortcuts.iter().map(|b| b["slot"].as_u64().unwrap()).collect();
    slots.sort_unstable();
    assert_eq!(slots, (0..20).collect::<Vec<u64>>());

    // 旧 slot5（b6）→ 新 slot0，且未知字段 / 图标覆盖跟着搬。
    let moved = shortcuts.iter().find(|b| b["slot"] == json!(0)).unwrap();
    assert_eq!(moved["id"], json!("b6"));
    assert_eq!(moved["futureBindingField"], json!("keep-me"));
    assert_eq!(moved["userIconOverride"], json!("C:\\Icons\\six.png"));
    // 旧 slot0（b1）→ 新 slot1
    let second = shortcuts.iter().find(|b| b["slot"] == json!(1)).unwrap();
    assert_eq!(second["id"], json!("b1"));

    // slotAppearance 重映射：old i6 → new i1；old i1 → new i2；i17 原地；i21 丢弃
    let appearance = profile["slotAppearance"].as_object().unwrap();
    assert_eq!(appearance["i1"]["text"], json!("六"));
    assert_eq!(appearance["i2"]["text"], json!("一"));
    assert_eq!(appearance["i17"]["text"], json!("十七"));
    assert!(!appearance.contains_key("i6"), "旧键必须已被重映射掉");
    assert!(!appearance.contains_key("i21"), "未保留位置的外观条目必须丢弃");

    // iconOrder 重映射 + 丢弃越界项；scroll 锚点跟着位置搬。
    assert_eq!(profile["layout"]["iconOrder"], json!(["i1", "i2"]));
    assert_eq!(profile["scroll"]["anchorSlotId"], json!("i1"));
    assert_eq!(profile["scroll"]["offsetFraction"], json!(0.25));

    // 派生键不落盘
    assert!(profile.get("capExceededMarker").is_none());
    assert!(profile.get("capReducedSlots").is_none());

    // 其余屏深度相等（含未知字段、成员、图标覆盖）
    assert_eq!(
        after["monitors"][1], before_doc["monitors"][1],
        "其他屏必须逐字段不动"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 6. 保留的空槽只占位置、不产生绑定 ───────────────────────────────── */

#[test]
fn keeping_empty_positions_counts_toward_slot_count_only() {
    let dir = scratch("apply-empty");
    write_doc(&dir, &doc(vec![screen("MON-A", 40, bindings(35))]));
    let insight = inspect(&dir);
    let keep: Vec<usize> = (0..15).chain(35..40).collect();
    let dropped = dropped_ids_of(&insight, 0, &keep);
    assert_eq!(dropped.len(), 20, "35 条绑定保留 15 条 → 放弃 20 条");

    let result = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, dropped, insight.baseline.clone()),
    )
    .unwrap();
    assert_eq!(result.kept, 20);
    assert_eq!(result.dropped_bindings, 20);
    assert_eq!(result.dropped_empty, 0);

    let after: Value = serde_json::from_slice(&disk_bytes(&dir)).unwrap();
    let profile = &after["monitors"][0];
    assert_eq!(profile["slotCount"], json!(20));
    let shortcuts = profile["shortcuts"].as_array().unwrap();
    assert_eq!(shortcuts.len(), 15, "空槽不产生绑定条目");
    let mut slots: Vec<u64> = shortcuts.iter().map(|b| b["slot"].as_u64().unwrap()).collect();
    slots.sort_unstable();
    assert_eq!(slots, (0..15).collect::<Vec<u64>>());
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 7. 绑定落在保留的空槽之后：slot 跟着新位置号走（回归） ─────────── */

#[test]
fn apply_keeps_a_binding_behind_kept_empty_positions() {
    let dir = scratch("apply-gap-single");
    let shortcuts = vec![binding("only", 5)];
    write_doc(&dir, &doc(vec![screen("MON-A", 21, shortcuts)]));

    let insight = inspect(&dir);
    assert!(insight.applicable);
    let keep: Vec<usize> = (0..20).collect();
    let dropped = dropped_ids_of(&insight, 0, &keep);
    assert!(dropped.is_empty(), "唯一那条绑定在 keep 里，不该被放弃");

    let result = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, dropped, insight.baseline.clone()),
    )
    .expect("21 槽仅第 6 位有绑定、保留 0..19：这是合法裁定，自检不得拒它");
    assert_eq!(result.kept, 20);
    assert_eq!(result.slot_count, 20);

    let after: Value = serde_json::from_slice(&disk_bytes(&dir)).unwrap();
    let shortcuts = after["monitors"][0]["shortcuts"].as_array().unwrap();
    assert_eq!(shortcuts.len(), 1);
    assert_eq!(shortcuts[0]["slot"], json!(5), "前面 5 个保留的空槽照样占位");
    assert_eq!(shortcuts[0]["id"], json!("only"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn apply_maps_slots_across_kept_empties_with_reordering() {
    let dir = scratch("apply-gap-multi");
    let mut shortcuts = vec![binding("early", 2), binding("late", 7)];
    shortcuts.sort_by_key(|b| b["slot"].as_u64().unwrap());
    write_doc(&dir, &doc(vec![screen("MON-A", 25, shortcuts)]));

    let insight = inspect(&dir);
    assert!(insight.applicable);
    let keep: Vec<usize> = std::iter::once(7usize)
        .chain(std::iter::once(2usize))
        .chain((0..20).filter(|i| *i != 7 && *i != 2))
        .collect();
    assert_eq!(keep.len(), 20);
    let dropped = dropped_ids_of(&insight, 0, &keep);
    assert!(dropped.is_empty());

    let result = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, dropped, insight.baseline.clone()),
    )
    .expect("空槽夹在绑定之间且顺序重排，仍是合法裁定");
    assert_eq!(result.slot_count, 20);

    let after: Value = serde_json::from_slice(&disk_bytes(&dir)).unwrap();
    let shortcuts = after["monitors"][0]["shortcuts"].as_array().unwrap();
    assert_eq!(shortcuts.len(), 2);
    let by_slot = |n: u64| {
        shortcuts
            .iter()
            .find(|b| b["slot"] == json!(n))
            .unwrap_or_else(|| panic!("没有 slot={n} 的绑定"))["id"]
            .clone()
    };
    assert_eq!(by_slot(0), json!("late"), "原先在 slot7 的绑定应落到新 slot0");
    assert_eq!(by_slot(1), json!("early"), "原先在 slot2 的绑定应落到新 slot1");
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 8. 没列全 / 多列被放弃的绑定：拒绝，且不多出备份 ───────────────── */

#[test]
fn apply_refuses_when_dropped_ids_are_not_listed() {
    let dir = scratch("apply-missing-dropped");
    let before = write_doc(&dir, &doc(vec![screen("MON-A", 40, bindings(35))]));
    let insight = inspect(&dir);
    let keep: Vec<usize> = (0..20).collect();
    let backups_before = backup_count(&dir, PRE_CAP_PREFIX);

    let error = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, Vec::new(), insight.baseline.clone()),
    )
    .unwrap_err();
    assert!(
        matches!(&error, CapError::DroppedMismatch { actual, claimed } if actual.len() == 15 && claimed.is_empty()),
        "实际：{error}"
    );
    assert_eq!(disk_bytes(&dir), before, "磁盘必须一字未改");
    assert_eq!(backup_count(&dir, PRE_CAP_PREFIX), backups_before, "拒绝时不该留下本次备份");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn apply_refuses_when_dropped_ids_contain_an_extra_id() {
    let dir = scratch("apply-extra-dropped");
    let before = write_doc(&dir, &doc(vec![screen("MON-A", 40, bindings(35))]));
    let insight = inspect(&dir);
    let keep: Vec<usize> = (0..20).collect();

    // 多列一条保留下来的 id（b1 在 keep 里）
    let mut dropped = dropped_ids_of(&insight, 0, &keep);
    dropped.push("b1".to_string());
    let error = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep.clone(), dropped, insight.baseline.clone()),
    )
    .unwrap_err();
    assert!(matches!(error, CapError::DroppedMismatch { .. }), "实际：{error}");
    assert_eq!(disk_bytes(&dir), before);

    // 多列一条根本不存在的 id 也一样
    let mut ghost = dropped_ids_of(&insight, 0, &keep);
    ghost.push("ghost-binding".to_string());
    assert!(apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, ghost, insight.baseline.clone())
    )
    .is_err());
    assert_eq!(disk_bytes(&dir), before);
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 9. 基线不匹配（外部改过文件）：拒绝，磁盘保持外部改动后的样子 ───── */

#[test]
fn apply_refuses_on_baseline_mismatch() {
    let dir = scratch("apply-baseline");
    let before = write_doc(&dir, &doc(vec![screen("MON-A", 40, bindings(35))]));
    let insight = inspect(&dir);
    let keep: Vec<usize> = (0..20).collect();
    let dropped = dropped_ids_of(&insight, 0, &keep);
    let stale = insight.baseline.clone();

    let mut tampered: Value = serde_json::from_slice(&before).unwrap();
    tampered["monitors"][0]["shortcuts"][0]["name"] = json!("外部改过");
    let tampered_bytes = write_doc(&dir, &tampered);

    let error = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep.clone(), dropped.clone(), stale.clone()),
    )
    .unwrap_err();
    match error {
        CapError::StaleSnapshot { current } => {
            assert_eq!(current, baseline_of(&tampered_bytes), "必须回报磁盘当前基线");
        }
        other => panic!("期望 StaleSnapshot，实际：{other}"),
    }
    assert_eq!(disk_bytes(&dir), tampered_bytes, "磁盘必须保持外部改动后的样子");
    assert_eq!(backup_count(&dir, PRE_CAP_PREFIX), 0, "基线不匹配时不该留下备份");

    // 同一份请求用新基线预览必须通过 —— 界面重读快照后能继续。
    let refreshed = inspect(&dir);
    let preview = preview_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, dropped, refreshed.baseline.clone()),
    )
    .unwrap();
    assert_eq!(preview.slot_count, 20);
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 10. 备份读回核验：纯函数，喂被篡改的内容必须报错 ───────────────── */

#[test]
fn verify_backup_rejects_tampered_or_truncated_readback() {
    let original = br#"{"schemaVersion":4,"monitors":[]}"#;
    assert!(verify_backup(original, original).is_ok());

    let mut flipped = original.to_vec();
    flipped[3] = b'X';
    let error = verify_backup(original, &flipped).unwrap_err();
    assert!(matches!(&error, CapError::BackupVerifyFailed(m) if m.contains("备份读回校验失败")), "实际：{error}");

    let truncated = &original[..original.len() - 2];
    let error = verify_backup(original, truncated).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("读回") && message.contains("字节"), "实际：{message}");
}

/* ── 11. apply 之后能完整还原回裁定前的原始字节 ──────────────────────── */

#[test]
fn restore_brings_back_the_exact_original_bytes() {
    let dir = scratch("restore");
    let original = write_doc(
        &dir,
        &doc(vec![screen("MON-A", 40, bindings(35)), other_screen()]),
    );
    let insight = inspect(&dir);
    let keep: Vec<usize> = (0..20).collect();
    let dropped = dropped_ids_of(&insight, 0, &keep);
    let result = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, dropped, insight.baseline.clone()),
    )
    .unwrap();
    assert_ne!(disk_bytes(&dir), original, "裁定确实写入了新内容");

    let backup_name = std::path::Path::new(&result.backup_path)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(validate_backup_name(&backup_name).is_ok());

    // 还原会把**当前（已裁定）**的内容先备份 —— 它必须与裁定结果逐字节相同，
    // 这样「点一下还原看看」本身也是可回退的。
    let applied_bytes = disk_bytes(&dir);
    let restored = restore_in_dir(&dir, &CapRestoreRequest::confirmed(backup_name)).unwrap();
    assert!(restored.ok);
    assert_eq!(restored.path, settings_path(&dir).display().to_string());
    assert_eq!(disk_bytes(&dir), original, "还原后必须与裁定前逐字节相同");
    assert_eq!(backup_count(&dir, PRE_RESTORE_PREFIX), 1);
    assert_eq!(
        std::fs::read(&restored.pre_restore_backup).unwrap(),
        applied_bytes,
        "pre-restore 备份必须是还原前那一份已裁定内容"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 12. keep / screenIndex / confirm 的各种非法形状：各自拒绝 ───────── */

#[test]
fn apply_refuses_every_illegal_keep() {
    let dir = scratch("apply-keep");
    let before = write_doc(&dir, &doc(vec![screen("MON-A", 40, bindings(35))]));
    let insight = inspect(&dir);
    let baseline = insight.baseline.clone();

    let too_many: Vec<usize> = (0..21).collect();
    let empty: Vec<usize> = Vec::new();
    let repeated = vec![0usize, 1, 1, 2];
    let out_of_range = vec![0usize, 999];
    let cases: Vec<(Vec<usize>, &str)> = vec![
        (empty, "keep 为空"),
        (too_many, "超过上限"),
        (repeated, "重复下标"),
    ];
    for (keep, needle) in cases {
        let error = apply_in_dir(
            &dir,
            &CapApplyRequest::confirmed(0, keep.clone(), Vec::new(), baseline.clone()),
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains(needle), "keep={keep:?} 期望包含 {needle}，实际：{message}");
        assert!(matches!(error, CapError::BadRequest(_)), "keep={keep:?} 必须是请求错误");
        assert_eq!(disk_bytes(&dir), before, "keep={keep:?} 时磁盘必须一字未改");
    }

    // 越界下标是 KeepOutOfRange（界面要区分「位置不存在」与「请求写错」）
    let error = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, out_of_range, Vec::new(), baseline.clone()),
    )
    .unwrap_err();
    match &error {
        CapError::KeepOutOfRange { index, positions } => {
            assert_eq!(*index, 999);
            assert_eq!(*positions, 40);
        }
        other => panic!("期望 KeepOutOfRange，实际：{other}"),
    }

    // screenIndex 越界
    match apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(9, vec![0], Vec::new(), baseline.clone()),
    ) {
        Err(CapError::ScreenOutOfRange { index, screens }) => {
            assert_eq!(index, 9);
            assert_eq!(screens, 1);
        }
        other => panic!("期望 ScreenOutOfRange，实际：{other:?}"),
    }

    // 负数 keep / 负数 screenIndex 也是请求错误而不是猜测
    let mut negative_keep = CapApplyRequest::confirmed(0, vec![0], Vec::new(), baseline.clone());
    negative_keep.keep = Some(vec![-1]);
    assert!(matches!(
        apply_in_dir(&dir, &negative_keep),
        Err(CapError::BadRequest(_))
    ));
    let mut negative_screen = CapApplyRequest::confirmed(0, vec![0], Vec::new(), baseline.clone());
    negative_screen.screen_index = Some(-2);
    assert!(matches!(
        apply_in_dir(&dir, &negative_screen),
        Err(CapError::BadRequest(_))
    ));

    // confirm 缺失 / false：拒绝写入（预览不需要确认）
    let mut unconfirmed = CapApplyRequest::confirmed(0, vec![0], Vec::new(), baseline.clone());
    unconfirmed.confirm = None;
    assert!(matches!(
        apply_in_dir(&dir, &unconfirmed),
        Err(CapError::BadRequest(_))
    ));
    let mut refused =
        CapApplyRequest::confirmed(0, vec![0], Vec::new(), baseline.clone());
    refused.confirm = Some(false);
    assert!(matches!(
        apply_in_dir(&dir, &refused),
        Err(CapError::BadRequest(_))
    ));
    // 预览不写盘，因此不要求确认 —— 用一份**合法**的选择验证它确实能出结果。
    let previewable = CapApplyRequest {
        confirm: None,
        expected_baseline: Some(baseline.clone()),
        ..CapApplyRequest::default()
    };
    let mut previewable = previewable;
    previewable.screen_index = Some(0);
    previewable.keep = Some((0..20).collect());
    previewable.dropped_binding_ids = Some(dropped_ids_of(&insight, 0, &(0..20).collect::<Vec<_>>()));
    let preview = preview_in_dir(&dir, &previewable).expect("预览不写盘，不要求 confirm");
    assert_eq!(preview.slot_count, 20);

    // 缺 baseline
    let mut no_baseline = CapApplyRequest::confirmed(0, vec![0], Vec::new(), "  ");
    no_baseline.expected_baseline = None;
    assert!(matches!(
        apply_in_dir(&dir, &no_baseline),
        Err(CapError::BadRequest(_))
    ));
    assert_eq!(disk_bytes(&dir), before);
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 13. 同一 slot 重复绑定：一条都不丢，不显式放弃就拒绝 ───────────── */

#[test]
fn duplicate_slot_bindings_are_listed_and_never_silently_dropped() {
    let dir = scratch("duplicates");
    let mut shortcuts = bindings(20);
    for id in ["d1", "d2", "d3"] {
        shortcuts.push(binding(id, 5));
    }
    let before = write_doc(&dir, &doc(vec![screen("MON-A", 25, shortcuts)]));

    let insight = inspect(&dir);
    assert!(insight.applicable);
    let target = &insight.screens[0];
    assert_eq!(target.binding_count, 23);
    assert_eq!(target.max_slot, 19);
    assert_eq!(target.slots.len(), 28, "位置池 25 + 3 条追加条目");
    let duplicates: Vec<_> = target.slots.iter().filter(|s| s.duplicate).collect();
    assert_eq!(duplicates.len(), 3, "重复 slot 的其余绑定必须作为追加条目出现");
    assert_eq!(duplicates[0].index, 25);
    assert_eq!(duplicates[0].slot_id, "i26");

    let mut ids: Vec<&str> = target
        .slots
        .iter()
        .filter_map(|s| s.binding.as_ref().map(|b| b.id.as_str()))
        .collect();
    ids.sort();
    assert_eq!(ids.len(), 23);
    assert!(ids.contains(&"d1") && ids.contains(&"d2") && ids.contains(&"d3"));

    let keep: Vec<usize> = (0..20).collect();
    // 未显式放弃 → 拒绝
    let error = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep.clone(), Vec::new(), insight.baseline.clone()),
    )
    .unwrap_err();
    assert!(matches!(error, CapError::DroppedMismatch { .. }), "实际：{error}");
    assert_eq!(disk_bytes(&dir), before);

    // 显式放弃那三条 → 允许写入
    let dropped: Vec<String> = vec!["d1".into(), "d2".into(), "d3".into()];
    let result = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, dropped, insight.baseline.clone()),
    )
    .unwrap();
    assert_eq!(result.dropped_bindings, 3);
    let after: Value = serde_json::from_slice(&disk_bytes(&dir)).unwrap();
    assert_eq!(after["monitors"][0]["shortcuts"].as_array().unwrap().len(), 20);
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 14. 位置池被截断时，池外的绑定也必须被列出 ─────────────────────── */

#[test]
fn absurd_declared_slot_count_still_lists_every_binding() {
    let dir = scratch("absurd-declared");
    let mut shortcuts = bindings(2);
    shortcuts.push(binding("far", 200_000));
    write_doc(&dir, &doc(vec![screen("MON-A", 4_000_000, shortcuts)]));

    let insight = inspect(&dir);
    assert!(insight.applicable);
    let target = &insight.screens[0];
    assert_eq!(target.declared_slot_count, 4_000_000);
    assert_eq!(target.binding_count, 3);
    assert_eq!(target.max_slot, 200_000);
    assert_eq!(
        target.slots.len(),
        MAX_LISTED_SLOTS + 1,
        "位置池按上限截断，但池外的绑定作为追加条目出现"
    );
    let mut ids: Vec<&str> = target
        .slots
        .iter()
        .filter_map(|s| s.binding.as_ref().map(|b| b.id.as_str()))
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["b1", "b2", "far"]);
    assert!(target.slots[MAX_LISTED_SLOTS].duplicate);
    assert_eq!(target.slots[MAX_LISTED_SLOTS].binding.as_ref().unwrap().id, "far");
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 15. 当前配置不是健康基座时，还原必须拒绝且不多出备份 ───────────── */

#[test]
fn restore_is_refused_when_the_current_config_is_not_a_healthy_base() {
    let good_backup =
        serde_json::to_string_pretty(&doc(vec![screen("MON-A", 12, bindings(2))])).unwrap();
    let name = "settings.pre-cap-20261110-123456.json";
    let request = CapRestoreRequest::confirmed(name);

    // ① 当前是未来 schema
    {
        let dir = scratch("restore-guard-future");
        std::fs::write(dir.join(name), good_backup.as_bytes()).unwrap();
        let current = br#"{"schemaVersion": 99, "monitors": []}"#.to_vec();
        std::fs::write(settings_path(&dir), &current).unwrap();
        let error = restore_in_dir(&dir, &request).unwrap_err();
        assert!(matches!(&error, CapError::BaseNotHealthy(m) if m.contains("不是本程序支持的")), "实际：{error}");
        assert_eq!(disk_bytes(&dir), current, "拒绝时磁盘必须一字未改");
        assert_eq!(backup_count(&dir, PRE_RESTORE_PREFIX), 0, "守卫必须在备份之前");
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ② 当前是坏 JSON
    {
        let dir = scratch("restore-guard-broken");
        std::fs::write(dir.join(name), good_backup.as_bytes()).unwrap();
        let current = br#"{"schemaVersion":4,"monitors":["#.to_vec();
        std::fs::write(settings_path(&dir), &current).unwrap();
        let error = restore_in_dir(&dir, &request).unwrap_err();
        assert!(matches!(&error, CapError::BaseNotHealthy(m) if m.contains("无法解析")), "实际：{error}");
        assert_eq!(disk_bytes(&dir), current);
        assert_eq!(backup_count(&dir, PRE_RESTORE_PREFIX), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ③ 当前是非 UTF-8
    {
        let dir = scratch("restore-guard-utf8");
        std::fs::write(dir.join(name), good_backup.as_bytes()).unwrap();
        let current = vec![0xffu8, 0xfe, 0x00, 0x01];
        std::fs::write(settings_path(&dir), &current).unwrap();
        let error = restore_in_dir(&dir, &request).unwrap_err();
        assert!(matches!(&error, CapError::BaseNotHealthy(m) if m.contains("不是 UTF-8")), "实际：{error}");
        assert_eq!(disk_bytes(&dir), current);
        assert_eq!(backup_count(&dir, PRE_RESTORE_PREFIX), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ④ 当前文件不存在：不能默认为能写
    {
        let dir = scratch("restore-guard-missing");
        std::fs::write(dir.join(name), good_backup.as_bytes()).unwrap();
        let error = restore_in_dir(&dir, &request).unwrap_err();
        assert!(matches!(&error, CapError::BaseNotHealthy(m) if m.contains("不存在")), "实际：{error}");
        assert!(!settings_path(&dir).exists(), "不得因恢复而创建配置文件");
        assert_eq!(backup_count(&dir, PRE_RESTORE_PREFIX), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ⑤ 当前解析会降级（程序组结构不认识）
    {
        let dir = scratch("restore-guard-degraded");
        std::fs::write(dir.join(name), good_backup.as_bytes()).unwrap();
        let degraded = serde_json::to_string_pretty(&json!({
            "schemaVersion": SCHEMA_VERSION,
            "monitors": [{
                "id": "MON-A",
                "slotCount": 12,
                "shortcuts": [{
                    "id": "x", "slot": 0, "name": "X", "source": "C:\\x.exe", "kind": "exe",
                    "programMode": "multiple",
                    "programs": []
                }]
            }]
        }))
        .unwrap();
        std::fs::write(settings_path(&dir), degraded.as_bytes()).unwrap();
        let error = restore_in_dir(&dir, &request).unwrap_err();
        assert!(
            matches!(&error, CapError::BaseNotHealthy(m) if m.contains("已降级")),
            "实际：{error}"
        );
        assert_eq!(backup_count(&dir, PRE_RESTORE_PREFIX), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/* ── 16. inspect 必须一并报告恢复可用性，且与还原入口同源 ───────────── */

#[test]
fn inspect_reports_whether_restore_is_usable() {
    // 正常 schema 4：可恢复，但不需要裁定
    {
        let dir = scratch("inspect-restore-ok");
        write_doc(&dir, &doc(vec![screen("MON-A", 12, bindings(2))]));
        let value = inspect(&dir);
        assert!(!value.applicable);
        assert!(value.restore_usable);
        assert!(value.restore_reason.is_none());
        assert!(check_healthy_base(&dir).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }
    // 未来版本：不可恢复，inspect 本身也不适用
    {
        let dir = scratch("inspect-restore-future");
        let mut value = doc(vec![screen("MON-A", 12, bindings(2))]);
        value["schemaVersion"] = json!(SCHEMA_VERSION + 1);
        write_doc(&dir, &value);
        let insight = inspect(&dir);
        assert!(!insight.applicable);
        assert!(!insight.restore_usable);
        let reason = insight.restore_reason.unwrap();
        assert!(reason.contains("不是本程序支持的"), "实际：{reason}");
        assert!(check_healthy_base(&dir).is_err(), "两个入口必须同一套判定");
        std::fs::remove_dir_all(dir).unwrap();
    }
    // 坏 JSON：不可恢复
    {
        let dir = scratch("inspect-restore-broken");
        std::fs::write(settings_path(&dir), b"{\"schemaVersion\":4,\n").unwrap();
        let insight = inspect(&dir);
        assert!(!insight.restore_usable);
        assert!(!insight.restore_reason.as_deref().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
    // 文件不存在：不可恢复（而不是「空着就能写」）
    {
        let dir = scratch("inspect-restore-missing");
        let insight = inspect(&dir);
        assert!(!insight.restore_usable);
        assert!(insight.restore_reason.as_deref().unwrap().contains("不存在"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/* ── 17. 正常 schema 4 基座（含刚裁定完的）必须允许还原 ─────────────── */

#[test]
fn restore_accepts_a_healthy_schema4_base() {
    let dir = scratch("restore-healthy");
    let original = write_doc(&dir, &doc(vec![screen("MON-A", 40, bindings(35))]));
    let insight = inspect(&dir);
    assert!(insight.applicable);
    let keep: Vec<usize> = (0..20).collect();
    let dropped = dropped_ids_of(&insight, 0, &keep);
    let result = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, dropped, insight.baseline.clone()),
    )
    .unwrap();
    assert_ne!(disk_bytes(&dir), original);

    let after_apply = inspect(&dir);
    assert!(
        after_apply.restore_usable,
        "刚裁定完的 schema 4 必须可以恢复，否则超限保护变成了全局只读逃生口"
    );
    assert!(after_apply.restore_reason.is_none());

    let name = std::path::Path::new(&result.backup_path)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let restored = restore_in_dir(&dir, &CapRestoreRequest::confirmed(name)).unwrap();
    assert!(restored.ok);
    assert_eq!(disk_bytes(&dir), original);
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 18. 备份名白名单 ───────────────────────────────────────────────── */

#[test]
fn backup_name_whitelist_accepts_only_fixed_shapes() {
    for ok in [
        FIXED_BACKUP_NAME,
        "settings.pre-cap-20261110-123456.json",
        "settings.pre-cap-20261110-123456-1.json",
        "settings.pre-restore-20261110-123456.json",
        "settings.pre-restore-20261110-123456-2.json",
    ] {
        assert!(validate_backup_name(ok).is_ok(), "{ok} 应当被接受");
    }
    for bad in [
        "",
        "../settings.pre-cap.json",
        "..\\settings.pre-cap.json",
        "C:\\Users\\x\\settings.pre-cap.json",
        "sub/settings.pre-cap-20261110-123456.json",
        "settings.json",
        "settings.pre-cap-2026.json",
        "settings.pre-cap-20261110-abcdef.json",
        ".settings.pre-cap.json",
        "settings.pre-restore-20261110123-123456.json",
    ] {
        assert!(
            validate_backup_name(bad).is_err(),
            "{bad} 应当被拒绝"
        );
    }
}

/* ── 19. 还原拒绝坏备份名与坏内容 ───────────────────────────────────── */

#[test]
fn restore_rejects_bad_names_and_broken_content() {
    let dir = scratch("restore-guard");
    write_doc(&dir, &doc(vec![screen("MON-A", 12, bindings(2))]));
    let before = disk_bytes(&dir);

    // 名字带路径成分
    assert!(matches!(
        restore_in_dir(&dir, &CapRestoreRequest::confirmed("../settings.json")),
        Err(CapError::BackupNameRejected(_))
    ));
    // 名字合法但文件不存在
    assert!(matches!(
        restore_in_dir(
            &dir,
            &CapRestoreRequest::confirmed("settings.pre-cap-20261110-123456.json")
        ),
        Err(CapError::Io(_))
    ));

    // 坏内容的备份：名字合法、内容不可解析
    std::fs::write(
        dir.join("settings.pre-cap-20261010-101010.json"),
        br#"{"schemaVersion":4,"#,
    )
    .unwrap();
    assert!(restore_in_dir(
        &dir,
        &CapRestoreRequest::confirmed("settings.pre-cap-20261010-101010.json")
    )
    .is_err());
    assert_eq!(disk_bytes(&dir), before, "拒绝还原时磁盘必须一字未改");

    // 未来版本的备份也不还原（我们并不理解它的字段）
    std::fs::write(
        dir.join("settings.pre-cap-20261011-101010.json"),
        br#"{"schemaVersion":99,"monitors":[]}"#,
    )
    .unwrap();
    assert!(restore_in_dir(
        &dir,
        &CapRestoreRequest::confirmed("settings.pre-cap-20261011-101010.json")
    )
    .is_err());
    assert_eq!(disk_bytes(&dir), before);

    // 未确认的还原请求不写盘
    assert!(matches!(
        restore_in_dir(&dir, &CapRestoreRequest::default()),
        Err(CapError::BadRequest(_))
    ));
    assert_eq!(disk_bytes(&dir), before);
    assert_eq!(backup_count(&dir, PRE_RESTORE_PREFIX), 0);
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 20. inspect 只在固定名备份 == 当前原文时报 backupPath ───────────── */

#[test]
fn inspect_reports_fixed_backup_only_when_it_matches_the_current_bytes() {
    let dir = scratch("fixed-backup");
    let before = write_doc(&dir, &doc(vec![screen("MON-A", 40, bindings(35))]));

    // 没有固定名备份：不报路径
    assert_eq!(inspect(&dir).backup_path, None);

    // 写一份与原文一致的固定名备份：报路径
    std::fs::write(dir.join(FIXED_BACKUP_NAME), &before).unwrap();
    let value = inspect(&dir);
    assert_eq!(
        value.backup_path.as_deref(),
        Some(dir.join(FIXED_BACKUP_NAME).display().to_string().as_str())
    );

    assert!(value.read_only_note().unwrap().contains("已保留原配置备份"));

    // 原文变了（备份落后）：不再宣称已备份
    let mut changed: Value = serde_json::from_slice(&before).unwrap();
    changed["monitors"][0]["shortcuts"][0]["name"] = json!("改过");
    write_doc(&dir, &changed);
    let stale_backup = inspect(&dir);
    assert_eq!(stale_backup.backup_path, None, "过期的固定名备份不足以宣称原文已保护");
    assert!(stale_backup.read_only_note().unwrap().contains("确认裁定前会先备份原文件"));
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 22. 备份永不覆盖：连续两次裁定的备份名不同、原文各自完整 ────────── */

#[test]
fn each_apply_writes_its_own_backup_and_never_overwrites() {
    let dir = scratch("backup-unique");
    let mut second = screen("MON-A", 40, bindings(35));
    second["id"] = json!("MON-B");
    let original = write_doc(&dir, &doc(vec![screen("MON-A", 40, bindings(35)), second]));

    let insight = inspect(&dir);
    let keep: Vec<usize> = (0..20).collect();
    let dropped = dropped_ids_of(&insight, 0, &keep);
    // 第一块屏裁定完，第二块屏仍然超限。
    let first = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep.clone(), dropped, insight.baseline.clone()),
    )
    .unwrap();
    assert_eq!(first.remaining_over_capacity, 1, "另一块屏还没裁定");

    let after_first = inspect(&dir);
    assert!(after_first.applicable, "仍有屏超限 → 仍可继续裁定");
    assert_eq!(after_first.over_capacity_screens(), vec![1]);

    let dropped2 = dropped_ids_of(&after_first, 1, &keep);
    let second_result = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(1, keep, dropped2, after_first.baseline.clone()),
    )
    .unwrap();
    assert_eq!(second_result.remaining_over_capacity, 0, "两块屏都裁定完毕");
    assert_ne!(
        first.backup_path, second_result.backup_path,
        "第二次裁定不得复用/覆盖第一份备份"
    );
    assert_eq!(std::fs::read(&first.backup_path).unwrap(), original, "第一份备份仍是原文");
    assert_eq!(backup_count(&dir, PRE_CAP_PREFIX), 2);

    // 裁定完毕后不再适用，且固定名备份体系没有被动过
    let done = inspect(&dir);
    assert!(!done.applicable);
    assert!(done.reason.unwrap().contains("没有任何屏超出上限"));
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 23. 原子提交：不留临时文件，前后字节可预测 ─────────────────────── */

#[test]
fn apply_leaves_no_temporary_files_and_lands_exactly_the_expected_bytes() {
    let dir = scratch("atomic");
    write_doc(&dir, &doc(vec![screen("MON-A", 40, bindings(35))]));
    let insight = inspect(&dir);
    let keep: Vec<usize> = (0..20).collect();
    let dropped = dropped_ids_of(&insight, 0, &keep);

    let preview = preview_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep.clone(), dropped.clone(), insight.baseline.clone()),
    )
    .unwrap();
    let result = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, dropped, insight.baseline.clone()),
    )
    .unwrap();

    // 预览算出的 after 基线 == 真正写入后的基线：界面可以据此判断有没有别人插队。
    assert_eq!(preview.baseline_after, result.baseline_after);
    assert_eq!(result.baseline_after, baseline_of(&disk_bytes(&dir)));

    // 目录里只剩 settings.json 与两份备份，没有 .tmp 残渣。
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    assert!(
        !names.iter().any(|name| name.ends_with(".tmp")),
        "不得留下临时文件：{names:?}"
    );
    assert_eq!(
        names,
        vec![
            "settings.json".to_string(),
            names[1].clone(), // settings.pre-cap-<stamp>.json
        ],
        "只允许 settings.json 与本次原文备份两份文件"
    );
    assert!(
        names[1].starts_with("settings.pre-cap-")
            && names[1].ends_with(".json")
            && validate_backup_name(&names[1]).is_ok(),
        "本次备份名必须命中白名单：{}",
        names[1]
    );

    // 落盘内容能被本版本正常读回（不是「写进去就完事」）。
    let reloaded = inspect(&dir);
    assert!(!reloaded.applicable);
    assert_eq!(reloaded.schema_version, SCHEMA_VERSION);
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 24. after 状态保留未知字段，且与落盘一致 ───────────────────────── */

#[test]
fn after_state_keeps_unknown_fields_and_matches_the_disk() {
    let dir = scratch("after-fields");
    let mut target = screen("MON-A", 30, bindings(25));
    target["futureScreenField"] = json!({"a": [1, 2], "b": null});
    target["shortcuts"][3]["futureBindingField"] = json!({"deep": {"x": true}});
    write_doc(&dir, &doc(vec![target, other_screen()]));

    let insight = inspect(&dir);
    assert_eq!(insight.screens[0].slots.len(), 30);
    assert_eq!(insight.screens[0].slots[0].binding.as_ref().unwrap().program_count, 1);
    // 其余屏的程序组成员数如实上报（2 名成员）
    assert_eq!(insight.screens[1].slots[0].binding.as_ref().unwrap().program_count, 2);

    let keep: Vec<usize> = (0..20).collect();
    let dropped = dropped_ids_of(&insight, 0, &keep);
    let result = apply_in_dir(
        &dir,
        &CapApplyRequest::confirmed(0, keep, dropped, insight.baseline.clone()),
    )
    .unwrap();

    // after 投影与实际落盘一致（位置号、绑定 id 一一对应）
    let disk: Value = serde_json::from_slice(&disk_bytes(&dir)).unwrap();
    for (index, slot) in result.screens_after[0].slots.iter().enumerate() {
        assert_eq!(slot.index, index);
        let on_disk = disk["monitors"][0]["shortcuts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["slot"] == json!(index));
        match (&slot.binding, on_disk) {
            (Some(binding), Some(entry)) => assert_eq!(&binding.id, entry["id"].as_str().unwrap()),
            (None, None) => {}
            _ => panic!("位置 {index} 的绑定状态与磁盘不一致"),
        }
    }
    // 未知字段跟着保留位置的绑定一起搬走
    let kept_unknown = disk["monitors"][0]["shortcuts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == json!("b4"))
        .unwrap();
    assert_eq!(kept_unknown["futureBindingField"], json!({"deep": {"x": true}}));
    assert_eq!(disk["monitors"][0]["futureScreenField"], json!({"a": [1, 2], "b": null}));
    std::fs::remove_dir_all(dir).unwrap();
}

/* ── 21. 文件名时间戳是纯函数且形状合法 ─────────────────────────────── */

#[test]
fn stamp_is_a_pure_function_with_whitelisted_shape() {
    // 参考值由 Python datetime 独立算出（UTC），不是拿实现自己对自己。
    assert_eq!(stamp_of_unix_secs(0), "19700101-000000"); // 1970-01-01T00:00:00Z
    assert_eq!(stamp_of_unix_secs(1_794_314_096), "20261110-123456"); // 2026-11-10T12:34:56Z
    assert_eq!(stamp_of_unix_secs(951_782_400), "20000229-000000"); // 闰日
    assert_eq!(stamp_of_unix_secs(86_399), "19700101-235959"); // 当天最后一秒
    assert_eq!(stamp_of_unix_secs(4_102_444_800), "21000101-000000"); // 2100 不是闰年
    for secs in [0u64, 1, 86_399, 951_782_400, 1_794_314_096, 4_102_444_800] {
        let stamp = stamp_of_unix_secs(secs);
        assert_eq!(stamp.len(), 15, "{stamp}");
        let name = format!("{PRE_CAP_PREFIX}-{stamp}.json");
        assert!(validate_backup_name(&name).is_ok(), "{name} 必须是可还原的备份名");
    }
}
