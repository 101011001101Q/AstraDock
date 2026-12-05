//! F13c 的保存状态与底部操作：唯一判定处。
//!
//! 规格 v1.26 把保存状态、配置位置和只读/失败原因放到左侧导航底部，
//! 右下只保留悬浮的「恢复当前屏默认」「保存」。界面只负责布局；**状态
//! 优先级与按钮可用性在这里判定**，这样五种状态（保存中/失败/待保存/成功/
//! 只读）都能在没有窗口的单测里逐条钉住，而不是靠肉眼比对几十毫秒的瞬间。

/// 状态文字的语气（对应主题的表面色）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FooterTone {
    Accent,
    Danger,
    Muted,
}

/// 左侧底部与右下按钮共用的一次判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FooterStatus {
    pub label: String,
    pub tone: FooterTone,
    /// 配置位置的**完整**文本；界面按窄栏折行，不做截断。
    pub location: String,
    pub read_only: Option<String>,
    /// 有未保存修改（含未登记热键）时，左侧显示「放弃修改」。
    pub discard_visible: bool,
    pub save_enabled: bool,
    pub reset_enabled: bool,
}

/// 判定输入。字段与 `SettingsSession` 的只读面一一对应。
#[derive(Debug, Clone, Copy)]
pub struct FooterInput<'a> {
    pub saving: bool,
    pub last_error: Option<&'a str>,
    pub ui_error: Option<&'a str>,
    pub dirty: bool,
    pub hotkey_dirty: bool,
    pub last_saved_location: Option<&'a str>,
    pub config_location: &'a str,
    pub read_only_reason: Option<&'a str>,
}

/// 按固定优先级给出状态与按钮可用性。
///
/// 优先级沿用 v1.11 起的页脚语义：保存中 > 保存失败 > 本次操作失败 >
/// 待保存 > 已保存。失败必须盖过「待保存」，否则磁盘上的内容与界面
/// 不一致时，用户会把它读成正常的未保存状态而不会重试。
pub fn status(input: FooterInput<'_>) -> FooterStatus {
    let (label, tone) = if input.saving {
        ("保存中…".to_string(), FooterTone::Accent)
    } else if let Some(error) = input.last_error {
        (format!("保存失败：{error}"), FooterTone::Danger)
    } else if let Some(error) = input.ui_error {
        (format!("操作未生效：{error}"), FooterTone::Danger)
    } else if input.dirty {
        ("有未保存的修改".to_string(), FooterTone::Accent)
    } else if input.hotkey_dirty {
        ("热键修改尚未登记".to_string(), FooterTone::Accent)
    } else if let Some(location) = input.last_saved_location {
        (format!("已保存到 {location}"), FooterTone::Accent)
    } else {
        ("所有修改已同步".to_string(), FooterTone::Muted)
    };
    let read_only = input.read_only_reason.map(str::to_string);
    let enabled = read_only.is_none();
    FooterStatus {
        label,
        tone,
        location: input.config_location.to_string(),
        read_only,
        discard_visible: input.dirty || input.hotkey_dirty,
        save_enabled: enabled,
        reset_enabled: enabled,
    }
}
