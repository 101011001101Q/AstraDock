//! 槽位整卡拖动排序（spec v1.25 F17b）的手势状态机。
//!
//! 与旧实现（poc/src/settings-ui/slot-reorder.ts）对齐的门控：
//!
//! | 指针 | 起拖条件 | 快速移动 |
//! |---|---|---|
//! | 鼠标 / 笔 | 静止长按 300ms **或** 位移超过 7px | 越过 7px 立刻起拖 |
//! | 触屏 | 只能静止长按 300ms | 越过 7px 即取消，把手势还给滚动 |
//!
//! 阈值来自旧实现实测结论（HOLD_MS = 300、DRAG_THRESHOLD_PX = 7）：
//! 点击时的抖动在 3px 量级，真实拖动的第一段位移远大于 7px。
//!
//! ## 为什么要有「普通控件操作」的区分
//!
//! 卡片行内仍有按钮（删除/前移/后移）与可编辑文本。这些控件自己会吃
//! pointerdown；本状态机额外要求「按下点没有落在控件上」，并且一旦判定
//! 为拖动就设置 suppress_next_click，让行点击（选中）不再触发。
//!
//! ## 取消无写
//!
//! 取消路径（Esc、失焦、切屏、换页、移出有效目标、触屏滑动）一律只把
//! 状态清回 Idle，**不产生任何提交**。提交只发生在 Drop 且目标合法时，
//! 而且只提交一次（take 掉 pending）。
//!
//! ## 插入位
//!
//! 反馈是「插到第几个位置之前」，不是「换到哪个槽」。用 before/after
//! 二分法：指针在目标行上半 → 插到它之前；下半 → 之后。空槽与已绑定槽
//! 同等可作目标（F17b「支持空槽和已绑定槽」）。

/// 长按起拖时长（毫秒），与旧实现 HOLD_MS 一致。
pub const HOLD_MS: u64 = 300;
/// 起拖位移阈值（逻辑像素），与旧实现 DRAG_THRESHOLD_PX 一致。
pub const DRAG_THRESHOLD_PX: f32 = 7.0;

/// 指针类型。触屏与鼠标的规则不同（见模块注释）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerKind {
    Mouse,
    Touch,
}

/// 手势阶段。
#[derive(Debug, Clone, PartialEq)]
pub enum DragPhase {
    /// 没有手势。
    Idle,
    /// 已按下但还没起拖（等长按计时器或位移阈值）。
    Pressed {
        slot: u32,
        kind: PointerKind,
        origin: (f32, f32),
        /// 已按住多久（由调用方按帧注入，状态机不读时钟）。
        held_ms: u64,
    },
    /// 拖动进行中。
    Dragging {
        slot: u32,
        kind: PointerKind,
        /// 当前插入位：插入到第 index 个位置之前（0..=slot_count）。
        insert_at: usize,
    },
}

impl DragPhase {
    pub fn is_dragging(&self) -> bool {
        matches!(self, DragPhase::Dragging { .. })
    }

    pub fn is_pressed(&self) -> bool {
        matches!(self, DragPhase::Pressed { .. })
    }

    pub fn dragging_slot(&self) -> Option<u32> {
        match self {
            DragPhase::Dragging { slot, .. } => Some(*slot),
            _ => None,
        }
    }
}

/// 一次按下的判定上下文。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PressContext {
    /// 主指针、左键。
    pub primary_left: bool,
    /// 上下文是否允许起拖（只读 / 保存中 / 非当前编辑屏 → false）。
    pub can_start: bool,
    /// 按下点是否落在行内控件（按钮/输入框）上。
    pub on_control: bool,
}

/// 是否允许这次按下作为拖动候选。
pub fn press_allowed(context: PressContext) -> bool {
    context.primary_left && context.can_start && !context.on_control
}

/// 位移后 / 计时到点后的判定结果。
#[derive(Debug, Clone, PartialEq)]
pub enum DragDecision {
    /// 继续等（阈值内且未到长按时长）。
    Wait,
    /// 开始拖动。
    Start,
    /// 取消这次手势（触屏滑动 → 还给滚动；或不再允许）。
    Cancel,
}

/// 判定是否起拖。
///
/// - 超过阈值：鼠标/笔立即起拖；触屏取消（用户想滚动）。
/// - 未超过阈值：到长按时长则起拖，否则继续等。
pub fn decide(
    phase: &DragPhase,
    pointer: (f32, f32),
    now_ms: u64,
    still_allowed: bool,
) -> DragDecision {
    if !still_allowed {
        return DragDecision::Cancel;
    }
    let DragPhase::Pressed {
        kind,
        origin,
        held_ms,
        ..
    } = phase
    else {
        return DragDecision::Wait;
    };
    let dx = pointer.0 - origin.0;
    let dy = pointer.1 - origin.1;
    let distance = (dx * dx + dy * dy).sqrt();
    if distance > DRAG_THRESHOLD_PX {
        return match kind {
            PointerKind::Touch => DragDecision::Cancel,
            PointerKind::Mouse => DragDecision::Start,
        };
    }
    let held = (*held_ms).max(now_ms);
    if held >= HOLD_MS {
        DragDecision::Start
    } else {
        DragDecision::Wait
    }
}

/// 插入位计算：给定每行的高度与间距，返回插入到第几个位置之前。
///
/// 行高必须一致（gpui-component List 的要求）；返回 0..=count。
///
/// 用**四舍五入**而不是向下取整：指针落在某行的下半部分（含行后间距）时，
/// 用户的意图是「插到这一行之后」。向下取整会让整行下半段 + 间距都变成
/// 「插到本行之前」，拖到两行之间时反馈永远慢半拍。
pub fn insert_index(row_height: f32, gap: f32, count: usize, local_y: f32) -> usize {
    if count == 0 || row_height <= 0.0 {
        return 0;
    }
    let stride = row_height + gap;
    if stride <= 0.0 {
        return 0;
    }
    let index = ((local_y / stride).round() as isize).clamp(0, count as isize);
    index as usize
}

/// 把插入位换算成目标下标（拖到第 index 个位置之前 → 移动后的新下标）。
///
/// 语义：从 from 取出元素，插入到 before 之前；若 before > from，插入后
/// 实际下标要减一（因为取出使后面的元素整体前移）。返回 None = 移动后
/// 位置不变（无需提交）。
pub fn target_index(from: usize, insert_before: usize, count: usize) -> Option<usize> {
    if count == 0 || from >= count {
        return None;
    }
    let insert_before = insert_before.min(count);
    let to = if insert_before > from {
        insert_before - 1
    } else {
        insert_before
    };
    if to == from {
        None
    } else {
        Some(to)
    }
}

/// 手势的完整状态机。**不读时钟、不碰窗口**：时间与指针由调用方注入。
#[derive(Debug, Clone)]
pub struct ReorderGesture {
    phase: DragPhase,
    /// 一次手势只提交一次。
    committed: bool,
}

impl Default for ReorderGesture {
    fn default() -> Self {
        Self {
            phase: DragPhase::Idle,
            committed: false,
        }
    }
}

impl ReorderGesture {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn phase(&self) -> &DragPhase {
        &self.phase
    }

    pub fn is_dragging(&self) -> bool {
        self.phase.is_dragging()
    }

    /// 按下。返回 false = 这次按下不作为拖动候选（行点击照常处理）。
    pub fn press(
        &mut self,
        slot: u32,
        kind: PointerKind,
        context: PressContext,
        at: (f32, f32),
    ) -> bool {
        self.committed = false;
        if !press_allowed(context) {
            self.phase = DragPhase::Idle;
            return false;
        }
        self.phase = DragPhase::Pressed {
            slot,
            kind,
            origin: at,
            held_ms: 0,
        };
        true
    }

    /// 推进长按计时（调用方按帧注入已按住毫秒数）。
    pub fn tick(&mut self, held_ms: u64) {
        if let DragPhase::Pressed { held_ms: held, .. } = &mut self.phase {
            *held = held_ms;
        }
    }

    /// 指针移动。返回 true = 本次移动**起拖**了（调用方据此抑制随后的 click）。
    pub fn moved(
        &mut self,
        pointer: (f32, f32),
        now_ms: u64,
        still_allowed: bool,
        insert_at: usize,
    ) -> bool {
        match decide(&self.phase, pointer, now_ms, still_allowed) {
            DragDecision::Wait => false,
            DragDecision::Cancel => {
                self.phase = DragPhase::Idle;
                false
            }
            DragDecision::Start => {
                let slot = match &self.phase {
                    DragPhase::Pressed { slot, kind, .. } => (*slot, *kind),
                    _ => return false,
                };
                self.phase = DragPhase::Dragging {
                    slot: slot.0,
                    kind: slot.1,
                    insert_at,
                };
                true
            }
        }
    }

    /// 拖动中更新插入位。
    pub fn update_insert(&mut self, insert_at: usize) {
        if let DragPhase::Dragging {
            insert_at: current, ..
        } = &mut self.phase
        {
            *current = insert_at;
        }
    }

    /// 取消（Esc / 失焦 / 切屏 / 换页 / 移出有效目标）。**不产生提交。**
    pub fn cancel(&mut self) {
        self.phase = DragPhase::Idle;
        self.committed = false;
    }

    /// 松手。返回 Some((from, to)) = 应提交的顺序变化；None = 不提交
    /// （没在拖、位置没变、或已经提交过）。
    pub fn drop_and_take(&mut self, count: usize) -> Option<(u32, u32)> {
        let DragPhase::Dragging {
            slot, insert_at, ..
        } = self.phase.clone()
        else {
            self.phase = DragPhase::Idle;
            return None;
        };
        self.phase = DragPhase::Idle;
        if self.committed {
            return None;
        }
        let to = target_index(slot as usize, insert_at, count)?;
        self.committed = true;
        Some((slot, to as u32))
    }
}
