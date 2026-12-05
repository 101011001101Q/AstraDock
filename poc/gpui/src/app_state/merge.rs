//! 三方合并与并发冲突判定：**逐条移植** 1.12.2 `poc/src-tauri/src/settings_merge.rs`。
//!
//! 为什么必须复用而不是「重新设计一个合并」：
//!
//! 1. 合并规则是用户可见语义。两个窗口先后保存同一份配置时，哪一份改动被保留、
//!    哪一次被要求「请重试」，是 1.12.2 已经发布并验收过的行为。换一套新规则
//!    等于给同一批用户换一种丢数据的方式。
//! 2. 规则本身有大量「反直觉但必要」的细节（`monitors` 按 id 而不是数组原子、
//!    `scroll` 整条原子、`slotAppearance` 按槽位身份逐键、删除与修改冲突时修改
//!    胜出、绑定编辑与准入闸门耦合）。这些细节只能照搬，不能凭直觉重写。
//!
//! 与基线的**唯一**差异是输入类型：这里直接吃 `serde_json::Value`，与 legacy 相同；
//! 因为配置层已经用 `Value` 做迁移，合并层不需要再引一套镜像类型。
//!
//! # 三方合并的基本形状
//!
//! 三个输入：`base`（这个窗口读到的基线）、`next`（基线 + 它的改动）、
//! `current`（磁盘上此刻的内容，可能已被别的窗口改过）。目标是把 `next` 相对
//! `base` 的改动应用到 `current` 上，保住别人已落盘的改动。
//!
//! # 数组不是原子编辑
//!
//! `monitors` 按 **profile id** 做三方合并：以 id 为键逐个 profile 递归合并；
//! `current` 里存在而 `next` 里没有的 profile 保留。**顺序以 `current` 为准**，
//! 本窗口新增的 profile 追加到末尾。
//!
//! 其余数组（`shortcuts`、`iconOrder`）仍然是**原子编辑**：它们是同一个屏里的
//! 一条有序列表，逐元素合并会让「重排」变成不可判定的一堆碎片。

use serde_json::Value;

use crate::config::slot_index_of_id;

/// `monitors` 数组里 profile 的身份字段名。
const PROFILE_ID_KEY: &str = "id";
/// 根上「每块屏一份」的数组键名。
const MONITORS_KEY: &str = "monitors";
/// 每屏的滚动视口状态（schema 3）。**整体是一个值**，不能逐字段合并。
const SCROLL_KEY: &str = "scroll";
const APPEARANCE_KEY: &str = "slotAppearance";

/// 通用三方合并。
pub fn merge(base: &Value, next: &Value, current: &Value) -> Value {
    if base == next {
        return current.clone();
    }
    if let (Some(before), Some(after)) = (base.as_object(), next.as_object()) {
        let mut result = current.as_object().cloned().unwrap_or_default();
        for key in before.keys() {
            if !after.contains_key(key) {
                result.remove(key);
            }
        }
        for (key, value) in after {
            match before.get(key) {
                Some(previous) => {
                    if previous != value {
                        let merged = if key == MONITORS_KEY {
                            let latest = result.get(key).cloned().unwrap_or(Value::Null);
                            merge_monitors(previous, value, &latest)
                        } else if key == SCROLL_KEY {
                            // 视口是一个**状态**，不是一个可以逐字段取的配置：
                            // 锚点来自 A 窗口、偏移来自 B 窗口会得到一个两边
                            // 都没停过的位置。所以整条以本次提交为准。
                            value.clone()
                        } else {
                            let latest = result.get(key).unwrap_or(&Value::Null);
                            merge(previous, value, latest)
                        };
                        result.insert(key.clone(), merged);
                    }
                }
                None => {
                    if key == MONITORS_KEY {
                        // 本窗口的基线里没有 monitors（形状漂移的旧文档）：
                        // 仍然按 id 合并，不能整列覆盖磁盘。
                        let latest = result.get(key).cloned().unwrap_or(Value::Null);
                        result.insert(
                            key.clone(),
                            merge_monitors(&Value::Array(Vec::new()), value, &latest),
                        );
                    } else if key == APPEARANCE_KEY {
                        // 空映射不落盘。两次「首次编辑」仍要按槽位身份合并，
                        // 而不是把磁盘上的映射整体替换。
                        let latest = result.get(key).unwrap_or(&Value::Null);
                        let merged = merge(&Value::Object(Default::default()), value, latest);
                        result.insert(key.clone(), merged);
                    } else {
                        result.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        Value::Object(result)
    } else {
        // 数组是单次编辑；null 是显式值，不是删除。
        next.clone()
    }
}

/// 按 profile `id` 三方合并 `monitors`。
///
/// 规则：
/// 1. 这个窗口没动过 `monitors`（按 id 对齐逐条比较，顺序变化不算编辑）→ 用 `current`。
/// 2. 逐 id 做子配置三方合并。
/// 3. **顺序以 `current` 为准**，`next` 独有的新 id 追加到末尾。
/// 4. 删除/修改冲突：修改胜出（与 git 的 delete/modify 一致）。
fn merge_monitors(base: &Value, next: &Value, current: &Value) -> Value {
    let (Some(base_arr), Some(next_arr)) = (base.as_array(), next.as_array()) else {
        // 形状不是数组：不是能安全合并的编辑，整体采信 next。
        return next.clone();
    };
    let empty: Vec<Value> = Vec::new();
    let cur_arr: &Vec<Value> = current.as_array().unwrap_or(&empty);

    let (Some(base_map), Some(next_map), Some(cur_map)) = (
        profiles_by_id(base_arr),
        profiles_by_id(next_arr),
        profiles_by_id(cur_arr),
    ) else {
        return next.clone();
    };

    // 这个窗口动过 monitors 没有：按 id 对齐比较，忽略顺序。
    if base_map == next_map {
        return current.clone();
    }

    let mut out: Vec<Value> = Vec::new();

    // ① 以 current 的顺序为骨架。
    for item in cur_arr {
        let Some(id) = item.get(PROFILE_ID_KEY).and_then(|v| v.as_str()) else {
            out.push(item.clone());
            continue;
        };
        let key = id.to_lowercase();
        let base_item = base_map.get(&key);
        let next_item = next_map.get(&key);
        match (base_item, next_item) {
            // 本窗口删掉了这块屏。磁盘上也被改过 → 修改胜出，保留磁盘版本。
            (Some(before), None) => {
                if *before != *item {
                    out.push(item.clone());
                }
            }
            // 本窗口改过 / 没改过：都按 id 做三方合并。
            (Some(before), Some(after)) => out.push(merge_profile(before, after, item)),
            // 本窗口新增的屏；别的窗口也建了同 id → 取并集。
            (None, Some(after)) => out.push(merge_new_profile(after, item)),
            // 别的窗口新增的屏（本窗口基线里没有，也没动）→ 原样保留。
            (None, None) => out.push(item.clone()),
        }
    }

    // ② 本窗口新增、磁盘上还没有的屏：按 next 的顺序追加。
    for item in next_arr {
        let Some(id) = item.get(PROFILE_ID_KEY).and_then(|v| v.as_str()) else {
            out.push(item.clone());
            continue;
        };
        if cur_map.contains_key(&id.to_lowercase()) {
            continue;
        }
        // 基线里有它 → 本窗口删掉了，保持删除。
        if base_map.contains_key(&id.to_lowercase()) {
            continue;
        }
        out.push(item.clone());
    }

    Value::Array(out)
}

fn merge_profile(base: &Value, next: &Value, current: &Value) -> Value {
    let mut result = merge(base, next, current);
    let Some(params) = result.get_mut("params").and_then(Value::as_object_mut) else {
        return result;
    };
    // Merge the coordinates independently; carry the matching legacy percentage
    // from whichever edit actually moved that axis.
    for (path, key) in [
        ("/layout/anchor/x", "defaultPositionX"),
        ("/layout/anchor/y", "defaultPositionY"),
    ] {
        let (Some(before), Some(wanted), Some(latest)) =
            (
                base.pointer(path).and_then(Value::as_f64),
                next.pointer(path).and_then(Value::as_f64),
                current.pointer(path).and_then(Value::as_f64),
            )
        else {
            continue;
        };
        let winner = if wanted != before {
            next
        } else if latest != before {
            current
        } else {
            continue;
        };
        match winner.get("params").and_then(|map| map.get(key)) {
            Some(value) => {
                params.insert(key.into(), value.clone());
            }
            None => {
                params.remove(key);
            }
        }
    }
    result
}

/// 同 id 的「并发新增」合并：两边都没有基线，做**字段级并集**。
fn merge_new_profile(next: &Value, current: &Value) -> Value {
    match (next.as_object(), current.as_object()) {
        (Some(after), Some(latest)) => {
            let mut out = after.clone();
            for (key, cv) in latest {
                match out.get(key) {
                    Some(nv) if nv.is_object() && cv.is_object() => {
                        // 视口是状态而不是配置：两边各自「新建同一块屏」时
                        // 递归并集只会得到一个谁也不在的位置。以本次为准。
                        if key == SCROLL_KEY {
                            continue;
                        }
                        let merged = merge_new_profile(nv, cv);
                        out.insert(key.clone(), merged);
                    }
                    Some(nv) if nv.is_array() && cv.is_array() => {
                        let merged = merge_new_array(nv, cv);
                        out.insert(key.clone(), merged);
                    }
                    Some(_) => {}
                    // 磁盘独有的字段：保留。丢掉它就是静默数据丢失。
                    None => {
                        out.insert(key.clone(), cv.clone());
                    }
                }
            }
            Value::Object(out)
        }
        // 形状不是对象：本次是正在提交的意图。
        _ => next.clone(),
    }
}

/// [`merge_new_profile`] 里的数组并集。
fn merge_new_array(next: &Value, current: &Value) -> Value {
    let (Some(next_items), Some(cur_items)) = (next.as_array(), current.as_array()) else {
        return next.clone();
    };
    let id_of = |v: &Value| {
        v.get(PROFILE_ID_KEY)
            .and_then(|x| x.as_str())
            .map(str::to_string)
    };

    if next_items.iter().all(|v| id_of(v).is_some())
        && cur_items.iter().all(|v| id_of(v).is_some())
    {
        let mut out = next_items.clone();
        let mut seen: Vec<String> = next_items.iter().filter_map(id_of).collect();
        for item in cur_items {
            let id = id_of(item).unwrap_or_default();
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            out.push(item.clone());
        }
        return Value::Array(out);
    }

    if next_items.iter().all(|v| v.is_string()) && cur_items.iter().all(|v| v.is_string()) {
        let mut out: Vec<Value> = cur_items.to_vec();
        for item in next_items {
            if !out.contains(item) {
                out.push(item.clone());
            }
        }
        return Value::Array(out);
    }

    next.clone()
}

/// `monitors` → `id -> profile` 映射。id 缺失或重复时返回 `None`。
fn profiles_by_id(list: &[Value]) -> Option<std::collections::HashMap<String, Value>> {
    let mut map = std::collections::HashMap::with_capacity(list.len());
    for item in list {
        let id = item.get(PROFILE_ID_KEY)?.as_str()?;
        let key = id.to_lowercase();
        if map.contains_key(&key) {
            return None;
        }
        map.insert(key, item.clone());
    }
    Some(map)
}

/// 一屏里耦合的三项集合数据：`shortcuts` / `layout.iconOrder` / `slotCount`。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CoupledGroup {
    shortcuts: Option<Value>,
    order: Option<Value>,
    slot_count: Option<Value>,
}

impl CoupledGroup {
    fn of(profile: Option<&Value>) -> Self {
        Self {
            shortcuts: profile.and_then(|p| p.get("shortcuts")).cloned(),
            order: profile
                .and_then(|p| p.pointer("/layout/iconOrder"))
                .cloned(),
            slot_count: profile.and_then(|p| p.get("slotCount")).cloned(),
        }
    }

    /// 只看绑定：准入闸门只约束「写绑定」这一类编辑。
    fn shortcuts_edit(&self, other: &Self) -> bool {
        self.shortcuts != other.shortcuts
    }
}

/// 拖入开关门禁值的归一化：缺省 = 开启，显式 false = 关闭，非法值 = 关闭。
fn shortcut_drop_gate_of(value: Option<Value>) -> Option<Value> {
    Some(match value {
        Some(Value::Bool(flag)) => Value::Bool(flag),
        None => Value::Bool(true),
        Some(_) => Value::Bool(false),
    })
}

/// 准入闸门：启用开关、拖入开关、Dock 开关、桌面层级。
fn gates_of(
    profile: Option<&Value>,
) -> (Option<Value>, Option<Value>, Option<Value>, Option<Value>) {
    (
        profile.and_then(|p| p.get("enabled")).cloned(),
        shortcut_drop_gate_of(
            profile
                .and_then(|p| p.pointer("/params/enableShortcutDrop"))
                .cloned(),
        ),
        profile.and_then(|p| p.pointer("/params/enableDock")).cloned(),
        profile
            .and_then(|p| p.pointer("/layout/desktopLayer"))
            .cloned(),
    )
}

/// 外观条目 vs 槽位数：本窗口给某个槽位设了文字，而另一个窗口把槽位数缩到
/// 它**渲染不到**的范围（或反过来）→ 冲突，请重试。
///
/// 这不是「合并粒度」问题：`slotAppearance` 按槽位键逐键合并是对的，但
/// 「i99 有文字」与 `slotCount = 12` 不能同时为真 —— 归一化之后那条文字还在
/// 文件里，却永远渲染不到，用户看到的是「我的文字丢了」，而没有任何报错。
/// 这类「两个结论互相矛盾」只能靠拒绝。
fn check_appearance_against_slot_count(
    id: &str,
    before: &Value,
    after: Option<&Value>,
    latest: Option<&Value>,
) -> Result<(), String> {
    let Some(after) = after else { return Ok(()) };
    let Some(latest) = latest else { return Ok(()) };
    let count = |v: &Value| v.get("slotCount").and_then(Value::as_u64);
    for (appearance_side, count_side) in [(after, latest), (latest, after)] {
        if count(before) == count(count_side) {
            continue;
        }
        let Some(merged_count) = count(count_side) else { continue };
        let Some(map) = appearance_side
            .get(APPEARANCE_KEY)
            .and_then(Value::as_object)
        else {
            continue;
        };
        for (key, value) in map {
            if before.get(APPEARANCE_KEY).and_then(|m| m.get(key)) == Some(value) {
                continue;
            }
            let Some(index) = slot_index_of_id(key) else { continue };
            if u64::from(index) >= merged_count {
                return Err(format!(
                    "显示器 {id} 的槽位文字（{key}）与槽位数量（{merged_count}）互相矛盾，已被其他窗口改变，请重试"
                ));
            }
        }
    }
    Ok(())
}

/// 在应用本次编辑前，判定它与别人已落盘的改动是否冲突。
pub fn check_shortcut_conflicts(base: &Value, next: &Value, current: &Value) -> Result<(), String> {
    if has_monitors(base) || has_monitors(next) {
        return check_profile_conflicts(base, next, current);
    }
    check_root_conflicts(base, next, current)
}

fn has_monitors(v: &Value) -> bool {
    v.get(MONITORS_KEY).is_some_and(|m| m.is_array())
}

/// schema 1 形态（根上直接放 shortcuts / layout / params）的冲突检查。
fn check_root_conflicts(base: &Value, next: &Value, current: &Value) -> Result<(), String> {
    let group = CoupledGroup::of(Some(base));
    if group != CoupledGroup::of(Some(next)) && group != CoupledGroup::of(Some(current)) {
        return Err("快捷方式或排序已被其他窗口修改，请重试".to_string());
    }
    if group.shortcuts_edit(&CoupledGroup::of(Some(next)))
        && gates_of(Some(base)) != gates_of(Some(current))
    {
        return Err("拖入开关或桌面层级已变化，请重试".to_string());
    }
    Ok(())
}

/// 每屏的冲突检查。
fn check_profile_conflicts(base: &Value, next: &Value, current: &Value) -> Result<(), String> {
    let base_list = base.get(MONITORS_KEY).and_then(|v| v.as_array());
    let next_list = next.get(MONITORS_KEY).and_then(|v| v.as_array());
    let cur_map = current
        .get(MONITORS_KEY)
        .and_then(|v| v.as_array())
        .and_then(|list| profiles_by_id(list))
        .unwrap_or_default();

    let empty: Vec<Value> = Vec::new();
    let base_map = base_list
        .and_then(|l| profiles_by_id(l))
        .unwrap_or_default();
    let next_map = next_list
        .and_then(|l| profiles_by_id(l))
        .unwrap_or_default();

    // 这个窗口**改动过**的屏：先按基线顺序，再看它新增/删除的屏。
    let mut ids: Vec<String> = Vec::new();
    for list in [base_list.unwrap_or(&empty), next_list.unwrap_or(&empty)] {
        for item in list {
            if let Some(id) = item.get(PROFILE_ID_KEY).and_then(|v| v.as_str()) {
                let key = id.to_lowercase();
                if !ids.contains(&key) {
                    ids.push(key);
                }
            }
        }
    }

    for id in ids {
        let before = base_map.get(&id);
        let after = next_map.get(&id);
        let latest = cur_map.get(&id);
        let Some(before) = before else {
            // 并发创建无法并集两套互不相容的槽位集合：不同绑定 id 可能占同一槽位。
            if let (Some(after), Some(latest)) = (after, latest) {
                let proposed = CoupledGroup::of(Some(after));
                let existing = CoupledGroup::of(Some(latest));
                let both_bound = [&proposed.shortcuts, &existing.shortcuts]
                    .into_iter()
                    .all(|bindings| {
                        bindings
                            .as_ref()
                            .and_then(Value::as_array)
                            .is_some_and(|items| !items.is_empty())
                    });
                if (both_bound && proposed.shortcuts != existing.shortcuts)
                    || proposed.order != existing.order
                    || proposed.slot_count != existing.slot_count
                {
                    return Err(format!("显示器 {id} 的槽位配置已被其他窗口创建，请重试"));
                }
            }
            continue;
        };
        let group_before = CoupledGroup::of(Some(before));
        let group_after = CoupledGroup::of(after);
        check_appearance_against_slot_count(&id, before, after, latest)?;
        if group_before == group_after {
            continue;
        }
        if group_before != CoupledGroup::of(latest) {
            return Err(format!(
                "快捷方式、槽位或排序已被其他窗口修改（显示器 {id}），请重试"
            ));
        }
        // 只有绑定被这个窗口改动时才依赖准入闸门；颜色/位置等仍然合并。
        if group_before.shortcuts_edit(&group_after) && gates_of(Some(before)) != gates_of(latest) {
            return Err(format!("拖入开关或桌面层级已变化（显示器 {id}），请重试"));
        }
    }
    Ok(())
}

/// 生产保存路径的**纯编排**：先判冲突，再合并。
pub fn merge_for_save(base: &Value, next: &Value, current: &Value) -> Result<Value, String> {
    // 身份缺失/重复要在合并的兼容回退把整列覆盖之前拒绝。
    for snapshot in [base, next, current] {
        if let Some(profiles) = snapshot.get(MONITORS_KEY).and_then(Value::as_array) {
            if profiles_by_id(profiles).is_none() {
                return Err("显示器配置身份缺失或重复，拒绝合并".into());
            }
        }
    }
    check_shortcut_conflicts(base, next, current)?;
    Ok(merge(base, next, current))
}
