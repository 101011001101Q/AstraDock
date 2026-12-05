//! 设置窗口（GPUI）：数据模型 + 参数表 + 组件化视图 + 预览适配。
//!
//! # 给主控的接线面
//!
//! 1. `lib.rs` 加 `pub mod settings;`（共享文件由主控改）。
//! 2. `Cargo.toml` 增加 `gpui-component = "=0.5.1"`（与本工作区 GPUI 0.2.2
//!    同一依赖图；已在隔离 manifest 中验证 Windows 编译）。**不升级 GPUI。**
//! 3. 用 `model::DirConfigSource` 指向 `app_config_dir()`，并实现
//!    `model::SettingsHost`（快捷方式解析/启动、图标、资源管理器、开机自启、
//!    热键登记、导入导出对话框、预览宿主）。
//! 4. 窗口根视图必须是 `gpui_component::Root::new(settings_view, ...)`，
//!    **不能**把 `SettingsView` 直接交给 `cx.open_window`：gpui-component 的
//!    List/Select/Dialog/Input 通过 `Root::read` 找窗口根，直接挂会 panic
//!    （实测 gpui-component 0.5.1 `root.rs:268`）。用 `view::SettingsView::new(...)` 作为设置窗口根视图；窗口创建照
//!    `poc/gpui/src/main.rs` 现有的 `cx.open_window`，并在 `Application::new()`
//!    之后先调 `gpui_component::init(cx)`、再 `settings::view::init_theme(cx)`。
//!
//! # 硬边界
//!
//! - 本模块**没有** Win32 调用、进程启动、注册表访问、环境变量解析；
//! - 配置只经 `ConfigSource` 读写，默认实现要求显式传入目录；
//! - 快捷方式解析/运行、注册表副作用、热键登记全部是 `SettingsHost` 请求。
//!
//! # 分层
//!
//! ```text
//! params.rs    参数表（范围/步进/默认值/归一）——唯一真源
//! shortcuts.rs 热键文本解析（纯逻辑）
//! theme.rs     设置窗口表面色（三态在 config::theme）
//! model.rs     编辑会话、草稿、保存/回执、槽位与成员操作
//! preview.rs   预览适配接口（主控接正式渲染）
//! view.rs      GPUI 视图：导航、各页、页脚回执、Dialog/Switch/Slider/Input/Select/List
//! fixtures.rs  隔离夹具（假 Host + 临时目录），不碰真实配置
//! ```

pub mod colors;
pub mod confirm_layout;
pub mod drop_target;
pub mod fixtures;
pub mod footer_status;
pub mod model;
pub mod params;
pub mod preview;
pub mod reorder;
pub mod reset;
pub mod shortcuts;
mod slider_paint;
pub mod theme;
pub mod view;

pub use colors::parse_color_input;
pub use drop_target::{DropReject, DropState, DropTicket, DropZone, DropZoneKind};
pub use footer_status::{FooterInput, FooterStatus, FooterTone};
pub use model::{
    AutostartState, ConfigSource, DirectoryConfigSource, ExportReceipt, HotkeyState, IconHandle,
    IconScope, ImportReceipt, Navigation, PreviewSlot, PreviewSnapshot, SavedReceipt, SettingsHost,
    SettingsSession,
};
pub use params::{Page, ParamKind, ParamSpec, ParamValue};
pub use preview::{PlaceholderPreviewRenderer, PreviewRenderer, PreviewShape, PreviewShapeKind};
pub use reorder::{
    decide, insert_index, press_allowed, DragDecision, DragPhase, PointerKind, ReorderGesture,
    DRAG_THRESHOLD_PX, HOLD_MS,
};
pub use reset::{
    apply_reset_area, apply_reset_count, plan_reset_count, summarize_reset_area, RemovedBinding,
    ResetAreaSummary, ResetCountPlan, PRESERVED_FIELDS,
};
pub mod touch_input;
#[cfg(windows)]
pub mod touch_native;

pub use shortcuts::{Hotkey, Modifiers};
pub use theme::{ResolvedWindowTheme, SurfaceColors, WindowThemeChoice};

/// 配置编辑器的能力清单（给主控与验收用的自描述）。
///
/// spec F13/F17/F19/F25/F27 的每一项要么是「本窗口已实现并通过测试」，
/// 要么明确标注为「待主控接线」或「本批次未覆盖」。这张表就是
/// 交付报告里那份清单的代码版本，防止文档与实现漂移。
pub const CAPABILITIES: &[Capability] = &[
    Capability::done(
        "F13",
        "设置页导航与页面结构（概览/外观/行为/快捷方式/高级与关于）",
    ),
    Capability::done(
        "F13",
        "参数编辑：外观 6 组参数页签 + 行为 7 组，全部走同一参数表",
    ),
    Capability::done(
        "F13",
        "保存与错误回执：左侧底部加载/保存中/待保存/保存失败/已保存 + 右下悬浮保存/恢复",
    ),
    Capability::done("F13", "恢复当前屏默认（只重置本屏，不动其他屏）"),
    Capability::done(
        "F13a",
        "效果预览适配接口 + 占位渲染器（正式 Dock 渲染待主控接入）",
    ),
    Capability::done(
        "F13b",
        "行为页分组顺序（基本行为/拖拽/自动隐藏/位置/自动布局/手动布局/运行提醒）",
    ),
    Capability::done("F13d", "设置窗口主题三态（跟随系统/浅色/深色）与浅深表面色"),
    Capability::done("F17", "槽位列表、新增空槽（上限 20）、删除、移除绑定、改名"),
    Capability::done(
        "F17a",
        "删除槽位重映射 slotAppearance / anchorSlotId / 绑定 slot",
    ),
    Capability::done(
        "F17b",
        "整卡长按/位移起拖、插入位反馈、取消不写、按稳定身份一次提交并落盘",
    ),
    Capability::done("F21", "文字外观编辑（文字/字色/底色，颜色归一）与清除"),
    Capability::done("F25", "单/多程序模式、成员增删与上下移、组内重复拒绝"),
    Capability::done(
        "F19",
        "开机自启开关（真实状态查询与登记是 SettingsHost 请求）",
    ),
    Capability::done("F27", "快捷唤出热键解析与显式登记请求（不直接注册）"),
    Capability::done("F07", "每屏编辑对象切换（有未保存修改时拒绝切屏）"),
    Capability::done("F13/F18", "导入/导出（经宿主文件对话框；校验失败不改内存）"),
    Capability::done(
        "F13/F18",
        "导入走 ConfigSource 事务入口（生产备份+原子替换），失败不改内存与基线",
    ),
    Capability::done(
        "F13c",
        "重置图标两项菜单：仅重置数量（优先删空槽、按显示顺序列名确认）/ 重置整个快捷方式区",
    ),
    Capability::done(
        "F04/F25",
        "快捷方式与成员的浏览入口（pick_shortcut_file / pick_shortcut_folder）",
    ),
    Capability::pending(
        "F05",
        "自定义图标选择（pick_icon_file 已定义，取图与缩略图待主控接）",
    ),
    Capability::pending("F13a/F28g", "正式预览渲染（需 Dock 样式几何与裁剪协调）"),
    Capability::pending(
        "F17b",
        "滚动区边缘自动滚动（旧实现 42px 内加速，本批次未接）",
    ),
    Capability::pending("F19/F27", "真实注册表与热键登记实现（本批次只有请求面）"),
    Capability::done(
        "F16",
        "设置窗口空槽拖入：真实 OLE COPY 接收、落点判定与原子绑定",
    ),
];

/// 能力条目：编号 + 说明 + 状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capability {
    pub requirement: &'static str,
    pub summary: &'static str,
    pub state: CapabilityState,
}

impl Capability {
    const fn done(requirement: &'static str, summary: &'static str) -> Self {
        Self {
            requirement,
            summary,
            state: CapabilityState::Implemented,
        }
    }

    const fn pending(requirement: &'static str, summary: &'static str) -> Self {
        Self {
            requirement,
            summary,
            state: CapabilityState::AwaitingWiring,
        }
    }

    /// 反查某需求编号下的条目。
    pub fn for_requirement(requirement: &str) -> Vec<&'static Capability> {
        CAPABILITIES
            .iter()
            .filter(|c| c.requirement == requirement)
            .collect()
    }
}

/// 能力状态。**没有「已完成验收」这一档** —— 验收只能由开发者给出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityState {
    /// 本窗口已实现并有定向测试覆盖。
    Implemented,
    /// 界面/接口已在，但真实实现要主控接线或平台批次。
    AwaitingWiring,
}
