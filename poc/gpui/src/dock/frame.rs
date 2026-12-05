//! 单帧几何：绘制、命中、裁剪共用的唯一快照。
//!
//! 对应 poc/src/render/frame-geometry.ts + bridge/frame-snapshot.ts + bridge/click-region.ts。
//! 四条几何**互不推导**（F24 / style-contract v1）：
//!
//! | 名称 | 定义 | 倍数 |
//! |---|---|---|
//! | 可见轮廓 | .glyph 内缩后的形状 | mask 0.9 |
//! | 命中轮廓 | 图层 bounds 整格矩形 | 1.0 |
//! | 捕获轮廓 | 原生 SetWindowRgn 的块 | 0.9 |
//! | 绘制包围 | 捕获轮廓 + AA 余量 | 0.9 + max(2px, ceil(2%)) |
//!
//! 命中绝不跟 mask 变化；捕获框绝不放大到 1.0；AA 余量绝不按可见圆算。

use super::layout::{compute_hidden_offset, effective_layout_mode, normalized_to_scene, DockAnchor};
use super::params::{scene_to_pixel_scale, DockParams, MonitorRect};
use super::state::DockState;

/// 样式契约 v1 的默认适配（遮罩 0.9 / 圆角 0.5 / 圆角遮罩开）。
pub const STYLE_MASK_RATIO: f64 = 0.9;
pub const STYLE_CORNER_RATIO: f64 = 0.5;
pub const STYLE_ANTIALIAS_RATIO: f64 = 0.02;
pub const STYLE_ANTIALIAS_MIN_PX: f64 = 2.0;
/// 原生捕获轮廓倍数（= mask 0.9）。
pub const CAPTURE_RATIO: f64 = STYLE_MASK_RATIO;

/// AA 余量（物理像素）：max(2px, ceil(size_px * 0.02))。ceil 不可换 round。
pub fn antialias_margin_px(size_px: f64) -> i32 {
    const MIN_PX: i32 = 2;
    const RATIO: f64 = 0.02;
    if !size_px.is_finite() || size_px <= 0.0 {
        return MIN_PX;
    }
    let by_ratio = (size_px * RATIO).ceil();
    let by_ratio = if by_ratio > i32::MAX as f64 { i32::MAX } else { by_ratio as i32 };
    by_ratio.max(MIN_PX)
}

/// 底座表面不透明度（旧版 `render/surfaces.ts::surfaceOpacity`）。
///
/// 旧版把 `baseOpacity` 乘在独立的 `dockOpacity` 曲线上，而不是线性
/// `animProgress`；两条曲线刻意存在时间差（spec 对照 L1021-1022）。
pub fn base_surface_opacity(base_opacity: f64, dock_opacity: f64) -> f64 {
    unit_alpha(base_opacity) * unit_alpha(dock_opacity)
}

/// 拖拽条表面不透明度：同样乘 `dockOpacity`（旧版同函数第二项）。
pub fn drag_bar_surface_opacity(bar_opacity: f64, dock_opacity: f64) -> f64 {
    unit_alpha(bar_opacity) * unit_alpha(dock_opacity)
}

fn unit_alpha(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// 物理像素整数矩形（窗口客户区坐标，左上原点，右/下开）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PxRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PxRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    pub fn intersects(&self, other: &PxRect) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }
    pub fn center(&self) -> (f64, f64) {
        (
            self.left as f64 + self.width() as f64 / 2.0,
            self.top as f64 + self.height() as f64 / 2.0,
        )
    }
}

/// 浮点矩形（绘制用，不取整）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// 命中形状：图层 bounds 的轴对齐矩形（F03 已定案，不按 alpha 取样）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitRect {
    /// 场景单位的中心与边长。
    pub cx: f64,
    pub cy: f64,
    pub edge: f64,
}

impl HitRect {
    /// 边界一律闭区间（与 TS hit.ts 一致）。
    pub fn contains_local(&self, dx: f64, dy: f64) -> bool {
        dx.abs() <= self.edge / 2.0 && dy.abs() <= self.edge / 2.0
    }
}

/// 一个槽位的完整帧描述。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphFrame {
    pub cx: f64,
    pub cy: f64,
    pub edge: f64,
    /// 应用 clickScale 后的渲染边长（场景单位）。
    pub render_edge: f64,
    pub alpha: f64,
    /// 绘制用可见矩形（物理像素、浮点，窗口坐标）。
    pub visual: RectF,
    /// 绘制裁剪上界（视觉矩形 + AA）。
    pub draw_clip: RectF,
    /// 命中矩形（场景单位）。
    pub hit: HitRect,
    /// 原生捕获框：完整原形，物理像素整数，**未与工作区求交**。
    pub capture: PxRect,
    /// 绘制/命中共用的求交边界（工作区 ∩ 客户区），物理像素。
    pub bounds: PxRect,
    pub visible: bool,
}

impl GlyphFrame {
    /// 命中矩形在窗口内的物理半边长（1.0 × render_edge，不乘 mask）。
    pub fn hit_half_px(&self, k: f64) -> f64 {
        self.render_edge * k / 2.0
    }
}

/// 一帧的不可变几何。
#[derive(Clone, Debug, PartialEq)]
pub struct DockFrame {
    pub generation: u64,
    /// 客户区尺寸（物理像素）。
    pub client: (i32, i32),
    /// 本帧所在显示器的物理矩形（虚拟桌面坐标）。
    pub monitor: MonitorRect,
    pub glyphs: Vec<GlyphFrame>,
    /// 原生区域块（捕获框与 bounds 求交后的整数矩形）。
    pub regions: Vec<PxRect>,
    /// 整条 Dock 的可见带（物理像素，窗口坐标；底座/拖拽条基准）。
    pub band: Option<PxRect>,
}

impl DockFrame {
    /// 命中测试：窗口内物理像素 → 槽位下标。
    ///
    /// 规则：整格矩形命中、**后者优先**（iconOrder 下标大者优先）。
    pub fn hit_index(&self, x: f64, y: f64) -> Option<usize> {
        let k = scene_to_pixel_scale(self.monitor);
        let mut found = None;
        for (i, g) in self.glyphs.iter().enumerate() {
            if !g.visible || g.alpha <= 0.01 {
                continue;
            }
            if !g.bounds.contains(x as i32, y as i32) {
                continue;
            }
            let (cx, cy) = g.visual.center();
            let half = g.hit_half_px(k);
            if (x - cx).abs() <= half && (y - cy).abs() <= half {
                found = Some(i);
            }
        }
        found
    }

    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }
}

/// 帧代次：客户区尺寸或缩放变化即换新代次。
pub fn generation_for(client_w: i32, client_h: i32, scale_milli: i64) -> u64 {
    let w = client_w.max(0) as u64;
    let h = client_h.max(0) as u64;
    let s = scale_milli.max(0) as u64;
    (w << 40) ^ (h << 16) ^ s
}

/// 场景中心 → 窗口内物理像素。
///
/// 场景原点在显示器中心、Y 向上；减窗口原点后得到客户区坐标。
pub fn scene_to_client(
    scene_x: f64,
    scene_y: f64,
    monitor: MonitorRect,
    window_origin: (i32, i32),
) -> (f64, f64) {
    let k = scene_to_pixel_scale(monitor);
    // 先在**虚拟桌面**坐标里算：显示器原点 + 显示器内位置。
    // 漏加 monitor.left/top 会在副屏（负原点）整体偏一个屏宽 —— 看得见点不到。
    let px = monitor.left as f64 + monitor.width() as f64 / 2.0 + scene_x * k;
    let py = monitor.top as f64 + monitor.height() as f64 / 2.0 - scene_y * k;
    (px - window_origin.0 as f64, py - window_origin.1 as f64)
}

/// 底座相对图标带的额外内边距（场景单位）。
pub const BAND_PADDING_SCENE: f64 = 12.0;

pub const DRAG_BAR_THICKNESS_SCENE: f64 = 4.0;

/// Physical screen bounds for an anchored standard Dock, including the whole
/// show/hide path. The axis along the slots stays full length, so scrolling
/// and the width of a crowded layout do not change the window size.
pub fn standard_surface_bounds(
    params: &DockParams,
    monitor: MonitorRect,
    anchor: DockAnchor,
    placement_anchor: DockAnchor,
    auto_hide: bool,
    drag_bar_offset: Option<f64>,
) -> MonitorRect {
    let vertical = effective_layout_mode(params, placement_anchor) == 2;
    let (x, y) = normalized_to_scene(anchor.norm_x, anchor.norm_y, monitor);
    let (dx, dy) = if auto_hide {
        compute_hidden_offset(params, placement_anchor)
    } else {
        (0.0, 0.0)
    };
    let start = scene_to_client(x, y, monitor, (0, 0));
    let end = scene_to_client(x + dx, y + dy, monitor, (0, 0));
    let (start, end) = if vertical { (start.0, end.0) } else { (start.1, end.1) };

    let k = scene_to_pixel_scale(monitor);
    // The click multiplier affects both the interpolated slot size and
    // the frame's immediate click scale.
    let click = params.click_anim_scale.max(1.0);
    let edge = params.base_render_size().max(params.hover_render_size()) * click * click * k;
    let aa = f64::from(antialias_margin_px(edge));
    let bar = drag_bar_offset.map_or(0.0, |offset| {
        offset * k + (DRAG_BAR_THICKNESS_SCENE * k).max(1.0)
    });
    // Round outward and leave room for the frame's integer capture rounding.
    let margin = edge / 2.0 + aa.max(bar).max(BAND_PADDING_SCENE * k) + 2.0;
    if !start.is_finite() || !end.is_finite() || !margin.is_finite() || margin <= 0.0 {
        return monitor;
    }
    let low = (start.min(end) - margin).floor() as i32;
    let high = (start.max(end) + margin).ceil() as i32;
    let bounds = if vertical {
        MonitorRect::new(low.max(monitor.left), monitor.top, high.min(monitor.right), monitor.bottom)
    } else {
        MonitorRect::new(monitor.left, low.max(monitor.top), monitor.right, high.min(monitor.bottom))
    };
    if bounds.width() > 0 && bounds.height() > 0 { bounds } else { monitor }
}

/// 由一帧状态构建快照（唯一生产点）。
///
/// - bounds 是工作区 ∩ 客户区（窗口坐标）；
/// - capture 是完整原形，**不与 bounds 求交**（截短只体现为区域块的求交）；
/// - 空终态（无可见 glyph）产出空 regions，由平台层裁到窗口外。
pub fn build_frame(
    state: &DockState,
    monitor: MonitorRect,
    window_origin: (i32, i32),
    work: Option<MonitorRect>,
    client: (i32, i32),
    generation: u64,
) -> DockFrame {
    let k = scene_to_pixel_scale(monitor);
    let bounds = match work {
        Some(w) => PxRect::new(
            (w.left - window_origin.0).max(0),
            (w.top - window_origin.1).max(0),
            (w.right - window_origin.0).min(client.0),
            (w.bottom - window_origin.1).min(client.1),
        ),
        None => PxRect::new(0, 0, client.0, client.1),
    };

    let mut glyphs = Vec::with_capacity(state.slots.len());
    let mut regions = Vec::new();
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    for slot in &state.slots {
        let render_edge = slot.size * slot.click_scale;
        let (cx, cy) = scene_to_client(slot.x, slot.y, monitor, window_origin);
        let visible = slot.visible && slot.alpha > 0.01;

        let visual = RectF::new(
            cx - render_edge * k / 2.0,
            cy - render_edge * k / 2.0,
            render_edge * k,
            render_edge * k,
        );
        let aa = antialias_margin_px(render_edge * k) as f64;
        let draw_clip = RectF::new(
            visual.x - aa,
            visual.y - aa,
            visual.w + aa * 2.0,
            visual.h + aa * 2.0,
        );

        // 捕获框：完整原形，0.9 倍数，先 floor/ceil 成整数再求交。
        let half = render_edge * k * CAPTURE_RATIO / 2.0;
        let capture = PxRect::new(
            (cx - half).floor() as i32,
            (cy - half).floor() as i32,
            (cx + half).ceil() as i32,
            (cy + half).ceil() as i32,
        );

        if visible && !capture.is_empty() {
            min_x = min_x.min(capture.left as f64);
            min_y = min_y.min(capture.top as f64);
            max_x = max_x.max(capture.right as f64);
            max_y = max_y.max(capture.bottom as f64);

            // 完全在 bounds 外 ⇒ 不产出块（F20「完全裁掉不可点」）。
            if capture.intersects(&bounds) {
                let clipped = PxRect::new(
                    capture.left.max(bounds.left),
                    capture.top.max(bounds.top),
                    capture.right.min(bounds.right),
                    capture.bottom.min(bounds.bottom),
                );
                if !clipped.is_empty() {
                    regions.push(clipped);
                }
            }
        }

        glyphs.push(GlyphFrame {
            cx: slot.x,
            cy: slot.y,
            edge: slot.size,
            render_edge,
            alpha: slot.alpha,
            visual,
            draw_clip,
            hit: HitRect { cx: slot.x, cy: slot.y, edge: render_edge },
            capture,
            bounds,
            visible,
        });
    }

    let band = if min_x.is_finite() && max_x > min_x {
        let pad = (BAND_PADDING_SCENE * k).round() as i32;
        let r = PxRect::new(
            min_x.floor() as i32 - pad,
            min_y.floor() as i32 - pad,
            max_x.ceil() as i32 + pad,
            max_y.ceil() as i32 + pad,
        );
        Some(PxRect::new(
            r.left.max(bounds.left),
            r.top.max(bounds.top),
            r.right.min(bounds.right),
            r.bottom.min(bounds.bottom),
        ))
    } else {
        None
    };

    DockFrame { generation, client, monitor, glyphs, regions, band }
}