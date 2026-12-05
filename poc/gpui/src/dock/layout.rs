//! 布局：位置 / 缩放 / alpha / 推挤的目标值。
//!
//! 逐条对应 poc/src/core/layout.ts::computeTargetsWithLayout（原版 L838-989）。
//! 所有 x/y/size 都是 REF_HEIGHT=1440 基准的场景单位，原点在显示器中心，Y 向上为正。
//!
//! 数值纪律（不得简化）：
//! - 推挤截断 abs_dist <= 2，分母必须是 3（不是 PUSH_MAX_DISTANCE）；
//! - 悬停图标自身不被推挤；
//! - 顺序不可换：先乘 click_scale，再乘 anim_progress。

use super::params::{ICON_MODEL_SIZE, MonitorRect, REF_HEIGHT};

/// 推挤截断距离。
pub const PUSH_MAX_DISTANCE: i32 = 2;
/// 推挤公式分母。必须 3。
pub const PUSH_FALLOFF_DENOMINATOR: f64 = 3.0;
/// 静默点击倍率。
pub const NO_CLICK_SCALE: f64 = 1.0;

/// Dock 归一化锚点（0..1，左上原点）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DockAnchor {
    pub norm_x: f64,
    pub norm_y: f64,
}

/// 归一化 → 场景坐标（原版 normalizedToOrigin，L181-188）。
pub fn normalized_to_scene(nx: f64, ny: f64, monitor: MonitorRect) -> (f64, f64) {
    let ref_width = REF_HEIGHT * (monitor.width() as f64 / monitor.height() as f64);
    ((nx - 0.5) * ref_width, (0.5 - ny) * REF_HEIGHT)
}

/// 单个槽位目标状态（场景单位）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotTarget {
    pub x: f64,
    pub y: f64,
    pub size: f64,
    pub alpha: f64,
}

/// 一帧的全部槽位目标。
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutTargets {
    pub slots: Vec<SlotTarget>,
    pub hovered: Option<usize>,
}

/// 当前生效的排列模式：1 横排、2 竖排。
///
/// autoLayout 的判定是**对称**的（左带或右带任一成立都纵排），
/// 而隐藏方向的判定不对称（只有左带），原版如此。
pub fn effective_layout_mode(params: &super::params::DockParams, anchor: DockAnchor) -> i32 {
    if !params.auto_layout {
        return params.layout_mode;
    }
    let zone = params.vertical_zone_width / 100.0;
    if anchor.norm_x < zone {
        return 2;
    }
    if anchor.norm_x > 1.0 - zone {
        return 2;
    }
    1
}

/// 完全收起时相对锚点的偏移（场景单位）。
pub fn compute_hidden_offset(
    params: &super::params::DockParams,
    anchor: DockAnchor,
) -> (f64, f64) {
    let mode = effective_layout_mode(params, anchor);
    if mode == 1 {
        let split = params.horizontal_split_line / 100.0;
        let dy = if anchor.norm_y <= split {
            params.reveal_distance
        } else {
            -params.reveal_distance
        };
        (0.0, dy)
    } else {
        let zone = params.vertical_zone_width / 100.0;
        let dx = if anchor.norm_x < zone {
            -params.reveal_distance
        } else {
            params.reveal_distance
        };
        (dx, 0.0)
    }
}

/// 布局输入：显式参数，不引入隐藏可变状态。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutInput {
    /// 本帧 Dock 中心（场景单位，取夹取后的锚点）。
    pub center: (f64, f64),
    /// 显隐进度 0..1。
    pub anim_progress: f64,
    /// 完全收起时的偏移（场景单位）。
    pub hidden_offset: (f64, f64),
    /// 排列模式：1 横排、2 竖排。
    pub layout_mode: i32,
}

impl LayoutInput {
    pub fn fully_shown(center: (f64, f64)) -> Self {
        Self { center, anim_progress: 1.0, hidden_offset: (0.0, 0.0), layout_mode: 1 }
    }
}

/// 计算一帧的目标布局。
///
/// click_scales 是**瞬时量**：长度不足或为 None 时一律按 1.0，绝不沿用上一帧。
pub fn compute_targets(
    params: &super::params::DockParams,
    slot_count: usize,
    hovered: Option<usize>,
    input: &LayoutInput,
    click_scales: Option<&[f64]>,
) -> LayoutTargets {
    let spacing = params.base_spacing;
    let hover_active = matches!(hovered, Some(h) if h < slot_count);
    let vertical = input.layout_mode == 2;

    let mut slots = Vec::with_capacity(slot_count);
    let total = (slot_count as f64 - 1.0) * spacing;
    let start_x = input.center.0 - total / 2.0;
    let start_y = input.center.1 - total / 2.0;

    for i in 0..slot_count {
        let click_scale = click_scales
            .and_then(|s| s.get(i).copied())
            .unwrap_or(NO_CLICK_SCALE);

        let mut target_x = if vertical { input.center.0 } else { start_x + i as f64 * spacing };
        let mut target_y = if vertical { start_y + i as f64 * spacing } else { input.center.1 };
        // 显隐：TS 的写法是 hide + (show - hide) * progress（原版 L945-947）。
        // 必须逐字照抄这三次运算，不能化简成 center + offset*(1-progress)：
        // 后者在 progress=1 时也可能留下 1ulp 残差，而黄金对拍是零容差。
        let (show_main, hide_main) = if vertical {
            (input.center.0, input.center.0 + input.hidden_offset.0)
        } else {
            (input.center.1, input.center.1 + input.hidden_offset.1)
        };
        let interpolated = hide_main + (show_main - hide_main) * input.anim_progress;
        if vertical {
            target_x = interpolated;
        } else {
            target_y = interpolated;
        }
        let mut target_size = params.base_size;
        let mut target_alpha = params.base_alpha;

        if hover_active {
            let h = hovered.unwrap();
            let dist = i as i32 - h as i32;
            let abs_dist = dist.abs();

            if dist != 0 && abs_dist <= PUSH_MAX_DISTANCE {
                let sign = if dist > 0 { 1.0 } else { -1.0 };
                let push = sign
                    * params.hover_push_amount
                    * (1.0 - abs_dist as f64 / PUSH_FALLOFF_DENOMINATOR);
                if vertical {
                    target_y += push;
                } else {
                    target_x += push;
                }
            }
            if dist == 0 {
                target_size = params.hover_size;
            }
            let effect = (1.0 - abs_dist as f64 / params.alpha_effect_falloff).max(0.0);
            target_alpha = params.base_alpha + (params.hover_alpha - params.base_alpha) * effect;
        }

        // 顺序不可换：先乘 click_scale，再乘 anim_progress。
        target_size *= click_scale;
        target_alpha *= input.anim_progress;


        slots.push(SlotTarget {
            x: target_x,
            y: target_y,
            size: ICON_MODEL_SIZE * target_size,
            alpha: target_alpha,
        });
    }

    LayoutTargets { slots, hovered: if hover_active { hovered } else { None } }
}