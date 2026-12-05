//! F16 设置窗口拖入落点：纯几何与状态判定。
//!
//! 真实 OLE 接收（`windows::product_drop`）只负责「一批受支持的目标 + COPY」
//! 与屏幕坐标；**能不能落到哪个槽位**由本模块决定，因此可以在没有窗口的
//! 单测里覆盖左右两栏、空槽顺序、非空槽、开关关闭、只读、切屏与过期落点。

use gpui::{Bounds, Pixels, Point};

use super::params::Page;

/// 可接收拖入的区域。行用于「指定一条可见空槽」，列是左右两栏的兜底。
#[derive(Debug, Clone, Copy)]
pub struct DropZone {
    pub kind: DropZoneKind,
    pub slot: u32,
    pub bounds: Bounds<Pixels>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropZoneKind {
    /// 左栏里的一条槽位行（只有空槽行会细化目标）。
    Row,
    /// 左栏整列。
    LeftColumn,
    /// 右栏整列（当前所选槽位的详情与留白）。
    RightColumn,
}

/// 拖入语义：左栏逐个绑定空槽，右栏加入当前所选槽位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropSide {
    Left,
    Right,
}

/// 拒绝原因；`message()` 是给界面/诊断日志的简短中文说明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReject {
    WrongPage,
    Disabled,
    ReadOnly,
    Saving,
    SlotMissing,
    SlotOccupied,
    NoSelection,
    NotOnTarget,
}

impl DropReject {
    pub fn message(self) -> &'static str {
        match self {
            Self::WrongPage => "只能在「快捷方式」页接收拖入",
            Self::Disabled => "外部拖入已关闭（布局与行为 → 拖拽）",
            Self::ReadOnly => "当前屏只读，不能绑定拖入的目标",
            Self::Saving => "正在保存，请稍后再拖入",
            Self::SlotMissing => "落点槽位已不存在，请重新拖入",
            Self::SlotOccupied => "落点槽位已有绑定，不替换已有绑定",
            Self::NoSelection => "请先选择一个槽位，再把程序加入当前槽位",
            Self::NotOnTarget => "请拖到左栏槽位列表或右栏详情区域",
        }
    }
}

/// 一次落点判定的上下文（来自当前编辑会话与最近一帧）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropState {
    pub page: Page,
    pub monitor_id: String,
    pub epoch: u64,
    pub read_only: bool,
    pub saving: bool,
    pub drop_enabled: bool,
    pub slot_count: u32,
    pub occupied: Vec<u32>,
    /// 槽位显示顺序：左栏按它填充空槽。
    pub display_order: Vec<u32>,
    /// 当前所选槽位：右栏加入对象。
    pub selected_slot: Option<u32>,
}

/// 判定通过的落点。绑定提交前必须再比对 `monitor_id`/`epoch`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropTicket {
    pub side: DropSide,
    /// 左栏：落点所在的可见空槽（没有则按显示顺序）；右栏：当前所选槽位。
    pub slot: Option<u32>,
    pub monitor_id: String,
    pub epoch: u64,
}

/// 按最近一帧登记的区域做命中。
///
/// 行优先于整列：列区域包住行，若按登记顺序命中，落在空槽行上的拖入会退化成
/// 「按显示顺序」。行与列不会同时命中同一语义之外的区域。
pub fn hit_test(point: Point<Pixels>, zones: &[DropZone]) -> Option<DropZone> {
    zones
        .iter()
        .copied()
        .find(|zone| zone.kind == DropZoneKind::Row && zone.bounds.contains(&point))
        .or_else(|| zones.iter().copied().find(|zone| zone.bounds.contains(&point)))
}

/// 右下悬浮动作容器是否盖住了这个点。
///
/// 悬浮按钮不在正文布局流里，但视觉上会盖住其下方的槽位行/详情；拖入必须
/// 先排除这块区域，否则会在看不见的正文上松手。
pub fn blocked(point: Point<Pixels>, blockers: &[Bounds<Pixels>]) -> bool {
    blockers.iter().any(|bounds| bounds.contains(&point))
}

fn base_valid(state: &DropState) -> Result<(), DropReject> {
    if state.page != Page::Shortcuts {
        return Err(DropReject::WrongPage);
    }
    if !state.drop_enabled {
        return Err(DropReject::Disabled);
    }
    if state.read_only {
        return Err(DropReject::ReadOnly);
    }
    if state.saving {
        return Err(DropReject::Saving);
    }
    Ok(())
}

/// 命中 + 基础校验，返回左右语义与目标槽位。
///
/// 左栏整列都接收：落在可见空槽行上时先用该槽，其余按显示顺序；
/// 右栏整列都接收：一律加入当前所选槽位（没有选择就明确拒绝）。
pub fn resolve(
    point: Point<Pixels>,
    zones: &[DropZone],
    blockers: &[Bounds<Pixels>],
    state: &DropState,
) -> Result<DropTicket, DropReject> {
    if blocked(point, blockers) {
        return Err(DropReject::NotOnTarget);
    }
    let zone = hit_test(point, zones).ok_or(DropReject::NotOnTarget)?;
    base_valid(state)?;
    let (side, slot) = match zone.kind {
        DropZoneKind::Row => (
            DropSide::Left,
            (!state.occupied.contains(&zone.slot)).then_some(zone.slot),
        ),
        DropZoneKind::LeftColumn => (DropSide::Left, None),
        DropZoneKind::RightColumn => (DropSide::Right, state.selected_slot),
    };
    if side == DropSide::Right && slot.is_none() {
        return Err(DropReject::NoSelection);
    }
    Ok(DropTicket {
        side,
        slot,
        monitor_id: state.monitor_id.clone(),
        epoch: state.epoch,
    })
}

/// 左栏批量落点：锚定空槽优先，其余按显示顺序填空槽。
///
/// 只使用当前已存在的空槽；不会覆盖已有绑定，也不会增加槽位数量。
pub fn plan_left(state: &DropState, anchor: Option<u32>, count: usize) -> Result<Vec<u32>, String> {
    let mut empties: Vec<u32> = state
        .display_order
        .iter()
        .copied()
        .filter(|slot| *slot < state.slot_count && !state.occupied.contains(slot))
        .collect();
    if let Some(anchor) = anchor {
        if empties.contains(&anchor) {
            empties.retain(|slot| *slot != anchor);
            empties.insert(0, anchor);
        }
    }
    if empties.len() < count {
        return Err(format!(
            "空槽不足：需要 {count} 个，当前只有 {} 个空槽；请先新增空槽再拖入",
            empties.len()
        ));
    }
    empties.truncate(count);
    Ok(empties)
}

/// 提交前复核：切屏或重载后旧落点必须作废。
pub fn is_current(ticket: &DropTicket, state: &DropState) -> bool {
    ticket.monitor_id == state.monitor_id && ticket.epoch == state.epoch
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds { origin: point(px(x), px(y)), size: size(px(w), px(h)) }
    }

    fn state() -> DropState {
        DropState {
            page: Page::Shortcuts,
            monitor_id: "m".into(),
            epoch: 3,
            read_only: false,
            saving: false,
            drop_enabled: true,
            slot_count: 5,
            occupied: vec![1, 3],
            display_order: vec![3, 1, 4, 0, 2],
            selected_slot: Some(2),
        }
    }

    fn zones() -> Vec<DropZone> {
        vec![
            DropZone { kind: DropZoneKind::Row, slot: 0, bounds: bounds(10., 10., 100., 20.) },
            DropZone { kind: DropZoneKind::Row, slot: 1, bounds: bounds(10., 40., 100., 20.) },
            DropZone { kind: DropZoneKind::LeftColumn, slot: 0, bounds: bounds(0., 0., 160., 300.) },
            DropZone { kind: DropZoneKind::RightColumn, slot: 0, bounds: bounds(200., 0., 400., 300.) },
        ]
    }

    #[test]
    fn rows_win_over_the_enclosing_column_regardless_of_order() {
        let reordered = vec![zones()[2], zones()[0], zones()[3]];
        let ticket = resolve(point(px(20.), px(20.)), &reordered, &[], &state()).unwrap();
        assert_eq!(ticket.slot, Some(0));
    }

    #[test]
    fn left_column_anchors_a_visible_empty_row_first() {
        let ticket = resolve(point(px(20.), px(20.)), &zones(), &[], &state()).unwrap();
        assert_eq!(ticket.side, DropSide::Left);
        assert_eq!(ticket.slot, Some(0));
    }

    #[test]
    fn occupied_rows_and_other_left_points_fill_by_display_order() {
        let occupied = resolve(point(px(20.), px(50.)), &zones(), &[], &state()).unwrap();
        assert_eq!(occupied.side, DropSide::Left);
        assert_eq!(occupied.slot, None);
        let column = resolve(point(px(20.), px(200.)), &zones(), &[], &state()).unwrap();
        assert_eq!(column.side, DropSide::Left);
        assert_eq!(column.slot, None);
        assert_eq!(plan_left(&state(), column.slot, 3).unwrap(), vec![4, 0, 2]);
    }

    #[test]
    fn anchor_is_used_before_display_order() {
        assert_eq!(plan_left(&state(), Some(2), 2).unwrap(), vec![2, 4]);
        assert_eq!(plan_left(&state(), Some(3), 2).unwrap(), vec![4, 0]);
    }

    #[test]
    fn left_plan_reports_when_empty_slots_run_out() {
        let error = plan_left(&state(), None, 4).unwrap_err();
        assert!(error.contains("空槽不足"), "{error}");
    }

    #[test]
    fn right_column_requires_a_selected_slot() {
        let ticket = resolve(point(px(300.), px(100.)), &zones(), &[], &state()).unwrap();
        assert_eq!(ticket.side, DropSide::Right);
        assert_eq!(ticket.slot, Some(2));
        let mut no_selection = state();
        no_selection.selected_slot = None;
        assert_eq!(
            resolve(point(px(300.), px(100.)), &zones(), &[], &no_selection),
            Err(DropReject::NoSelection)
        );
    }

    #[test]
    fn blockers_and_modes_reject_before_any_plan() {
        let blocker = bounds(0., 0., 400., 400.);
        assert_eq!(
            resolve(point(px(300.), px(100.)), &zones(), &[blocker], &state()),
            Err(DropReject::NotOnTarget)
        );
        let mut read_only = state();
        read_only.read_only = true;
        assert_eq!(
            resolve(point(px(20.), px(20.)), &zones(), &[], &read_only),
            Err(DropReject::ReadOnly)
        );
        let mut other_page = state();
        other_page.page = Page::Overview;
        assert_eq!(
            resolve(point(px(20.), px(20.)), &zones(), &[], &other_page),
            Err(DropReject::WrongPage)
        );
    }

    #[test]
    fn stale_ticket_is_rejected_after_a_reload() {
        let ticket = resolve(point(px(20.), px(20.)), &zones(), &[], &state()).unwrap();
        let mut next = state();
        next.epoch += 1;
        assert!(!is_current(&ticket, &next));
    }
}
