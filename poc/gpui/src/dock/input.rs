//! 输入手势状态机（纯逻辑，阈值由平台注入）。
//!
//! 覆盖 F09 图标排序拖拽、F10 整体拖动、以及"矩形内松手算点击"。
//!
//! ## 两条阈值必须分开
//!
//! | 交互 | 阈值 | 来源 |
//! |---|---|---|
//! | F09 图标排序 | 以按下点为中心的 `SM_CXDRAG`×`SM_CYDRAG` **矩形** | 系统指标（随拖动灵敏度变化）**不得写死** |
//! | F10 整体拖动 | 距离**严格大于** 50 场景单位才移动，等于 50 不移动 | 原版常量 |
//!
//! 一条是矩形、一条是距离，语义不同；合并成一个常量会让「拖条刚好 50」时
//! 措手不及地开始移动。

/// 按下点与拖拽矩形（场景单位）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PressOrigin {
    pub x: f64,
    pub y: f64,
    /// 拖拽矩形半宽（`SM_CXDRAG` 换算到场景单位）。
    pub half_w: f64,
    /// 拖拽矩形半高（`SM_CYDRAG` 换算到场景单位）。
    pub half_h: f64,
}

impl PressOrigin {
    /// 以按下点为中心的矩形判定（F09：矩形内松手 = 点击）。
    pub fn inside_rect(&self, x: f64, y: f64) -> bool {
        (x - self.x).abs() <= self.half_w && (y - self.y).abs() <= self.half_h
    }
}

/// 手势种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    /// 已按下，未越过任何阈值。
    Pressed,
    /// 越过`SM_CXDRAG/CYDRAG` 矩形（F09 排序）。
    IconDrag,
    /// 越过 50 场景单位（F10 整体拖动）。
    DockDrag,
}

/// 拖拽条目标不透明度（旧版 `render/surfaces.ts::dragBarTargetOpacity`）。
///
/// 抓取中的图标手势不能再点亮整条 Dock 的把手；整体拖动则钉在 1。
/// 未拖动时只由指针是否悬停在条上决定。
pub fn drag_bar_target_opacity(over_bar: bool, gesture: Option<Gesture>) -> f64 {
    match gesture {
        Some(Gesture::DockDrag) => 1.0,
        Some(Gesture::IconDrag) => 0.12,
        _ => {
            if over_bar {
                1.0
            } else {
                0.12
            }
        }
    }
}

/// 拖拽条淡入淡出的一步（旧版 `main.ts` L2963 的指数逼近）。
///
/// 返回 `(新不透明度, 是否还需动画帧)`。与目标差小于 0.001 时直接收敛，
/// 从而让静止的 Dock 退出交互调度器，不再持续重绘。
pub fn drag_bar_fade_step(current: f64, target: f64, speed: f64, dt: f64) -> (f64, bool) {
    if !current.is_finite() || !target.is_finite() {
        return (target, false);
    }
    let speed = if speed.is_finite() { speed.max(0.0) } else { 0.0 };
    let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
    let mut next = current + (target - current) * (1.0 - (-speed * dt).exp());
    if (target - next).abs() < 0.001 {
        next = target;
    }
    (next, next != target)
}

/// 推进结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GestureStep {
    pub gesture: Gesture,
    /// 本次调用是否**刚刚**进入拖拽。
    ///
    /// F09「进入拖拽后不得启动应用」依赖这个沿：没有它就只能靠"当前是否拖拽"
    /// 反推，而松手那一帧已经不成立。
    pub just_entered_drag: bool,
}

/// F10 整体拖动阈值：**严格大于** 50 场景单位才移动。
pub const DOCK_DRAG_THRESHOLD: f64 = 50.0;

/// 推进一次指针移动。
///
/// - `on_bar`：按下点是否落在拖拽条上（F10 的唯一抓手）；
/// - `dock_drag_enabled`：配置 `enableDockDrag`；关掉时整条 dock 一动不动（原版行为）。
pub fn step(
    current: Gesture,
    origin: PressOrigin,
    x: f64,
    y: f64,
    on_bar: bool,
    dock_drag_enabled: bool,
) -> GestureStep {
    if current != Gesture::Pressed {
        return GestureStep { gesture: current, just_entered_drag: false };
    }
    if on_bar {
        // 条上只可能进整体拖动；未过 50 时连图标排序也不成立（原版：条上不排序）。
        let distance = ((x - origin.x).powi(2) + (y - origin.y).powi(2)).sqrt();
        if dock_drag_enabled && distance > DOCK_DRAG_THRESHOLD {
            return GestureStep { gesture: Gesture::DockDrag, just_entered_drag: true };
        }
        return GestureStep { gesture: Gesture::Pressed, just_entered_drag: false };
    }
    if !origin.inside_rect(x, y) {
        return GestureStep { gesture: Gesture::IconDrag, just_entered_drag: true };
    }
    GestureStep { gesture: Gesture::Pressed, just_entered_drag: false }
}

/// 松手语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// 视为点击（F09：矩形内松手视为点击）。
    Click,
    /// 排序结束：提交新顺序。
    Reorder,
    /// 整体移动结束：提交新位置。
    DockMove,
    /// 在条上松手但没越过 50：**什么也不做**（不移动、不点击）。
    Cancelled,
}

pub fn release(gesture: Gesture, origin: PressOrigin, x: f64, y: f64, on_bar: bool) -> Release {
    match gesture {
        Gesture::DockDrag => Release::DockMove,
        Gesture::IconDrag => Release::Reorder,
        Gesture::Pressed => {
            if on_bar {
                // 条上短按不点图标：原版把条自身当抓手，短按不启动任何应用。
                return Release::Cancelled;
            }
            if origin.inside_rect(x, y) {
                Release::Click
            } else {
                Release::Cancelled
            }
        }
    }
}

/// 取消（Esc、失焦、切屏、移出有效目标）：不提交任何改动。
pub fn cancel() -> Release {
    Release::Cancelled
}

/// 把 `from` 处的项移动到 `to` 位置，返回**新序列**（稳定身份，不是下标持久化）。
///
/// `to` 越界时夹到尾部；`from` 非法时原样返回（不 panic、不丢项）。
pub fn move_item(order: &[String], from: usize, to: usize) -> Vec<String> {
    if order.is_empty() || from >= order.len() {
        return order.to_vec();
    }
    let mut next: Vec<String> = order.to_vec();
    let item = next.remove(from);
    let target = to.min(next.len());
    next.insert(target, item);
    next
}

/// F23 pans the existing work area while an internal reorder is active.
/// All positions and the returned offset use scene units along the display order.
pub fn edge_drag_offset(
    current: f64,
    content: (f64, f64),
    viewport: (f64, f64),
    pointer: f64,
    scene_per_dip: f64,
    spacing: f64,
    dt: f64,
) -> f64 {
    let width = viewport.1 - viewport.0;
    if width <= 0.0 || content.1 - content.0 <= width || scene_per_dip <= 0.0 {
        return 0.0;
    }
    let leading = (pointer - viewport.0) / scene_per_dip;
    let trailing = (viewport.1 - pointer) / scene_per_dip;
    let rate = |distance: f64| (1.0 - distance.max(0.0) / 24.0).clamp(0.0, 1.0);
    let motion = (rate(leading) - rate(trailing)) * 6.0 * spacing * dt;
    let min = (viewport.1 - content.1).min(0.0);
    let max = (viewport.0 - content.0).max(0.0);
    (current + motion).clamp(min, max)
}
