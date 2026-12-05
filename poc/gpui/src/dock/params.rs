//! 标准样式参数（L3 夹具）与坐标常量。
//!
//! 与归档 poc/native/src/core/params.rs 的区别（不得沿用归档值）：
//! - 归档缺 overall_scale / reveal_distance / vertical_zone_width / vertical_expand / horizontal_expand，本模块补齐；
//! - 槽位上限是 20（spec v1.15+），不是归档的 17；
//! - hover_smoothness 的产品缺省是 30（50 只是黄金曲线参照点）。

/// 桌面图标模型基准边长（scene.json 图层 size）。
pub const ICON_MODEL_SIZE: f64 = 180.0;
/// 原版脚本基准分辨率（短边）。
pub const BASE_RESOLUTION: f64 = 2160.0;
/// 场景单位基准高度（原版 REF_HEIGHT）。
pub const REF_HEIGHT: f64 = 1440.0;
/// 收敛阈值（lerpWithThreshold）。
pub const CONVERGE_THRESHOLD: f64 = 0.001;
/// 悬停平滑度曲线参照点（原版 animSpeed 曲线原点）。
pub const HOVER_SMOOTHNESS_REFERENCE: f64 = 50.0;
/// 悬停平滑度产品缺省。
pub const DEFAULT_HOVER_SMOOTHNESS: f64 = 30.0;
/// 槽位缺省数量。
pub const DEFAULT_SLOT_COUNT: usize = 12;
/// 槽位数量上限（spec v1.15）。
pub const MAX_SLOT_COUNT: usize = 20;

/// 一块显示器的物理几何（虚拟桌面坐标，可为负）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl MonitorRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// 场景单位 → 物理像素的缩放因子 k = 屏高 / 1440。
///
/// 只允许在这里推导；渲染、命中、区域都调它（spec §4 单一换算出口）。
pub fn scene_to_pixel_scale(monitor: MonitorRect) -> f64 {
    monitor.height() as f64 / REF_HEIGHT
}

/// 分辨率缩放：min(w,h)/2160，只作用于参数（不是坐标换算）。
pub fn resolution_scale(monitor: MonitorRect) -> f64 {
    let short = monitor.width().min(monitor.height()) as f64;
    short / BASE_RESOLUTION
}

/// L3 原始参数（与 user-current.json 一致，不含任何推导值）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawParams {
    pub base_size: f64,
    pub hover_size: f64,
    pub base_spacing: f64,
    pub hover_push_amount: f64,
    pub base_alpha: f64,
    pub hover_alpha: f64,
    pub alpha_effect_falloff: f64,
    pub anim_speed: f64,
    pub dock_opacity_speed: f64,
    pub overall_scale: f64,
    pub click_anim_scale: f64,
    pub click_anim_duration: f64,
    pub auto_layout: bool,
    pub layout_mode: i32,
    pub vertical_zone_width: f64,
    pub horizontal_split_line: f64,
    pub reveal_distance: f64,
    pub vertical_expand: f64,
    pub horizontal_expand: f64,
    pub hover_smoothness: f64,
}

impl RawParams {
    /// L3 用户当前设置（poc/src/core/presets/user-current.json）。
    pub const L3: Self = Self {
        base_size: 0.6,
        hover_size: 0.7,
        base_spacing: 110.0,
        hover_push_amount: 20.0,
        base_alpha: 0.32,
        hover_alpha: 1.0,
        alpha_effect_falloff: 4.0,
        anim_speed: 12.0,
        dock_opacity_speed: 7.0,
        overall_scale: 1.0,
        click_anim_scale: 1.4,
        click_anim_duration: 0.15,
        auto_layout: true,
        layout_mode: 1,
        vertical_zone_width: 35.0,
        horizontal_split_line: 50.0,
        reveal_distance: 60.0,
        vertical_expand: 5.0,
        horizontal_expand: 2.0,
        hover_smoothness: 30.0,
    };
}

/// 已做分辨率换算的运行时参数（对应 TS buildRuntimeConfig）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DockParams {
    pub base_size: f64,
    pub hover_size: f64,
    pub base_spacing: f64,
    pub hover_push_amount: f64,
    pub base_alpha: f64,
    pub hover_alpha: f64,
    pub alpha_effect_falloff: f64,
    pub anim_speed: f64,
    pub dock_opacity_speed: f64,
    pub overall_scale: f64,
    pub click_anim_scale: f64,
    pub click_anim_duration: f64,
    pub auto_layout: bool,
    pub layout_mode: i32,
    pub vertical_zone_width: f64,
    pub horizontal_split_line: f64,
    pub reveal_distance: f64,
    pub vertical_expand: f64,
    pub horizontal_expand: f64,
    pub hover_smoothness: f64,
}

impl DockParams {
    pub fn from_raw(raw: RawParams, monitor: MonitorRect) -> Self {
        let s = resolution_scale(monitor);
        Self {
            base_size: raw.base_size * raw.overall_scale * s,
            hover_size: raw.hover_size * raw.overall_scale * s,
            base_spacing: raw.base_spacing * s,
            hover_push_amount: raw.hover_push_amount * s,
            base_alpha: raw.base_alpha,
            hover_alpha: raw.hover_alpha,
            alpha_effect_falloff: raw.alpha_effect_falloff,
            anim_speed: raw.anim_speed,
            dock_opacity_speed: raw.dock_opacity_speed,
            overall_scale: raw.overall_scale,
            click_anim_scale: raw.click_anim_scale,
            click_anim_duration: raw.click_anim_duration,
            auto_layout: raw.auto_layout,
            layout_mode: raw.layout_mode,
            vertical_zone_width: raw.vertical_zone_width,
            horizontal_split_line: raw.horizontal_split_line,
            reveal_distance: raw.reveal_distance * s,
            vertical_expand: raw.vertical_expand / 100.0,
            horizontal_expand: raw.horizontal_expand / 100.0,
            hover_smoothness: normalize_hover_smoothness(raw.hover_smoothness),
        }
    }

    pub fn base_render_size(&self) -> f64 {
        ICON_MODEL_SIZE * self.base_size
    }

    pub fn hover_render_size(&self) -> f64 {
        ICON_MODEL_SIZE * self.hover_size
    }
}

/// F15 归一化：0..100 整数，非有限值按 30，越界夹取。
pub fn normalize_hover_smoothness(raw: f64) -> f64 {
    if !raw.is_finite() {
        return DEFAULT_HOVER_SMOOTHNESS;
    }
    raw.clamp(0.0, 100.0).round()
}
