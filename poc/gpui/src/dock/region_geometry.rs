//! 标准样式 Dock 的原生区域几何（纯逻辑：无 Win32、无 GPUI、无时钟）。
//!
//! # 为什么形状必须由配置推导
//!
//! 标准样式的可见轮廓由三个参数决定：`maskSize`（相对整格的比例）、
//! `roundedMask`（是否圆角）、`cornerRadius`（圆角比例，相对整格边长）。
//! 原生区域同时容纳绘制轮廓与 F03 的矩形命中范围。透明图片像素、圆角和
//! 遮罩比例不会缩小命中矩形。条带装饰由独立的输入穿透层绘制。
//!
//! # 为什么"先出完整轮廓、再求交"
//!
//! F06 / F24 要求「完整轮廓先生成再求交」。若先把矩形裁到工作区、再补圆角，
//! 贴边处会出现一个**被削掉一角的圆角**，而不是一条干净的直边 —— 这正是贴边时
//! 看到的"缺失角"。本模块因此只产出**完整**轮廓与一个裁剪矩形，交集交给
//! `styles::windows_region` 一次完成（多边形并集后 AND 裁剪矩形）。
//!
//! # 与 `dock::frame` 的分工
//!
//! `frame.glyphs[i].capture` 仍是契约 v1 里那个 0.9 名义捕获框（黄金逐帧测试与
//! `bounds` 记账依赖它），**本模块不改它**。真正提交给 `SetWindowRgn` 的形状由
//! 这里按配置现算：两者语义不同、不得互相替代。

use super::frame::{antialias_margin_px, DockFrame, GlyphFrame, PxRect};
use super::params::scene_to_pixel_scale;
use crate::styles::runtime::CenterRegion;

/// 标准样式形状参数（三个配置值的规范化结果）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaskShape {
    /// `maskSize`：轮廓边长相对整格边长的比例，夹到 0.5..=1.0。
    pub fraction: f64,
    /// 圆角比例（相对整格边长）：0 = 方角，0.5 = 圆。
    pub corner_ratio: f64,
}

impl MaskShape {
    /// 参数缺省时的形状（mask 0.9 / 圆角遮罩开 / cornerRadius 0.5），与设置页默认一致。
    pub const DEFAULT: Self = Self { fraction: 0.9, corner_ratio: 0.5 };

    /// 由三个**已生效**的配置值构造。
    ///
    /// 调用方用 `effective_number` / `effective_bool` 取"本屏生效值"；这里只做范围夹取，
    /// 保证越界配置不会产出非法轮廓（也不 panic）。
    pub fn new(mask_size: f64, rounded_mask: bool, corner_radius: f64) -> Self {
        let fraction = if mask_size.is_finite() { mask_size.clamp(0.5, 1.0) } else { 0.9 };
        let corner_ratio = if rounded_mask {
            if corner_radius.is_finite() { corner_radius.clamp(0.0, 0.5) } else { 0.5 }
        } else {
            0.0
        };
        Self { fraction, corner_ratio }
    }

    /// 整格边长 → 轮廓边长（物理像素）。
    pub fn side(&self, cell_px: f64) -> f64 {
        if !cell_px.is_finite() || cell_px <= 0.0 {
            return 0.0;
        }
        (cell_px * self.fraction).max(0.0)
    }
}

/// 圆角矩形轮廓（客户区物理像素，左上原点，右/下开）。
///
/// - `radius` 由调用方按"比例 × 边长"算好；
/// - `padding` 向外扩张（AA 余量），半径同步加 padding，避免圆角被余量拉方；
/// - 半径夹到 `min(宽,高)/2`，因此任何输入都得到凸多边形，不会自交。
pub fn rounded_rect_contour(
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
    radius: f64,
    padding: f64,
) -> Vec<(i32, i32)> {
    if !(left.is_finite() && top.is_finite() && right.is_finite() && bottom.is_finite()) {
        return Vec::new();
    }
    let pad = if padding.is_finite() { padding.max(0.0) } else { 0.0 };
    let (l, t, r, b) = (left - pad, top - pad, right + pad, bottom + pad);
    if r <= l || b <= t {
        return Vec::new();
    }
    let half_w = (r - l) / 2.0;
    let half_h = (b - t) / 2.0;
    let cx = l + half_w;
    let cy = t + half_h;
    let limit = half_w.min(half_h);
    let radius = if radius.is_finite() { (radius + pad).clamp(0.0, limit) } else { 0.0 };
    let inset_x = half_w - radius;
    let inset_y = half_h - radius;

    // 弦高限制在四分之一像素内；半径极小时退化成方角（parts = 1）。
    let parts = if radius <= 0.5 {
        1
    } else {
        let step = 2.0 * (1.0 - 0.25 / radius).acos();
        ((std::f64::consts::FRAC_PI_2 / step).ceil() as usize).clamp(2, 128)
    };

    // 屏幕坐标 Y 向下：这个顺序（右下 → 左下 → 左上 → 右上）给出顺时针凸环。
    let corners = [(1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)];
    let mut points: Vec<(i32, i32)> = Vec::with_capacity(4 * (parts + 1));
    for (quarter, (sx, sy)) in corners.into_iter().enumerate() {
        for segment in 0..=parts {
            let angle =
                (quarter as f64 + segment as f64 / parts as f64) * std::f64::consts::FRAC_PI_2;
            let x = cx + sx * inset_x + radius * angle.cos();
            let y = cy + sy * inset_y + radius * angle.sin();
            let point = (x.round() as i32, y.round() as i32);
            if points.last() != Some(&point) {
                points.push(point);
            }
        }
    }
    if points.len() > 1 && points.first() == points.last() {
        points.pop();
    }
    points
}

/// 一个槽位的**完整**捕获轮廓（未与任何矩形求交）。
///
/// 边长取 `glyph.visual.w`（已含 clickScale 与 DPI 换算），再乘配置的 mask 比例；
/// AA 余量与 `frame::antialias_margin_px` 同源，避免两处各算一套。
pub fn glyph_contour(glyph: &GlyphFrame, shape: MaskShape) -> Vec<(i32, i32)> {
    let side = shape.side(glyph.visual.w);
    if side <= 0.0 {
        return Vec::new();
    }
    let (cx, cy) = glyph.visual.center();
    rounded_rect_contour(
        cx - side / 2.0,
        cy - side / 2.0,
        cx + side / 2.0,
        cy + side / 2.0,
        side * shape.corner_ratio,
        f64::from(antialias_margin_px(side)),
    )
}

/// 胶囊轮廓（底座 / 拖拽条：两端半圆的长条）。
///
/// 不加 AA 余量：这两者本身是硬边色块，轮廓就是绘制边界。
pub fn capsule_contour(rect: PxRect) -> Vec<(i32, i32)> {
    if rect.is_empty() {
        return Vec::new();
    }
    let radius = f64::from(rect.width().min(rect.height())) / 2.0;
    rounded_rect_contour(
        f64::from(rect.left),
        f64::from(rect.top),
        f64::from(rect.right),
        f64::from(rect.bottom),
        radius,
        0.0,
    )
}

/// 本帧裁剪矩形：工作区 ∩ 客户区（`build_frame` 已算好并写进每个 glyph 的 bounds）。
///
/// 没有 glyph 时退化为整个客户区。
pub fn clip_for(frame: &DockFrame) -> PxRect {
    frame
        .glyphs
        .first()
        .map(|glyph| glyph.bounds)
        .unwrap_or_else(|| PxRect::new(0, 0, frame.client.0, frame.client.1))
}

/// 标准样式的整帧区域：完整轮廓 + 一次求交。
///
pub fn standard_region(
    frame: &DockFrame,
    shape: MaskShape,
    drag_bar: Option<PxRect>,
) -> CenterRegion {
    let mut contours: Vec<Vec<(i32, i32)>> = Vec::new();
    let scale = scene_to_pixel_scale(frame.monitor);
    for glyph in &frame.glyphs {
        if !glyph.visible || glyph.alpha <= 0.01 {
            continue;
        }
        let contour = glyph_contour(glyph, shape);
        if contour.len() >= 3 {
            contours.push(contour);
        }
        let half = glyph.hit_half_px(scale);
        let (x, y) = glyph.visual.center();
        // Win32 polygons exclude their right and bottom edges. Input uses
        // physical integer points and DockFrame::hit_index includes both edges.
        let left = (x - half).ceil() as i32;
        let top = (y - half).ceil() as i32;
        let right = ((x + half).floor() as i32).saturating_add(1);
        let bottom = ((y + half).floor() as i32).saturating_add(1);
        if left < right && top < bottom {
            contours.push(vec![(left, top), (right, top), (right, bottom), (left, bottom)]);
        }
    }
    if let Some(bar) = drag_bar {
        let contour = capsule_contour(bar);
        if contour.len() >= 3 {
            contours.push(contour);
        }
    }
    CenterRegion { clip: clip_for(frame), contours }
}
