//! Shared icon selection, artwork decoding and F25 compositing.
//! Call the synchronous loaders on a background worker. The caller owns cache lifetime.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use image::{codecs::png::PngEncoder, ImageEncoder, ImageFormat, ImageReader, Limits};

use crate::config::{
    effective_group_icon, programs_of, sha256::sha256_hex, slot_index_of_id, write_bytes_atomic,
    AppKind, EffectiveGroupIcon, MonitorProfile, ProgramMember, SlotAppearance,
    MAX_PROGRAMS_PER_GROUP,
};
use crate::settings::model::IconScope;
use crate::shortcuts::{
    extract_icon, icon::extract_icon_with, normalize_path, ForceMethod, RgbaImage,
};

pub const DEFAULT_DOMINANT: [u8; 3] = [0x4D, 0xA3, 0xFF];
pub const MISSING_WEDGE: [u8; 4] = [0x4A, 0x4A, 0x4A, 0xFF];
pub const MAX_ART_EDGE: u32 = 512;
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DECODE_EDGE: u32 = 8192;
const MAX_DECODE_BYTES: u64 = 128 * 1024 * 1024;
const DOMINANT_SAMPLE_EDGE: u32 = 32;
const LEGACY_PIPELINE_VERSION: u32 = 2;
const LEGACY_COMPOSITE_VERSION: u32 = 2;
const LEGACY_DPI_BUCKET: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum IconSource {
    Custom(PathBuf),
    Member { path: String, index: Option<i32> },
}

#[derive(Clone, Debug, PartialEq)]
pub enum IconPlan {
    Empty,
    Text {
        appearance: SlotAppearance,
        bound: bool,
    },
    Single {
        source: IconSource,
        label: String,
    },
    Composite {
        members: Vec<IconSource>,
    },
    BoundUnavailable {
        label: String,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterArt {
    /// Straight alpha, row-major RGBA. Obey the renderer's channel order when
    /// handing these pixels to a GPUI RenderImage.
    pub rgba: RgbaImage,
    pub dominant: [u8; 3],
}

impl RasterArt {
    fn new(rgba: RgbaImage) -> Self {
        let dominant = dominant_color(&rgba).unwrap_or(DEFAULT_DOMINANT);
        Self { rgba, dominant }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum IconArtwork {
    Empty,
    Text {
        appearance: SlotAppearance,
        bound: bool,
        dominant: [u8; 3],
    },
    Image(RasterArt),
    BoundUnavailable {
        label: String,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedIcon {
    pub path: PathBuf,
    pub art: RasterArt,
}

/// Select an icon from the caller's profile snapshot and stable iN slot key.
pub fn plan_slot(
    profile: &MonitorProfile,
    id: &str,
    scope: &IconScope,
) -> Result<IconPlan, String> {
    let slot = slot_index_of_id(id)
        .filter(|slot| *slot < profile.slot_count)
        .ok_or("快捷方式槽位不存在")?;
    let binding = profile
        .shortcuts
        .iter()
        .find(|binding| binding.slot == slot);
    if scope == &IconScope::Binding {
        if let Some(appearance) = profile
            .slot_appearance
            .get(id)
            .filter(|appearance| appearance.kind == "text" && !appearance.text.trim().is_empty())
        {
            return Ok(IconPlan::Text {
                appearance: appearance.clone(),
                bound: binding.is_some(),
            });
        }
    }

    let Some(binding) = binding else {
        return if matches!(scope, IconScope::Member(_)) {
            Err("该槽位没有程序成员".into())
        } else {
            Ok(IconPlan::Empty)
        };
    };
    let label = if binding.name.trim().is_empty() {
        binding.source.clone()
    } else {
        binding.name.clone()
    };
    let members = programs_of(binding);
    if let IconScope::Member(id) = scope {
        let member = members
            .iter()
            .find(|member| member.member_id == *id)
            .ok_or("指定成员不在这个槽位的程序组中")?;
        return Ok(IconPlan::Single {
            source: member_source(member),
            label: member.name.clone(),
        });
    }

    if scope != &IconScope::OriginalApp {
        if let Some(path) = binding
            .user_icon_override
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
        {
            return Ok(IconPlan::Single {
                source: IconSource::Custom(PathBuf::from(path)),
                label,
            });
        }
    }
    let selection = effective_group_icon(binding);
    if (scope == &IconScope::AllMembers || selection == EffectiveGroupIcon::All)
        && members.len() >= 2
    {
        return Ok(IconPlan::Composite {
            members: members.iter().map(member_source).collect(),
        });
    }

    let selected = match selection {
        EffectiveGroupIcon::Member(id) => members.iter().find(|member| member.member_id == id),
        _ => members.first(),
    };
    Ok(match selected {
        Some(member) => IconPlan::Single {
            source: member_source(member),
            label,
        },
        None => IconPlan::BoundUnavailable {
            label,
            reason: "绑定没有可读取的图标来源".into(),
        },
    })
}

fn member_source(member: &ProgramMember) -> IconSource {
    let (path, index) = match member.resolved_target.as_ref() {
        Some(AppKind::Lnk {
            icon_location: Some((path, index)),
            ..
        }) => (path.to_string_lossy().into_owned(), Some(*index)),
        Some(
            AppKind::Exe { target, .. }
            | AppKind::Lnk { target, .. }
            | AppKind::Folder { path: target },
        ) => (target.to_string_lossy().into_owned(), None),
        Some(AppKind::AppsFolder { app_user_model_id }) => {
            (format!("shell:AppsFolder\\{app_user_model_id}"), None)
        }
        _ => (member.source.clone(), None),
    };
    IconSource::Member { path, index }
}

/// Read current artwork for a real profile and slot. An optional legacy cache
/// directory is read-only and supplied by the owning application.
pub fn load_slot(
    profile: &MonitorProfile,
    id: &str,
    scope: &IconScope,
    size: u32,
    legacy_cache_dir: Option<&Path>,
) -> Result<IconArtwork, String> {
    let plan = plan_slot(profile, id, scope)?;
    Ok(load_plan(&plan, size, legacy_cache_dir))
}

pub(crate) fn load_plan(
    plan: &IconPlan,
    size: u32,
    legacy_cache_dir: Option<&Path>,
) -> IconArtwork {
    execute(
        plan,
        size,
        legacy_cache_dir,
        |source, size| match source {
            IconSource::Custom(path) => decode_raster(&read_limited(path)?),
            IconSource::Member { path, index } => {
                let result = match index {
                    Some(index) => {
                        extract_icon_with(path, size, ForceMethod::PrivateExtractIcons, *index)
                            .or_else(|_| {
                                extract_icon_with(path, size, ForceMethod::ExtractIconEx, *index)
                            })
                    }
                    None => extract_icon(path, size),
                };
                result
                    .map(|outcome| crop_native(outcome.image))
                    .map_err(|error| error.to_string())
            }
        },
    )
}

/// Apply a plan with an injected source loader (for tests or an app-owned cache).
pub fn execute_plan(
    plan: &IconPlan,
    size: u32,
    load: impl FnMut(&IconSource, u32) -> Result<RgbaImage, String>,
) -> IconArtwork {
    execute(plan, size, None, load)
}

fn execute(
    plan: &IconPlan,
    size: u32,
    legacy_cache: Option<&Path>,
    mut load: impl FnMut(&IconSource, u32) -> Result<RgbaImage, String>,
) -> IconArtwork {
    let size = size.clamp(1, MAX_ART_EDGE);
    let mut read = |source: &IconSource| {
        let digest = legacy_cache.and_then(|_| member_digest(source, size));
        let hit = legacy_cache
            .zip(digest.as_deref())
            .and_then(|(dir, key)| read_cached_png(dir, key));
        let result = hit
            .map(Ok)
            .unwrap_or_else(|| load(source, size))
            .and_then(|rgba| {
                if valid_rgba(&rgba) {
                    Ok(rgba)
                } else {
                    Err("图标像素数据无效".into())
                }
            });
        (result, digest)
    };

    match plan {
        IconPlan::Empty => IconArtwork::Empty,
        IconPlan::Text { appearance, bound } => IconArtwork::Text {
            appearance: appearance.clone(),
            bound: *bound,
            dominant: text_dominant(appearance),
        },
        IconPlan::BoundUnavailable { label, reason } => IconArtwork::BoundUnavailable {
            label: label.clone(),
            reason: reason.clone(),
        },
        IconPlan::Single { source, label } => match read(source).0 {
            Ok(image) => IconArtwork::Image(RasterArt::new(image)),
            Err(reason) => IconArtwork::BoundUnavailable {
                label: label.clone(),
                reason,
            },
        },
        IconPlan::Composite { members } => {
            let loaded = members
                .iter()
                .take(MAX_PROGRAMS_PER_GROUP)
                .map(&mut read)
                .collect::<Vec<_>>();
            let cached = legacy_cache.and_then(|dir| {
                let keys = loaded
                    .iter()
                    .map(|(result, digest)| {
                        if result.is_err() {
                            Some("-")
                        } else {
                            digest.as_deref()
                        }
                    })
                    .collect::<Option<Vec<_>>>()?;
                read_cached_png(dir, &composite_digest(size, &keys))
                    .filter(|rgba| rgba.width == size && rgba.height == size)
            });
            let image = cached.unwrap_or_else(|| {
                let images = loaded
                    .into_iter()
                    .map(|(result, _)| result.ok())
                    .collect::<Vec<_>>();
                compose_members(&images, size)
            });
            IconArtwork::Image(RasterArt::new(image))
        }
    }
}

fn text_dominant(appearance: &SlotAppearance) -> [u8; 3] {
    visible_rgb(&appearance.background)
        .or_else(|| visible_rgb(&appearance.foreground))
        .unwrap_or(DEFAULT_DOMINANT)
}

fn visible_rgb(value: &str) -> Option<[u8; 3]> {
    let value = crate::config::canonical_rgba(value)?;
    let alpha = u8::from_str_radix(&value[7..9], 16).ok()?;
    (alpha != 0).then(|| {
        [
            u8::from_str_radix(&value[1..3], 16).unwrap_or(0),
            u8::from_str_radix(&value[3..5], 16).unwrap_or(0),
            u8::from_str_radix(&value[5..7], 16).unwrap_or(0),
        ]
    })
}

fn valid_rgba(image: &RgbaImage) -> bool {
    image.width > 0
        && image.height > 0
        && (image.width as usize)
            .checked_mul(image.height as usize)
            .and_then(|length| length.checked_mul(4))
            == Some(image.pixels.len())
}

/// F26 alpha-weighted 32x32 histogram. A tie favors the lower 5-bit RGB key.
pub fn dominant_color(image: &RgbaImage) -> Option<[u8; 3]> {
    if !valid_rgba(image) {
        return None;
    }
    let sample = (image.width.max(image.height) > DOMINANT_SAMPLE_EDGE).then(|| {
        let (w, h) = fit_size(image, DOMINANT_SAMPLE_EDGE);
        bilinear_resize(image, w, h)
    });
    let image = sample.as_ref().unwrap_or(image);
    let mut buckets = BTreeMap::<[u8; 3], [u64; 4]>::new();
    for pixel in image.pixels.chunks_exact(4) {
        let alpha = u64::from(pixel[3]);
        if alpha == 0 {
            continue;
        }
        let bucket = buckets
            .entry([pixel[0] / 8, pixel[1] / 8, pixel[2] / 8])
            .or_default();
        bucket[3] += alpha;
        for channel in 0..3 {
            bucket[channel] += u64::from(pixel[channel]) * alpha;
        }
    }
    let (_, winner) = buckets.into_iter().rev().max_by_key(|(_, sums)| sums[3])?;
    let weight = winner[3];
    Some([0, 1, 2].map(|channel| ((winner[channel] + weight / 2) / weight) as u8))
}

fn fit_size(image: &RgbaImage, size: u32) -> (u32, u32) {
    let factor = f64::from(size) / f64::from(image.width.max(image.height));
    let edge = |length| {
        (f64::from(length) * factor)
            .round()
            .clamp(1.0, f64::from(size)) as u32
    };
    (edge(image.width), edge(image.height))
}

/// Read a user-selected custom picture for draft preview without writing it.
pub fn read_custom_icon(path: &Path) -> Result<RasterArt, String> {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "ico") {
        return Err("请选择 PNG、JPEG 或 ICO 图像".into());
    }
    let bytes = read_limited(path)?;
    decode_raster(&bytes).map(RasterArt::new)
}

/// Materialize validated content in the configured managed asset directory.
/// The caller associates the returned path with the slot only upon save.
pub fn import_custom_icon(path: &Path, managed_dir: &Path) -> Result<ImportedIcon, String> {
    let art = read_custom_icon(path)?;
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(
            &art.rgba.pixels,
            art.rgba.width,
            art.rgba.height,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|error| format!("无法保存图标 PNG：{error}"))?;
    let digest = sha256_hex(&png);
    let path = managed_dir.join(format!("{digest}.png"));
    if read_limited(&path).ok().as_deref() != Some(png.as_slice()) {
        write_bytes_atomic(&path, &png)?;
    }
    Ok(ImportedIcon { path, art })
}

fn read_limited(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|error| format!("无法读取图标：{error}"))?;
    let info = file
        .metadata()
        .map_err(|error| format!("无法读取图标：{error}"))?;
    if !info.is_file() || info.len() > MAX_FILE_BYTES {
        return Err("图标必须是不超过 32 MB 的文件".into());
    }
    let mut data = Vec::with_capacity(info.len() as usize);
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|error| format!("无法读取图标：{error}"))?;
    if data.len() as u64 > MAX_FILE_BYTES {
        return Err("图标必须是不超过 32 MB 的文件".into());
    }
    Ok(data)
}

fn decode_raster(bytes: &[u8]) -> Result<RgbaImage, String> {
    let mut decoder = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("无法识别图标格式：{error}"))?;
    if !matches!(
        decoder.format(),
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Ico)
    ) {
        return Err("请选择 PNG、JPEG 或 ICO 图像".into());
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_EDGE);
    limits.max_image_height = Some(MAX_DECODE_EDGE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    decoder.limits(limits);
    let decoded = decoder
        .decode()
        .map_err(|error| format!("图标格式损坏或无法解码：{error}"))?;
    let rgba = if decoded.width().max(decoded.height()) > MAX_ART_EDGE {
        decoded.thumbnail(MAX_ART_EDGE, MAX_ART_EDGE).into_rgba8()
    } else {
        decoded.into_rgba8()
    };
    Ok(RgbaImage {
        width: rgba.width(),
        height: rgba.height(),
        pixels: rgba.into_raw(),
    })
}

fn read_cached_png(dir: &Path, digest: &str) -> Option<RgbaImage> {
    let bytes = read_limited(&dir.join(format!("{digest}.png"))).ok()?;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    decode_raster(&bytes).ok()
}

// Exact legacy v2 digests keep already-rendered 1.12.2 artwork reusable.
// A signed resource index is part of the source path portion of the key.
fn member_digest(source: &IconSource, size: u32) -> Option<String> {
    let IconSource::Member { path, index } = source else {
        return None;
    };
    let normalized_path = normalize_path(path);
    let (mtime, len) = std::fs::metadata(&normalized_path)
        .ok()
        .map_or((0, 0), |metadata| {
            let mtime = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |duration| duration.as_nanos());
            (mtime, metadata.len())
        });
    let suffix = index
        .map(|index| format!("|icon-index={index}"))
        .unwrap_or_default();
    let payload = format!(
        "{normalized_path}{suffix}|{mtime}|{len}|{size}|{LEGACY_DPI_BUCKET}|{LEGACY_PIPELINE_VERSION}"
    );
    Some(sha256_hex(payload.as_bytes())[..16].to_owned())
}

fn composite_digest(size: u32, digests: &[&str]) -> String {
    let payload = format!(
        "composite:v{LEGACY_COMPOSITE_VERSION}|all|{size}|{LEGACY_DPI_BUCKET}|{}",
        digests.join("|")
    );
    sha256_hex(payload.as_bytes())[..16].to_owned()
}

fn crop_native(image: RgbaImage) -> RgbaImage {
    let Some((left, top, right, bottom)) = image.opaque_bbox_above(128) else {
        return image;
    };
    let left = left.saturating_sub(2);
    let top = top.saturating_sub(2);
    let right = right.saturating_add(2).min(image.width - 1);
    let bottom = bottom.saturating_add(2).min(image.height - 1);
    let width = right - left + 1;
    let height = bottom - top + 1;
    let side = width.max(height);
    if left == 0 && top == 0 && width == image.width && height == image.height && width == height {
        return image;
    }

    let x = (i64::from(left) * 2 + i64::from(width) - i64::from(side)) / 2;
    let y = (i64::from(top) * 2 + i64::from(height) - i64::from(side)) / 2;
    let mut pixels = vec![0; (side * side * 4) as usize];
    for dy in 0..side {
        for dx in 0..side {
            let sx = x + i64::from(dx);
            let sy = y + i64::from(dy);
            if sx >= 0 && sy >= 0 && sx < i64::from(image.width) && sy < i64::from(image.height) {
                let from = ((sy as u32 * image.width + sx as u32) * 4) as usize;
                let to = ((dy * side + dx) * 4) as usize;
                pixels[to..to + 4].copy_from_slice(&image.pixels[from..from + 4]);
            }
        }
    }
    RgbaImage {
        width: side,
        height: side,
        pixels,
    }
}

pub fn brand_star() -> Result<RgbaImage, String> {
    decode_raster(include_bytes!(
        "../../../src/assets/brand/astradock-star.png"
    ))
}

/// Legacy grayscale may be used as a tintable alpha mask for positions 1–17.
/// Later positions can use the same numeric ring widget as the Dock renderer.
pub fn circular_placeholder(number: usize, tint: [u8; 3]) -> Option<RgbaImage> {
    const ASSETS: [&[u8]; 17] = [
        include_bytes!("../../../src/assets/placeholders/p1.png"),
        include_bytes!("../../../src/assets/placeholders/p2.png"),
        include_bytes!("../../../src/assets/placeholders/p3.png"),
        include_bytes!("../../../src/assets/placeholders/p4.png"),
        include_bytes!("../../../src/assets/placeholders/p5.png"),
        include_bytes!("../../../src/assets/placeholders/p6.png"),
        include_bytes!("../../../src/assets/placeholders/p7.png"),
        include_bytes!("../../../src/assets/placeholders/p8.png"),
        include_bytes!("../../../src/assets/placeholders/p9.png"),
        include_bytes!("../../../src/assets/placeholders/p10.png"),
        include_bytes!("../../../src/assets/placeholders/p11.png"),
        include_bytes!("../../../src/assets/placeholders/p12.png"),
        include_bytes!("../../../src/assets/placeholders/p13.png"),
        include_bytes!("../../../src/assets/placeholders/p14.png"),
        include_bytes!("../../../src/assets/placeholders/p15.png"),
        include_bytes!("../../../src/assets/placeholders/p16.png"),
        include_bytes!("../../../src/assets/placeholders/p17.png"),
    ];
    let bytes = ASSETS.get(number.checked_sub(1)?)?;
    let mut icon = decode_raster(bytes).ok()?;
    for pixel in icon.pixels.chunks_exact_mut(4) {
        let luminance =
            (54 * u16::from(pixel[0]) + 183 * u16::from(pixel[1]) + 19 * u16::from(pixel[2]) + 128)
                / 256;
        let alpha = ((luminance * u16::from(pixel[3]) + 127) / 255) as u8;
        pixel[..3].copy_from_slice(&tint);
        pixel[3] = alpha;
    }
    Some(icon)
}

/// Legacy v2 center wedges start at the top and run clockwise. Each full
/// source is aspect-fit, premultiplied while interpolating, and only masked by
/// angle. The caller applies its current outer shape.
pub fn compose_members(sources: &[Option<RgbaImage>], size: u32) -> RgbaImage {
    let n = sources.len().min(MAX_PROGRAMS_PER_GROUP);
    let size = size.clamp(1, MAX_ART_EDGE);
    let total = (size as usize) * (size as usize) * 4;
    let mut pixels = vec![0u8; total];
    if n == 0 {
        return RgbaImage {
            width: size,
            height: size,
            pixels,
        };
    }
    let span = std::f64::consts::TAU / n as f64;
    let center = (size as f64 - 1.0) / 2.0;
    let placed: Vec<Option<Placed>> = sources
        .iter()
        .take(n)
        .map(|source| {
            source
                .as_ref()
                .filter(|image| valid_rgba(image))
                .map(|image| place_centered(image, size))
        })
        .collect();
    let fallback = [
        f64::from(MISSING_WEDGE[0]),
        f64::from(MISSING_WEDGE[1]),
        f64::from(MISSING_WEDGE[2]),
        f64::from(MISSING_WEDGE[3]),
    ];
    let weight = 1.0 / n as f64;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f64 - center;
            let dy = y as f64 - center;
            if dx == 0.0 && dy == 0.0 {
                let mut acc = [0f64; 4];
                for slot in &placed {
                    acc = add(
                        acc,
                        scale(premultiply(colour_of(slot, x, y, fallback)), weight),
                    );
                }
                write_px(&mut pixels, size, x, y, unpremultiply(acc));
                continue;
            }
            let (index, fraction) = sector_of(dx, dy, n, span);
            let current = &placed[index];
            let to_start = fraction * span;
            let to_end = (1.0 - fraction) * span;
            let mut colour = colour_of(current, x, y, fallback);
            if to_start < EDGE_WINDOW_RADII {
                let prev = &placed[(index + n - 1) % n];
                colour = mix(
                    colour,
                    colour_of(prev, x, y, fallback),
                    edge_weight(to_start),
                );
            }
            if to_end < EDGE_WINDOW_RADII {
                let next = &placed[(index + 1) % n];
                colour = mix(colour, colour_of(next, x, y, fallback), edge_weight(to_end));
            }
            write_px(&mut pixels, size, x, y, colour);
        }
    }
    RgbaImage {
        width: size,
        height: size,
        pixels,
    }
}

fn edge_weight(distance: f64) -> f64 {
    let t = (1.0 - (distance / EDGE_WINDOW_RADII).clamp(0.0, 1.0)).clamp(0.0, 1.0);
    0.5 * (t * t * (3.0 - 2.0 * t))
}

fn mix(a: [f64; 4], b: [f64; 4], t: f64) -> [f64; 4] {
    let t = t.clamp(0.0, 1.0);
    let pa = premultiply(a);
    let pb = premultiply(b);
    let mut out = [0f64; 4];
    for c in 0..4 {
        out[c] = pa[c] * (1.0 - t) + pb[c] * t;
    }
    unpremultiply(out)
}

fn premultiply(p: [f64; 4]) -> [f64; 4] {
    let a = (p[3] / 255.0).clamp(0.0, 1.0);
    [p[0] * a, p[1] * a, p[2] * a, p[3]]
}

fn unpremultiply(p: [f64; 4]) -> [f64; 4] {
    if p[3] <= 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let inv = 255.0 / p[3];
    [
        (p[0] * inv).clamp(0.0, 255.0),
        (p[1] * inv).clamp(0.0, 255.0),
        (p[2] * inv).clamp(0.0, 255.0),
        p[3].clamp(0.0, 255.0),
    ]
}

const EDGE_WINDOW_RADII: f64 = 0.0125;

struct Placed {
    pixels: Vec<u8>,
    width: u32,
}

fn place_centered(src: &RgbaImage, size: u32) -> Placed {
    let (sw, sh) = (src.width, src.height);
    if sw == 0 || sh == 0 {
        return Placed {
            pixels: vec![0; (size as usize) * (size as usize) * 4],
            width: size,
        };
    }
    let scale = (size as f64) / f64::from(sw.max(sh));
    let tw = ((sw as f64 * scale).round() as u32).max(1).min(size);
    let th = ((sh as f64 * scale).round() as u32).max(1).min(size);
    let resized = bilinear_resize(src, tw, th);
    let mut canvas = vec![0u8; (size as usize) * (size as usize) * 4];
    let ox = (size - tw) / 2;
    let oy = (size - th) / 2;
    for y in 0..th {
        let dst = (((y + oy) as usize) * size as usize + ox as usize) * 4;
        let src_row = (y as usize) * tw as usize * 4;
        canvas[dst..dst + tw as usize * 4]
            .copy_from_slice(&resized.pixels[src_row..src_row + tw as usize * 4]);
    }
    Placed {
        pixels: canvas,
        width: size,
    }
}

fn bilinear_resize(src: &RgbaImage, tw: u32, th: u32) -> RgbaImage {
    if src.width == tw && src.height == th {
        return src.clone();
    }
    let mut out = vec![0u8; (tw as usize) * (th as usize) * 4];
    let sx = src.width as f64 / tw as f64;
    let sy = src.height as f64 / th as f64;
    for y in 0..th {
        for x in 0..tw {
            let fx = ((x as f64 + 0.5) * sx - 0.5).clamp(0.0, (src.width - 1) as f64);
            let fy = ((y as f64 + 0.5) * sy - 0.5).clamp(0.0, (src.height - 1) as f64);
            let x0 = fx.floor() as u32;
            let y0 = fy.floor() as u32;
            let x1 = (x0 + 1).min(src.width - 1);
            let y1 = (y0 + 1).min(src.height - 1);
            let tx = fx - x0 as f64;
            let ty = fy - y0 as f64;
            let p00 = premultiply(texel_f(src, x0, y0));
            let p10 = premultiply(texel_f(src, x1, y0));
            let p01 = premultiply(texel_f(src, x0, y1));
            let p11 = premultiply(texel_f(src, x1, y1));
            let mut acc = [0f64; 4];
            for c in 0..4 {
                let top = p00[c] * (1.0 - tx) + p10[c] * tx;
                let bottom = p01[c] * (1.0 - tx) + p11[c] * tx;
                acc[c] = top * (1.0 - ty) + bottom * ty;
            }
            let px = unpremultiply(acc);
            let dst = ((y as usize) * tw as usize + x as usize) * 4;
            for (c, value) in px.iter().enumerate() {
                out[dst + c] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    RgbaImage {
        width: tw,
        height: th,
        pixels: out,
    }
}

fn texel(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let i = ((y as usize) * img.width as usize + x as usize) * 4;
    [
        img.pixels[i],
        img.pixels[i + 1],
        img.pixels[i + 2],
        img.pixels[i + 3],
    ]
}

fn texel_f(img: &RgbaImage, x: u32, y: u32) -> [f64; 4] {
    let t = texel(img, x, y);
    [
        f64::from(t[0]),
        f64::from(t[1]),
        f64::from(t[2]),
        f64::from(t[3]),
    ]
}

fn colour_of(slot: &Option<Placed>, x: u32, y: u32, missing: [f64; 4]) -> [f64; 4] {
    match slot {
        None => missing,
        Some(placed) => {
            let i = ((y as usize) * placed.width as usize + x as usize) * 4;
            [
                f64::from(placed.pixels[i]),
                f64::from(placed.pixels[i + 1]),
                f64::from(placed.pixels[i + 2]),
                f64::from(placed.pixels[i + 3]),
            ]
        }
    }
}

fn sector_of(dx: f64, dy: f64, n: usize, span: f64) -> (usize, f64) {
    let tau = std::f64::consts::TAU;
    let angle = dy.atan2(dx); // (-π, π]
    let mut local = (angle + std::f64::consts::FRAC_PI_2) % tau;
    if local < 0.0 {
        local += tau;
    }
    let index = ((local / span).floor() as usize).min(n - 1);
    let fraction = (local - index as f64 * span) / span;
    (index, fraction)
}

fn scale(p: [f64; 4], k: f64) -> [f64; 4] {
    [p[0] * k, p[1] * k, p[2] * k, p[3] * k]
}

fn add(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]]
}

fn write_px(pixels: &mut [u8], size: u32, x: u32, y: u32, px: [f64; 4]) {
    let i = ((y as usize) * size as usize + x as usize) * 4;
    pixels[i] = px[0].round().clamp(0.0, 255.0) as u8;
    pixels[i + 1] = px[1].round().clamp(0.0, 255.0) as u8;
    pixels[i + 2] = px[2].round().clamp(0.0, 255.0) as u8;
    pixels[i + 3] = px[3].round().clamp(0.0, 255.0) as u8;
}
