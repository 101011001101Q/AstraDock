//! 参数表：现版设置的每个数值/开关参数在本窗口里的唯一描述。
//!
//! ## 为什么必须有一张表
//!
//! 设置窗口重设计（spec §2「GPUI 设置页可重新设计信息架构」）允许换导航与
//! 分组，但 **不允许改变参数含义、范围、步进与默认值**（spec §4「禁止静默改变
//! 字段含义、坐标单位、默认值」）。所以参数的范围、步进、默认值只能有一份：
//! 就是这里。界面渲染控件的范围、变更校验、恢复默认、预览采样全部读同一行。
//!
//! ## 可追溯性
//!
//! 每一行都对应 Tauri 1.12.2 `poc/src/settings/params.ts` 的同一 key。`label`
//! 沿用现版中文名（便于开发者逐项对照），`legacy_group` 记录现版分组，
//! 新分组只用于本窗口的导航（见 `ParamGroup`）。默认值来自
//! `poc/src/core/presets/user-current.json`（L3 用户实配）与 `params.ts` 中
//! 明确写出的扩展项默认值，**不在这里另造一套出厂值**。
//!
//! ## 三类归一，不可合并
//!
//! | 参数 | 坏值语义 | 依据 |
//! |---|---|---|
//! | 原版 29 项 + 遮罩 4 项 | 非数值/非布尔 → 回落该参数默认值 | 现版 `coerceParam` |
//! | `hoverSmoothness`（F15） | 非数值/非有限 → **30**；越界夹到 0–100 并取整 | spec F15 / `normalizeHoverSmoothness` |
//! | `enableShortcutDrop`（F16） | 缺省 → **开启**；其他非法值 → **关闭** | spec F16 / `normalizeEnableShortcutDrop` |
//!
//! 第三行的「缺省开启、坏值关闭」不是矛盾：前者是出厂意图，后者是
//! fail-closed 防御。写成 `raw != false` 会把坏配置吞成「用户开了拖入」。

use serde_json::{Map, Value};

/// 设置窗口页面（本窗口的新导航；不是现版分组）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Overview,
    Appearance,
    Behavior,
    Shortcuts,
    Advanced,
}

impl Page {
    pub const ALL: [Page; 5] = [
        Page::Overview,
        Page::Appearance,
        Page::Behavior,
        Page::Shortcuts,
        Page::Advanced,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Page::Overview => "概览",
            Page::Appearance => "外观",
            Page::Behavior => "行为",
            Page::Shortcuts => "快捷方式",
            Page::Advanced => "高级与关于",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Page::Overview => "当前编辑屏幕、槽位统计与常用快速设置",
            Page::Appearance => "Dock 的样式、参数与效果预览",
            Page::Behavior => "显隐、拖拽、停靠位置与运行状态提醒",
            Page::Shortcuts => "逐个槽位编辑绑定、名称与图标外观",
            Page::Advanced => "设置窗口主题、快捷唤出、配置管理与关于",
        }
    }
}

/// 参数所属的编辑页。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamPage {
    Appearance,
    Behavior,
    Advanced,
}

/// 外观页的六个参数页签（spec F13a 原文分组）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppearanceGroup {
    IconLayout,
    Transparency,
    Animation,
    Mask,
    DockColor,
    DragBar,
}

impl AppearanceGroup {
    pub const ALL: [AppearanceGroup; 6] = [
        AppearanceGroup::IconLayout,
        AppearanceGroup::Transparency,
        AppearanceGroup::Animation,
        AppearanceGroup::Mask,
        AppearanceGroup::DockColor,
        AppearanceGroup::DragBar,
    ];

    pub fn title(self) -> &'static str {
        match self {
            AppearanceGroup::IconLayout => "图标与布局",
            AppearanceGroup::Transparency => "透明度",
            AppearanceGroup::Animation => "动画",
            AppearanceGroup::Mask => "圆角遮罩",
            AppearanceGroup::DockColor => "Dock 底色",
            AppearanceGroup::DragBar => "拖拽条",
        }
    }
}

/// 行为页的分组（spec F13b 顺序：基本行为 → 拖拽 → 自动隐藏参数 → 停靠位置 →
/// 位置 → 自动布局判定 → 手动布局 → 运行状态提醒；桌面层级已由 spec v1.25
/// 移除，本窗口不再提供入口）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BehaviorGroup {
    Basic,
    Drag,
    AutoHide,
    Position,
    AutoLayout,
    ManualLayout,
    RunningIndicator,
}

impl BehaviorGroup {
    pub const ALL: [BehaviorGroup; 7] = [
        BehaviorGroup::Basic,
        BehaviorGroup::Drag,
        BehaviorGroup::AutoHide,
        BehaviorGroup::Position,
        BehaviorGroup::AutoLayout,
        BehaviorGroup::ManualLayout,
        BehaviorGroup::RunningIndicator,
    ];

    pub fn title(self) -> &'static str {
        match self {
            BehaviorGroup::Basic => "基本行为",
            BehaviorGroup::Drag => "拖拽",
            BehaviorGroup::AutoHide => "自动隐藏参数",
            BehaviorGroup::Position => "停靠位置",
            BehaviorGroup::AutoLayout => "自动布局判定",
            BehaviorGroup::ManualLayout => "手动布局",
            BehaviorGroup::RunningIndicator => "运行状态提醒",
        }
    }
}

/// 参数值类型。数值参数一律用 `f64` 承载，`integer` 标记是否要求整数。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamKind {
    Bool,
    Number {
        min: f64,
        max: f64,
        step: f64,
        integer: bool,
    },
}

impl ParamKind {
    pub fn is_bool(self) -> bool {
        matches!(self, ParamKind::Bool)
    }
}

/// 一条参数描述。
#[derive(Debug, Clone, Copy)]
pub struct ParamSpec {
    /// 落盘 key（`monitor.params` 的键，沿用现版 camelCase）。
    pub key: &'static str,
    /// 现版中文名（逐字沿用，便于对照）。
    pub label: &'static str,
    /// 现版分组名（`params.ts` 原文，仅用于追溯）。
    pub legacy_group: &'static str,
    pub page: ParamPage,
    pub appearance_group: Option<AppearanceGroup>,
    pub behavior_group: Option<BehaviorGroup>,
    pub kind: ParamKind,
    /// 出厂默认值。与 `user-current.json` / `params.ts` 一致。
    pub default: ParamValue,
    /// 界面上的一句话说明。空串 = 不显示说明。
    pub hint: &'static str,
}

/// 参数默认值。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamValue {
    Bool(bool),
    Number(f64),
}

impl ParamValue {
    pub fn as_bool(self) -> Option<bool> {
        match self {
            ParamValue::Bool(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_number(self) -> Option<f64> {
        match self {
            ParamValue::Number(v) => Some(v),
            _ => None,
        }
    }
}

const fn rbool(
    key: &'static str,
    label: &'static str,
    group: &'static str,
    page: ParamPage,
    ag: Option<AppearanceGroup>,
    bg: Option<BehaviorGroup>,
    default: bool,
    hint: &'static str,
) -> ParamSpec {
    ParamSpec {
        key,
        label,
        legacy_group: group,
        page,
        appearance_group: ag,
        behavior_group: bg,
        kind: ParamKind::Bool,
        default: ParamValue::Bool(default),
        hint,
    }
}

const fn rnum(
    key: &'static str,
    label: &'static str,
    group: &'static str,
    page: ParamPage,
    ag: Option<AppearanceGroup>,
    bg: Option<BehaviorGroup>,
    min: f64,
    max: f64,
    step: f64,
    default: f64,
    hint: &'static str,
) -> ParamSpec {
    ParamSpec {
        key,
        label,
        legacy_group: group,
        page,
        appearance_group: ag,
        behavior_group: bg,
        kind: ParamKind::Number {
            min,
            max,
            step,
            integer: false,
        },
        default: ParamValue::Number(default),
        hint,
    }
}

const fn rint(
    key: &'static str,
    label: &'static str,
    group: &'static str,
    page: ParamPage,
    ag: Option<AppearanceGroup>,
    bg: Option<BehaviorGroup>,
    min: f64,
    max: f64,
    step: f64,
    default: f64,
    hint: &'static str,
) -> ParamSpec {
    ParamSpec {
        key,
        label,
        legacy_group: group,
        page,
        appearance_group: ag,
        behavior_group: bg,
        kind: ParamKind::Number {
            min,
            max,
            step,
            integer: true,
        },
        default: ParamValue::Number(default),
        hint,
    }
}

/// 全部参数。顺序即界面渲染顺序：外观页按六个页签各一组，行为页按 F13b 顺序。
///
/// 每一行的默认值与 `poc/src/core/presets/user-current.json` 的
/// `params` / `mask` 字段逐项对应；扩展项默认值见 F15/F16 与
/// `poc/src/settings/params.ts`。
pub static PARAMS: &[ParamSpec] = &[
    // ---- 外观：图标与布局 ----
    rnum(
        "overallScale",
        "整体大小缩放",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::IconLayout),
        None,
        0.2,
        2.5,
        0.05,
        1.0,
        "",
    ),
    rnum(
        "baseSize",
        "图标基础大小",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::IconLayout),
        None,
        0.1,
        2.0,
        0.01,
        0.6,
        "",
    ),
    rnum(
        "hoverSize",
        "图标悬停大小",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::IconLayout),
        None,
        0.1,
        3.0,
        0.01,
        0.7,
        "",
    ),
    rnum(
        "baseSpacing",
        "图标基础间距",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::IconLayout),
        None,
        50.0,
        300.0,
        1.0,
        110.0,
        "",
    ),
    rnum(
        "hoverPushAmount",
        "悬停时推开距离",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::IconLayout),
        None,
        0.0,
        100.0,
        1.0,
        20.0,
        "",
    ),
    rnum(
        "alphaEffectFalloff",
        "透明度影响范围",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::IconLayout),
        None,
        1.0,
        8.0,
        1.0,
        4.0,
        "影响邻近图标受透明度衰减的范围",
    ),
    // ---- 外观：透明度 ----
    rnum(
        "basealpha",
        "图标基础透明度",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::Transparency),
        None,
        0.0,
        1.0,
        0.01,
        0.32,
        "",
    ),
    rnum(
        "hoveralpha",
        "图标悬停透明度",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::Transparency),
        None,
        0.0,
        1.0,
        0.01,
        1.0,
        "",
    ),
    // ---- 外观：动画 ----
    rnum(
        "animSpeed",
        "动画速度",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::Animation),
        None,
        1.0,
        30.0,
        0.1,
        12.0,
        "",
    ),
    rnum(
        "dockOpacitySpeed",
        "Dock 透明度渐变速度",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::Animation),
        None,
        0.5,
        20.0,
        0.1,
        7.0,
        "",
    ),
    rnum(
        "clickAnimScale",
        "点击动画缩放倍数",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::Animation),
        None,
        1.0,
        2.0,
        0.05,
        1.4,
        "",
    ),
    rnum(
        "clickAnimDuration",
        "点击动画时长 (秒)",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::Animation),
        None,
        0.05,
        0.5,
        0.01,
        0.15,
        "",
    ),
    rint(
        "hoverSmoothness",
        "悬停过渡平滑度",
        "应用扩展",
        ParamPage::Appearance,
        Some(AppearanceGroup::Animation),
        None,
        0.0,
        100.0,
        1.0,
        30.0,
        "0 直接到位，50 保持原版曲线，100 时间常数加倍；缺省 30",
    ),
    // ---- 外观：圆角遮罩 ----
    rbool(
        "roundedMask",
        "启用圆角遮罩",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::Mask),
        None,
        true,
        "",
    ),
    rnum(
        "cornerRadius",
        "圆角大小",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::Mask),
        None,
        0.0,
        1.0,
        0.05,
        0.5,
        "0 为直角，1 为正圆。作用于已绑定的图片或文字图标，空槽保留数字圆环。",
    ),
    rnum(
        "maskSize",
        "遮罩大小",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::Mask),
        None,
        0.5,
        1.0,
        0.01,
        0.9,
        "",
    ),
    rnum(
        "edgeSoftness",
        "边缘柔化",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::Mask),
        None,
        0.0,
        1.0,
        0.01,
        0.03,
        "",
    ),
    // ---- 外观：Dock 底色 ----
    rnum(
        "baseOpacity",
        "底色透明度",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::DockColor),
        None,
        0.0,
        1.0,
        0.01,
        0.0,
        "",
    ),
    // ---- 外观：拖拽条 ----
    rnum(
        "dragBarOffset",
        "拖拽条与 Dock 距离",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::DragBar),
        None,
        0.0,
        150.0,
        1.0,
        20.0,
        "0 表示与实际图标可见轮廓相切",
    ),
    rnum(
        "dragBarFadeSpeed",
        "拖拽条淡入淡出速度",
        "外观",
        ParamPage::Appearance,
        Some(AppearanceGroup::DragBar),
        None,
        1.0,
        20.0,
        0.1,
        8.0,
        "",
    ),
    // ---- 行为：基本行为 ----
    rbool(
        "enableDock",
        "显示本屏 Dock",
        "基本",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::Basic),
        true,
        "",
    ),
    rbool(
        "autoHideDock",
        "自动隐藏任务栏",
        "基本",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::Basic),
        false,
        "",
    ),
    rbool(
        "enableDragSwap",
        "启用图标拖拽排序",
        "基本",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::Basic),
        true,
        "",
    ),
    rbool(
        "enableDockDrag",
        "启用整体位置拖拽",
        "基本",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::Basic),
        false,
        "",
    ),
    // ---- 行为：拖拽 ----
    rbool(
        "enableShortcutDrop",
        "允许外部拖入快捷方式",
        "应用扩展",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::Drag),
        true,
        "缺省开启；显式关闭后保留",
    ),
    // ---- 行为：自动隐藏参数 ----
    rnum(
        "revealDistance",
        "自动隐藏: 出现距离",
        "基本",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::AutoHide),
        20.0,
        500.0,
        1.0,
        60.0,
        "",
    ),
    rint(
        "triggerPaddingX",
        "触发区水平留白",
        "应用扩展",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::AutoHide),
        0.0,
        200.0,
        1.0,
        16.0,
        "逻辑像素，0 贴合包围框",
    ),
    rint(
        "triggerPaddingY",
        "触发区垂直留白",
        "应用扩展",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::AutoHide),
        0.0,
        200.0,
        1.0,
        16.0,
        "逻辑像素，0 贴合包围框",
    ),
    // ---- 行为：停靠位置（九宫格 + 水平/垂直精调） ----
    rnum(
        "defaultPositionX",
        "默认水平位置 (%)",
        "基本",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::Position),
        0.0,
        100.0,
        1.0,
        50.0,
        "",
    ),
    rnum(
        "defaultPositionY",
        "默认垂直位置 (%)",
        "基本",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::Position),
        0.0,
        100.0,
        1.0,
        12.0,
        "",
    ),
    // ---- 行为：自动布局判定 ----
    rbool(
        "autoLayout",
        "自动布局模式",
        "基本",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::AutoLayout),
        true,
        "",
    ),
    rnum(
        "verticalZoneWidth",
        "自动布局: 纵向分布区域宽度 (%)",
        "基本",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::AutoLayout),
        5.0,
        50.0,
        1.0,
        35.0,
        "",
    ),
    rnum(
        "horizontalSplitLine",
        "自动布局: 横向分布上下分割线 (%)",
        "基本",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::AutoLayout),
        10.0,
        90.0,
        1.0,
        50.0,
        "",
    ),
    // ---- 行为：手动布局 ----
    rint(
        "layoutMode",
        "手动布局方向（1=横向 2=纵向）",
        "基本",
        ParamPage::Behavior,
        None,
        Some(BehaviorGroup::ManualLayout),
        1.0,
        2.0,
        1.0,
        1.0,
        "",
    ),
    // ---- 调试（高级与关于页） ----
    rbool(
        "enableDebug",
        "启用调试日志",
        "基本",
        ParamPage::Advanced,
        None,
        None,
        false,
        "写入 params.enableDebug；运行期是否输出由 Dock 读取同一键",
    ),
];

/// 按 key 查参数。
pub fn spec(key: &str) -> Option<&'static ParamSpec> {
    PARAMS.iter().find(|p| p.key == key)
}

/// 外观页某组里的参数（按表内顺序）。
pub fn appearance_group(group: AppearanceGroup) -> impl Iterator<Item = &'static ParamSpec> {
    PARAMS
        .iter()
        .filter(move |p| p.page == ParamPage::Appearance && p.appearance_group == Some(group))
}

/// 行为页某组里的参数（按表内顺序）。
pub fn behavior_group(group: BehaviorGroup) -> impl Iterator<Item = &'static ParamSpec> {
    PARAMS
        .iter()
        .filter(move |p| p.page == ParamPage::Behavior && p.behavior_group == Some(group))
}

/* ==========================================================================
 * 归一化
 * ========================================================================== */

/// 原版参数的布尔归一：只有真正的布尔算数，其余回落默认值。
pub fn coerce_original_bool(raw: Option<&Value>, default: bool) -> bool {
    match raw {
        Some(Value::Bool(v)) => *v,
        _ => default,
    }
}

/// 原版参数的数值归一：非数值/非有限回落默认值，越界夹到区间，整数项取整。
pub fn coerce_original_number(raw: Option<&Value>, spec: &ParamSpec) -> f64 {
    let ParamKind::Number {
        min,
        max,
        step,
        integer,
    } = spec.kind
    else {
        return spec.default.as_number().unwrap_or(0.0);
    };
    let Some(value) = raw.and_then(|v| v.as_f64()) else {
        return spec.default.as_number().unwrap_or(0.0);
    };
    if !value.is_finite() {
        return spec.default.as_number().unwrap_or(0.0);
    }
    let clamped = value.clamp(min, max);
    if integer {
        return clamped.round();
    }
    if step <= 0.0 {
        return clamped;
    }
    // 步进对齐：避免滑杆产生 0.30000000000000004 这类尾数写进配置。
    let steps = ((clamped - min) / step).round();
    let aligned = min + steps * step;
    (aligned.clamp(min, max) * 1e6).round() / 1e6
}

/// F15：悬停过渡平滑度。**坏值按 30，不按 0**；越界夹到 0–100 并取整。
///
/// 与 `poc/src/core/params.ts::normalizeHoverSmoothness` 逐条一致：
/// 非数值、NaN、±Infinity 一律回落默认 30（不夹端点 —— 无穷大是写坏了，
/// 不是「想要最柔和」）。
pub const HOVER_SMOOTHNESS_DEFAULT: f64 = 30.0;
pub const HOVER_SMOOTHNESS_MIN: f64 = 0.0;
pub const HOVER_SMOOTHNESS_MAX: f64 = 100.0;
pub const HOVER_SMOOTHNESS_REFERENCE: f64 = 50.0;

pub fn normalize_hover_smoothness(raw: Option<&Value>) -> f64 {
    let Some(value) = raw.and_then(|v| v.as_f64()) else {
        return HOVER_SMOOTHNESS_DEFAULT;
    };
    if !value.is_finite() {
        return HOVER_SMOOTHNESS_DEFAULT;
    }
    value
        .clamp(HOVER_SMOOTHNESS_MIN, HOVER_SMOOTHNESS_MAX)
        .round()
}

/// F16：外部拖入开关。缺省（键不存在）→ 开启；显式布尔原样；其他非法值 → 关闭。
pub const ENABLE_SHORTCUT_DROP_DEFAULT: bool = true;

pub fn normalize_enable_shortcut_drop(raw: Option<&Value>) -> bool {
    match raw {
        Some(Value::Bool(v)) => *v,
        None => ENABLE_SHORTCUT_DROP_DEFAULT,
        _ => false,
    }
}

/// 读取任意参数在该屏上的生效值。
pub fn effective_bool(params: &Map<String, Value>, key: &str) -> bool {
    match key {
        "enableShortcutDrop" => normalize_enable_shortcut_drop(params.get(key)),
        _ => {
            let default = spec(key).and_then(|s| s.default.as_bool()).unwrap_or(false);
            coerce_original_bool(params.get(key), default)
        }
    }
}

/// 读取任意数值参数在该屏上的生效值。
pub fn effective_number(params: &Map<String, Value>, key: &str) -> f64 {
    match key {
        "hoverSmoothness" => normalize_hover_smoothness(params.get(key)),
        _ => match spec(key) {
            Some(s) => coerce_original_number(params.get(key), s),
            None => 0.0,
        },
    }
}

pub fn profile_number(profile: &crate::config::MonitorProfile, key: &str) -> f64 {
    match key {
        // Legacy settings store radius as a fraction of the icon side. The
        // slider measures the fraction of the maximum radius instead.
        "cornerRadius" => effective_number(&profile.params, key).clamp(0.0, 0.5) * 2.0,
        "defaultPositionX" => profile.layout.anchor.position_percent().0,
        "defaultPositionY" => profile.layout.anchor.position_percent().1,
        _ => effective_number(&profile.params, key),
    }
}

/// 写入前的值校验：返回落盘用的 JSON 值或一句可定位的错误。
pub fn coerce_for_write(key: &str, value: ParamValue) -> Result<Value, String> {
    let Some(spec) = spec(key) else {
        return Err(format!(
            "未知参数 `{key}`：设置窗口只写参数表里声明过的键（防止拼写错误被静默写进配置）"
        ));
    };
    match (spec.kind, value) {
        (ParamKind::Bool, ParamValue::Bool(v)) => Ok(Value::Bool(v)),
        (ParamKind::Bool, _) => Err(format!("`{key}` 是开关，只接受布尔值")),
        (
            ParamKind::Number {
                min, max, integer, ..
            },
            ParamValue::Number(v),
        ) => {
            if !v.is_finite() {
                return Err(format!("`{key}` 必须是有限数值"));
            }
            if v < min || v > max {
                return Err(format!("`{key}` 超出范围 {min}–{max}（收到 {v}）"));
            }
            if integer && (v.fract().abs() > f64::EPSILON) {
                return Err(format!("`{key}` 必须是整数"));
            }
            let stored = if key == "cornerRadius" { v * 0.5 } else { v };
            Ok(serde_json::json!(stored))
        }
        (ParamKind::Number { .. }, _) => Err(format!("`{key}` 是数值参数，只接受数字")),
    }
}

/// 该参数是否已偏离默认值（用于「单项恢复」按钮的可用性）。
pub fn is_modified(params: &Map<String, Value>, spec: &ParamSpec) -> bool {
    match (spec.kind, spec.default) {
        (ParamKind::Bool, ParamValue::Bool(d)) => effective_bool(params, spec.key) != d,
        (ParamKind::Number { .. }, ParamValue::Number(d)) => {
            (effective_number(params, spec.key) - d).abs() > 1e-9
        }
        _ => false,
    }
}
