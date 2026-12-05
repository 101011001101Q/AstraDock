//! 状态推进：三条曲线的唯一施加点。
//!
//! 每帧顺序不可重排：先 ramp 进度、再算目标、最后逼近（原版 L851-855 + L991-1026）。
//! dt 由外部显式注入；core 不读系统时钟。

use super::easing::{dock_opacity_follow_t, hover_follow_t, icon_follow_t, lerp_with_threshold};
use super::layout::{compute_targets, LayoutInput, LayoutTargets, SlotTarget};
use super::params::{DockParams, CONVERGE_THRESHOLD};

/// 可交互阈值：dockOpacity > 0.01。
pub const DOCK_INTERACTIVE_OPACITY_THRESHOLD: f64 = 0.01;
/// 图标可见阈值：alpha > 0.01。
pub const ICON_VISIBLE_ALPHA_THRESHOLD: f64 = 0.01;

/// 单个槽位当前状态（场景单位）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotState {
    pub x: f64,
    pub y: f64,
    pub size: f64,
    pub alpha: f64,
    pub click_scale: f64,
    pub visible: bool,
}

/// Dock 完整当前状态（纯数据）。
#[derive(Clone, Debug, PartialEq)]
pub struct DockState {
    pub slots: Vec<SlotState>,
    pub anim_progress: f64,
    pub dock_opacity: f64,
    pub hovered: Option<usize>,
    pub dock_interactive: bool,
}

/// 推进一帧的输入。
/// 注意：**不能** `Copy` —— `click_scales` 是 `Vec`（槽位数是运行期 1..=20）。
#[derive(Clone, Debug, PartialEq)]
pub struct TickInput {
    pub dt: f64,
    pub target_progress: f64,
    pub hovered: Option<usize>,
    pub center: (f64, f64),
    pub layout_mode: i32,
    pub hidden_offset: (f64, f64),
    /// 瞬时点击倍率（None = 全部 1.0，绝不沿用上一帧）。
    ///
    /// 用 `Vec` 而不是 `[f64; 12]`：槽位数是 1..=20 的运行期值（spec v1.15），
    /// 固定长度会把 13..20 槽的点击动画静默吞掉。
    pub click_scales: Option<Vec<f64>>,
}

/// 推进一帧的结果。
#[derive(Clone, Debug, PartialEq)]
pub struct TickOutput {
    pub state: DockState,
    pub targets: LayoutTargets,
    pub settled: bool,
}

fn follow(current: f64, target: f64, t: f64) -> f64 {
    if t >= 1.0 {
        return target;
    }
    lerp_with_threshold(current, target, t, CONVERGE_THRESHOLD)
}

fn ramp_progress(current: f64, target: f64, anim_speed: f64, dt: f64) -> f64 {
    if current < target {
        (current + anim_speed * dt).min(1.0)
    } else if current > target {
        (current - anim_speed * dt).max(0.0)
    } else {
        current
    }
}

/// 初始状态：current 直接等于 target，不走缓动（首帧没有开场动画）。
pub fn initial_state(
    params: &DockParams,
    slot_count: usize,
    center: (f64, f64),
    layout_mode: i32,
) -> DockState {
    let input = LayoutInput { center, anim_progress: 1.0, hidden_offset: (0.0, 0.0), layout_mode };
    let targets = compute_targets(params, slot_count, None, &input, None);
    DockState {
        slots: targets
            .slots
            .iter()
            .map(|t| SlotState {
                x: t.x,
                y: t.y,
                size: t.size,
                alpha: t.alpha,
                click_scale: 1.0,
                visible: t.alpha > ICON_VISIBLE_ALPHA_THRESHOLD,
            })
            .collect(),
        anim_progress: 1.0,
        dock_opacity: 1.0,
        hovered: None,
        dock_interactive: 1.0 > DOCK_INTERACTIVE_OPACITY_THRESHOLD,
    }
}

fn ease_into(
    params: &DockParams,
    prev: &DockState,
    targets: &[SlotTarget],
    input: &TickInput,
    anim_progress: f64,
    hovered: Option<usize>,
    suppress_hover_smoothing: bool,
) -> (DockState, bool) {
    let icon_t = icon_follow_t(params.anim_speed, input.dt);

    // 显隐尾段沿用图标曲线，不假定底座比图标收敛得慢。
    let reveal_settling = (prev.anim_progress - 1.0).abs() > 0.0
        || (anim_progress - 1.0).abs() > 0.0
        || (prev.dock_opacity - 1.0).abs() > 0.0;
    let t = if !reveal_settling && !suppress_hover_smoothing {
        hover_follow_t(params.anim_speed, params.hover_smoothness, input.dt)
    } else {
        icon_t
    };

    let mut settled = anim_progress == input.target_progress;

    let slots: Vec<SlotState> = prev
        .slots
        .iter()
        .enumerate()
        .map(|(i, before)| {
            let tgt = &targets[i];
            let x = follow(before.x, tgt.x, t);
            let y = follow(before.y, tgt.y, t);
            let size = follow(before.size, tgt.size, t);
            let alpha = follow(before.alpha, tgt.alpha, t);
            if x != tgt.x || y != tgt.y || size != tgt.size || alpha != tgt.alpha {
                settled = false;
            }
            let click_scale = input
                .click_scales
                .as_deref()
                .and_then(|s| s.get(i).copied())
                .unwrap_or(1.0);
            SlotState {
                x,
                y,
                size,
                alpha,
                click_scale,
                visible: alpha > ICON_VISIBLE_ALPHA_THRESHOLD,
            }
        })
        .collect();

    let dock_t = dock_opacity_follow_t(params.dock_opacity_speed, input.dt);
    let dock_opacity = follow(prev.dock_opacity, anim_progress, dock_t);
    if dock_opacity != anim_progress {
        settled = false;
    }

    (
        DockState {
            slots,
            anim_progress,
            dock_opacity,
            hovered,
            dock_interactive: dock_opacity > DOCK_INTERACTIVE_OPACITY_THRESHOLD,
        },
        settled,
    )
}

/// 推进一帧（纯函数）。
pub fn tick(params: &DockParams, prev: &DockState, input: &TickInput) -> TickOutput {
    let anim_progress = ramp_progress(
        prev.anim_progress,
        input.target_progress,
        params.anim_speed,
        input.dt,
    );

    let layout_input = LayoutInput {
        center: input.center,
        anim_progress,
        hidden_offset: input.hidden_offset,
        layout_mode: input.layout_mode,
    };
    let targets = compute_targets(
        params,
        prev.slots.len(),
        input.hovered,
        &layout_input,
        input.click_scales.as_deref(),
    );

    let (state, settled) = ease_into(
        params,
        prev,
        &targets.slots,
        input,
        anim_progress,
        targets.hovered,
        false,
    );
    TickOutput { state, targets, settled }
}
