//! 设置窗口主题偏好（spec F13d「设置窗口主题」）。
//!
//! ## 为什么在配置层，而不是塞进 settings.json
//!
//! F13d 明文：**主题选择仅存于设置窗口本地偏好，不改变 Dock 外观、配置 schema
//! 或 IPC**。所以它不能进 `Settings` —— 为一个纯 UI 偏好加根字段会同时进 schema、
//! 进导出/导入与未知字段保留的语义，代价与收益不成比例。
//!
//! ## 为什么 GPUI 版必须落成文件，而 Tauri 版用了 localStorage
//!
//! 1.12.2 的偏好存在 WebView 的 `localStorage` 里，GPUI 没有 WebView，也没有
//! `localStorage`。沿用「同样的三态 + 同样的容错」并把载体换成配置目录下的
//! 一个小 JSON，是唯一能保证「重新打开后保留」的做法。
//!
//! ## 三态规则（与 `window-theme.ts` 逐条一致）
//!
//! | 输入 | 输出 |
//! |---|---|
//! | `system` / `light` / `dark`（大小写与首尾空白容错） | 对应三态 |
//! | 其他任何值 / 缺失 / 空串 / 非字符串 | `system`（跟随系统） |

use std::path::{Path, PathBuf};

/// 主题偏好文件名（与 `settings.json` 同目录，但**不是**配置 schema 的一部分）。
pub const THEME_FILE_NAME: &str = "settings-ui.json";

/// 用户可选的三态。`System` = 跟随 Windows 应用颜色模式（默认）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl WindowThemeChoice {
    /// 落盘/IPC 用的稳定字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            WindowThemeChoice::System => "system",
            WindowThemeChoice::Light => "light",
            WindowThemeChoice::Dark => "dark",
        }
    }

    /// 把存储里的原始字符串归一成三态。任何不认识的值回落 `system`：
    /// 用户没表达过偏好，就按系统走 —— 比「记住一个坏值导致每次打开都怪怪的」安全。
    pub fn parse(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return WindowThemeChoice::System;
        };
        match raw.trim().to_lowercase().as_str() {
            "light" => WindowThemeChoice::Light,
            "dark" => WindowThemeChoice::Dark,
            _ => WindowThemeChoice::System,
        }
    }

    /// 偏好 + 系统状态 -> 真正要应用的两种外观之一。
    pub fn resolve(self, prefers_light: bool) -> ResolvedWindowTheme {
        match self {
            WindowThemeChoice::Light => ResolvedWindowTheme::Light,
            WindowThemeChoice::Dark => ResolvedWindowTheme::Dark,
            // 系统没有提供偏好时回落深色：它是正式版原有主题，至少不会让界面不可读。
            WindowThemeChoice::System => {
                if prefers_light {
                    ResolvedWindowTheme::Light
                } else {
                    ResolvedWindowTheme::Dark
                }
            }
        }
    }
}

/// 解析后真正生效的两种外观。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedWindowTheme {
    Light,
    Dark,
}

impl ResolvedWindowTheme {
    pub fn as_str(self) -> &'static str {
        match self {
            ResolvedWindowTheme::Light => "light",
            ResolvedWindowTheme::Dark => "dark",
        }
    }
}

/// 主题偏好文件路径。
pub fn theme_path(config_dir: &Path) -> PathBuf {
    config_dir.join(THEME_FILE_NAME)
}

/// 读偏好。**任何读取或解析失败都回落 `system`** —— 主题存不下来不该让设置页打不开。
pub fn read_window_theme(config_dir: &Path) -> WindowThemeChoice {
    let Ok(text) = std::fs::read_to_string(theme_path(config_dir)) else {
        return WindowThemeChoice::System;
    };
    let Ok(raw) = serde_json::from_str::<serde_json::Value>(&text) else {
        return WindowThemeChoice::System;
    };
    WindowThemeChoice::parse(raw.get("windowTheme").and_then(|v| v.as_str()))
}

/// 写偏好。返回是否真的写进去了（失败不抛）；界面本身不该因为它失败而卡住 ——
/// 本次会话里主题已经立刻生效，重开窗口退回系统值是可接受的降级。
pub fn write_window_theme(config_dir: &Path, choice: WindowThemeChoice) -> bool {
    let path = theme_path(config_dir);
    let mut root = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    root.insert(
        "windowTheme".to_string(),
        serde_json::Value::String(choice.as_str().to_string()),
    );
    let value = serde_json::Value::Object(root);
    let text = match serde_json::to_string_pretty(&value) {
        Ok(t) => t,
        Err(_) => return false,
    };
    super::io::write_bytes_atomic(&path, text.as_bytes()).is_ok()
}
