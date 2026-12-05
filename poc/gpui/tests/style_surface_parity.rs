//! Precise regressions for the standard-style surface parity batch.
//!
//! These assert painted pixels and geometry formulas rather than window state:
//! the legacy placeholder texture is a luminance coverage mask (white fill),
//! the 328px ring artwork must be centred in its 360px texture, and the Dock
//! base / drag bar alphas must follow the two independent legacy curves.

use std::collections::BTreeMap;

use astradock_gpui_prototype::{
    config::Anchor,
    dock::{
        frame::{base_surface_opacity, drag_bar_surface_opacity},
        input::{drag_bar_fade_step, drag_bar_target_opacity, Gesture},
    },
    product_assets::{feather_alpha_pixels, feathered_text_background, numbered_ring, render_image, ring_coverage_pixels},
    services::icon_art::RasterArt,
    settings::{PreviewSlot, PreviewSnapshot},
    shortcuts::icon::RgbaImage,
    styles::{
        preview::{edge_softness_for_snapshot, DockPreviewRenderer, PaintKind},
        preview_paint::{ring_image_offset, ring_image_side},
    },
};

/// Read one RGBA pixel out of a GPUI `RenderImage` (stored as BGRA).
fn rgba_at(image: &gpui::RenderImage, x: u32, y: u32) -> [u8; 4] {
    let width = image.size(0).width.0 as usize;
    let bytes = image.as_bytes(0).expect("frame zero");
    let index = (y as usize * width + x as usize) * 4;
    [bytes[index + 2], bytes[index + 1], bytes[index], bytes[index + 3]]
}

#[test]
fn numbered_ring_is_white_luminance_coverage_not_an_opaque_black_square() {
    let ring = numbered_ring(1, 0.0).expect("p1 ring");
    assert_eq!(ring.size(0).width.0, 360);
    assert_eq!(ring.size(0).height.0, 360);

    // p1.png stores (0,0,0,255) in every corner: drawing it as colour is the
    // reported black square. The legacy mask made those pixels fully transparent.
    for (x, y) in [(0, 0), (359, 0), (0, 359), (359, 359)] {
        assert_eq!(rgba_at(&ring, x, y)[3], 0, "corner ({x},{y}) must be transparent");
    }

    // The centre of the numeral "1" is 242 grey in the source; luminance mask
    // turns that into 242/255 white coverage.
    let centre = rgba_at(&ring, 180, 180);
    assert_eq!([centre[0], centre[1], centre[2]], [255, 255, 255]);
    assert!((centre[3] as i32 - 242).abs() <= 2, "centre alpha {}", centre[3]);

    // A pixel just inside the ring stroke must be visible coverage.
    let stroke = (4..332)
        .map(|x| rgba_at(&ring, x, 180)[3])
        .max()
        .unwrap();
    assert!(stroke > 200, "ring coverage {stroke}");
}

#[test]
fn numbered_ring_edge_softness_fades_the_rim_without_touching_the_centre() {
    let plain = numbered_ring(1, 0.0).expect("plain ring");
    let soft = numbered_ring(1, 0.2).expect("soft ring");
    assert!(!std::sync::Arc::ptr_eq(&plain, &soft));
    assert!(
        std::sync::Arc::ptr_eq(&plain, &numbered_ring(1, 0.0).unwrap()),
        "different screen and preview settings must not evict each other's active artwork"
    );

    let mut found = false;
    for x in 4..60 {
        let a = rgba_at(&plain, x, 180)[3];
        if a > 80 && a < 250 {
            let b = rgba_at(&soft, x, 180)[3];
            assert!(b < a, "soft {b} !< plain {a} at ({x},180)");
            found = true;
            break;
        }
    }
    assert!(found, "no partial rim pixel found");
    assert_eq!(rgba_at(&soft, 180, 180)[3], rgba_at(&plain, 180, 180)[3]);
}

#[test]
fn default_edge_softness_preserves_the_legacy_placeholder_rim() {
    let plain = numbered_ring(1, 0.0).unwrap();
    let default = numbered_ring(1, 0.03).unwrap();
    assert!(plain.as_bytes(0) == default.as_bytes(0), "default softness must not dim the ring");
}

#[test]
fn rectangular_artwork_keeps_its_aspect_inside_the_roundable_slot() {
    let art = RasterArt {
        rgba: RgbaImage::new(8, 2, [0x23, 0x49, 0xE3, 255].repeat(16)).unwrap(),
        dominant: [0x23, 0x49, 0xE3],
    };
    let image = render_image(art).unwrap().image;
    assert_eq!((image.size(0).width.0, image.size(0).height.0), (8, 8));
    assert_eq!(rgba_at(&image, 0, 2)[3], 0);
    assert_eq!(rgba_at(&image, 0, 3), [0x23, 0x49, 0xE3, 255]);
    assert_eq!(rgba_at(&image, 7, 4), [0x23, 0x49, 0xE3, 255]);
    assert_eq!(rgba_at(&image, 7, 5)[3], 0);
}

#[test]
fn text_background_feathers_without_changing_its_centre_color_or_opacity() {
    let color = 0x2349E3CC;
    let image = feathered_text_background(color, 0.15).unwrap();
    assert_eq!(rgba_at(&image, 48, 48), color.to_be_bytes());
    assert_eq!(rgba_at(&image, 0, 0)[3], 0);
    assert!((1..0xCC).contains(&rgba_at(&image, 48, 5)[3]));
    assert!(feathered_text_background(color & 0xffffff00, 0.15).is_none());
}

#[test]
fn ring_coverage_uses_grayscale_luminance_and_white_fill() {
    let mut pixels = vec![0, 0, 0, 255, 255, 255, 255, 255, 128, 128, 128, 255];
    ring_coverage_pixels(3, 1, &mut pixels);
    assert_eq!(&pixels[0..4], &[255, 255, 255, 0]);
    assert_eq!(&pixels[4..8], &[255, 255, 255, 255]);
    assert_eq!(pixels[11], 128);
}

#[test]
fn edge_feather_stays_opaque_inside_and_reaches_zero_at_the_rim() {
    let mut pixels = vec![255u8; 101 * 101 * 4];
    feather_alpha_pixels(101, 101, &mut pixels, 0.05, 1.0);
    let alpha = |x: usize, y: usize| pixels[(y * 101 + x) * 4 + 3];
    assert_eq!(alpha(50, 50), 255);
    assert!(alpha(50, 0) < 40, "rim edge alpha {}", alpha(50, 0));
    assert_eq!(alpha(0, 0), 0);
    // 5% of the 50px radius fades over the last ~5px.
    assert!(alpha(50, 6) > 240, "inner alpha {}", alpha(50, 6));
}

#[test]
fn ring_texture_is_centred_from_its_4px_margin() {
    // 328 / 360 visible ratio; the ring centre is (168,168) not (180,180),
    // so the 360 texture must shift by 12/328 of the visible side.
    assert!((ring_image_side(328.0) - 360.0).abs() < 0.001);
    assert!((ring_image_offset(328.0) - 12.0).abs() < 0.001);
    assert!((ring_image_offset(164.0) - 6.0).abs() < 0.001);
}

#[test]
fn dock_base_and_drag_bar_follow_the_dock_opacity_curve() {
    assert!((base_surface_opacity(0.5, 0.4) - 0.2).abs() < 1e-9);
    assert!((drag_bar_surface_opacity(0.8, 0.5) - 0.4).abs() < 1e-9);
    assert_eq!(base_surface_opacity(0.5, 0.0), 0.0);
    assert_eq!(drag_bar_surface_opacity(0.8, -1.0), 0.0);
}

#[test]
fn drag_bar_target_and_fade_match_the_legacy_surface_rules() {
    assert_eq!(drag_bar_target_opacity(false, None), 0.12);
    assert_eq!(drag_bar_target_opacity(true, None), 1.0);
    assert_eq!(drag_bar_target_opacity(true, Some(Gesture::IconDrag)), 0.12);
    assert_eq!(drag_bar_target_opacity(false, Some(Gesture::DockDrag)), 1.0);

    let (mut value, mut moving) = (0.12, true);
    let mut steps = 0;
    while moving && steps < 600 {
        let (next, still) = drag_bar_fade_step(value, 1.0, 8.0, 1.0 / 120.0);
        value = next;
        moving = still;
        steps += 1;
    }
    assert_eq!(value, 1.0);
    assert!(steps < 600, "fade did not converge");
    assert_eq!(drag_bar_fade_step(0.12, 0.12, 8.0, 1.0 / 60.0), (0.12, false));
}

fn snapshot_with_mask(params: &[(&str, f64)]) -> PreviewSnapshot {
    PreviewSnapshot {
        monitor_id: "draft-monitor".into(),
        dock_style: "original".into(),
        slot_count: 3,
        vertical: false,
        anchor: Anchor { x: 0.5, y: 0.8 },
        dock_anchor: Anchor { x: 0.5, y: 0.8 },
        cluster_anchor: None,
        params: params.iter().map(|(key, value)| (key.to_string(), *value)).collect::<BTreeMap<_, _>>(),
        slots: (0..3)
            .map(|slot| PreviewSlot {
                slot,
                label: format!("Application {slot}"),
                binding_id: (slot == 1).then(|| "binding-1".into()),
                appearance: None,
                program_mode: None,
                member_count: 0,
                empty: slot != 1,
                group_icon: None,
            })
            .collect(),
        display_order: vec![0, 1, 2],
        selected_slot: None,
        read_only: true,
    }
}

#[test]
fn dock_preview_frame_stays_literal_compatible() {
    // The Windows pixel probe and the settings host build this struct with three
    // fields. Adding presentation-only state to it would break those callers.
    let frame = astradock_gpui_prototype::styles::preview::DockPreviewFrame {
        width: 1.0,
        height: 1.0,
        items: Vec::new(),
    };
    assert!(frame.items.is_empty());
}

#[test]
fn preview_icon_radius_is_the_effective_corner_ratio() {
    let renderer = DockPreviewRenderer::default();
    for corner in [0.0, 0.25, 0.5] {
        let frame = renderer.frame(
            &snapshot_with_mask(&[
                ("roundedMask", 1.0),
                ("cornerRadius", corner),
                ("maskSize", 0.8),
            ]),
            640.0,
            220.0,
        );
        let icon = frame
            .items
            .iter()
            .find(|item| matches!(item.kind, PaintKind::Application { .. }))
            .expect("bound slot");
        assert!(
            (icon.radius - icon.w * corner as f32).abs() < 0.001,
            "corner {corner}: radius {} w {}",
            icon.radius,
            icon.w
        );
    }
    let square = renderer.frame(
        &snapshot_with_mask(&[("roundedMask", 0.0), ("cornerRadius", 0.5), ("maskSize", 0.8)]),
        640.0,
        220.0,
    );
    let icon = square
        .items
        .iter()
        .find(|item| matches!(item.kind, PaintKind::Application { .. }))
        .expect("bound slot");
    assert_eq!(icon.radius, 0.0);
}

#[test]
fn preview_edge_softness_is_effective_only_for_a_round_mask() {
    let round = snapshot_with_mask(&[
        ("roundedMask", 1.0),
        ("cornerRadius", 0.5),
        ("edgeSoftness", 0.2),
    ]);
    assert!((edge_softness_for_snapshot(&round) - 0.2).abs() < 1e-6);
    let square = snapshot_with_mask(&[
        ("roundedMask", 0.0),
        ("cornerRadius", 0.5),
        ("edgeSoftness", 0.2),
    ]);
    assert_eq!(edge_softness_for_snapshot(&square), 0.0);
    let low_corner = snapshot_with_mask(&[
        ("roundedMask", 1.0),
        ("cornerRadius", 0.2),
        ("edgeSoftness", 0.2),
    ]);
    assert_eq!(edge_softness_for_snapshot(&low_corner), 0.0);
}
