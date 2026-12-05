//! 配置 → 槽位视觉投影（纯逻辑，无窗口 / GPU / 文件）。
//!
//! 真实 Dock 的每个槽位最终只有三种视觉之一，优先级与原版一致：
//!
//! | 优先级 | 条件 | 视觉 |
//! |---|---|---|
//! | 1 | `slot_appearance` 有该槽 text 条目（F21） | 文字图标（字色/底色） |
//! | 2 | 该槽有绑定 | 应用图标（取图由调用方注入，失败仍显示"已绑定"） |
//! | 3 | 无绑定 | 空槽：数字圆环，数字 = **当前显示位置** |
//!
//! ## 身份 vs 显示位置（最易写错的一对）
//!
//! 槽位身份（`iN`，也就是 `slotAppearance` 的键与绑定的 `slot` 下标）与显示
//! 顺序是两件事：用户排序后 `iconOrder` 变、身份不变。
//!
//! - 空槽数字画**当前显示位置**（F17「空槽数字由显示位置决定」）→ 用遍历下标；
//! - 外观与绑定按**身份**查表 → 用 `slot_id`。
//!
//! 两者写反的症状分别是「排序后数字错位」与「排序后图标错位」，都不会报错。

use crate::config::{slot_index_of_id, MonitorProfile, SlotAppearance, SlotBinding};

/// 一个槽位的视觉来源。
#[derive(Clone, Debug, PartialEq)]
pub enum SlotVisual {
    /// 空槽：number = 1 基**显示位置**。
    Empty { number: u32 },
    /// 文字图标（F21）。
    Text {
        text: String,
        foreground: String,
        background: String,
    },
    /// 绑定应用。取图由调用方按 `source` / `resolved_target` 完成。
    Bound {
        binding_id: String,
        name: String,
        source: String,
        /// 目标是否仍可启动（false = 失效，UI 灰化但**不删除**绑定）。
        launchable_hint: bool,
    },
}

/// 显示顺序上的一个槽位。
#[derive(Clone, Debug, PartialEq)]
pub struct SlotCell {
    /// 1 基显示位置（= 绘制序号 + 1）。
    pub position: u32,
    /// 稳定槽位身份（`iN`）。
    pub slot_id: String,
    pub visual: SlotVisual,
}

/// 把一份屏配置投影成**显示顺序**上的槽位列表。
///
/// - 数量取 `slot_count`（1..=20，配置层已夹取）；
/// - 顺序取 `layout.icon_order`，只保留落在本屏槽位池里的合法 id，
///   缺失的按 `i1..iN` 补齐；
/// - 外观按身份查 `slot_appearance`，绑定按身份查 `shortcuts`。
pub fn slot_cells(profile: &MonitorProfile) -> Vec<SlotCell> {
    let count = profile.slot_count.max(1) as usize;
    let ids: Vec<String> = (1..=count).map(|n| format!("i{n}")).collect();

    let mut order: Vec<String> = Vec::with_capacity(count);
    if let Some(configured) = profile.layout.icon_order.as_ref() {
        for raw in configured {
            let name = raw.trim();
            if !ids.iter().any(|id| id == name) {
                continue;
            }
            if order.iter().any(|existing| existing == name) {
                continue;
            }
            order.push(name.to_string());
        }
    }
    for id in ids {
        if !order.iter().any(|existing| existing == &id) {
            order.push(id);
        }
    }

    order
        .into_iter()
        .enumerate()
        .map(|(index, slot_id)| {
            let position = index as u32 + 1;
            let visual = visual_of(profile, &slot_id, position);
            SlotCell { position, slot_id, visual }
        })
        .collect()
}

fn visual_of(profile: &MonitorProfile, slot_id: &str, position: u32) -> SlotVisual {
    if let Some(appearance) = appearance_of(profile, slot_id) {
        return SlotVisual::Text {
            text: appearance.text.clone(),
            foreground: appearance.foreground.clone(),
            background: appearance.background.clone(),
        };
    }
    match binding_at(profile, slot_id) {
        Some(binding) => SlotVisual::Bound {
            binding_id: binding.id.clone(),
            name: display_name(binding),
            source: binding.source.clone(),
            launchable_hint: launchable_hint(binding),
        },
        None => SlotVisual::Empty { number: position },
    }
}

/// 外观按**身份**查（键是 `iN`）。空文本视为没有外观。
fn appearance_of<'a>(profile: &'a MonitorProfile, slot_id: &str) -> Option<&'a SlotAppearance> {
    profile
        .slot_appearance
        .get(slot_id)
        .filter(|a| !a.text.trim().is_empty())
}

/// 绑定按**身份**查：`slot` 是 0 基槽位下标，不是显示位置。
pub fn binding_at<'a>(profile: &'a MonitorProfile, slot_id: &str) -> Option<&'a SlotBinding> {
    let index = slot_index_of_id(slot_id)?;
    profile.shortcuts.iter().find(|b| b.slot == index)
}

/// 「还能启动吗」的**提示值**：仅为呈现灰化用，不参与任何写入判定。
///
/// 真实可启动性由 shortcuts 的解析结果决定（主控接线）；这里只做保守估计：
/// 有已解析目标且其本体路径存在 → 可启动；没有已解析目标但有来源 → 视为可尝试。
fn launchable_hint(binding: &SlotBinding) -> bool {
    let Some(kind) = binding.resolved_target.as_ref() else {
        return !binding.source.trim().is_empty();
    };
    match kind.primary_path() {
        Some(path) => path.exists(),
        // URL / AppsFolder 没有文件本体：按"存在"处理，不误灰化。
        None => true,
    }
}

fn display_name(binding: &SlotBinding) -> String {
    let name = binding.name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    if let Some(members) = binding.programs.as_ref() {
        if let Some(first) = members.first() {
            let member = first.name.trim();
            if !member.is_empty() {
                return member.to_string();
            }
        }
    }
    binding.source.trim().to_string()
}

/// 该槽是否为空槽（F16 外部拖入只接受空槽）。
///
/// 判据用**真实绑定数据**：文字外观不改变空槽语义（F21「文字空槽仍未绑定」）。
pub fn is_empty_slot(profile: &MonitorProfile, slot_id: &str) -> bool {
    binding_at(profile, slot_id).is_none()
}

/// 第一个空槽的稳定身份（F16 落点 / 「添加应用填首个空槽」）。
///
/// **判据必须是绑定数据，不是视觉**：F21 的文字空槽仍然未绑定，
/// 因此仍是合法的放置目标。若这里看 `SlotVisual::Empty`，文字槽会被跳过，
/// 用户往"看起来空着的格子"拖东西时会被拒绝 —— 而界面没有任何提示。
pub fn first_empty_slot(profile: &MonitorProfile) -> Option<String> {
    slot_cells(profile)
        .into_iter()
        .map(|cell| cell.slot_id)
        .find(|slot_id| is_empty_slot(profile, slot_id))
}

/// 显示顺序上的稳定身份序列（提交排序时用它，不要提交下标）。
pub fn display_order(profile: &MonitorProfile) -> Vec<String> {
    slot_cells(profile).into_iter().map(|cell| cell.slot_id).collect()
}
