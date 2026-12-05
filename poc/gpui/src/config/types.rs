//! schema 4 配置数据模型（单一 Rust 配置所有者）。
//!
//! 序列化形状与 Tauri 1.12.2 的 poc/src-tauri/src/shortcut/{settings,model}.rs
//! 逐字段一致：用户的 settings.json 由旧版写出、新版读取（以及反过来升级时
//! 由旧版读取）。任何字段名、判别值、可空性的差异都会让配置静默丢失 ——
//! 不报错，只是读不出来。因此这里的 serde 属性是对照抄写，不是按语义重新设计。
//!
//! ## 未知字段在各层都要保留
//!
//! | 层 | 载体 |
//! |---|---|
//! | 根 | Settings::unknown —— 未来版本的根字段（如 theme）降级往返不能丢 |
//! | 每屏 | MonitorProfile::unknown —— 屏专属字段不能因降级被挪到根上 |
//! | 每条绑定 | SlotBinding::unknown —— 绑定级新字段（如 groupIcon） |
//! | 每个成员 | ProgramMember::unknown —— 成员级启动载荷扩展 |
//! | groupIcon 对象内部 | GroupIcon 变体的 unknown |
//! | 一条文字外观 | SlotAppearance::unknown |
//!
//! Layout 刻意没有 unknown（与 Tauri 一致）：dockStyle 这类字段一旦没被声明
//! 就会被 serde 忽略、写回时消失。所以新样式字段必须显式声明。
//!
//! ## 三种容错等级，不可统一
//!
//! | 数据 | 坏值后果 | 策略 |
//! |---|---|---|
//! | programs（启动真源） | 少启动一个程序 | fail-closed：整份配置降级 |
//! | slotAppearance | 一个槽显示不对 | 宽松：丢坏条目，留好的 |
//! | groupIcon | 中心图标画错 | 宽松 + 保留原值写回 |

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 当前 schema 版本。加字段不用加版本；改字段语义或删字段必须加。
pub const SCHEMA_VERSION: u32 = 4;

/// 默认槽位数（spec F17）。
pub const DEFAULT_SLOT_COUNT: u32 = 12;

/// 槽位数量上限（spec v1.15 F17：总计最多 20）。
///
/// 这是硬上限：iconOrder 的合法名字集合、导入校验与 TS 侧
/// icon-order.ts::SLOT_ID_MAX 都锁在 1..=20。收紧上限时不得静默裁掉
/// 第 21 条及之后的绑定（spec F18a），见 config::normalize_profile_slots。
pub const MAX_SLOT_COUNT: u32 = 20;

/// 组内成员上限（F25「每组 1-20 项」）。与 MAX_SLOT_COUNT 是两条独立的轴。
pub const MAX_PROGRAMS_PER_GROUP: usize = 20;

/// 槽位身份空间上限（i1..i99）。不是当前槽位上限 20：旧配置里
/// i21..i99 是真实写盘过的身份，超限数据要保留待裁定。
const SLOT_ID_SPACE: u32 = 99;

/// skip_serializing_if 用的判定：false 不写键（= 没配过）。
fn is_false(value: &bool) -> bool {
    !*value
}

fn default_slot_count_u32() -> u32 {
    DEFAULT_SLOT_COUNT
}

fn clamp01(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    v.clamp(0.0, 1.0)
}

/* ==========================================================================
 * 标识符与规范化
 * ========================================================================== */

/// anchorSlotId / iconOrder / slotAppearance 键是不是合法槽位身份。
///
/// 与 TS icon-order.ts::isSlotId 同一张表：i0 / i01 / i100 / I1 都不认 ——
/// 槽位名是落盘身份的一部分，放宽只会让同一份配置在两端得到两个槽位。
pub fn is_slot_id(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('i') else {
        return false;
    };
    if rest.is_empty() || rest.len() > 2 || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if rest.len() == 2 && rest.starts_with('0') {
        return false;
    }
    matches!(rest.parse::<u32>(), Ok(1..=SLOT_ID_SPACE))
}

/// 身份是否落在当前槽位上限内（归一化/裁定用，与 is_slot_id 分开）。
pub fn is_slot_id_in_cap(name: &str) -> bool {
    is_slot_id(name)
        && name
            .strip_prefix('i')
            .and_then(|rest| rest.parse::<u32>().ok())
            .is_some_and(|n| n <= MAX_SLOT_COUNT)
}

/// 槽位身份 → 0 基下标；形状不对返回 None。
pub fn slot_index_of_id(name: &str) -> Option<u32> {
    if !is_slot_id(name) {
        return None;
    }
    name[1..].parse::<u32>().ok().map(|n| n - 1)
}

/// 偏移比例归一：[0,1) 之外一律回 0（不夹）。
pub fn normalize_offset_fraction(raw: f64) -> f64 {
    if !raw.is_finite() || !(0.0..1.0).contains(&raw) {
        return 0.0;
    }
    raw
}

/// 任意字符串 → canonical #RRGGBBAA；不认识返回 None。
///
/// 只收 6/8 位 HEX：rgb() 之类属于设置页输入语法，落盘只保留一种形状。
/// 与 TS slot-appearance.ts::canonicalRgba 逐字节一致。
pub fn canonical_rgba(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#')?;
    if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let rgb = hex[..6].to_ascii_uppercase();
    let alpha = if hex.len() == 8 {
        hex[6..].to_ascii_uppercase()
    } else {
        "FF".to_string()
    };
    Some(format!("#{rgb}{alpha}"))
}

/// 源路径归一，供身份派生使用：trim + 反斜杠归一。不转小写。
fn normalize_identity_path(raw: &str) -> String {
    raw.trim().replace('/', "\\")
}

/// 源路径 → 稳定成员身份（FNV-1a 32 位，与 TS syntheticMemberId 同一算法）。
///
/// 必须确定性：同一份配置在不同窗口/进程里要得到同一个 memberId。
pub fn synthetic_member_id(source: &str) -> String {
    let normalized = normalize_identity_path(source);
    let mut h: u32 = 0x811c9dc5;
    for b in normalized.chars() {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    format!("m{h:08x}")
}
/* ==========================================================================
 * 槽位外观 / 滚动 / 声音 / 快捷唤出
 * ========================================================================== */

/// 一条槽位文字外观（schema 3 / F21）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotAppearance {
    pub kind: String,
    pub text: String,
    pub foreground: String,
    pub background: String,
    #[serde(flatten, default)]
    pub unknown: serde_json::Map<String, serde_json::Value>,
}

/// 解析一条外观。任何不合规返回 None（不抛、不修正）。
pub fn parse_slot_appearance(raw: &serde_json::Value) -> Option<SlotAppearance> {
    if raw.get("kind").and_then(|v| v.as_str()) != Some("text") {
        return None;
    }
    let text = raw.get("text").and_then(|v| v.as_str())?.trim();
    if text.is_empty() {
        return None;
    }
    let foreground = canonical_rgba(raw.get("foreground").and_then(|v| v.as_str())?)?;
    let background = canonical_rgba(raw.get("background").and_then(|v| v.as_str())?)?;
    let unknown = raw
        .as_object()
        .map(|obj| {
            obj.iter()
                .filter(|(key, _)| {
                    !matches!(
                        key.as_str(),
                        "kind" | "text" | "foreground" | "background"
                    )
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default();
    Some(SlotAppearance {
        kind: "text".to_string(),
        text: text.to_string(),
        foreground,
        background,
        unknown,
    })
}

/// 解析整个外观映射。非对象 = 空映射（当没配）。
pub fn parse_slot_appearance_map(raw: &serde_json::Value) -> BTreeMap<String, SlotAppearance> {
    let mut out = BTreeMap::new();
    let Some(obj) = raw.as_object() else {
        return out;
    };
    for (key, value) in obj {
        if !is_slot_id(key) {
            continue;
        }
        if let Some(parsed) = parse_slot_appearance(value) {
            out.insert(key.clone(), parsed);
        }
    }
    out
}

/// 本屏滚动视口（schema 3 / F20）。锚点存槽位身份而不是下标。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScrollState {
    pub anchor_slot_id: String,
    pub offset_fraction: f64,
}

/// 从 JSON 值解析滚动状态。纯函数。
pub fn parse_scroll(raw: Option<&serde_json::Value>) -> Option<ScrollState> {
    let v = raw?;
    let anchor = v.get("anchorSlotId").and_then(|a| a.as_str())?;
    if !is_slot_id(anchor) {
        return None;
    }
    let fraction = v.get("offsetFraction")?.as_f64()?;
    Some(ScrollState {
        anchor_slot_id: anchor.to_string(),
        offset_fraction: normalize_offset_fraction(fraction),
    })
}

/// 点击音效（本地合成）。旧文件缺这个可选字段。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SoundSettings {
    pub enabled: bool,
    pub volume: f64,
    pub name: String,
}

impl Default for SoundSettings {
    /// 缺省 = 关闭、音量 50、声音名 bright（spec F11：默认关闭）。
    /// 显式实现而不是 derive：`name` 的缺省不是空串，写在这里有产品含义可注。
    fn default() -> Self {
        Self {
            enabled: false,
            volume: 50.0,
            name: "bright".to_string(),
        }
    }
}

/// 声音名只认 bright / soft / deep，其余回 bright（不降级整份配置）。
pub fn parse_sound(raw: &serde_json::Value) -> Option<SoundSettings> {
    // 非对象 = 不认识：当没配（None），而不是补一份默认值 ——
    // 两者的落盘形状不同，混用会让「从没配过」的文件里多出一行。
    if !raw.is_object() {
        return None;
    }
    let volume = raw
        .get("volume")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite())
        .unwrap_or(50.0)
        .clamp(0.0, 100.0);
    let name = match raw.get("name").and_then(|v| v.as_str()) {
        Some("soft") => "soft",
        Some("deep") => "deep",
        _ => "bright",
    };
    Some(SoundSettings {
        enabled: raw.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false),
        volume,
        name: name.to_string(),
    })
}

/// 全局快捷唤出配置（v4 / F27）。只有配置形态，没有热键登记状态：
/// 把“已登记”写进文件会让配置声称某热键已生效，而重启后它并没被注册。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickSummonSettings {
    pub enabled: bool,
    pub shortcut: Option<String>,
}

impl Default for QuickSummonSettings {
    /// 缺省 = 关闭且无热键（F27：初始关闭且无热键）。
    #[allow(clippy::derivable_impls)]
    fn default() -> Self {
        Self {
            enabled: false,
            shortcut: None,
        }
    }
}

/// quickSummon 的值解析：坏形状回 None（= 没配），不降级整份配置。
pub fn parse_quick_summon(raw: &serde_json::Value) -> Option<QuickSummonSettings> {
    if raw.is_null() || !raw.is_object() {
        return None;
    }
    let shortcut = raw
        .get("shortcut")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some(QuickSummonSettings {
        enabled: raw.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false),
        shortcut,
    })
}
/* ==========================================================================
 * 显示器目标 / 桌面层级 / 布局锚点
 * ========================================================================== */

/// dock 位置锚点，归一化到 [0,1]。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Anchor {
    pub x: f64,
    pub y: f64,
}

impl Default for Anchor {
    fn default() -> Self {
        Self { x: 0.5, y: 1.0 }
    }
}

impl Anchor {
    pub fn from_position_percent(x: f64, y: f64) -> Self {
        Self { x: x / 100.0, y: 1.0 - y / 100.0 }.clamped()
    }

    pub fn position_percent(self) -> (f64, f64) {
        (self.x * 100.0, (1.0 - self.y) * 100.0)
    }

    /// 夹到 [0,1]。必须在加载时做：超出范围的锚点会把窗口摆到桌面外。
    pub fn clamped(self) -> Self {
        Self {
            x: clamp01(self.x),
            y: clamp01(self.y),
        }
    }
}

/// 目标显示器（旧字段，v2 起由 MonitorProfile::id 表达）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorTarget {
    Primary,
    Fixed { id: String },
}

impl MonitorTarget {
    pub fn as_target_string(&self) -> String {
        match self {
            MonitorTarget::Primary => "primary".to_string(),
            MonitorTarget::Fixed { id } => format!("fixed:{id}"),
        }
    }
}

/// 从 JSON 值解析目标显示器。纯函数。不认识 -> None（当没配），绝不 Err。
pub fn parse_monitor_target(raw: Option<&serde_json::Value>) -> Option<MonitorTarget> {
    let v = raw?;
    if v.is_null() {
        return None;
    }
    match v.get("mode").and_then(|m| m.as_str()).unwrap_or("") {
        "primary" | "Primary" | "PRIMARY" => Some(MonitorTarget::Primary),
        "fixed" | "Fixed" | "FIXED" => {
            let id = v.get("id").and_then(|i| i.as_str()).unwrap_or("").trim();
            if id.is_empty() {
                return None;
            }
            Some(MonitorTarget::Fixed {
                id: id.to_string(),
            })
        }
        _ => None,
    }
}

impl Serialize for MonitorTarget {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(Some(2))?;
        match self {
            MonitorTarget::Primary => m.serialize_entry("mode", "primary")?,
            MonitorTarget::Fixed { id } => {
                m.serialize_entry("mode", "fixed")?;
                m.serialize_entry("id", id)?;
            }
        }
        m.end()
    }
}

fn de_monitor_target<'de, D>(d: D) -> Result<Option<MonitorTarget>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(d)?;
    Ok(parse_monitor_target(raw.as_ref()))
}

/// 桌面层级（旧字段）。spec v1.25：GPUI 固定 aboveIcons，但兼容读取旧值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopLayer {
    AboveIcons,
    BelowIcons,
}

impl DesktopLayer {
    /// 落盘用的稳定字符串。不要改名 —— 已发布配置里是这个值。
    pub fn as_str(&self) -> &'static str {
        match self {
            DesktopLayer::AboveIcons => "aboveIcons",
            DesktopLayer::BelowIcons => "belowIcons",
        }
    }
}

impl Serialize for DesktopLayer {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

/// 解析桌面层级。大小写/短横线/下划线/空白容错；不认识 -> None，绝不 Err。
pub fn parse_desktop_layer(raw: Option<&serde_json::Value>) -> Option<DesktopLayer> {
    let v = raw?;
    let s = v.as_str()?.trim().to_lowercase();
    let norm: String = s
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' ' | '\t'))
        .collect();
    match norm.as_str() {
        "aboveicons" => Some(DesktopLayer::AboveIcons),
        "belowicons" => Some(DesktopLayer::BelowIcons),
        _ => None,
    }
}

fn de_desktop_layer<'de, D>(d: D) -> Result<Option<DesktopLayer>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(d)?;
    Ok(parse_desktop_layer(raw.as_ref()))
}

/// 解析样式名：original / orbit / eightway，其余（含拼错）-> None。
pub fn parse_dock_style(raw: Option<&serde_json::Value>) -> Option<String> {
    let v = raw?;
    let s = v.as_str()?.trim().to_lowercase();
    let norm: String = s
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' ' | '\t'))
        .collect();
    match norm.as_str() {
        "original" => Some("original".to_string()),
        "orbit" => Some("orbit".to_string()),
        "eightway" => Some("eightway".to_string()),
        _ => None,
    }
}

fn de_dock_style<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(d)?;
    Ok(parse_dock_style(raw.as_ref()))
}

fn de_cluster_anchor<'de, D>(d: D) -> Result<Option<Anchor>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(d)?;
    let Some(value) = raw else { return Ok(None) };
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    let x = obj.get("x").and_then(|v| v.as_f64()).unwrap_or(0.5);
    let y = obj.get("y").and_then(|v| v.as_f64()).unwrap_or(0.5);
    Ok(Some(Anchor {
        x: clamp01(x),
        y: clamp01(y),
    }))
}

fn de_icon_order<'de, D>(d: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(d)?;
    Ok(raw.as_array().map(|items| {
        let mut names: Vec<String> = Vec::new();
        for item in items {
            // 只装当前上限内的身份：超出 20 的槽位不参与显示顺序，
            // 但数据层身份（scroll 锚点、外观键）仍由 is_slot_id 保留。
            if let Some(name) = item.as_str() {
                if is_slot_id_in_cap(name) && !names.iter().any(|seen| seen == name) {
                    names.push(name.to_string());
                }
            }
        }
        names
    }))
}

/// 每屏布局。
///
/// ## 与 Tauri 基线的唯一一处刻意差异
///
/// 基线 `Layout` 没有 `unknown`，于是「布局级未知字段」会在每次保存时被 serde
/// 静默丢掉 —— `dockStyle` 就曾因此丢失（见基线对该字段的长注释）。这里加
/// `flatten`：已知字段的落盘形状与基线逐字节一致，未知键原样带回。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Layout {
    #[serde(default)]
    pub anchor: Anchor,
    #[serde(
        default,
        deserialize_with = "de_monitor_target",
        skip_serializing_if = "Option::is_none"
    )]
    pub monitor: Option<MonitorTarget>,
    #[serde(
        default,
        deserialize_with = "de_desktop_layer",
        skip_serializing_if = "Option::is_none"
    )]
    pub desktop_layer: Option<DesktopLayer>,
    #[serde(
        default,
        deserialize_with = "de_icon_order",
        skip_serializing_if = "Option::is_none"
    )]
    pub icon_order: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "de_dock_style",
        skip_serializing_if = "Option::is_none"
    )]
    pub dock_style: Option<String>,
    #[serde(
        default,
        deserialize_with = "de_cluster_anchor",
        skip_serializing_if = "Option::is_none"
    )]
    pub cluster_anchor: Option<Anchor>,
    /// 本版本不认识的布局字段，原样带回。
    #[serde(flatten, default)]
    pub unknown: serde_json::Map<String, serde_json::Value>,
}

impl Default for Layout {
    /// 显式实现而不是 derive：`anchor` 的缺省是 (0.5, 1.0)（原版 defaultPositionX=50），
    /// 其余五个可选字段的缺省 None 各自有「没配过就不写键」的含义。
    #[allow(clippy::derivable_impls)]
    fn default() -> Self {
        Self {
            anchor: Anchor::default(),
            monitor: None,
            desktop_layer: None,
            icon_order: None,
            dock_style: None,
            cluster_anchor: None,
            unknown: serde_json::Map::new(),
        }
    }
}
/* ==========================================================================
 * 启动目标与程序组
 * ========================================================================== */

/// 已解析的启动目标。JSON 形如 {"kind":"exe","target":"...","args":[]}
/// （字段名是 snake_case，与 TS model.ts::ResolvedTarget 一致）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AppKind {
    Exe {
        target: PathBuf,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: Option<PathBuf>,
    },
    Lnk {
        path: PathBuf,
        target: PathBuf,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: Option<PathBuf>,
        #[serde(default)]
        icon_location: Option<(PathBuf, i32)>,
    },
    AppsFolder {
        app_user_model_id: String,
    },
    Url {
        url: String,
    },
    Folder {
        path: PathBuf,
    },
}

impl AppKind {
    /// 目标“本体”的路径，用于存在性检查与缓存键。
    pub fn primary_path(&self) -> Option<&PathBuf> {
        match self {
            AppKind::Exe { target, .. } => Some(target),
            AppKind::Lnk { target, .. } => Some(target),
            AppKind::AppsFolder { .. } => None,
            AppKind::Url { .. } => None,
            AppKind::Folder { path } => Some(path),
        }
    }

    /// 序列化到 JSON 时的 kind 判别值。
    pub fn kind_str(&self) -> &'static str {
        match self {
            AppKind::Exe { .. } => "exe",
            AppKind::Lnk { .. } => "lnk",
            AppKind::AppsFolder { .. } => "appsFolder",
            AppKind::Url { .. } => "url",
            AppKind::Folder { .. } => "folder",
        }
    }

    /// 是否含有独立可用的启动数据。
    pub fn has_launch_data(&self) -> bool {
        match self {
            AppKind::Exe { target, .. } => !target.as_os_str().is_empty(),
            AppKind::Lnk { target, .. } => !target.as_os_str().is_empty(),
            AppKind::AppsFolder { app_user_model_id } => !app_user_model_id.is_empty(),
            AppKind::Url { url } => !url.is_empty(),
            AppKind::Folder { path } => !path.as_os_str().is_empty(),
        }
    }
}

/// “一份已解析目标是否可用”的唯一判定。绑定与成员共用，避免两处口径分叉。
pub fn parse_resolved_target_value(raw: &serde_json::Value) -> Option<AppKind> {
    // 可选元数据坏了不丢弃整条旧绑定
    if matches!(
        raw.get("kind").and_then(|v| v.as_str()),
        Some("exe" | "lnk")
    ) && (!raw
        .get("args")
        .is_some_and(|a| a.as_array().is_some_and(|items| items.iter().all(|v| v.is_string())))
        || !raw
            .get("cwd")
            .is_some_and(|v| v.is_null() || v.as_str().is_some_and(|s| !s.trim().is_empty())))
    {
        return None;
    }
    let target = serde_json::from_value::<AppKind>(raw.clone()).ok()?;
    let usable = match &target {
        AppKind::Exe { target, .. } => !target.as_os_str().is_empty(),
        AppKind::Lnk {
            path,
            target,
            icon_location,
            ..
        } => {
            !path.as_os_str().is_empty()
                && !target.as_os_str().is_empty()
                && icon_location
                    .as_ref()
                    .is_none_or(|(path, _)| !path.as_os_str().is_empty())
        }
        AppKind::Folder { path } => !path.as_os_str().is_empty(),
        AppKind::Url { url } => !url.trim().is_empty(),
        AppKind::AppsFolder { app_user_model_id } => !app_user_model_id.trim().is_empty(),
    };
    usable.then_some(target)
}

fn de_resolved_target<'de, D>(d: D) -> Result<Option<AppKind>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(d)?;
    Ok(parse_resolved_target_value(&raw))
}

/// 单/多程序模式（F25）。不认识的值按缺省（单程序）处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProgramMode {
    Single,
    Multiple,
}

impl Default for ProgramMode {
    /// 缺省 = 单程序（F25：旧绑定默认单程序）。
    #[allow(clippy::derivable_impls)]
    fn default() -> Self {
        ProgramMode::Single
    }
}

/// 程序组的一名成员。身份不取数组下标。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgramMember {
    pub member_id: String,
    pub name: String,
    pub source: String,
    #[serde(default = "default_member_kind")]
    pub kind: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_resolved_target"
    )]
    pub resolved_target: Option<AppKind>,
    #[serde(flatten, default)]
    pub unknown: serde_json::Map<String, serde_json::Value>,
}

fn default_member_kind() -> String {
    "exe".to_string()
}

impl Default for ProgramMember {
    fn default() -> Self {
        Self {
            member_id: String::new(),
            name: String::new(),
            source: String::new(),
            kind: default_member_kind(),
            resolved_target: None,
            unknown: serde_json::Map::new(),
        }
    }
}

/// 从 JSON 值解析成员列表。fail-closed：畸形就整组作废并报错，绝不裁剪。
pub fn parse_program_members(raw: &serde_json::Value) -> Result<Option<Vec<ProgramMember>>, String> {
    if raw.is_null() {
        return Ok(None);
    }
    let Some(value) = raw.as_array() else {
        return Err("programs 不是数组（应为成员列表）".to_string());
    };
    if value.is_empty() {
        return Err("programs 是空数组（程序组至少要 1 个成员）".to_string());
    }
    if value.len() > MAX_PROGRAMS_PER_GROUP {
        return Err(format!(
            "程序组最多 {MAX_PROGRAMS_PER_GROUP} 个成员（当前 {} 个）",
            value.len()
        ));
    }
    let mut out: Vec<ProgramMember> = Vec::new();
    for (i, item) in value.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(format!("第 {} 个成员不是对象", i + 1));
        };
        let member_id = obj
            .get("memberId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if member_id.is_empty() {
            return Err(format!("第 {} 个成员缺少 memberId", i + 1));
        }
        let source = obj
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if source.is_empty() {
            return Err(format!("第 {} 个成员（{member_id}）缺少 source", i + 1));
        }
        if out.iter().any(|m| m.member_id == member_id) {
            return Err(format!("组成员 id 重复：{member_id}"));
        }
        // 无嵌套（F25 明文）：成员里出现 programs / programMode 就是畸形，
        // 放进 unknown 原样写回等于承认它是合法形状。
        if obj.contains_key("programs") {
            return Err(format!(
                "第 {} 个成员（{member_id}）里嵌套了程序组（F25 不允许嵌套）",
                i + 1
            ));
        }
        if obj.contains_key("programMode") {
            return Err(format!(
                "第 {} 个成员（{member_id}）带了 programMode（模式是组属性，不是成员属性）",
                i + 1
            ));
        }
        let name = obj
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let kind = obj
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("exe")
            .to_string();
        // 可选字段与“写坏了”是两回事：缺键/null 合法；形状不对 -> 整组报错。
        let resolved_target = match obj.get("resolvedTarget") {
            None | Some(serde_json::Value::Null) => None,
            Some(raw_target) => match parse_resolved_target_value(raw_target) {
                Some(target) => Some(target),
                None => {
                    return Err(format!(
                        "第 {} 个成员（{member_id}）的 resolvedTarget 形状不合法",
                        i + 1
                    ))
                }
            },
        };
        let unknown = obj
            .iter()
            .filter(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "memberId" | "name" | "source" | "kind" | "resolvedTarget"
                )
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        out.push(ProgramMember {
            member_id: member_id.to_string(),
            name: if name.trim().is_empty() {
                Path::new(source)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(source)
                    .to_string()
            } else {
                name
            },
            source: source.to_string(),
            kind,
            resolved_target,
            unknown,
        });
    }
    Ok(Some(out))
}

/// 程序组中心图标的来源。落盘形状的判别字段是 mode（不是裸字符串）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum GroupIcon {
    Member {
        member_id: String,
        #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
        unknown: serde_json::Map<String, serde_json::Value>,
    },
    All {
        #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
        unknown: serde_json::Map<String, serde_json::Value>,
    },
}

fn extra_keys(
    obj: &serde_json::Map<String, serde_json::Value>,
    known: &[&str],
) -> serde_json::Map<String, serde_json::Value> {
    obj.iter()
        .filter(|(key, _)| !known.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// 解析 groupIcon。畸形值返回 None（= 没配过），绝不报错。
///
/// 与 parse_program_members 的 fail-closed 刻意相反：外观字段最坏结果是
/// “画成首成员图标”；升级成“整份配置只读”会让用户连改回去都做不到。
pub fn parse_group_icon(raw: &serde_json::Value) -> Option<GroupIcon> {
    let obj = raw.as_object()?;
    match obj.get("mode").and_then(|v| v.as_str()) {
        Some("all") => {
            // 带着 memberId 说明这份配置对“全部”的理解与本版本不同 -> 不认识。
            if obj.get("memberId").is_some() {
                return None;
            }
            Some(GroupIcon::All {
                unknown: extra_keys(obj, &["mode", "memberId"]),
            })
        }
        Some("member") => {
            let id = obj.get("memberId")?.as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            Some(GroupIcon::Member {
                member_id: id.to_string(),
                unknown: extra_keys(obj, &["mode", "memberId"]),
            })
        }
        _ => None,
    }
}

/// groupIcon 的完整表示：认得的选择 + 读不懂时的原值。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GroupIconField {
    pub known: Option<GroupIcon>,
    pub raw: Option<serde_json::Value>,
}

impl GroupIconField {
    pub fn is_empty(&self) -> bool {
        self.known.is_none() && self.raw.is_none()
    }

    pub fn known(icon: GroupIcon) -> Self {
        Self {
            known: Some(icon),
            raw: None,
        }
    }

    /// 从原始 JSON 值判定：读得懂就解析，读不懂就留原值。null = 没配过。
    pub fn from_value(raw: &serde_json::Value) -> Self {
        if raw.is_null() {
            return Self::default();
        }
        match parse_group_icon(raw) {
            Some(icon) => Self {
                known: Some(icon),
                raw: None,
            },
            None => Self {
                known: None,
                raw: Some(raw.clone()),
            },
        }
    }

    pub fn to_value(&self) -> Option<serde_json::Value> {
        match (&self.known, &self.raw) {
            (Some(icon), _) => serde_json::to_value(icon).ok(),
            (None, Some(raw)) => Some(raw.clone()),
            (None, None) => None,
        }
    }
}

impl<'de> Deserialize<'de> for GroupIconField {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        Ok(Self::from_value(&raw))
    }
}

impl Serialize for GroupIconField {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.to_value() {
            Some(value) => value.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }
}

/// 生效的组图标来源。不含“没配过”态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveGroupIcon<'a> {
    Primary,
    Member(&'a str),
    All,
}

/// 一个槽位绑定（落盘状态，只有用户意图；运行期字段不进配置）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SlotBinding {
    /// 稳定 id（由 id_for 生成）。不是槽位号。
    pub id: String,
    pub slot: u32,
    pub name: String,
    /// 来源路径 / AUMID / URL，用户当初选了什么。
    /// v4 起这是首成员的兼容投影，不是真源（真源是 programs）。
    pub source: String,
    /// exe / lnk / appsFolder / url / folder。存字符串而不是枚举：
    /// 不认识的 kind 保留原值、不报错、不删除。
    pub kind: String,
    #[serde(default)]
    pub user_icon_override: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_resolved_target"
    )]
    pub resolved_target: Option<AppKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_mode: Option<ProgramMode>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_program_members"
    )]
    pub programs: Option<Vec<ProgramMember>>,
    #[serde(default, skip_serializing_if = "GroupIconField::is_empty")]
    pub group_icon: GroupIconField,
    #[serde(flatten, default)]
    pub unknown: serde_json::Map<String, serde_json::Value>,
}

impl Default for SlotBinding {
    fn default() -> Self {
        Self {
            id: String::new(),
            slot: 0,
            name: String::new(),
            source: String::new(),
            kind: default_member_kind(),
            user_icon_override: None,
            resolved_target: None,
            program_mode: None,
            programs: None,
            group_icon: GroupIconField::default(),
            unknown: serde_json::Map::new(),
        }
    }
}

fn de_program_members<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<ProgramMember>>, D::Error> {
    let raw = serde_json::Value::deserialize(deserializer)?;
    parse_program_members(&raw).map_err(serde::de::Error::custom)
}

/* ==========================================================================
 * 每屏配置与根配置
 * ========================================================================== */

/// 超限标记（运行时判定，绝不落盘）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapExceededMarker {
    pub original_slot_count: u32,
    pub original_binding_count: u32,
    pub limit: u32,
}

impl CapExceededMarker {
    /// 跨 IPC 的 JSON 形状（camelCase）。
    pub fn to_ipc(&self) -> serde_json::Value {
        serde_json::json!({
            "originalSlotCount": self.original_slot_count,
            "originalBindingCount": self.original_binding_count,
            "limit": self.limit,
        })
    }
}

/// 载入边界检测到的**任意屏超限**事实（spec F18a）。
///
/// 与逐屏的 CapExceededMarker 不同：这里是整份配置级别的结论 ——
/// 「这份文件里有任何一块屏超出 20」，供载入提示与所有保存守卫使用。
/// 三个数字都来自磁盘上的真实内容，不夹取、不改写 —— 它们是用户裁定时唯一的参照。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapExceededInfo {
    pub original_slot_count: u32,
    pub original_binding_count: u32,
    pub limit: u32,
}

impl CapExceededInfo {
    /// 跨 IPC 的 JSON 形状（camelCase，与 TS 侧逐字段对应）。
    pub fn to_ipc(&self) -> serde_json::Value {
        serde_json::json!({
            "originalSlotCount": self.original_slot_count,
            "originalBindingCount": self.original_binding_count,
            "limit": self.limit,
        })
    }
}

/// 载入时最多报告多少条「非致命」问题；超出只追加一条汇总。
///
/// 有界的理由是可读性：一份被外部工具写坏的文件可能有几十条绑定全部畸形，
/// 逐条列出会把真正的第一条冲出屏幕外。
pub const MAX_GROUP_ICON_WARNINGS: usize = 5;


/// 「槽位被夹但绑定无损失」的原始事实。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapReducedSlots {
    pub original_slot_count: u32,
    pub limit: u32,
}

/// marker 的反序列化：总是 None（真值由 normalize 按内容重算）。
fn de_cap_marker_ignored<'de, D>(d: D) -> Result<Option<CapExceededMarker>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let _ = serde_json::Value::deserialize(d)?;
    Ok(None)
}

fn de_reduced_ignored<'de, D>(d: D) -> Result<Option<CapReducedSlots>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let _ = serde_json::Value::deserialize(d)?;
    Ok(None)
}

fn de_slot_count<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // 只做形状校验，不在这里夹取：夹取统一在 normalize_profile_slots，
    // 那里同时负责 marker / reduced 的判定（否则“原来的 40 个位置已收为 20”
    // 这句告知永远不会触发）。
    let raw = serde_json::Value::deserialize(deserializer)?;
    let n = raw.as_u64().unwrap_or(DEFAULT_SLOT_COUNT as u64) as u32;
    Ok(n)
}

/// 槽位数量归一：缺省/越界都回到合法区间。0 夹到 1（不是回 12）。
pub fn normalize_slot_count(raw: Option<u32>) -> u32 {
    match raw {
        None => DEFAULT_SLOT_COUNT,
        Some(n) => n.clamp(1, MAX_SLOT_COUNT),
    }
}

/// `sound` 的手写反序列化：坏形状回 `None`，**不降级整份配置**。
///
/// 与 Tauri 基线 `de_sound` 同一套防御策略：一个手改坏的全局字段不该让用户的
/// 全部绑定消失。派生版遇到 `{"sound": "loud"}` 会 `Err`，而解析入口对 `Err`
/// 的处理是「整份配置退回默认值」—— 那正是静默丢绑定的形状。
fn de_sound<'de, D>(d: D) -> Result<Option<SoundSettings>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(d)?;
    Ok(parse_sound(&raw))
}

/// `scroll` 的手写反序列化：坏形状当没滚过，**不降级整份配置**。
fn de_scroll<'de, D>(d: D) -> Result<Option<ScrollState>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(d)?;
    Ok(parse_scroll(Some(&raw)))
}

/// `slotAppearance` 的手写反序列化：逐条校验，坏条目只丢自己。
///
/// **不按当前 slotCount 过滤键**：槽位数可以调小再调大，把一条「i15 的文字」
/// 在调成 12 槽时丢掉，用户调回 15 槽时文字就永久没了。
fn de_slot_appearance<'de, D>(d: D) -> Result<BTreeMap<String, SlotAppearance>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(d)?;
    Ok(parse_slot_appearance_map(&raw))
}

/// 一台显示器的独立 Dock 配置（schema 2 核心结构）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MonitorProfile {
    /// 显示器稳定标识。空串 = 目标未知但保留（不借用别的屏几何、不猜）。
    pub id: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(
        default = "default_slot_count_u32",
        deserialize_with = "de_slot_count"
    )]
    pub slot_count: u32,
    #[serde(default)]
    pub shortcuts: Vec<SlotBinding>,
    #[serde(default)]
    pub layout: Layout,
    /// 视觉参数覆盖层。稀疏，只存用户改过的项。
    #[serde(default)]
    pub params: serde_json::Map<String, serde_json::Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_sound"
    )]
    pub sound: Option<SoundSettings>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_scroll"
    )]
    pub scroll: Option<ScrollState>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "de_slot_appearance"
    )]
    pub slot_appearance: BTreeMap<String, SlotAppearance>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub running_indicator_enabled: bool,
    #[serde(flatten, default)]
    pub unknown: serde_json::Map<String, serde_json::Value>,
    #[serde(default, deserialize_with = "de_cap_marker_ignored")]
    pub cap_exceeded_marker: Option<CapExceededMarker>,
    #[serde(default, deserialize_with = "de_reduced_ignored")]
    pub cap_reduced_slots: Option<CapReducedSlots>,
}

impl Default for MonitorProfile {
    fn default() -> Self {
        Self {
            id: String::new(),
            enabled: false,
            slot_count: DEFAULT_SLOT_COUNT,
            shortcuts: Vec::new(),
            layout: Layout::default(),
            params: serde_json::Map::new(),
            sound: None,
            scroll: None,
            slot_appearance: BTreeMap::new(),
            running_indicator_enabled: false,
            unknown: serde_json::Map::new(),
            cap_exceeded_marker: None,
            cap_reduced_slots: None,
        }
    }
}

impl MonitorProfile {
    pub fn set_standard_anchor(&mut self, anchor: Anchor) {
        let anchor = anchor.clamped();
        let (x, y) = anchor.position_percent();
        self.layout.anchor = anchor;
        self.params.insert("defaultPositionX".into(), serde_json::json!(x));
        self.params.insert("defaultPositionY".into(), serde_json::json!(y));
    }

    /// 把超限标记转成跨 IPC 的 JSON 值；None = 没超限。
    pub fn marker_to_ipc(&self) -> Option<serde_json::Value> {
        self.cap_exceeded_marker.as_ref().map(|m| m.to_ipc())
    }

    /// 槽位收拢告知的 IPC 形状（camelCase）。
    pub fn reduced_to_ipc(&self) -> Option<serde_json::Value> {
        self.cap_reduced_slots.as_ref().map(|r| {
            serde_json::json!({
                "originalSlotCount": r.original_slot_count,
                "limit": r.limit,
            })
        })
    }
}

/// L3 配置的根（schema 4）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub schema_version: u32,
    /// 每块显示器的独立配置。顺序即持久顺序，Rust 不重排它。
    #[serde(default)]
    pub monitors: Vec<MonitorProfile>,
    /// 全局快捷唤出配置。None = 缺省（关闭且无热键）。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_quick_summon"
    )]
    pub quick_summon: Option<QuickSummonSettings>,
    /// 保留所有本版本不认识的顶层字段（如未来版本的 theme）。
    #[serde(flatten, default)]
    pub unknown: serde_json::Map<String, serde_json::Value>,
}

fn de_quick_summon<'de, D>(d: D) -> Result<Option<QuickSummonSettings>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(d)?;
    Ok(parse_quick_summon(&raw))
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            monitors: Vec::new(),
            quick_summon: None,
            unknown: serde_json::Map::new(),
        }
    }
}

impl Settings {
    /// 按显示器 id 找配置。空 id 永不匹配（“目标未知”的保留项）。
    pub fn profile(&self, id: &str) -> Option<&MonitorProfile> {
        if id.is_empty() {
            return None;
        }
        self.monitors.iter().find(|m| m.id.eq_ignore_ascii_case(id))
    }

    pub fn profile_mut(&mut self, id: &str) -> Option<&mut MonitorProfile> {
        if id.is_empty() {
            return None;
        }
        self.monitors
            .iter_mut()
            .find(|m| m.id.eq_ignore_ascii_case(id))
    }

    /// 取出该屏配置，不存在则用默认值；不在内存里凭空创建持久项。
    pub fn profile_or_default(&self, id: &str) -> MonitorProfile {
        self.profile(id).cloned().unwrap_or_else(|| MonitorProfile {
            id: id.to_string(),
            ..MonitorProfile::default()
        })
    }
}
