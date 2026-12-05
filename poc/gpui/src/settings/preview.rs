//! 预览适配接口：设置窗口只提供快照与宿主槽位，正式渲染由主控接入。
//!
//! ## 为什么是一层 trait 而不是直接画
//!
//! spec F13/F13a/F28g 要求「预览读取当前屏幕、样式和真实槽位，调节时即时
//! 更新；预览交互不启动应用、不改变桌面 Dock 的展开状态、不直接写配置」。
//! Dock 的三种样式（original / orbit / eightway）的真实几何与绘制已经在
//! Dock 批次里实现；设置页若自己再画一遍，就会出现两套几何 —— 那正是
//! F24「各消费者读取同实例、同几何代次的快照」禁止的。
//!
//! 所以这里只定义**稳定适配面**：
//!
//! - PreviewSnapshot：本窗口算好的只读输入（样式、槽位顺序、参数生效值）；
//! - PreviewRenderer：主控实现它，把快照画进给定区域；
//! - PlaceholderPreviewRenderer：不依赖 GPUI 的默认实现，用于本批次的占位
//!   绘制与测试（画的是槽位卡而非真实 Dock 外观，**不得**冒充正式预览）。
//!
//! ## 接入方式（给主控）
//!
//! 主控实现 PreviewRenderer，复用 Dock 的样式几何与裁剪，然后把它交给
//! settings::view 的 SettingsView（或直接在 SettingsHost::preview_snapshot
//! 里消费快照）。本模块不认识 Window、不认识 Win32、不写配置。

use super::model::{PreviewSlot, PreviewSnapshot};

/// 预览绘制出的一块形状（逻辑坐标，相对预览区域左上角）。
///
/// 这是给主控的最小交接面：正式渲染可以直接消费它，也可以完全忽略它、
/// 只读 PreviewSnapshot 用自己的几何画。
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewShape {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
    /// 0–1；空槽使用低对比。
    pub opacity: f32,
    pub kind: PreviewShapeKind,
}

/// 形状语义（供渲染方决定颜色与文字）。
#[derive(Debug, Clone, PartialEq)]
pub enum PreviewShapeKind {
    /// Dock 底座。
    DockBase,
    /// 一个槽位。
    Slot {
        slot: u32,
        label: String,
        empty: bool,
        selected: bool,
    },
}

/// 预览渲染器：主控实现，设置窗口调用。
pub trait PreviewRenderer {
    /// 把快照画成形状列表。max_width 是预览区域可用的逻辑宽度。
    fn render(&self, snapshot: &PreviewSnapshot, max_width: f32) -> Vec<PreviewShape>;

    fn dock_frame(
        &self,
        _snapshot: &PreviewSnapshot,
        _width: f32,
        _height: f32,
    ) -> Option<crate::styles::preview::DockPreviewFrame> {
        None
    }

    /// 渲染器的显示名（界面标注「正式预览 / 占位预览」，避免把占位当正式）。
    fn label(&self) -> &'static str {
        "预览"
    }
}

/// 本批次自带的占位渲染器：只排布槽位卡，不冒充 Dock 外观。
///
/// 它的价值是把「快照 → 布局」这条链路跑通并可测：槽位数量、顺序、选中态、
/// 空槽都来自快照，主控接入正式渲染时替换实现即可，界面代码不用改。
#[derive(Debug, Clone, Copy)]
pub struct PlaceholderPreviewRenderer;

impl PlaceholderPreviewRenderer {
    pub const SLOT: f32 = 48.0;
    pub const GAP: f32 = 8.0;
    pub const PADDING: f32 = 12.0;

    fn layout(slot_count: u32, max_width: f32) -> (usize, f32) {
        let usable = (max_width - Self::PADDING * 2.0).max(Self::SLOT);
        let per_row = (((usable + Self::GAP) / (Self::SLOT + Self::GAP)).floor() as usize).max(1);
        let per_row = per_row.min(slot_count.max(1) as usize);
        let rows = (slot_count as usize).div_ceil(per_row).max(1);
        (per_row, rows as f32)
    }
}

impl PreviewRenderer for PlaceholderPreviewRenderer {
    fn render(&self, snapshot: &PreviewSnapshot, max_width: f32) -> Vec<PreviewShape> {
        let (per_row, rows) = Self::layout(snapshot.slot_count, max_width);
        let content_w =
            per_row as f32 * Self::SLOT + (per_row.saturating_sub(1)) as f32 * Self::GAP;
        let content_h = rows * Self::SLOT + (rows - 1.0).max(0.0) * Self::GAP;
        let base_w = content_w + Self::PADDING * 2.0;
        let base_h = content_h + Self::PADDING * 2.0;
        let mut shapes = vec![PreviewShape {
            x: 0.0,
            y: 0.0,
            w: base_w.min(max_width.max(Self::SLOT)),
            h: base_h,
            radius: 18.0,
            opacity: 0.9,
            kind: PreviewShapeKind::DockBase,
        }];
        for slot in &snapshot.slots {
            let index = slot.slot as usize;
            let row = index / per_row;
            let col = index % per_row;
            shapes.push(PreviewShape {
                x: Self::PADDING + col as f32 * (Self::SLOT + Self::GAP),
                y: Self::PADDING + row as f32 * (Self::SLOT + Self::GAP),
                w: Self::SLOT,
                h: Self::SLOT,
                radius: 12.0,
                opacity: if slot.binding_id.is_some() {
                    0.95
                } else {
                    0.35
                },
                kind: PreviewShapeKind::Slot {
                    slot: slot.slot,
                    label: slot_label(slot),
                    empty: slot.binding_id.is_none(),
                    selected: snapshot.selected_slot == Some(slot.slot),
                },
            });
        }
        shapes
    }

    fn label(&self) -> &'static str {
        "占位预览（正式 Dock 渲染由主控接入）"
    }
}

fn slot_label(slot: &PreviewSlot) -> String {
    match &slot.appearance {
        Some(appearance) => appearance.text.clone(),
        None => slot.label.clone(),
    }
}

/// 预览是否与快照一致（主控可在接入正式渲染后用它做冒烟断言）。
pub fn snapshot_has_slots(snapshot: &PreviewSnapshot) -> bool {
    snapshot.slots.len() == snapshot.slot_count as usize
}
