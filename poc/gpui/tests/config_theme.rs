//! 设置窗口主题偏好（F13d）的三态规则与容错测试。
//!
//! 主题偏好**不进** settings.json，也不改变 Dock 外观；这里只验证三态解析、
//! 生效值解析与隔离目录下的读写往返。

use astradock_gpui_prototype::config::{
    read_window_theme, theme_path, write_window_theme, ResolvedWindowTheme, WindowThemeChoice,
};

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "astradock-theme-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn unknown_or_missing_values_fall_back_to_system() {
    for raw in [None, Some(""), Some("  "), Some("solarized"), Some("LIGHTY"), Some("2")] {
        assert_eq!(WindowThemeChoice::parse(raw), WindowThemeChoice::System, "{raw:?}");
    }
    assert_eq!(WindowThemeChoice::parse(Some("light")), WindowThemeChoice::Light);
    assert_eq!(WindowThemeChoice::parse(Some(" DARK ")), WindowThemeChoice::Dark);
    assert_eq!(WindowThemeChoice::parse(Some("SyStEm")), WindowThemeChoice::System);
}

#[test]
fn system_follows_the_windows_preference_and_defaults_to_dark() {
    assert_eq!(
        WindowThemeChoice::System.resolve(true),
        ResolvedWindowTheme::Light
    );
    assert_eq!(
        WindowThemeChoice::System.resolve(false),
        ResolvedWindowTheme::Dark,
        "没有系统偏好时回落深色（正式版原有主题）"
    );
    assert_eq!(
        WindowThemeChoice::Light.resolve(false),
        ResolvedWindowTheme::Light
    );
    assert_eq!(
        WindowThemeChoice::Dark.resolve(true),
        ResolvedWindowTheme::Dark
    );
}

#[test]
fn theme_preference_roundtrips_in_an_isolated_directory() {
    let dir = scratch("roundtrip");
    assert_eq!(read_window_theme(&dir), WindowThemeChoice::System, "缺文件 = 跟随系统");
    assert!(write_window_theme(&dir, WindowThemeChoice::Light));
    assert_eq!(read_window_theme(&dir), WindowThemeChoice::Light);
    assert!(theme_path(&dir).exists());
    let text = std::fs::read_to_string(theme_path(&dir)).unwrap();
    assert!(text.contains("windowTheme"));
    assert!(!text.contains("schemaVersion"), "主题偏好不是配置 schema 的一部分");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn corrupted_theme_file_does_not_block_the_settings_window() {
    let dir = scratch("corrupt");
    std::fs::write(theme_path(&dir), "{ not json").unwrap();
    assert_eq!(read_window_theme(&dir), WindowThemeChoice::System);
    // 坏文件也必须能被一次写入修复。
    assert!(write_window_theme(&dir, WindowThemeChoice::Dark));
    assert_eq!(read_window_theme(&dir), WindowThemeChoice::Dark);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn writing_the_theme_does_not_touch_settings_json() {
    let dir = scratch("isolation");
    let settings = dir.join("settings.json");
    std::fs::write(&settings, "{\"keep\":true}").unwrap();
    assert!(write_window_theme(&dir, WindowThemeChoice::Light));
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{\"keep\":true}");
    std::fs::remove_dir_all(dir).unwrap();
}
