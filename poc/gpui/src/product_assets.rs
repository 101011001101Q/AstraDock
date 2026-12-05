//! Shipped artwork shared by the desktop Dock and its settings preview.

use gpui::{Image, ImageFormat, RenderImage};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};
use crate::{config::MonitorProfile, services::icon_art::{self, IconArtwork, IconPlan, IconSource, RasterArt}, settings::IconScope};

#[derive(Clone)]
pub struct SlotImage {
    pub image: Arc<RenderImage>,
    pub dominant: [u8; 3],
}

pub fn render_image(art: RasterArt) -> Option<SlotImage> {
    render_image_with_edge(art, 0.0)
}

/// Rasterise one icon artwork. `edge_softness` is baked into the alpha channel
/// here, once per load, so painting never re-masks or decodes a texture.
fn render_image_with_edge(art: RasterArt, edge_softness: f32) -> Option<SlotImage> {
    let (width, height) = (art.rgba.width, art.rgba.height);
    let mut buffer = image::RgbaImage::from_raw(width, height, art.rgba.pixels)?;
    let side = width.max(height);
    if width != height {
        // Apply the GPUI corners to the slot, with the contained artwork
        // centered inside it, instead of rounding the artwork's own corners.
        let mut canvas = image::RgbaImage::new(side, side);
        image::imageops::replace(&mut canvas, &buffer, i64::from((side - width) / 2), i64::from((side - height) / 2));
        buffer = canvas;
    }
    if edge_softness > 0.0 {
        feather_alpha_pixels(side, side, &mut buffer, edge_softness, 1.0);
    }
    for pixel in buffer.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(SlotImage {
        image: Arc::new(RenderImage::new([image::Frame::new(buffer)])),
        dominant: art.dominant,
    })
}

/// Legacy `--glyph-edge-mask` only feathers a visible circle: `roundedMask`
/// on and `cornerRadius >= .49` (the same threshold as `style-contract.ts`).
pub fn image_feather(profile: &MonitorProfile) -> f32 {
    use crate::settings::params::{effective_bool, effective_number};
    let rounded = effective_bool(&profile.params, "roundedMask");
    let corner = effective_number(&profile.params, "cornerRadius");
    if rounded && corner >= 0.49 {
        effective_number(&profile.params, "edgeSoftness").clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

/// Cache key for textures that bake `image_feather` into their alpha.
pub fn image_feather_key(profile: &MonitorProfile) -> i32 {
    (image_feather(profile) * 1000.0).round() as i32
}

/// The legacy placeholder texture is a 360×360 grayscale coverage mask, not a
/// colour image: `.glyph--unbound::before` used `mask-mode: luminance` with a
/// white fill. Turning the grey level into alpha and painting the pixels white
/// is the same result and removes the opaque black margin the raw PNG shows.
pub fn ring_coverage_pixels(width: u32, height: u32, rgba: &mut [u8]) {
    if rgba.len() != width as usize * height as usize * 4 {
        return;
    }
    for pixel in rgba.chunks_exact_mut(4) {
        let luma = 0.2126 * f32::from(pixel[0])
            + 0.7152 * f32::from(pixel[1])
            + 0.0722 * f32::from(pixel[2]);
        pixel[0] = 255;
        pixel[1] = 255;
        pixel[2] = 255;
        pixel[3] = luma.round().clamp(0.0, 255.0) as u8;
    }
}

/// Radial alpha feather equivalent to the legacy `--glyph-edge-mask`:
/// full opacity inside `1 - 2 × edgeSoftness` of the visible radius, linear to
/// zero at the rim. `outer_ratio` is the visible radius / half box.
pub fn feather_alpha_pixels(
    width: u32,
    height: u32,
    rgba: &mut [u8],
    edge_softness: f32,
    outer_ratio: f32,
) {
    let (w, h) = (width as f32, height as f32);
    let radius = w.max(h) * 0.5 * outer_ratio.clamp(0.0, 1.0);
    feather_alpha(width, height, rgba, edge_softness, (w / 2.0, h / 2.0), radius);
}

fn feather_alpha(
    width: u32,
    height: u32,
    rgba: &mut [u8],
    edge_softness: f32,
    center: (f32, f32),
    outer: f32,
) {
    if !(edge_softness > 0.0) || width == 0 || height == 0 {
        return;
    }
    if rgba.len() != width as usize * height as usize * 4 {
        return;
    }
    let (cx, cy) = center;
    let inner = outer * (1.0 - 2.0 * edge_softness.clamp(0.0, 1.0)).max(0.0);
    if outer <= inner {
        return;
    }
    for y in 0..height {
        for x in 0..width {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let distance = (dx * dx + dy * dy).sqrt();
            if distance <= inner {
                continue;
            }
            let coverage = if distance >= outer {
                0.0
            } else {
                (outer - distance) / (outer - inner)
            };
            let index = (y as usize * width as usize + x as usize) * 4 + 3;
            rgba[index] = (f32::from(rgba[index]) * coverage).round().clamp(0.0, 255.0) as u8;
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
enum RasterSource {
    Single(IconSource),
    Composite(Vec<IconSource>),
}

pub fn load_profile_images(profile: &MonitorProfile) -> BTreeMap<u32, SlotImage> {
    let edge_softness = image_feather(profile);
    let legacy_cache = crate::services::product_startup::config_dir()
        .ok()
        .map(|dir| dir.join("icon-cache"));
    // A single load shares pixels and the GPUI texture key across slots with the
    // same artwork. The next load consults the source files again.
    let mut images = HashMap::new();
    profile.shortcuts.iter().filter_map(|binding| {
        let id = format!("i{}", binding.slot + 1);
        let plan = icon_art::plan_slot(profile, &id, &IconScope::Binding).ok()?;
        let source = match &plan {
            IconPlan::Single { source, .. } => RasterSource::Single(source.clone()),
            IconPlan::Composite { members } => RasterSource::Composite(members.clone()),
            _ => return None,
        };
        let image = images.entry(source).or_insert_with(|| {
            match icon_art::load_plan(&plan, 256, legacy_cache.as_deref()) {
                IconArtwork::Image(art) => render_image_with_edge(art, edge_softness),
                _ => None,
            }
        });
        image.clone().map(|image| (binding.slot, image))
    }).collect()
}

pub fn load_icon_choices(
    profile: &MonitorProfile,
    slot: u32,
    scopes: Vec<IconScope>,
) -> Vec<(IconScope, SlotImage)> {
    let legacy_cache = crate::services::product_startup::config_dir()
        .ok().map(|dir| dir.join("icon-cache"));
    let id = format!("i{}", slot + 1);
    let mut sources = profile.clone();
    sources.slot_appearance.remove(&id);
    let mut unmodified_sources = sources.clone();
    if let Some(binding) = unmodified_sources.shortcuts.iter_mut().find(|binding| binding.slot == slot) {
        binding.user_icon_override = None;
    }
    scopes.into_iter().filter_map(|scope| {
        let source = if scope == IconScope::Binding { &sources } else { &unmodified_sources };
        let IconArtwork::Image(art) = icon_art::load_slot(
            source, &id, &scope, 96, legacy_cache.as_deref(),
        ).ok()? else { return None };
        render_image(art).map(|image| (scope, image))
    }).collect()
}

pub fn hub_star() -> Arc<Image> {
    static STAR: LazyLock<Arc<Image>> =
        LazyLock::new(|| png(include_bytes!("../../src/assets/brand/astradock-star.png")));
    STAR.clone()
}

type ArtCache<Key> = Mutex<VecDeque<(Key, Arc<RenderImage>)>>;

fn cached_art<Key: PartialEq>(
    cache: &ArtCache<Key>,
    key: Key,
    limit: usize,
    load: impl FnOnce() -> Option<Arc<RenderImage>>,
) -> Option<Arc<RenderImage>> {
    let mut cache = cache.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(position) = cache.iter().position(|(cached, _)| *cached == key) {
        let entry = cache.remove(position)?;
        let image = entry.1.clone();
        cache.push_back(entry);
        return Some(image);
    }
    let image = load()?;
    if cache.len() == limit {
        cache.pop_front();
    }
    cache.push_back((key, image.clone()));
    Some(image)
}

/// The standard empty-slot ring, painted as the legacy white luminance mask.
pub fn numbered_ring(display_position: usize, edge_softness: f32) -> Option<Arc<RenderImage>> {
    macro_rules! rings {
        ($($position:literal),*) => {
            [$(include_bytes!(concat!("../../src/assets/placeholders/p", stringify!($position), ".png"))),*]
        };
    }
    const ASSETS: [&[u8]; 17] = rings!(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17);
    // A preview and multiple screens can be painted back to back with different
    // settings. Cache only requested art and retain multiple softness values.
    const CACHE_LIMIT: usize = 64;
    static CACHE: LazyLock<ArtCache<(usize, i32)>> = LazyLock::new(|| Mutex::new(VecDeque::new()));
    let index = display_position.checked_sub(1)?;
    let asset = ASSETS.get(index)?;
    let softness = (edge_softness.clamp(0.0, 1.0) * 1000.0).round() as i32;
    cached_art(&CACHE, (index, softness), CACHE_LIMIT, || {
        let decoded = image::load_from_memory(asset).ok()?.to_rgba8();
        let (width, height) = decoded.dimensions();
        let mut rgba = decoded.into_raw();
        ring_coverage_pixels(width, height, &mut rgba);
        // The original texture was shifted 12px inside the full 360px slot.
        feather_alpha(width, height, &mut rgba, softness as f32 / 1000.0, (168.0, 168.0), 180.0);
        render_image_from_rgba(width, height, rgba)
    })
}

fn render_image_from_rgba(width: u32, height: u32, mut pixels: Vec<u8>) -> Option<Arc<RenderImage>> {
    for rgba in pixels.chunks_exact_mut(4) { rgba.swap(0, 2); }
    let buffer = image::RgbaImage::from_raw(width, height, pixels)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

pub fn feathered_text_background(color: u32, softness: f32) -> Option<Arc<RenderImage>> {
    const SIDE: u32 = 96;
    const LIMIT: usize = 32;
    static CACHE: LazyLock<ArtCache<(u32, i32)>> = LazyLock::new(|| Mutex::new(VecDeque::new()));

    let softness = (softness.clamp(0.0, 1.0) * 1000.0).round() as i32;
    if color & 0xff == 0 || softness == 0 {
        return None;
    }
    cached_art(&CACHE, (color, softness), LIMIT, || {
        let mut pixels = color.to_be_bytes().repeat((SIDE * SIDE) as usize);
        feather_alpha_pixels(SIDE, SIDE, &mut pixels, softness as f32 / 1000.0, 1.0);
        render_image_from_rgba(SIDE, SIDE, pixels)
    })
}

fn png(bytes: &[u8]) -> Arc<Image> {
    Arc::new(Image::from_bytes(ImageFormat::Png, bytes.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_slot_artwork_shares_render_image_only_within_a_load() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let path = root.join("AstraDock.ico");
        let other = root.join("poc/src/assets/placeholders/p1.png");
        let profile = MonitorProfile {
            slot_count: 3,
            shortcuts: [path.as_path(), path.as_path(), other.as_path()]
                .into_iter()
                .enumerate()
                .map(|(slot, source)| crate::config::SlotBinding {
                    name: format!("Slot {slot}"),
                    slot: slot as u32,
                    user_icon_override: Some(source.to_string_lossy().into_owned()),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let first = load_profile_images(&profile);
        let refreshed = load_profile_images(&profile);
        assert!(Arc::ptr_eq(&first[&0].image, &first[&1].image));
        assert!(!Arc::ptr_eq(&first[&0].image, &first[&2].image));
        assert!(!Arc::ptr_eq(&first[&0].image, &refreshed[&0].image));
    }

    #[test]
    fn legacy_rings_use_display_numbers_and_keep_high_slots_for_generated_art() {
        assert!(numbered_ring(0, 0.0).is_none());
        assert!(numbered_ring(1, 0.0).is_some());
        assert!(numbered_ring(17, 0.0).is_some());
        assert!(numbered_ring(18, 0.0).is_none());
        assert!(Arc::ptr_eq(
            &numbered_ring(1, 0.0).expect("ring"),
            &numbered_ring(1, 0.0).expect("cached ring")
        ));
        assert!(Arc::ptr_eq(&hub_star(), &hub_star()));
    }
}
