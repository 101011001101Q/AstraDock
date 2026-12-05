use astradock_gpui_prototype::{
    config::{
        AppKind, GroupIcon, GroupIconField, MonitorProfile, ProgramMember, ProgramMode,
        SlotAppearance, SlotBinding,
    },
    services::icon_art::{
        self, IconArtwork, IconPlan, IconSource, DEFAULT_DOMINANT, MISSING_WEDGE,
    },
    settings::model::IconScope,
    shortcuts::RgbaImage,
};
use std::path::{Path, PathBuf};

fn group() -> MonitorProfile {
    let members = ["first", "missing", "last"].map(|id| ProgramMember {
        member_id: id.into(),
        name: id.into(),
        source: format!("C:/apps/{id}.exe"),
        ..Default::default()
    });
    MonitorProfile {
        id: "monitor".into(),
        slot_count: 4,
        shortcuts: vec![SlotBinding {
            id: "bound".into(),
            slot: 1,
            name: "Group".into(),
            source: "C:/old-projection.exe".into(),
            program_mode: Some(ProgramMode::Multiple),
            programs: Some(members.into()),
            group_icon: GroupIconField::known(GroupIcon::All {
                unknown: Default::default(),
            }),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn text(background: &str, foreground: &str) -> SlotAppearance {
    SlotAppearance {
        kind: "text".into(),
        text: "应用".into(),
        background: background.into(),
        foreground: foreground.into(),
        unknown: Default::default(),
    }
}

fn pixel(image: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    let index = ((y * image.width + x) * 4) as usize;
    image.pixels[index..index + 4].try_into().unwrap()
}

fn solid(width: u32, height: u32, pixel: [u8; 4]) -> RgbaImage {
    RgbaImage::new(width, height, pixel.repeat((width * height) as usize)).unwrap()
}

#[test]
fn text_custom_image_and_member_preview_obey_the_saved_slot_priority() {
    let mut profile = group();
    profile
        .slot_appearance
        .insert("i2".into(), text("#123456FF", "#AABBCCFF"));
    profile
        .slot_appearance
        .insert("i1".into(), text("#00000000", "#AABBCCFF"));
    profile.shortcuts[0].user_icon_override = Some("C:/icons/custom.ico".into());
    let saved = profile.clone();
    let art = icon_art::load_slot(&profile, "i1", &IconScope::Binding, 32, None).unwrap();
    assert!(matches!(
        art,
        IconArtwork::Text {
            bound: false,
            dominant: [0xAA, 0xBB, 0xCC],
            ..
        }
    ));
    let art = icon_art::load_slot(&profile, "i2", &IconScope::Binding, 32, None).unwrap();
    assert!(matches!(
        art,
        IconArtwork::Text {
            bound: true,
            dominant: [0x12, 0x34, 0x56],
            ..
        }
    ));
    assert!(
        matches!(icon_art::plan_slot(&profile, "i2", &IconScope::AllMembers).unwrap(),
        IconPlan::Single { source: IconSource::Custom(ref path), .. } if path == Path::new("C:/icons/custom.ico"))
    );

    let plan = icon_art::plan_slot(&profile, "i2", &IconScope::Member("last".into())).unwrap();
    assert!(
        matches!(plan, IconPlan::Single { source: IconSource::Member { ref path, index: None }, .. } if path.ends_with("last.exe"))
    );
    assert!(icon_art::plan_slot(&profile, "i2", &IconScope::Member("other-group".into())).is_err());
    assert!(matches!(
        icon_art::plan_slot(&profile, "i2", &IconScope::OriginalApp).unwrap(),
        IconPlan::Composite { .. }
    ));
    assert!(matches!(
        icon_art::plan_slot(&profile, "i3", &IconScope::Binding).unwrap(),
        IconPlan::Empty
    ));
    assert!(icon_art::plan_slot(&profile, "i7", &IconScope::Binding).is_err());
    assert_eq!(profile, saved);
}

#[test]
fn single_mode_starts_at_first_member_and_deleted_group_choice_falls_back() {
    let mut profile = group();
    profile.shortcuts[0].program_mode = Some(ProgramMode::Single);
    assert!(
        matches!(icon_art::plan_slot(&profile, "i2", &IconScope::Binding).unwrap(),
        IconPlan::Single { source: IconSource::Member { ref path, .. }, .. } if path.ends_with("first.exe"))
    );

    let binding = &mut profile.shortcuts[0];
    binding.program_mode = Some(ProgramMode::Multiple);
    binding.group_icon = GroupIconField::known(GroupIcon::Member {
        member_id: "deleted".into(),
        unknown: Default::default(),
    });
    binding.programs.as_mut().unwrap()[0].resolved_target = Some(AppKind::Lnk {
        path: PathBuf::from("old.lnk"),
        target: PathBuf::from("C:/Apps/current.exe"),
        args: Vec::new(),
        cwd: None,
        icon_location: Some((PathBuf::from("C:/Apps/icons.dll"), -12)),
    });
    assert!(
        matches!(icon_art::plan_slot(&profile, "i2", &IconScope::Binding).unwrap(),
        IconPlan::Single { source: IconSource::Member { ref path, index: Some(-12) }, .. } if path.ends_with("icons.dll"))
    );
}

#[test]
fn group_composition_keeps_the_missing_middle_wedge_and_native_order() {
    let plan = icon_art::plan_slot(&group(), "i2", &IconScope::Binding).unwrap();
    let art = icon_art::execute_plan(&plan, 65, |source, _| match source {
        IconSource::Member { path, .. } if path.ends_with("first.exe") => {
            Ok(solid(2, 2, [255, 0, 0, 255]))
        }
        IconSource::Member { path, .. } if path.ends_with("last.exe") => {
            Ok(solid(2, 2, [0, 0, 255, 255]))
        }
        _ => Err("fixture member missing".into()),
    });
    let IconArtwork::Image(art) = art else {
        panic!("composite absent");
    };
    assert_eq!(pixel(&art.rgba, 55, 30), [255, 0, 0, 255]);
    assert_eq!(pixel(&art.rgba, 30, 53), MISSING_WEDGE);
    assert_eq!(pixel(&art.rgba, 9, 30), [0, 0, 255, 255]);
    assert_eq!(pixel(&art.rgba, 32, 32), [110, 25, 110, 255]);
    assert_eq!(pixel(&art.rgba, 64, 0), [255, 0, 0, 255]);
}

#[test]
fn weighted_dominant_ignores_transparent_pixels_and_breaks_ties_consistently() {
    let rgba = RgbaImage::new(
        5,
        1,
        vec![
            255, 0, 0, 0, 0, 0, 250, 128, 0, 0, 252, 127, 249, 0, 0, 255, 1, 240, 0, 10,
        ],
    )
    .unwrap();
    assert_eq!(icon_art::dominant_color(&rgba), Some([0, 0, 251]));
    let art = icon_art::execute_plan(
        &IconPlan::Text {
            appearance: text("#00000000", "#AABBCC00"),
            bound: true,
        },
        32,
        |_, _| panic!("text should not read an image"),
    );
    assert!(matches!(
        art,
        IconArtwork::Text {
            dominant: DEFAULT_DOMINANT,
            ..
        }
    ));
}

#[test]
fn real_png_jpeg_ico_validate_before_managed_import_and_survive_source_removal() {
    let directory = tempfile::tempdir().unwrap();
    let managed = directory.path().join("icons");
    for (name, format) in [
        ("picked.png", image::ImageFormat::Png),
        ("picked.jpg", image::ImageFormat::Jpeg),
        ("picked.ico", image::ImageFormat::Ico),
    ] {
        let picked = directory.path().join(name);
        if format == image::ImageFormat::Ico {
            image::RgbaImage::from_pixel(24, 16, image::Rgba([245, 30, 12, 255]))
                .save_with_format(&picked, format)
                .unwrap();
        } else {
            image::RgbImage::from_pixel(24, 16, image::Rgb([245, 30, 12]))
                .save_with_format(&picked, format)
                .unwrap();
        }
        let draft = icon_art::read_custom_icon(&picked).unwrap();
        assert_eq!((draft.rgba.width, draft.rgba.height), (24, 16));
        assert!(draft.dominant[0] > 230);
        let asset = icon_art::import_custom_icon(&picked, &managed).unwrap();
        assert!(asset.path.starts_with(&managed));
        assert_eq!(asset.path.extension().unwrap(), "png");
        assert_eq!(asset.art, draft);
        std::fs::remove_file(picked).unwrap();
        assert_eq!(icon_art::read_custom_icon(&asset.path).unwrap(), draft);
    }
    let invalid = directory.path().join("invalid.png");
    std::fs::write(&invalid, b"not an image").unwrap();
    let before = std::fs::read_dir(&managed).unwrap().count();
    assert!(icon_art::import_custom_icon(&invalid, &managed).is_err());
    assert_eq!(std::fs::read_dir(&managed).unwrap().count(), before);
}

#[test]
fn read_only_legacy_cache_honors_saved_resource_indices_and_existing_pngs() {
    use astradock_gpui_prototype::{config::sha256::sha256_hex, shortcuts::normalize_path};
    use std::time::UNIX_EPOCH;

    let directory = tempfile::tempdir().unwrap();
    let dll = directory.path().join("fake.dll");
    std::fs::write(&dll, b"fixture, no loadable resources").unwrap();
    let mut profile = group();
    let binding = &mut profile.shortcuts[0];
    binding.program_mode = Some(ProgramMode::Single);
    binding.programs.as_mut().unwrap()[0].resolved_target = Some(AppKind::Lnk {
        path: directory.path().join("unused.lnk"),
        target: dll.clone(),
        args: Vec::new(),
        cwd: None,
        icon_location: Some((dll.clone(), -42)),
    });

    let info = std::fs::metadata(&dll).unwrap();
    let mtime = info
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let normalized = normalize_path(dll.to_str().unwrap());
    let legacy_payload = format!("{normalized}|icon-index=-42|{mtime}|{}|64|1|2", info.len());
    let digest = sha256_hex(legacy_payload.as_bytes());
    let cached = directory.path().join(format!("{}.png", &digest[..16]));
    image::RgbaImage::from_pixel(7, 7, image::Rgba([9, 85, 130, 255]))
        .save(&cached)
        .unwrap();

    let without_cache = icon_art::load_slot(&profile, "i2", &IconScope::Binding, 64, None).unwrap();
    assert!(matches!(
        without_cache,
        IconArtwork::BoundUnavailable { .. }
    ));
    let before = std::fs::read(&cached).unwrap();
    let artwork = icon_art::load_slot(
        &profile,
        "i2",
        &IconScope::Binding,
        64,
        Some(directory.path()),
    )
    .unwrap();
    let IconArtwork::Image(art) = artwork else {
        panic!("existing legacy PNG was not reused");
    };
    assert_eq!(art.dominant, [9, 85, 130]);
    assert_eq!(art.rgba.width, 7);
    assert_eq!(std::fs::read(&cached).unwrap(), before);
}

#[test]
fn brand_and_digit_assets_keep_their_original_transparency_and_tint() {
    let star = icon_art::brand_star().unwrap();
    assert_eq!(star.width, star.height);
    assert!(star.opaque_count() > 0);
    assert_eq!(pixel(&star, 0, 0)[3], 0);
    let ring = icon_art::circular_placeholder(17, [250, 201, 47]).unwrap();
    assert_eq!((ring.width, ring.height), (360, 360));
    assert_eq!(pixel(&ring, 0, 0), [250, 201, 47, 0]);
    assert!(ring.opaque_count() > 0);
    assert!(icon_art::circular_placeholder(0, [0; 3]).is_none());
}

#[test]
fn v2_composite_pixels_match_the_legacy_alpha_and_non_square_golden() {
    let sources: Vec<_> = (0..3)
        .map(|i| {
            if i == 1 {
                return None;
            }
            let width = 3 + (i % 11) * 2;
            let height = 2 + (i % 7) * 3;
            let pixels = (0..width * height * 4)
                .map(|position| ((i * 17 + position * 31 + 7) % 256) as u8)
                .collect();
            RgbaImage::new(width, height, pixels)
        })
        .collect();
    let rgba = icon_art::compose_members(&sources, 65);
    assert_eq!(
        astradock_gpui_prototype::config::sha256::sha256_hex(&rgba.pixels),
        "f71340955d3ec76372fe4cb68c9c11cde3fbb20970da31efa55702d23f869399"
    );
}

#[test]
fn legacy_group_cache_digest_preserves_member_order_and_the_missing_key() {
    use astradock_gpui_prototype::{config::sha256::sha256_hex, shortcuts::normalize_path};
    use std::time::UNIX_EPOCH;

    let directory = tempfile::tempdir().unwrap();
    let mut profile = group();
    let programs = profile.shortcuts[0].programs.as_mut().unwrap();
    let mut digests = Vec::new();
    for (index, member) in programs.iter_mut().enumerate() {
        let path = directory.path().join(format!("fixture-{index}.dll"));
        member.resolved_target = Some(AppKind::Lnk {
            path: directory.path().join(format!("fixture-{index}.lnk")),
            target: path.clone(),
            args: Vec::new(),
            cwd: None,
            icon_location: Some((path.clone(), -16)),
        });
        if index == 1 {
            digests.push("-".into());
            continue;
        }
        std::fs::write(&path, b"not a PE file").unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let mtime = metadata
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = normalize_path(path.to_str().unwrap());
        let key = format!("{path}|icon-index=-16|{mtime}|{}|65|1|2", metadata.len());
        let digest = sha256_hex(key.as_bytes())[..16].to_owned();
        let color = if index == 0 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        };
        image::RgbaImage::from_pixel(7, 7, image::Rgba(color))
            .save(directory.path().join(format!("{digest}.png")))
            .unwrap();
        digests.push(digest);
    }
    let key = format!("composite:v2|all|65|1|{}", digests.join("|"));
    let digest = &sha256_hex(key.as_bytes())[..16];
    let mut composed = icon_art::compose_members(
        &[
            Some(solid(7, 7, [255, 0, 0, 255])),
            None,
            Some(solid(7, 7, [0, 0, 255, 255])),
        ],
        65,
    );
    composed.pixels[..4].copy_from_slice(&[8, 42, 101, 255]);
    let saved = image::RgbaImage::from_raw(65, 65, composed.pixels.clone()).unwrap();
    saved
        .save(directory.path().join(format!("{digest}.png")))
        .unwrap();

    let art = icon_art::load_slot(
        &profile,
        "i2",
        &IconScope::Binding,
        65,
        Some(directory.path()),
    )
    .unwrap();
    let IconArtwork::Image(art) = art else {
        panic!("no composed artwork");
    };
    assert_eq!(art.rgba, composed);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 5);
}
