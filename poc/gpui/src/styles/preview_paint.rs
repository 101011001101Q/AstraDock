//! GPUI presentation of the shared Dock preview frame inside Settings.

use std::sync::Arc;

use gpui::{
    div, img, prelude::*, px, rgba, AnyElement, Div, FontWeight, ObjectFit, RenderImage, Rgba,
};

use crate::{
    config::canonical_rgba,
    product_assets::{feathered_text_background, hub_star, numbered_ring},
    settings::SurfaceColors,
};

use super::preview::{DockPreviewFrame, PaintItem, PaintKind};

pub fn render(
    frame: DockPreviewFrame,
    eightway: bool,
    surfaces: SurfaceColors,
    icon: impl Fn(u32, &str) -> Option<Arc<RenderImage>>,
) -> Div {
    render_with_outline_and_softness(frame, eightway, surfaces, icon, |_| None, 0.0)
}

/// Settings preview entry point: applies the draft's effective `edgeSoftness`
/// without changing the public `DockPreviewFrame` shape.
pub fn render_soft(
    frame: DockPreviewFrame,
    eightway: bool,
    surfaces: SurfaceColors,
    icon: impl Fn(u32, &str) -> Option<Arc<RenderImage>>,
    edge_softness: f32,
) -> Div {
    render_with_outline_and_softness(frame, eightway, surfaces, icon, |_| None, edge_softness)
}

pub fn render_with_outline(
    frame: DockPreviewFrame,
    eightway: bool,
    surfaces: SurfaceColors,
    icon: impl Fn(u32, &str) -> Option<Arc<RenderImage>>,
    outline: impl Fn(u32) -> Option<Rgba>,
) -> Div {
    render_with_outline_and_softness(frame, eightway, surfaces, icon, outline, 0.0)
}

pub fn render_with_outline_and_softness(
    frame: DockPreviewFrame,
    eightway: bool,
    surfaces: SurfaceColors,
    icon: impl Fn(u32, &str) -> Option<Arc<RenderImage>>,
    outline: impl Fn(u32) -> Option<Rgba>,
    edge_softness: f32,
) -> Div {
    div()
        .relative()
        .w(px(frame.width))
        .h(px(frame.height))
        .overflow_hidden()
        .children(
            frame
                .items
                .into_iter()
                .filter(|item| item.opacity > 0.)
                .map(|item| {
                    let artwork = paint_item(&item, eightway, surfaces, &icon, edge_softness);
                    let stroke = item.slot.and_then(&outline);
                    div()
                        .absolute()
                        .left(px(item.x))
                        .top(px(item.y))
                        .w(px(item.w))
                        .h(px(item.h))
                        .rounded(px(item.radius))
                        .when(item.selected, |this| {
                            this.border_1().border_color(color(surfaces.accent))
                        })
                        .child(div().size_full().opacity(item.opacity.clamp(0., 1.)).child(artwork))
                        .when_some(stroke, |this, stroke| {
                            this.child(div().absolute().inset_0().rounded(px(item.radius)).border_2().border_color(stroke))
                        })
                }),
        )
}

fn paint_item(
    item: &PaintItem,
    eightway: bool,
    surfaces: SurfaceColors,
    icon: &impl Fn(u32, &str) -> Option<Arc<RenderImage>>,
    edge_softness: f32,
) -> AnyElement {
    let symbol_size = (item.h * 0.4).max(8.);
    let shape = centered().rounded(px(item.radius));
    match &item.kind {
        PaintKind::DockBase => shape
            .bg(color("#1C1F28"))
            .border_1()
            .border_color(rgba(0xFFFFFF33))
            .into_any_element(),
        PaintKind::Hub { logo_ratio } => shape
            .border_1()
            .border_color(color(surfaces.border))
            .child(
                img(hub_star())
                    .object_fit(ObjectFit::Contain)
                    .w(px(item.w * logo_ratio))
                    .h(px(item.h * logo_ratio)),
            )
            .into_any_element(),
        PaintKind::Empty { number } => {
            if let Some(ring) = (!eightway)
                .then(|| numbered_ring(*number, edge_softness))
                .flatten()
            {
                let side = ring_image_side(item.w);
                let offset = ring_image_offset(item.w);
                return shape
                    .child(
                        img(ring)
                            .flex_shrink_0()
                            .object_fit(ObjectFit::Contain)
                            .w(px(side))
                            .h(px(side))
                            .relative()
                            .left(px(offset))
                            .top(px(offset)),
                    )
                    .into_any_element();
            }
            shape
                .border_1()
                .border_color(color(surfaces.text_muted))
                .text_size(px(symbol_size))
                .text_color(color(surfaces.text_muted))
                .child(number.to_string())
                .into_any_element()
        }
        PaintKind::Text { appearance } => {
            let background = color_code(&appearance.background);
            let feathered = (item.radius > 0.0)
                .then(|| feathered_text_background(background, edge_softness))
                .flatten();
            let shape = if let Some(mask) = feathered {
                shape.relative().child(img(mask).absolute().inset_0().size_full().rounded(px(item.radius)))
            } else {
                shape.bg(rgba(background))
            };
            shape.overflow_hidden()
                .text_color(color(&appearance.foreground))
                .text_size(px(symbol_size))
                .font_weight(FontWeight::BOLD)
                .child(appearance.text.clone())
                .into_any_element()
        }
        PaintKind::Application {
            binding_id,
            fallback,
        } => {
            if let Some(image) = item.slot.and_then(|slot| icon(slot, binding_id)) {
                // GPUI's content mask only intersects rectangles, so clipping the
                // parent div cannot produce the legacy rounded sprite. The corner
                // radii must reach `paint_image` on the image itself.
                return shape
                    .overflow_hidden()
                    .child(
                        img(image)
                            .size_full()
                            .object_fit(ObjectFit::Contain)
                            .rounded(px(item.radius)),
                    )
                    .into_any_element();
            }
            shape
                .bg(color(surfaces.accent_soft))
                .text_color(color(surfaces.text))
                .text_size(px(symbol_size))
                .font_weight(FontWeight::BOLD)
                .child(fallback.chars().next().unwrap_or('•').to_string())
                .into_any_element()
        }
    }
}

/// The 360px placeholder texture carries a 328px ring at (4..332), so the
/// image is drawn at 360/328 of the visible slot and shifted right/down by
/// 12/328 of that side — the legacy `translate(3.3333%, 3.3333%)`.
pub fn ring_image_side(visible_side: f32) -> f32 {
    visible_side * 360.0 / 328.0
}

pub fn ring_image_offset(visible_side: f32) -> f32 {
    visible_side * 12.0 / 328.0
}

fn centered() -> Div {
    div().size_full().flex().items_center().justify_center()
}

fn color(input: &str) -> Rgba {
    rgba(color_code(input))
}

fn color_code(input: &str) -> u32 {
    canonical_rgba(input)
        .and_then(|hex| u32::from_str_radix(hex.trim_start_matches('#'), 16).ok())
        .unwrap_or(0x4DA3FFFF)
}
