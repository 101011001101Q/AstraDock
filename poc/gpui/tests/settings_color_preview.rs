//! 颜色输入语法（spec F21）与预览适配的定向测试。

use astradock_gpui_prototype::settings::colors::parse_color_input;
use astradock_gpui_prototype::settings::preview::{
    snapshot_has_slots, PlaceholderPreviewRenderer, PreviewRenderer,
};
use astradock_gpui_prototype::settings::theme::{self, WindowThemeChoice};

#[test]
fn hex_forms_normalize_to_rgba() {
    assert_eq!(parse_color_input("#fff").unwrap(), "#FFFFFFFF");
    assert_eq!(parse_color_input("#f00").unwrap(), "#FF0000FF");
    assert_eq!(parse_color_input("#ff0000").unwrap(), "#FF0000FF");
    assert_eq!(parse_color_input("#ff000080").unwrap(), "#FF000080");
    assert_eq!(parse_color_input("#f008").unwrap(), "#FF000088");
    // 无 # 的裸 HEX 也接受（现版输入习惯）
    assert_eq!(parse_color_input("00ff00").unwrap(), "#00FF00FF");
}

#[test]
fn rgb_and_rgba_forms() {
    assert_eq!(parse_color_input("rgb(1,2,3)").unwrap(), "#010203FF");
    assert_eq!(parse_color_input("rgba(1,2,3,0.5)").unwrap(), "#01020380");
    assert_eq!(
        parse_color_input("rgb(100%, 0%, 50%)").unwrap(),
        "#FF0080FF"
    );
    assert_eq!(parse_color_input("rgba(0,0,0,50%)").unwrap(), "#00000080");
}

#[test]
fn hsl_and_hsv_forms() {
    assert_eq!(parse_color_input("hsl(0, 100%, 50%)").unwrap(), "#FF0000FF");
    assert_eq!(
        parse_color_input("hsl(120, 100%, 50%)").unwrap(),
        "#00FF00FF"
    );
    assert_eq!(
        parse_color_input("hsla(240, 100%, 50%, 1)").unwrap(),
        "#0000FFFF"
    );
    assert_eq!(
        parse_color_input("hsv(0, 100%, 100%)").unwrap(),
        "#FF0000FF"
    );
    assert_eq!(
        parse_color_input("hsb(120, 100%, 100%)").unwrap(),
        "#00FF00FF"
    );
}

#[test]
fn invalid_colors_are_rejected_with_reason() {
    for bad in [
        "",
        "#12345",
        "rgb(1,2)",
        "rgb(a,b,c)",
        "hsl(400%, 10%, 10%)",
        "rgba(0,0,0,2)",
        "rgb(1 2 3 / 0.5)",
        "cmyk(1,2,3,4)",
        "#GGGGGG",
    ] {
        assert!(parse_color_input(bad).is_err(), "{bad} 应被拒绝");
    }
}

#[test]
fn theme_surfaces_match_spec_values() {
    let light = theme::surfaces(theme::ResolvedWindowTheme::Light);
    assert_eq!(light.window, "#F4F6F5");
    assert_eq!(light.title_bar, "#FFFFFF");
    assert_eq!(light.sidebar, "#F8FAF9");
    assert_eq!(light.accent, "#63918A");
    let dark = theme::surfaces(theme::ResolvedWindowTheme::Dark);
    assert_ne!(dark.window, light.window);
}

#[test]
fn theme_resolution_follows_three_state_rule() {
    assert_eq!(
        WindowThemeChoice::System.resolve(true),
        theme::ResolvedWindowTheme::Light
    );
    assert_eq!(
        WindowThemeChoice::System.resolve(false),
        theme::ResolvedWindowTheme::Dark
    );
    assert_eq!(
        WindowThemeChoice::Light.resolve(false),
        theme::ResolvedWindowTheme::Light
    );
    assert_eq!(
        WindowThemeChoice::parse(Some("DARK")),
        WindowThemeChoice::Dark
    );
    assert_eq!(
        WindowThemeChoice::parse(Some("weird")),
        WindowThemeChoice::System
    );
}

#[test]
fn placeholder_renderer_never_drops_slots() {
    use astradock_gpui_prototype::config::{
        normalize_settings, MonitorProfile, Settings, SCHEMA_VERSION,
    };
    use astradock_gpui_prototype::settings::SettingsSession;

    let mut profile = MonitorProfile {
        id: "MON-A".into(),
        enabled: true,
        slot_count: 20,
        ..Default::default()
    };
    profile
        .params
        .insert("layoutMode".into(), serde_json::json!(2));
    let mut settings = Settings {
        schema_version: SCHEMA_VERSION,
        monitors: vec![profile],
        quick_summon: None,
        unknown: Default::default(),
    };
    normalize_settings(&mut settings);
    let session = SettingsSession::from_settings(settings, "MON-A", Some("fixture"));
    let snapshot = session.build_preview();
    assert!(snapshot.vertical, "layoutMode=2 应为纵向");
    assert!(snapshot_has_slots(&snapshot));
    assert_eq!(snapshot.slots.len(), 20);
    let renderer = PlaceholderPreviewRenderer;
    let shapes = renderer.render(&snapshot, 600.0);
    assert_eq!(shapes.len(), 21, "底座 + 20 个槽位");
    // 所有形状必须落在可用宽度内
    for shape in &shapes {
        assert!(shape.x + shape.w <= 600.0 + 1.0, "{shape:?}");
    }
    assert!(!renderer.label().is_empty());
}
