//! 图标层：路径规范化、像素转换、RGBA 容器，以及受控夹具上的读取行为。
//!
//! **不启动任何程序、不改任何用户文件。** 读取目标是一个现场写入临时目录的文本
//! 文件 —— 图标链最后一档（SHGetFileInfoW）对任意存在的文件都能给出通用图标，
//! 正好用来验证「能读到一张合法的 RGBA 图」而不去碰用户的应用程序。

use astradock_gpui_prototype::shortcuts::icon::{
    bgra_to_rgba_in_place, clamp_size, extract_icon, extract_icon_with, mask_to_alpha,
    normalize_path, ExtractMethod, ForceMethod, RgbaImage, MAX_NATIVE_SIZE,
};
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// 路径规范化（纯函数）
// ---------------------------------------------------------------------------

#[test]
fn normalize_converts_forward_slashes() {
    assert_eq!(normalize_path("C:/Windows/notepad.exe"), "C:\\Windows\\notepad.exe");
    assert_eq!(normalize_path("C:\\Windows\\notepad.exe"), "C:\\Windows\\notepad.exe");
}

#[test]
fn normalize_is_idempotent() {
    for input in [
        "C:\\a\\b",
        "C:/a/b",
        "\\\\server\\share\\dir",
        "C:relative",
        "relative\\path",
        "\\\\?\\C:\\a",
    ] {
        let once = normalize_path(input);
        let twice = normalize_path(&once);
        assert_eq!(once, twice, "规范化必须幂等：{input:?}");
    }
}

#[test]
fn normalize_collapses_separators_and_dots() {
    assert_eq!(normalize_path("C:\\\\a\\\\b"), "C:\\a\\b");
    assert_eq!(normalize_path("C:\\a\\.\\b"), "C:\\a\\b");
    assert_eq!(normalize_path("C:\\a\\b\\..\\c"), "C:\\a\\c");
    assert_eq!(normalize_path("C:\\..\\a"), "C:\\a", "绝对路径不得越过根");
}

#[test]
fn normalize_keeps_drive_root_and_strips_trailing_separator() {
    assert_eq!(normalize_path("C:\\"), "C:\\");
    assert_eq!(normalize_path("C:\\Windows\\"), "C:\\Windows");
    assert_eq!(normalize_path("C:\\Windows\\\\"), "C:\\Windows");
}

#[test]
fn normalize_keeps_unc_prefix_and_strips_its_trailing_separator() {
    assert_eq!(normalize_path("\\\\server\\share\\dir"), "\\\\server\\share\\dir");
    assert_eq!(normalize_path("\\\\server\\share\\"), "\\\\server\\share");
}

#[test]
fn normalize_keeps_drive_relative_distinct_from_absolute() {
    // C:foo 是「C 盘当前目录下的 foo」，与 C:\foo 不是同一个文件
    assert_eq!(normalize_path("C:foo"), "C:foo");
    assert_ne!(normalize_path("C:foo"), normalize_path("C:\\foo"));
    assert_eq!(normalize_path("C:"), "C:");
}

#[test]
fn normalize_handles_incomplete_unc_without_panicking() {
    for input in ["\\\\", "\\\\server", "\\\\server\\"] {
        let out = normalize_path(input);
        assert!(!out.is_empty(), "非空输入不得变成空串：{input:?}");
    }
}

#[test]
fn normalize_never_returns_empty_for_nonempty_input() {
    assert_eq!(normalize_path(""), "");
    assert!(!normalize_path("a\\..").is_empty());
}

#[test]
fn normalize_preserves_non_ascii_and_spaces() {
    assert_eq!(
        normalize_path("C:\\Program Files\\我的 工具\\app.exe"),
        "C:\\Program Files\\我的 工具\\app.exe"
    );
}

#[test]
fn normalize_preserves_verbatim_prefix() {
    assert_eq!(normalize_path("\\\\?\\C:\\a\\b"), "\\\\?\\C:\\a\\b");
}

// ---------------------------------------------------------------------------
// 像素工具（纯函数）
// ---------------------------------------------------------------------------

#[test]
fn bgra_swap_only_swaps_red_and_blue() {
    let mut buf = vec![10, 20, 30, 40];
    bgra_to_rgba_in_place(&mut buf);
    assert_eq!(buf, vec![30, 20, 10, 40], "只换 0/2，不动 alpha");

    // 末尾不足 4 字节不得 panic
    let mut short = vec![1, 2, 3];
    bgra_to_rgba_in_place(&mut short);
    assert_eq!(short, vec![1, 2, 3]);
}

#[test]
fn mask_inverts_each_level() {
    assert_eq!(mask_to_alpha(&[0, 128, 255]), vec![255, 127, 0]);
}

#[test]
fn clamp_caps_at_native_size_and_never_zero() {
    assert_eq!(clamp_size(0), 1);
    assert_eq!(clamp_size(32), 32);
    assert_eq!(clamp_size(MAX_NATIVE_SIZE), MAX_NATIVE_SIZE);
    assert_eq!(clamp_size(MAX_NATIVE_SIZE + 1), MAX_NATIVE_SIZE);
    assert_eq!(clamp_size(u32::MAX), MAX_NATIVE_SIZE);
}

#[test]
fn rgba_image_rejects_bad_lengths() {
    assert!(RgbaImage::new(0, 1, vec![]).is_none());
    assert!(RgbaImage::new(1, 0, vec![]).is_none());
    assert!(RgbaImage::new(2, 2, vec![0; 8]).is_none());
    assert!(RgbaImage::new(2, 2, vec![0; 16]).is_some());
}

#[test]
fn rgba_image_counts_and_bbox() {
    let mut pixels = vec![0u8; 4 * 4 * 4];
    // 在 (1,1) 与 (2,2) 放两个不透明像素
    for (x, y) in [(1usize, 1usize), (2, 2)] {
        let i = (y * 4 + x) * 4;
        pixels[i + 3] = 255;
    }
    let img = RgbaImage::new(4, 4, pixels.clone()).unwrap();
    assert_eq!(img.opaque_count(), 2);
    assert_eq!(img.area(), 16);
    assert_eq!(img.opaque_bbox(), Some((1, 1, 2, 2)));

    let empty = RgbaImage::new(2, 2, vec![0; 16]).unwrap();
    assert_eq!(empty.opaque_count(), 0);
    assert_eq!(empty.opaque_bbox(), None);
    assert_eq!(empty.alpha_levels(), 1);
}

#[test]
fn premul_violation_detects_straight_alpha() {
    // 直通存储：RGB 可以大于 alpha
    let straight = RgbaImage::new(2, 1, vec![255, 0, 0, 128, 0, 0, 0, 0]).unwrap();
    assert_eq!(straight.premul_violations(), 1);
    // 全不透明图：违反数恒为 0（只能证伪，不能证实）
    let opaque = RgbaImage::new(1, 1, vec![255, 255, 255, 255]).unwrap();
    assert_eq!(opaque.premul_violations(), 0);
}

// ---------------------------------------------------------------------------
// 受控夹具上的读取
// ---------------------------------------------------------------------------

fn fixture_file(tag: &str, ext: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "astradock-icon-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("创建夹具目录");
    let path = dir.join(format!("fixture.{ext}"));
    std::fs::write(&path, b"fixture").expect("写夹具文件");
    path
}

#[test]
fn extracts_a_valid_rgba_image_from_a_controlled_file() {
    let path = fixture_file("png", "txt");
    let outcome = extract_icon(&path.display().to_string(), 256).expect("通用文件应能取到图标");
    assert!(outcome.image.width > 0 && outcome.image.height > 0);
    assert!(outcome.image.width <= MAX_NATIVE_SIZE && outcome.image.height <= MAX_NATIVE_SIZE);
    assert_eq!(
        outcome.image.pixels.len(),
        (outcome.image.width as usize) * (outcome.image.height as usize) * 4
    );
    assert!(
        matches!(
            outcome.method,
            ExtractMethod::ShellItemImage
                | ExtractMethod::ShGetFileInfo
                | ExtractMethod::PrivateExtractIcons
                | ExtractMethod::SystemDefault
        ),
        "文本文件不会命中 ExtractIconEx：{:?}",
        outcome.method
    );
    assert!(!outcome.describe().is_empty());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn extraction_of_missing_path_reports_every_attempt() {
    let missing = "C:\\astradock-does-not-exist-7f3a\\nope.exe";
    let err = extract_icon(missing, 256).expect_err("不存在的路径必须失败");
    assert!(!err.attempts.is_empty(), "失败必须记录尝试过的每一档");
    assert!(
        err.attempts.iter().any(|a| a.contains("COM:")),
        "失败原因里必须带 COM 状态：{:?}",
        err.attempts
    );
    // 归一化后的路径必须出现在错误里（Display 用 Debug 形式带引号输出）
    assert_eq!(err.path, normalize_path(missing));
    assert!(
        err.to_string().contains("nope.exe"),
        "错误里必须点名是哪条路径：{err}"
    );
}

#[test]
fn shared_windows_icon_is_available_without_a_file_specific_handler() {
    let path = fixture_file("stock", "txt");
    let outcome = extract_icon_with(
        &path.display().to_string(), 256, ForceMethod::SystemDefault, 0,
    ).expect("现有文件可回退到系统图标");
    assert_eq!(outcome.method, ExtractMethod::SystemDefault);
    assert!(outcome.image.opaque_bbox_above(0).is_some());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn forcing_the_extract_icon_ex_tier_on_a_non_executable_fails_cleanly() {
    let path = fixture_file("iconex", "txt");
    let err = extract_icon_with(
        &path.display().to_string(),
        256,
        ForceMethod::ExtractIconEx,
        -114,
    )
    .expect_err("文本文件不是可执行体");
    assert_eq!(err.attempts.len(), 2, "只有该档与 COM 诊断各一条");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn native_size_extraction_is_capped_and_returns_something() {
    let path = fixture_file("native", "txt");
    let outcome =
        astradock_gpui_prototype::shortcuts::icon::extract_icon_at_native_size(&path.display().to_string())
            .expect("通用文件应能取到图标");
    assert!(outcome.image.width <= MAX_NATIVE_SIZE);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
