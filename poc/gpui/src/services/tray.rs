//! 系统托盘：菜单项、动作映射与状态语义（纯逻辑，无 Win32 调用）。
//!
//! # 为什么必须有托盘
//!
//! Dock 窗口是 `WS_EX_TOOLWINDOW` + 无任务栏按钮 + 无标题栏：任务栏里看不到、
//! Alt+Tab 里看不到、也没有关闭按钮。三条路全堵死，没有托盘时用户唯一的关闭
//! 方式是任务管理器。这是用户在 M0 验收时**当场提出**的问题，所以托盘是产品的
//! 必要部件，不是可选装饰。
//!
//! # 与 Win32 的分工
//!
//! 本模块只放"能被单测钉住"的部分：id ↔ 动作映射、随状态变化的文案、菜单顺序、
//! 全局启用态。"注册图标、弹菜单、收消息"在 [crate::services::tray_win32]。
//!
//! 这样切是因为托盘菜单是原生 `#32768` 类窗口，UIA 读不到子项，真机上只能人工
//! 点击验证。把能自动验的部分全部切出来，剩下的实机抽查面积才小到可以接受。
//!
//! # 动作集合以现版为准
//!
//! 现版（Tauri 1.12.2）的公开动作是：启用 Dock、重新载入、恢复默认桌面层级、
//! 打开设置、打开日志目录、退出。spec v1.25 去掉了 GPUI 设置页里的层级选择
//! 入口，但**托盘动作属于现版用户语义**，"恢复默认桌面层级"作为一键修复保留：
//! 用户手改配置写成 belowIcons 后，这是唯一不依赖设置窗口的出口。

use std::sync::atomic::{AtomicBool, Ordering};

/// 托盘图标 id（多个托盘图标共存时用它区分回调归属）。
pub const TRAY_ID: u32 = 1;

/// 托盘提示文案。Windows 的 `szTip` 上限是 128 个 UTF-16 单元（含结尾 NUL）。
pub const TRAY_TOOLTIP: &str = "群星之屿 AstraDock";

/// 菜单命令 id。用 u32 而不是字符串：Win32 菜单项本来就是整数命令 id。
pub mod ids {
    /// 启用/禁用 Dock（勾选态）。
    pub const TOGGLE: u32 = 1001;
    /// 重新载入 Dock。
    pub const RELOAD: u32 = 1002;
    /// 恢复默认桌面层级。
    pub const RESET_DESKTOP_LAYER: u32 = 1003;
    /// 打开设置窗口。
    pub const OPEN_SETTINGS: u32 = 1004;
    /// 打开日志目录。
    pub const OPEN_LOG: u32 = 1005;
    /// 退出进程。
    pub const QUIT: u32 = 1006;
}

/// 菜单项对应的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    /// 切换启用态。**不退出进程**——托盘必须常驻。
    Toggle,
    /// 重新载入 Dock（改配置后无需重启进程）。
    Reload,
    /// 恢复默认桌面层级（aboveIcons）。
    ResetDesktopLayer,
    /// 打开设置窗口。
    OpenSettings,
    /// 打开日志目录。
    OpenLog,
    /// 退出进程。
    Quit,
}

impl MenuAction {
    /// 是否需要应用层读配置（其余都是纯 UI/生命周期动作）。
    pub fn touches_settings(&self) -> bool {
        matches!(self, MenuAction::ResetDesktopLayer)
    }

    /// 是否会结束进程。
    pub fn quits(self) -> bool {
        matches!(self, MenuAction::Quit)
    }
}

/// 菜单项 id → 动作。
///
/// 不认识的 id 返回 None 而不是猜一个默认动作：菜单里可能混进系统项（分隔符、
/// 将来的子菜单），把它们当动作执行会做出用户没要求的事。
pub fn menu_action(id: u32) -> Option<MenuAction> {
    match id {
        ids::TOGGLE => Some(MenuAction::Toggle),
        ids::RELOAD => Some(MenuAction::Reload),
        ids::RESET_DESKTOP_LAYER => Some(MenuAction::ResetDesktopLayer),
        ids::OPEN_SETTINGS => Some(MenuAction::OpenSettings),
        ids::OPEN_LOG => Some(MenuAction::OpenLog),
        ids::QUIT => Some(MenuAction::Quit),
        _ => None,
    }
}

/// 菜单项文案（随状态变）。
///
/// 抽出来是因为：文案与状态写反了，用户会点错方向，而这在编译期完全看不出来。
/// 文案与现版一致，不改措辞——用户已经习惯这个说法。
pub fn toggle_label(enabled: bool) -> &'static str {
    if enabled {
        "启用 Dock（已开启）"
    } else {
        "启用 Dock（已关闭）"
    }
}

/// 菜单的呈现顺序与分组。
///
/// 返回 `(id, 文案, 是否勾选项)`，分隔符用 None 表示。顺序集中定义，避免
/// 建菜单的调用点散落一堆 `AppendMenuW`。
///
/// "恢复默认桌面层级"排在"打开设置"上面：它是一键修复，位置越靠上越容易在
/// 出问题时找到。
pub fn menu_layout(enabled: bool) -> Vec<Option<(u32, &'static str, bool)>> {
    vec![
        Some((ids::TOGGLE, toggle_label(enabled), true)),
        Some((ids::RELOAD, "重新载入 Dock", false)),
        None,
        Some((ids::RESET_DESKTOP_LAYER, "恢复默认桌面层级", false)),
        Some((ids::OPEN_SETTINGS, "打开设置…", false)),
        Some((ids::OPEN_LOG, "打开日志目录", false)),
        None,
        Some((ids::QUIT, "退出", false)),
    ]
}

/// 全局启用态的共享存储。
///
/// 与"当前是否可见"是两回事：被遮挡时会自动隐藏，但用户意图仍是"启用"。
/// 合并这两个概念会让"取消勾选"变成一个用户无法理解的开关——明明没关，勾却掉了。
#[derive(Debug)]
pub struct EnabledFlag(AtomicBool);

impl EnabledFlag {
    /// 新建（默认启用）。
    pub fn new(enabled: bool) -> Self {
        Self(AtomicBool::new(enabled))
    }

    /// 读取。
    pub fn get(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// 设置，返回旧值。
    pub fn set(&self, value: bool) -> bool {
        self.0.swap(value, Ordering::SeqCst)
    }

    /// 取反，返回新值。
    pub fn toggle(&self) -> bool {
        !self.0.fetch_xor(true, Ordering::SeqCst)
    }
}

impl Default for EnabledFlag {
    fn default() -> Self {
        Self::new(true)
    }
}

/// Dock 窗口该不该可见。
///
/// 两个条件**都**要满足：这个窗口被要求显示，且全局启用态为真。写成 `a || b`
/// 会让"关掉 Dock"被单屏的显示请求抵消。创建、附加、恢复三条路径都要做这个
/// 判断，三处各写一遍的后果是"关掉 Dock 后切换分辨率，它又出现了"。
pub fn window_should_be_visible(requested: bool, globally_enabled: bool) -> bool {
    requested && globally_enabled
}

/// 托盘线程发给应用层的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayEvent {
    /// 菜单项被选中。
    Menu(MenuAction),
    /// 左键单击托盘图标（现版语义：切换 Dock 显示）。
    LeftClick,
    /// 托盘图标注册失败（附可读原因）。应用层应记日志并继续运行。
    RegistrationFailed(String),
}

/// 把一次菜单选择翻译成应用层需要做的事。
///
/// 这是"判定"与"执行"的分界线：本函数不碰配置、不开窗口、不退出进程，只回答
/// "该做哪一类事、要不要改启用态"。执行由应用层完成。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEffect {
    /// 切换全局启用态，并同步所有 Dock 窗口可见性。
    SetEnabled(bool),
    /// 重新载入当前所有 Dock 窗口。
    Reload,
    /// 清除配置里的桌面层级覆盖并广播变更（失败要回滚界面状态）。
    ResetDesktopLayer,
    /// 打开设置窗口（可能已在运行时聚焦）。
    OpenSettings,
    /// 打开日志目录。
    OpenLog,
    /// 退出进程。
    Quit,
}

/// 规划一次菜单动作的效果。`enabled` 是**动作前**的全局启用态。
pub fn plan_menu(action: MenuAction, enabled: bool) -> TrayEffect {
    match action {
        MenuAction::Toggle => TrayEffect::SetEnabled(!enabled),
        MenuAction::Reload => TrayEffect::Reload,
        MenuAction::ResetDesktopLayer => TrayEffect::ResetDesktopLayer,
        MenuAction::OpenSettings => TrayEffect::OpenSettings,
        MenuAction::OpenLog => TrayEffect::OpenLog,
        MenuAction::Quit => TrayEffect::Quit,
    }
}

/// 左键单击的效果（与现版一致：切换显示，不弹菜单）。
pub fn plan_left_click(enabled: bool) -> TrayEffect {
    TrayEffect::SetEnabled(!enabled)
}

/// 诊断日志用的动作名（英文，便于 grep 日志）。
pub fn action_name(action: MenuAction) -> &'static str {
    match action {
        MenuAction::Toggle => "toggle",
        MenuAction::Reload => "reload",
        MenuAction::ResetDesktopLayer => "reset-desktop-layer",
        MenuAction::OpenSettings => "open-settings",
        MenuAction::OpenLog => "open-log",
        MenuAction::Quit => "quit",
    }
}
