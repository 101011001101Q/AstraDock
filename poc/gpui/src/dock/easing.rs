//! 三条缓动曲线，必须分离实现（spec §3.5）。
//!
//! (a) animProgress 线性 ramp，无缓动           原版 L851-855
//! (b) 图标 pos/size/alpha 指数逼近，rate=animSpeed  原版 L995 / L1013-1018
//! (c) dock 底座透明度指数逼近，rate=dockOpacitySpeed 原版 L1021-1022
//!
//! 数值与 poc/src/core/easing.ts 逐条对齐，不得代数化简。

use super::params::{CONVERGE_THRESHOLD, HOVER_SMOOTHNESS_REFERENCE};

/// 线性插值（原版 L115-117）。
#[inline]
pub fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// 阈值吸附式插值（原版 L119-124）。
///
/// |target-current| < threshold 时直接返回 target（不是 current），
/// 这是全局唯一的收敛判据。
#[inline]
pub fn lerp_with_threshold(current: f64, target: f64, t: f64, threshold: f64) -> f64 {
    if (target - current).abs() < threshold {
        target
    } else {
        lerp(current, target, t)
    }
}

/// 指数逼近系数 1 - exp(-rate*dt)。
#[inline]
pub fn exp_approach(rate: f64, dt: f64) -> f64 {
    1.0 - (-rate * dt).exp()
}

/// 曲线 (a)：线性 ramp，0→1 恒速。
pub fn step_anim_progress(current: f64, dir: i8, anim_speed: f64, dt: f64) -> f64 {
    let delta = anim_speed * dt;
    if dir > 0 {
        (current + delta).min(1.0)
    } else if dir < 0 {
        (current - delta).max(0.0)
    } else {
        current
    }
}

/// 曲线 (b) 的独立入口。
#[inline]
pub fn icon_follow_t(anim_speed: f64, dt: f64) -> f64 {
    exp_approach(anim_speed, dt)
}

/// 悬停时间常数按 hoverSmoothness/50 缩放。
///
/// 分母与「x=50 短路」用的都是参照点 50，不是产品缺省 30。
pub fn hover_follow_t(anim_speed: f64, hover_smoothness: f64, dt: f64) -> f64 {
    if hover_smoothness == HOVER_SMOOTHNESS_REFERENCE {
        return icon_follow_t(anim_speed, dt);
    }
    if hover_smoothness == 0.0 {
        return 1.0;
    }
    let rate = (anim_speed * HOVER_SMOOTHNESS_REFERENCE) / hover_smoothness;
    exp_approach(rate, dt)
}

/// 曲线 (c) 的独立入口，rate ≠ animSpeed。
#[inline]
pub fn dock_opacity_follow_t(dock_opacity_speed: f64, dt: f64) -> f64 {
    exp_approach(dock_opacity_speed, dt)
}

/// 收敛用阈值。
#[inline]
pub fn converge_threshold() -> f64 {
    CONVERGE_THRESHOLD
}

/// 点击动画半程点。
const CLICK_PEAK_AT: f64 = 0.5;
/// 点击三角波端点倍率（起止都是 1.0）。
const CLICK_BASE: f64 = 1.0;

/// 点击动画瞬时倍率：三角波（原版 L876-892）。
///
/// 逐字保留 progress*2 与 (progress-0.5)*2 的结构。
pub fn click_scale_at(progress: f64, click_anim_scale: f64) -> f64 {
    let amplitude = click_anim_scale - CLICK_BASE;
    if progress < CLICK_PEAK_AT {
        CLICK_BASE + amplitude * (progress * 2.0)
    } else {
        click_anim_scale - amplitude * ((progress - CLICK_PEAK_AT) * 2.0)
    }
}

/// 由已过毫秒算点击瞬时倍率（原版取数部分）。
pub fn click_scale_from_elapsed(
    elapsed_ms: f64,
    duration_sec: f64,
    click_anim_scale: f64,
) -> (f64, bool) {
    let duration = duration_sec * 1000.0;
    let progress = if duration > 0.0 {
        (elapsed_ms / duration).min(1.0)
    } else {
        1.0
    };
    if progress >= 1.0 {
        (1.0, true)
    } else {
        (click_scale_at(progress, click_anim_scale), false)
    }
}
