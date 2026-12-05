//! 设置窗口主题（spec F13d）：跟随/浅色/深色三态的表面色。
//!
//! **配色与持久化都在 config::theme 里**（配置层的唯一真源：它负责
//! settings-ui.json 的读写与系统偏好回落）。本文件只把"当前生效外观"
//! 翻译成设置窗口要用的表面色，不重复定义三态、不另写一份偏好文件。
//!
//! 浅色取 spec F13d 的原文数值：正文 #F4F6F5、顶栏 #FFFFFF、侧栏 #F8FAF9，
//! 强调色雾海青 #63918A。深色沿用既有深色配色（近黑正文 + 深灰表面）。

pub use crate::config::theme::{ResolvedWindowTheme, WindowThemeChoice};

/// 一组设置窗口表面色。全部为 #RRGGBB。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceColors {
    pub window: &'static str,
    pub title_bar: &'static str,
    pub sidebar: &'static str,
    pub card: &'static str,
    pub border: &'static str,
    pub text: &'static str,
    pub text_muted: &'static str,
    /// 选中/交互强调色（雾海青及其衍生）。
    pub accent: &'static str,
    pub accent_soft: &'static str,
    /// 错误/只读回执底色。
    pub danger: &'static str,
    pub danger_soft: &'static str,
    /// 成功回执底色。
    pub success_soft: &'static str,
}

/// 浅色（spec F13d 原文）。
pub const LIGHT: SurfaceColors = SurfaceColors {
    window: "#F4F6F5",
    title_bar: "#FFFFFF",
    sidebar: "#F8FAF9",
    card: "#FFFFFF",
    border: "#DCE4E1",
    text: "#1F2A28",
    text_muted: "#5C6B67",
    accent: "#63918A",
    accent_soft: "#E3EEEB",
    danger: "#A6403A",
    danger_soft: "#FBEAE8",
    success_soft: "#E7F2EA",
};

/// 深色（沿用既有深色配色）。
pub const DARK: SurfaceColors = SurfaceColors {
    window: "#1B1F22",
    title_bar: "#23282C",
    sidebar: "#202529",
    card: "#262C30",
    border: "#384147",
    text: "#E8ECEE",
    text_muted: "#9AA6AC",
    accent: "#7FB3AA",
    accent_soft: "#2D3B39",
    danger: "#E08A84",
    danger_soft: "#3A2A28",
    success_soft: "#26362C",
};

/// 取当前生效的表面色。
pub fn surfaces(theme: ResolvedWindowTheme) -> &'static SurfaceColors {
    match theme {
        ResolvedWindowTheme::Light => &LIGHT,
        ResolvedWindowTheme::Dark => &DARK,
    }
}

/// 三态选择器的显示名。
pub fn choice_label(choice: WindowThemeChoice) -> &'static str {
    match choice {
        WindowThemeChoice::System => "跟随系统",
        WindowThemeChoice::Light => "浅色",
        WindowThemeChoice::Dark => "深色",
    }
}
