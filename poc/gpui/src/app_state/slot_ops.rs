//! 槽位与绑定的**纯操作**：逐条移植 1.12.2 `settings/store.ts` 的
//! `removeSlot` / `moveSlot` / `reorderSlots` / `normalizeIconOrder` 语义。
//!
//! 为什么单独成文件并且只收 `MonitorProfile`：
//!
//! 1. 这些操作**最容易错**（删一个槽要联动绑定、文字外观、显示顺序与滚动锚点
//!    四处身份重映射），而它们全都与磁盘、窗口、IPC 无关，可以在普通单测里
//!    逐条钉住。
//! 2. 设置页与 Dock 共用同一套编辑：任何一处自己实现一遍「删槽」，就会出现
//!    「设置页里前移了、Dock 上没前移」这种只在一边可见的错位。
//!
//! # 身份 vs 位置
//!
//! `slot`（0 基下标）只是**显示位置**；`i1..i20` 才是身份，绑定、文字外观、
//! 图标草稿都挂在身份上。所以删除一个槽位时，凡是按身份存的数据都要重映射，
//! 否则用户看到的是「文字跑到隔壁图标上了」。

use crate::config::{
    is_slot_id, slot_index_of_id, SlotAppearance, SlotBinding, MonitorProfile, ScrollState,
    MAX_SLOT_COUNT,
};

/// 0 基下标 → 槽位身份（`0` → `i1`）。
pub fn slot_id_of(index: u32) -> String {
    format!("i{}", index + 1)
}

/// 本屏的**规范化显示顺序**：用户存过的合法身份在前，其余按 `iN` 升序补足。
///
/// 与 TS `normalizedDisplayOrder` 同一算法：`firstEmptySlot`、滚动锚点回退与
/// 删除槽位的「尾部」判断都必须是同一个结果。
pub fn normalized_display_order(profile: &MonitorProfile) -> Vec<String> {
    let mut names: Vec<String> = (0..profile.slot_count).map(slot_id_of).collect();
    let saved: Vec<String> = profile
        .layout
        .icon_order
        .clone()
        .unwrap_or_default()
        .into_iter()
        .filter(|name| names.contains(name))
        .collect::<Vec<_>>();
    let mut out: Vec<String> = Vec::new();
    for name in saved {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    for name in names.drain(..) {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// 追加一个空槽（到末尾）。达到 20 上限时返回 `Err`，**不自动挤掉**任何绑定。
pub fn append_empty_slot(profile: &mut MonitorProfile) -> Result<u32, String> {
    if profile.slot_count >= MAX_SLOT_COUNT {
        return Err(format!(
            "已达槽位上限 {MAX_SLOT_COUNT} 个，无法再新增槽位"
        ));
    }
    if profile.shortcuts.len() as u32 >= MAX_SLOT_COUNT {
        return Err(format!("绑定数已达上限 {MAX_SLOT_COUNT} 个，无法再新增槽位"));
    }
    let slot = profile.slot_count;
    profile.slot_count += 1;
    Ok(slot)
}

/// 删除一个槽位，并把它带走的身份按「删了下标 k」重映射。
///
/// 规则（spec F17a 逐条）：
///
/// | 数据 | 处理 |
/// |---|---|
/// | 该槽的绑定 | 移除 |
/// | 下标 > slot 的绑定 | `slot -= 1`（前移） |
/// | `slotAppearance` 键 | 按身份重映射；被删身份移除 |
/// | `layout.iconOrder` | 移除被删身份，其余前移，相对顺序不变 |
/// | `scroll.anchorSlotId` | 指向被删项时回退一格；否则前移 |
/// | `slotCount` | 减一（至少保留 1） |
///
/// **不认识的身份键原样保留**：它们是未来版本或手改数据，静默丢就是数据丢失。
pub fn remove_slot(profile: &mut MonitorProfile, slot: u32) -> Result<(), String> {
    if slot >= profile.slot_count {
        return Err(format!(
            "槽位 {} 不存在（当前共 {} 个）",
            slot + 1,
            profile.slot_count
        ));
    }
    if profile.slot_count <= 1 {
        return Err("至少保留 1 个槽位，无法再删除".to_string());
    }
    let removed_id = slot_id_of(slot);
    let remap = |name: &str| -> Option<String> {
        if name == removed_id {
            return None;
        }
        let Some(index) = slot_index_of_id(name) else {
            // 本版本不认识的键原样保留，不静默丢。
            return Some(name.to_string());
        };
        Some(slot_id_of(if index > slot { index - 1 } else { index }))
    };

    // ① 绑定：删掉被删槽位上那条，其余下标 > slot 的前移。
    profile.shortcuts.retain(|b| b.slot != slot);
    for binding in &mut profile.shortcuts {
        if binding.slot > slot {
            binding.slot -= 1;
        }
    }
    profile.shortcuts.sort_by_key(|b| b.slot);

    // ② 槽位外观：键按身份前移。
    let before: std::collections::BTreeMap<String, SlotAppearance> =
        std::mem::take(&mut profile.slot_appearance);
    for (key, value) in before {
        if let Some(next) = remap(&key) {
            profile.slot_appearance.insert(next, value);
        }
    }

    // ③ 显示顺序：移除被删身份，其余按身份前移，相对顺序不变。
    if let Some(order) = profile.layout.icon_order.clone() {
        let mut remapped: Vec<String> = Vec::new();
        for name in order {
            if let Some(next) = remap(&name) {
                if !remapped.contains(&next) {
                    remapped.push(next);
                }
            }
        }
        profile.layout.icon_order = Some(remapped);
    }

    // ④ 滚动锚点：指向被删项时回退到前一个位置，否则前移。
    if let Some(scroll) = profile.scroll.clone() {
        let anchor = if scroll.anchor_slot_id == removed_id {
            let fallback = if slot > 0 { slot - 1 } else { 0 };
            slot_id_of(fallback)
        } else {
            match slot_index_of_id(&scroll.anchor_slot_id) {
                Some(index) if index > slot => slot_id_of(index - 1),
                _ => scroll.anchor_slot_id.clone(),
            }
        };
        profile.scroll = Some(ScrollState {
            anchor_slot_id: anchor,
            offset_fraction: scroll.offset_fraction,
        });
    }

    profile.slot_count -= 1;
    Ok(())
}

/// 用**稳定槽位身份**整次重排（快捷方式长按拖动）。
///
/// - 没在这次拖动里出现的身份按原顺序接在末尾，不静默丢弃；
/// - 只接受合法身份（`i1..i20`），其余忽略；
/// - **一次**写入整份顺序，不产生中间态。
pub fn reorder_slots(profile: &mut MonitorProfile, order: &[String]) -> Result<(), String> {
    let current = normalized_display_order(profile);
    let mut next: Vec<String> = Vec::new();
    for name in order {
        if !is_slot_id(name) {
            continue;
        }
        if !current.contains(name) {
            continue;
        }
        if !next.contains(name) {
            next.push(name.clone());
        }
    }
    for name in current {
        if !next.contains(&name) {
            next.push(name);
        }
    }
    if next == normalized_display_order(profile) {
        return Ok(());
    }
    profile.layout.icon_order = Some(next);
    Ok(())
}

/// 上移/下移一个显示位置（`-1` 上移，`1` 下移）。
pub fn move_slot(profile: &mut MonitorProfile, slot: u32, direction: i32) -> Result<(), String> {
    if !matches!(direction, -1 | 1) {
        return Err("方向只能是 -1 或 1".to_string());
    }
    let mut order = normalized_display_order(profile);
    let name = slot_id_of(slot);
    let Some(from) = order.iter().position(|n| *n == name) else {
        return Err(format!("槽位 {name} 不在显示顺序里"));
    };
    let to = from as i32 + direction;
    if to < 0 || to as usize >= order.len() {
        return Err("槽位已在边界".to_string());
    }
    order.swap(from, to as usize);
    profile.layout.icon_order = Some(order);
    Ok(())
}

/// 在指定槽位新增一条绑定。**只允许空槽**，重复 id 拒绝。
pub fn add_binding(
    profile: &mut MonitorProfile,
    slot: u32,
    name: String,
    source: String,
    kind: String,
    resolved_target: Option<crate::config::AppKind>,
) -> Result<(), String> {
    if slot >= profile.slot_count {
        return Err(format!(
            "槽位 {} 不存在（当前共 {} 个）",
            slot + 1,
            profile.slot_count
        ));
    }
    if profile.shortcuts.iter().any(|b| b.slot == slot) {
        return Err(format!("槽位 {} 已被占用，请先移除再绑定", slot + 1));
    }
    if profile.shortcuts.len() as u32 >= MAX_SLOT_COUNT {
        return Err(format!("绑定数已达上限 {MAX_SLOT_COUNT} 个"));
    }
    if source.trim().is_empty() {
        return Err("绑定来源不能为空".to_string());
    }
    let id = crate::config::binding_id_for(&source);
    if profile.shortcuts.iter().any(|b| b.id == id) {
        return Err(format!("该来源已绑定在别处（id {id}）"));
    }
    let name = if name.trim().is_empty() {
        std::path::Path::new(source.trim())
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(source.trim())
            .to_string()
    } else {
        name
    };
    let mut binding = SlotBinding {
        id,
        slot,
        name,
        source: source.trim().to_string(),
        kind,
        resolved_target,
        ..SlotBinding::default()
    };
    // 旧绑定在 v4 里也要有成员（启动真源），与 normalize 的回落口径一致。
    crate::config::normalize_program_binding(&mut binding);
    profile.shortcuts.push(binding);
    profile.shortcuts.sort_by_key(|b| b.slot);
    Ok(())
}

/// 按槽位移除绑定：只清绑定，**不删槽位**、不动文字外观。
pub fn remove_binding(profile: &mut MonitorProfile, slot: u32) -> Result<(), String> {
    let before = profile.shortcuts.len();
    profile.shortcuts.retain(|b| b.slot != slot);
    if profile.shortcuts.len() == before {
        return Err(format!("槽位 {} 上没有任何绑定", slot + 1));
    }
    Ok(())
}

/// 修改槽位绑定的用户可见字段（名称 / 图标覆盖 / 来源）。
///
/// `source` 变化会重新派生绑定 id —— 但**不允许**改到与别的绑定撞 id。
pub fn update_binding(
    profile: &mut MonitorProfile,
    slot: u32,
    name: Option<String>,
    user_icon_override: Option<Option<String>>,
    source: Option<String>,
) -> Result<(), String> {
    // 冲突检查必须在拿可变借用之前算完：一边 `iter_mut` 一边 `iter` 是借用错误。
    let derived_id = source
        .as_deref()
        .map(|s| crate::config::binding_id_for(s.trim()));
    if let Some(id) = &derived_id {
        if profile
            .shortcuts
            .iter()
            .any(|b| b.id == *id && b.slot != slot)
        {
            return Err(format!("该来源已绑定在别处（id {id}）"));
        }
    }
    let Some(binding) = profile.shortcuts.iter_mut().find(|b| b.slot == slot) else {
        return Err(format!("槽位 {} 上没有绑定", slot + 1));
    };
    if let Some(name) = name {
        if name.trim().is_empty() {
            return Err("名称不能为空".to_string());
        }
        binding.name = name;
    }
    if let Some(icon) = user_icon_override {
        binding.user_icon_override = icon.filter(|s| !s.trim().is_empty());
    }
    if let Some(source) = source {
        let trimmed = source.trim();
        if trimmed.is_empty() {
            return Err("来源不能为空".to_string());
        }
        let id = derived_id.clone().unwrap_or_else(|| crate::config::binding_id_for(trimmed));
        binding.id = id;
        binding.source = trimmed.to_string();
    }
    crate::config::normalize_program_binding(binding);
    Ok(())
}
