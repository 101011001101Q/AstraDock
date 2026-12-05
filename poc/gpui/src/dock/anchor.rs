//! 锚点夹取：按完整 Dock 包围盒把归一化锚点夹进工作区。
//!
//! 对应 poc/src/bridge/window-rect.ts::clampAnchorToScreen（R3 第 6 条）。
//! 关键：夹的是**完整跨度**，不是中心；不改写用户配置的锚点本身。
//!
//! 单位：屏幕尺寸与 icon_max/spacing 都是**同一单位**（这里统一用 CSS/逻辑像素，
//! 与 TS 调用点一致；物理像素只在窗口与区域层出现）。

use super::params::MonitorRect;

/// 排列跨度（决定纵/横两个方向的半跨度）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutSpan {
    /// 1 = 横排，2 = 竖排。
    pub layout_mode: i32,
    /// 可见图标数。
    pub icon_count: usize,
    /// 图标中心间距（与 screen 同单位）。
    pub spacing: f64,
    /// 锚点额外留白（胶囊 + 推挤余量）。
    pub anchor_padding: f64,
}

/// 夹取结果（归一化）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchorClamp {
    pub x: f64,
    pub y: f64,
}

fn clamp_axis(v: f64, half: f64, total: f64) -> f64 {
    if !(total > 0.0) || !(half > 0.0) {
        return v.clamp(0.0, 1.0);
    }
    let half_norm = half / total;
    if half * 2.0 >= total {
        return 0.5;
    }
    v.clamp(half_norm, 1.0 - half_norm)
}

/// 按包围盒夹取锚点。
///
/// - 横排：纵向只需容纳一个图标，横向容纳整排；
/// - 竖排：纵向容纳整列，横向容纳一个图标；
/// - 半跨度超过半屏时退化为居中（不产生非法区间）。
pub fn clamp_anchor_to_screen(
    norm_x: f64,
    norm_y: f64,
    span: LayoutSpan,
    icon_max: f64,
    screen_w: f64,
    screen_h: f64,
) -> AnchorClamp {
    let safe_x = if norm_x.is_finite() { norm_x } else { 0.5 };
    let safe_y = if norm_y.is_finite() { norm_y } else { 1.0 };

    let count = span.icon_count.max(1) as f64;
    let spacing = span.spacing.max(0.0);
    let column = (count - 1.0) * spacing;

    let vertical_half = if span.layout_mode == 2 {
        column / 2.0 + icon_max / 2.0
    } else {
        icon_max / 2.0
    };
    let horizontal_half = if span.layout_mode == 2 {
        icon_max / 2.0
    } else {
        column / 2.0 + icon_max / 2.0
    };

    AnchorClamp {
        x: clamp_axis(safe_x, horizontal_half + span.anchor_padding.max(0.0), screen_w),
        y: clamp_axis(safe_y, vertical_half + span.anchor_padding.max(0.0), screen_h),
    }
}

/// Clamp against the work area while keeping the saved anchor relative to the monitor.
pub fn clamp_anchor_to_work_area(
    anchor: AnchorClamp,
    span: LayoutSpan,
    icon_max: f64,
    monitor: MonitorRect,
    work: MonitorRect,
) -> AnchorClamp {
    let width = f64::from(monitor.width());
    let height = f64::from(monitor.height());
    let work_width = f64::from(work.width());
    let work_height = f64::from(work.height());
    if width <= 0.0 || height <= 0.0 || work_width <= 0.0 || work_height <= 0.0 {
        return clamp_anchor_to_screen(anchor.x, anchor.y, span, icon_max, width, height);
    }
    let dx = f64::from(work.left) - f64::from(monitor.left);
    let dy = f64::from(work.top) - f64::from(monitor.top);
    let inside = clamp_anchor_to_screen(
        (anchor.x * width - dx) / work_width,
        (anchor.y * height - dy) / work_height,
        span,
        icon_max,
        work_width,
        work_height,
    );
    AnchorClamp {
        x: (dx + inside.x * work_width) / width,
        y: (dy + inside.y * work_height) / height,
    }
}
