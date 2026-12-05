//! 快捷方式区两种重置（spec v1.25 F13c）的纯逻辑。
//!
//! ## 两种语义不能合并
//!
//! | 菜单项 | 动什么 | 保留什么 |
//! |---|---|---|
//! | 仅重置图标数量 | 槽位数回到 12（优先删空槽，再从显示尾部删绑定） | 所有能保留的绑定、顺序、每个槽的外观身份 |
//! | 重置快捷方式区所有图标 | 12 个默认空槽 + 清空绑定/外观/顺序 | 本屏参数、位置、启用状态、声音、运行提醒、其他屏 |
//!
//! 第一项的难点是「删哪些槽」：用户有 15 槽、11 空 4 绑定，从头截断会
//! 删掉绑定；先删空槽才能全保住。而「尾部」必须按**显示顺序**算，不是按
//! 槽位号 —— 用户拖过顺序后两者不同，确认框里列的名字必须与眼前的图标
//! 一致（旧实现按物理 slot 降序排，主审已抓过一次）。
//!
//! 第二项的风险是「顺手动到别的东西」：参数、位置、启用、声音、运行提醒
//! 全都不属于快捷方式区。这里用 PRESERVED_FIELDS 把清单钉在代码里，
//! 它同时是测试断言表。
//!
//! ## 失败必须回滚
//!
//! 本模块只做「算」与「构造新 profile」，**不改任何传入值**。调用方拿到
//! 新 profile 后一次性替换；替换失败（或随后保存失败）时拿旧 profile 还原，
//! 因此不存在半重置状态。

use crate::config::{
    normalize_settings, MonitorProfile, Settings, SlotAppearance, SlotBinding, DEFAULT_SLOT_COUNT,
};

/// 重置后必须保持原样的字段（F13c 原文清单，同时是测试断言表）。
pub const PRESERVED_FIELDS: &[&str] = &[
    "params",
    "anchor",
    "enabled",
    "sound",
    "runningIndicatorEnabled",
    "otherMonitors",
];

/// 一条将被移除的绑定（带应用名，供确认文案逐个列出）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedBinding {
    pub slot: u32,
    pub name: String,
}

/// 「仅重置图标数量」的计算结果。**只描述，不执行。**
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetCountPlan {
    pub target_count: u32,
    /// 将被移除的已绑定槽位（按显示顺序从尾部开始）。
    /// 非空 = 必须先确认，且确认文案要逐个列出这些名字。
    pub removed_bindings: Vec<RemovedBinding>,
    /// 预计移除的空槽数（仅告知，不需要确认）。
    pub removed_empty_slots: u32,
    /// 执行后补上的空槽数（原槽位少于目标时）。
    pub added_empty_slots: u32,
    /// 执行后保留的绑定条数。
    pub kept_bindings: u32,
    /// 是否需要用户确认（= 会移除已绑定槽位）。
    pub requires_confirm: bool,
    /// 本次操作实际生效的显示顺序（供确认文案与调试核对）。
    pub display_order: Vec<u32>,
}

impl ResetCountPlan {
    /// 一句话确认文案；列出将被移除的应用名（F13c 强制要求）。
    pub fn confirm_message(&self) -> String {
        if self.removed_bindings.is_empty() {
            return format!(
                "将把槽位数重置为 {}：移除 {} 个空槽，保留全部 {} 个绑定。",
                self.target_count, self.removed_empty_slots, self.kept_bindings
            );
        }
        let names: Vec<String> = self
            .removed_bindings
            .iter()
            .map(|b| format!("{}（槽位 {}）", b.name, b.slot + 1))
            .collect();
        format!(
            "将把槽位数重置为 {}。绑定多于目标数量，以下应用将从尾部移除：{}。其余 {} 个绑定保留。",
            self.target_count,
            names.join("、"),
            self.kept_bindings
        )
    }
}

/// 显示顺序：优先 layout.icon_order，缺失/不完整时退回槽位号升序。
///
/// 与 Dock 的真实显示顺序同源（F28f「两种样式共用同一套绑定、顺序」）。
pub fn display_slots(profile: &MonitorProfile) -> Vec<u32> {
    let count = profile.slot_count;
    let mut order: Vec<u32> = Vec::new();
    if let Some(icon_order) = &profile.layout.icon_order {
        for name in icon_order {
            let Some(index) = crate::config::slot_index_of_id(name) else {
                continue;
            };
            if index >= count || order.contains(&index) {
                continue;
            }
            order.push(index);
        }
    }
    for slot in 0..count {
        if !order.contains(&slot) {
            order.push(slot);
        }
    }
    order
}

fn bound_of(profile: &MonitorProfile) -> Vec<u32> {
    profile
        .shortcuts
        .iter()
        .filter(|b| !b.source.trim().is_empty())
        .map(|b| b.slot)
        .collect()
}

fn name_of(profile: &MonitorProfile, slot: u32) -> String {
    profile
        .shortcuts
        .iter()
        .find(|b| b.slot == slot)
        .map(|b| {
            if b.name.trim().is_empty() {
                format!("槽位 {}", slot + 1)
            } else {
                b.name.clone()
            }
        })
        .unwrap_or_else(|| format!("槽位 {}", slot + 1))
}

/// 计算「仅重置图标数量」。
///
/// 顺序不能换：
/// 1. 当前 <= 目标：不删任何绑定，只补空槽到目标。
/// 2. 当前 > 目标：先从**显示尾部**删空槽，直到降到目标或没有空槽。
/// 3. 仍超：再从显示尾部删已绑定槽位，逐个记下名字（需要确认）。
pub fn plan_reset_count(profile: &MonitorProfile, target: u32) -> ResetCountPlan {
    let target = target.max(1);
    let order = display_slots(profile);
    let bound = bound_of(profile);
    let count = profile.slot_count;

    if count <= target {
        return ResetCountPlan {
            target_count: target,
            removed_bindings: Vec::new(),
            removed_empty_slots: 0,
            added_empty_slots: target - count,
            kept_bindings: bound.len() as u32,
            requires_confirm: false,
            display_order: order,
        };
    }

    let mut need = count - target;
    let mut removed_empty_slots = 0u32;
    let mut removed_bindings: Vec<RemovedBinding> = Vec::new();

    // (1) 先从显示尾部删空槽。
    for slot in order.iter().rev() {
        if need == 0 {
            break;
        }
        if bound.contains(slot) {
            continue;
        }
        removed_empty_slots += 1;
        need -= 1;
    }
    // (2) 仍不够，再从显示尾部删已绑定槽。
    if need > 0 {
        for slot in order.iter().rev() {
            if need == 0 {
                break;
            }
            if !bound.contains(slot) {
                continue;
            }
            removed_bindings.push(RemovedBinding {
                slot: *slot,
                name: name_of(profile, *slot),
            });
            need -= 1;
        }
    }

    let kept_bindings = bound.len() as u32 - removed_bindings.len() as u32;
    ResetCountPlan {
        target_count: target,
        requires_confirm: !removed_bindings.is_empty(),
        removed_bindings,
        removed_empty_slots,
        added_empty_slots: 0,
        kept_bindings,
        display_order: order,
    }
}

/// 「重置整个快捷方式区」会清掉多少东西（供确认文案）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetAreaSummary {
    pub target_count: u32,
    pub cleared_bindings: u32,
    pub cleared_appearances: u32,
}

impl ResetAreaSummary {
    pub fn confirm_message(&self) -> String {
        format!(
            "将把快捷方式区恢复为 {} 个默认空槽：清空 {} 个绑定、{} 项槽位外观与顺序。本屏参数、位置、启用状态、声音与运行提醒不变，其他屏幕不受影响。",
            self.target_count, self.cleared_bindings, self.cleared_appearances
        )
    }
}

pub fn summarize_reset_area(profile: &MonitorProfile, target: u32) -> ResetAreaSummary {
    ResetAreaSummary {
        target_count: target.max(1),
        cleared_bindings: profile
            .shortcuts
            .iter()
            .filter(|b| !b.source.trim().is_empty())
            .count() as u32,
        cleared_appearances: profile.slot_appearance.len() as u32,
    }
}

/// 应用「仅重置图标数量」，返回**新** profile（不改入参）。
pub fn apply_reset_count(profile: &MonitorProfile, plan: &ResetCountPlan) -> MonitorProfile {
    let order = plan.display_order.clone();
    let mut removed: Vec<u32> = plan.removed_bindings.iter().map(|b| b.slot).collect();
    {
        let bound = bound_of(profile);
        let mut need = plan.removed_empty_slots;
        for slot in order.iter().rev() {
            if need == 0 {
                break;
            }
            if bound.contains(slot) || removed.contains(slot) {
                continue;
            }
            removed.push(*slot);
            need -= 1;
        }
    }

    let kept: Vec<u32> = order
        .iter()
        .copied()
        .filter(|slot| !removed.contains(slot))
        .collect();

    let mut next = profile.clone();
    let mut remap: Vec<(u32, u32)> = Vec::new();
    for (new_index, old_slot) in kept.iter().enumerate() {
        remap.push((*old_slot, new_index as u32));
    }

    let mut appearance: std::collections::BTreeMap<String, SlotAppearance> =
        std::collections::BTreeMap::new();
    for (old_slot, new_slot) in &remap {
        if let Some(value) = profile.slot_appearance.get(&format!("i{}", old_slot + 1)) {
            appearance.insert(format!("i{}", new_slot + 1), value.clone());
        }
    }
    next.slot_appearance = appearance;

    let mut bindings: Vec<SlotBinding> = Vec::new();
    for (old_slot, new_slot) in &remap {
        if let Some(binding) = profile.shortcuts.iter().find(|b| b.slot == *old_slot) {
            let mut binding = binding.clone();
            binding.slot = *new_slot;
            bindings.push(binding);
        }
    }

    next.slot_count = plan.target_count;
    // 每个槽位都要有落盘条目：空槽也是槽位（F17「空槽数字由显示位置决定，
    // 绑定与数组下标解耦」）。只补「保留下来但原本没有条目」的那些 ——
    // 原配置里本来就没有空槽条目的情形很常见（正常保存不会写空壳）。
    for slot in 0..plan.target_count {
        if bindings.iter().any(|b| b.slot == slot) {
            continue;
        }
        let mut binding = SlotBinding::default();
        binding.slot = slot;
        bindings.push(binding);
    }
    bindings.sort_by_key(|b| b.slot);
    bindings.dedup_by_key(|b| b.slot);
    next.shortcuts = bindings;

    next.scroll = profile.scroll.clone().and_then(|scroll| {
        let index = crate::config::slot_index_of_id(&scroll.anchor_slot_id)?;
        let (_, new_slot) = remap.iter().find(|(old, _)| *old == index)?;
        Some(crate::config::ScrollState {
            anchor_slot_id: format!("i{}", new_slot + 1),
            offset_fraction: scroll.offset_fraction,
        })
    });
    next.layout.icon_order = None;
    next
}

/// 应用「重置整个快捷方式区」，返回新 profile（不改入参）。
pub fn apply_reset_area(profile: &MonitorProfile, target: u32) -> MonitorProfile {
    let target = target.max(1);
    let mut next = profile.clone();
    next.slot_count = target;
    next.shortcuts = (0..target)
        .map(|slot| {
            let mut binding = SlotBinding::default();
            binding.slot = slot;
            binding
        })
        .collect();
    next.slot_appearance.clear();
    next.scroll = None;
    next.layout.icon_order = None;
    next
}

/// 把重置作用到整份配置的**当前屏**，其余屏原样（F13c「不动其他屏幕」）。
pub fn reset_current_monitor(
    settings: &Settings,
    monitor_id: &str,
    replace: MonitorProfile,
) -> Settings {
    let mut next = settings.clone();
    if let Some(existing) = next
        .monitors
        .iter_mut()
        .find(|m| m.id.eq_ignore_ascii_case(monitor_id))
    {
        *existing = replace;
    }
    normalize_settings(&mut next);
    next
}

/// 目标槽位数（当前产品常量 12，spec F17「默认 12 个」）。
pub fn default_target() -> u32 {
    DEFAULT_SLOT_COUNT
}
