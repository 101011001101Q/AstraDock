//! Present the current settings draft through the same frame builders as Dock.

use crate::config::SlotAppearance;
use crate::dock::{
    frame::build_frame,
    layout::{effective_layout_mode, DockAnchor},
    params::{scene_to_pixel_scale, DockParams, MonitorRect, RawParams},
    state::initial_state,
};
use crate::settings::{
    params, PreviewRenderer, PreviewShape, PreviewShapeKind, PreviewSlot, PreviewSnapshot,
};

use super::{cluster, eightway, Glyph, Point, Shape, Slot, WorkArea};

const REFERENCE_MONITOR: MonitorRect = MonitorRect::new(0, 0, 3840, 2160);
const PREVIEW_HEIGHT: f32 = 240.0;
const PLACEHOLDER_VISIBLE_FRACTION: f64 = 328.0 / 360.0;

#[derive(Debug, Clone, PartialEq)]
pub enum PaintKind {
    DockBase,
    Hub {
        logo_ratio: f32,
    },
    Empty {
        number: usize,
    },
    Text {
        appearance: SlotAppearance,
    },
    Application {
        binding_id: String,
        fallback: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PaintItem {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
    pub opacity: f32,
    /// Positive screen-space rotation in radians.
    pub rotation: f32,
    /// The stable zero-based slot key. Empty labels use the display position.
    pub slot: Option<u32>,
    pub selected: bool,
    pub kind: PaintKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DockPreviewFrame {
    pub width: f32,
    pub height: f32,
    /// Back-to-front, with the central control on top.
    pub items: Vec<PaintItem>,
}

type MonitorLookup = dyn Fn(&str) -> Option<MonitorRect>;

#[derive(Default)]
pub struct DockPreviewRenderer {
    monitor: Option<Box<MonitorLookup>>,
}

impl DockPreviewRenderer {
    /// The settings host can resolve the edited monitor, independently of the
    /// display on which the settings window happens to be open.
    pub fn new(monitor: impl Fn(&str) -> Option<MonitorRect> + 'static) -> Self {
        Self {
            monitor: Some(Box::new(monitor)),
        }
    }

    pub fn frame(&self, snapshot: &PreviewSnapshot, width: f32, height: f32) -> DockPreviewFrame {
        let width = dimension(width);
        let height = dimension(height);
        let mut frame = DockPreviewFrame {
            width,
            height,
            items: Vec::new(),
        };
        if width == 0.0 || height == 0.0 {
            return frame;
        }

        let monitor = self
            .monitor
            .as_ref()
            .and_then(|lookup| lookup(&snapshot.monitor_id))
            .filter(|m| m.width() > 0 && m.height() > 0)
            .unwrap_or(REFERENCE_MONITOR);
        let raw = raw_preview_params(snapshot);
        let dock = DockParams::from_raw(raw, monitor);
        let mask = parameter(snapshot, "maskSize").clamp(0.5, 1.0);
        let corner_ratio = if parameter(snapshot, "roundedMask") == 1.0 {
            parameter(snapshot, "cornerRadius").clamp(0.0, 0.5)
        } else {
            0.0
        };

        frame.items = match snapshot.dock_style.as_str() {
            "orbit" => {
                let ids = slot_ids(snapshot);
                let slots = central_slots(snapshot, &ids);
                let scene = cluster::frame(
                    &cluster::State::preview(slots.len()),
                    Point::ZERO,
                    monitor_work(monitor),
                    &slots,
                    cluster::Config {
                        base_size: dock.base_render_size(),
                        hover_size: dock.hover_render_size(),
                        base_alpha: dock.base_alpha,
                        hover_alpha: dock.hover_alpha,
                        mask_fraction: mask,
                        corner_ratio,
                        click_peak: dock.click_anim_scale,
                        ..cluster::Config::default()
                    },
                );
                central_items(snapshot, scene, monitor)
            }
            "eightway" => {
                let ids = slot_ids(snapshot);
                let slots = central_slots(snapshot, &ids);
                let scene = eightway::frame(
                    &eightway::State::preview(),
                    Point::ZERO,
                    monitor_work(monitor),
                    &slots,
                    eightway::Config {
                        overall_scale: dock.overall_scale,
                        base_alpha: dock.base_alpha,
                        hover_alpha: dock.hover_alpha,
                        ..eightway::Config::default()
                    },
                );
                central_items(snapshot, scene, monitor)
            }
            _ => standard_items(snapshot, &dock, monitor, mask, corner_ratio),
        };

        fit_stage(&mut frame);
        frame
    }
}

impl PreviewRenderer for DockPreviewRenderer {
    fn dock_frame(
        &self, snapshot: &PreviewSnapshot, width: f32, height: f32,
    ) -> Option<DockPreviewFrame> {
        Some(self.frame(snapshot, width, height))
    }

    fn render(&self, snapshot: &PreviewSnapshot, max_width: f32) -> Vec<PreviewShape> {
        self.frame(snapshot, max_width, PREVIEW_HEIGHT)
            .items
            .into_iter()
            .map(|item| {
                let kind = match item.kind {
                    PaintKind::DockBase | PaintKind::Hub { .. } => PreviewShapeKind::DockBase,
                    PaintKind::Empty { number } => legacy_slot(&item, number.to_string(), true),
                    PaintKind::Text { ref appearance } => {
                        legacy_slot(&item, appearance.text.clone(), false)
                    }
                    PaintKind::Application { ref fallback, .. } => {
                        legacy_slot(&item, fallback.clone(), false)
                    }
                };
                PreviewShape {
                    x: item.x,
                    y: item.y,
                    w: item.w,
                    h: item.h,
                    radius: item.radius,
                    opacity: item.opacity,
                    kind,
                }
            })
            .collect()
    }

    fn label(&self) -> &'static str {
        "Dock 效果预览"
    }
}

fn legacy_slot(item: &PaintItem, label: String, empty: bool) -> PreviewShapeKind {
    PreviewShapeKind::Slot {
        slot: item.slot.expect("slot paint items carry a slot key"),
        label,
        empty,
        selected: item.selected,
    }
}

/// Visible rim feather for the settings preview. The legacy renderer only
/// applies `--glyph-edge-mask` to a visible circle (`roundedMask` on and
/// `cornerRadius >= .49`); a rounded square must not be cut by a circular
/// gradient (spec 1.9.0 defect ③).
pub fn edge_softness_for_snapshot(snapshot: &PreviewSnapshot) -> f32 {
    if snapshot.dock_style == "eightway" {
        return 0.0;
    }
    if parameter(snapshot, "roundedMask") == 1.0 && parameter(snapshot, "cornerRadius") >= 0.49 {
        parameter(snapshot, "edgeSoftness").clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

fn parameter(snapshot: &PreviewSnapshot, key: &str) -> f64 {
    snapshot
        .params
        .get(key)
        .copied()
        .filter(|value| value.is_finite())
        .or_else(|| {
            params::spec(key).map(|p| match p.default {
                params::ParamValue::Bool(value) => f64::from(value),
                params::ParamValue::Number(value) => value,
            })
        })
        .expect("a preview parameter must be registered in settings")
}

fn raw_preview_params(snapshot: &PreviewSnapshot) -> RawParams {
    RawParams {
        base_size: parameter(snapshot, "baseSize"),
        hover_size: parameter(snapshot, "hoverSize"),
        base_spacing: parameter(snapshot, "baseSpacing"),
        base_alpha: parameter(snapshot, "basealpha"),
        hover_alpha: parameter(snapshot, "hoveralpha"),
        overall_scale: parameter(snapshot, "overallScale"),
        click_anim_scale: parameter(snapshot, "clickAnimScale"),
        auto_layout: parameter(snapshot, "autoLayout") == 1.0,
        layout_mode: parameter(snapshot, "layoutMode") as i32,
        vertical_zone_width: parameter(snapshot, "verticalZoneWidth"),
        ..RawParams::L3
    }
}

fn standard_items(
    snapshot: &PreviewSnapshot,
    params: &DockParams,
    monitor: MonitorRect,
    mask: f64,
    corner_ratio: f64,
) -> Vec<PaintItem> {
    let anchor = DockAnchor {
        norm_x: snapshot.anchor.x,
        norm_y: snapshot.anchor.y,
    };
    let mode = effective_layout_mode(params, anchor);
    let state = initial_state(params, snapshot.slots.len(), (0.0, 0.0), mode);
    let frame = build_frame(
        &state,
        monitor,
        (monitor.left, monitor.top),
        None,
        (monitor.width(), monitor.height()),
        0,
    );
    let mut items = Vec::with_capacity(snapshot.slots.len() + 1);
    let base_opacity = parameter(snapshot, "baseOpacity");
    if let Some(band) = frame.band.filter(|_| base_opacity > 0.0) {
        let width = band.width() as f32;
        let height = band.height() as f32;
        items.push(PaintItem {
            x: band.left as f32,
            y: band.top as f32,
            w: width,
            h: height,
            radius: width.min(height) / 2.0,
            opacity: base_opacity as f32,
            rotation: 0.0,
            slot: None,
            selected: false,
            kind: PaintKind::DockBase,
        });
    }
    for (index, (slot, glyph)) in snapshot.slots.iter().zip(frame.glyphs).enumerate() {
        let kind = paint_kind(slot, index);
        let empty = matches!(kind, PaintKind::Empty { .. });
        let factor = if empty {
            PLACEHOLDER_VISIBLE_FRACTION
        } else {
            mask
        };
        let (x, y) = glyph.visual.center();
        let side = glyph.visual.w * factor;
        let (radius, rotation) = if empty {
            (side / 2.0, 0.0)
        } else {
            (side * corner_ratio, 0.0)
        };
        items.push(square(
            x,
            y,
            side,
            radius,
            rotation,
            if glyph.visible { glyph.alpha } else { 0.0 },
            Some(slot.slot),
            snapshot,
            kind,
        ));
    }
    items
}

fn slot_ids(snapshot: &PreviewSnapshot) -> Vec<String> {
    snapshot
        .slots
        .iter()
        .map(|slot| slot.slot.to_string())
        .collect()
}

fn central_slots<'a>(snapshot: &PreviewSnapshot, ids: &'a [String]) -> Vec<Slot<'a>> {
    snapshot
        .slots
        .iter()
        .zip(ids)
        .map(|(slot, id)| Slot {
            id,
            empty: slot.binding_id.is_none() && slot.appearance.is_none(),
        })
        .collect()
}

fn monitor_work(monitor: MonitorRect) -> WorkArea {
    let k = scene_to_pixel_scale(monitor);
    let half_w = monitor.width() as f64 / (2.0 * k);
    let half_h = monitor.height() as f64 / (2.0 * k);
    WorkArea {
        left: -half_w,
        right: half_w,
        bottom: -half_h,
        top: half_h,
    }
}

fn central_items(
    snapshot: &PreviewSnapshot,
    frame: super::Frame<'_>,
    monitor: MonitorRect,
) -> Vec<PaintItem> {
    let k = scene_to_pixel_scale(monitor);
    let mut items = Vec::with_capacity(frame.slots.len() + 1);
    for (slot, source) in frame.slots.into_iter().zip(&snapshot.slots) {
        items.push(central_item(
            snapshot,
            slot.visual,
            k,
            if slot.is_visible() { slot.opacity } else { 0.0 },
            Some(source.slot),
            paint_kind(source, slot.display_index),
        ));
    }
    items.push(central_item(
        snapshot,
        frame.hub.visual,
        k,
        if frame.hub.is_visible() {
            frame.hub.opacity
        } else {
            0.0
        },
        None,
        PaintKind::Hub {
            logo_ratio: frame.hub.logo_ratio as f32,
        },
    ));
    items
}

fn central_item(
    snapshot: &PreviewSnapshot,
    glyph: Glyph,
    scale: f64,
    opacity: f64,
    slot: Option<u32>,
    kind: PaintKind,
) -> PaintItem {
    let (corner, rotation) = match glyph.shape {
        Shape::Circle => (0.5, 0.0),
        Shape::RoundedSquare {
            corner_ratio,
            screen_rotation,
        } => (corner_ratio, screen_rotation),
    };
    let side = glyph.side * scale;
    square(
        glyph.center.x * scale,
        -glyph.center.y * scale,
        side,
        side * corner,
        rotation,
        opacity,
        slot,
        snapshot,
        kind,
    )
}

fn paint_kind(slot: &PreviewSlot, index: usize) -> PaintKind {
    if let Some(appearance) = slot
        .appearance
        .as_ref()
        .filter(|appearance| appearance.kind == "text")
    {
        return PaintKind::Text {
            appearance: appearance.clone(),
        };
    }
    let Some(binding_id) = &slot.binding_id else {
        return PaintKind::Empty { number: index + 1 };
    };
    PaintKind::Application {
        binding_id: binding_id.clone(),
        fallback: slot.label.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
fn square(
    cx: f64,
    cy: f64,
    side: f64,
    radius: f64,
    rotation: f64,
    opacity: f64,
    slot: Option<u32>,
    snapshot: &PreviewSnapshot,
    kind: PaintKind,
) -> PaintItem {
    let half = side / 2.0;
    PaintItem {
        x: (cx - half) as f32,
        y: (cy - half) as f32,
        w: side as f32,
        h: side as f32,
        radius: radius as f32,
        rotation: rotation as f32,
        opacity: opacity as f32,
        slot,
        selected: slot.is_some() && slot == snapshot.selected_slot,
        kind,
    }
}

fn fit_stage(frame: &mut DockPreviewFrame) {
    if frame.items.is_empty() {
        return;
    }
    let (mut left, mut right, mut top, mut bottom) = (
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
    );
    let hub = frame
        .items
        .iter()
        .find(|item| matches!(item.kind, PaintKind::Hub { .. }));
    for item in &frame.items {
        left = left.min(item.x);
        right = right.max(item.x + item.w);
        top = top.min(item.y);
        bottom = bottom.max(item.y + item.h);
    }
    let (cx, cy) = match hub {
        Some(hub) => (hub.x + hub.w / 2.0, hub.y + hub.h / 2.0),
        None => ((left + right) / 2.0, (top + bottom) / 2.0),
    };
    let pad = (0.07 * frame.width.min(frame.height)).min(14.0);
    let half_width = (cx - left).max(right - cx);
    let half_height = (cy - top).max(bottom - cy);
    let scale = 1.0f32
        .min((frame.width / 2.0 - pad) / half_width.max(f32::EPSILON))
        .min((frame.height / 2.0 - pad) / half_height.max(f32::EPSILON));
    for item in &mut frame.items {
        item.x = frame.width / 2.0 + (item.x - cx) * scale;
        item.y = frame.height / 2.0 + (item.y - cy) * scale;
        item.w *= scale;
        item.h *= scale;
        item.radius *= scale;
    }
}

fn dimension(size: f32) -> f32 {
    if size.is_finite() {
        size.max(0.0)
    } else {
        0.0
    }
}
