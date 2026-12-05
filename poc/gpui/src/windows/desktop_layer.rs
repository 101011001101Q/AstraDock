//! 桌面层级（任务 3）：把原型窗口挂到壁纸之上、普通应用之下。
//!
//! 参照归档 Win32 路线的**顺序**（只读复用，不继承其验收状态）：
//! 先取 Progman -> 发 0x052C -> 找 DefView -> 清 TOPMOST -> 转 WS_CHILD ->
//! SetParent -> 排兄弟序 -> 回读核验。每一步换序都有可观测后果，顺序是载荷性的。
//!
//! 本模块分两半：
//! - 纯逻辑：模式解析、清理计划、实例隔离、坐标与缩放判据。全部可单测。
//! - `win32`：真正调用 Win32 的薄壳，只消费纯逻辑给出的计划。

/// 遍历兄弟链的安全上限。
pub const MAX_CHILD_WALK: usize = 4096;

/// 让 Shell 准备桌面层的消息。Windows 11 上它是 no-op，但动态壁纸需要它。
pub const WM_SPAWN_WORKERW: u32 = 0x052C;

/// `WS_EX_TOPMOST`：桌面层窗口**不该**有这个位。
pub const WS_EX_TOPMOST_BIT: isize = 0x0000_0008;

/// 原型支持的唯一桌面挂载模式。
///
/// v1.24 迭代中，第二种模式（桌面图标在前的 belowIcons）经开发者验收后
/// **不再需要**，原型只保留 aboveIcons 与"完全不挂桌面层"两种诊断基线。
///
/// 注意：正式配置迁移不属于本阶段。读取配置时若遇到历史值 `belowIcons`，
/// 见 [`Self::from_config`]——按 aboveIcons 运行并留下兼容记录，不报错、
/// 不静默改成"普通顶层"。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopLayerMode {
    /// dock 在桌面图标**之上**，仍在普通应用之下。
    AboveIcons,
}

/// CLI 上 `--mode` 的解析结果。
///
/// 旧参数 `belowIcons` 必须走 [`Self::Invalid`]：显式传它不能被悄悄降级成
/// 普通顶层窗口，也不能被当成 `none` 静默忽略。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModeArg {
    Mount(DesktopLayerMode),
    NoMount,
    Invalid(String),
}

/// 配置值读取结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigMode {
    pub mode: Option<DesktopLayerMode>,
    /// 若原值是历史/未知写法，记录它，供调用方写兼容日志。
    pub mapped_from: Option<String>,
}

impl DesktopLayerMode {
    /// 解析 `--mode`。只接受 aboveIcons 系列与"不挂载"系列。
    pub fn parse_cli(raw: &str) -> ModeArg {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "none" | "off" | "0" => ModeArg::NoMount,
            "aboveicons" | "above_icons" | "above" => ModeArg::Mount(Self::AboveIcons),
            _ => ModeArg::Invalid(raw.trim().to_string()),
        }
    }

    /// 读取配置/导入文件里的桌面层级值。
    ///
    /// - 缺省、空或未知：按 aboveIcons 运行（Dock 至少可见），并记录来源值；
    /// - 历史值 `belowIcons`：**按 aboveIcons 运行**并记录兼容映射。
    pub fn from_config(raw: Option<&str>) -> ConfigMode {
        let value = raw.unwrap_or("").trim().to_string();
        let lowered = value.to_ascii_lowercase();
        match lowered.as_str() {
            "" | "aboveicons" | "above_icons" | "above" => ConfigMode {
                mode: Some(Self::AboveIcons),
                mapped_from: None,
            },
            _ => ConfigMode {
                mode: Some(Self::AboveIcons),
                mapped_from: Some(value),
            },
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AboveIcons => "aboveIcons",
        }
    }

    /// dock 是否应当在 DefView 之上。当前恒为 true。
    pub fn dock_above_icons(self) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountFailure {
    /// 句柄无效或窗口已销毁。
    InvalidWindow,
    /// 找不到 Progman（Shell 未就绪 / 正在重启）。
    NoProgman,
    /// 找不到 DefView（桌面图标层未就绪，或不是 Win11 布局）。
    NoDefView,
    /// `SetParent` 被系统拒绝（跨进程 UIPI 等）。
    ParentRejected { code: i32 },
    /// 挂上了，但兄弟顺序回读与期望不符。
    OrderUnverified,
    /// `GetParent` 回读不是 Progman。
    WrongParent,
    /// 回读发现 `WS_EX_TOPMOST` 残留。
    TopmostResidual,
    /// 显示后仍不可见。
    NotVisible,
    /// 挂载后 GPUI 缓存 / 客户区与挂载前不一致。
    CacheStale,
    /// 挂载后窗口几何发生变化（坐标基准可能已漂移）。
    GeometryChangedAfterMount,
}

impl MountFailure {
    /// 失败后是否需要把窗口从父链摘出来再回滚样式。
    ///
    /// `ParentRejected` / `WrongParent` 时窗口**没有**成为 Progman 的子窗口，
    /// 但仍可能已被改成 `WS_CHILD`——那是一个不会显示的状态，必须回滚。
    pub fn requires_detach(self) -> bool {
        matches!(
            self,
            MountFailure::OrderUnverified
                | MountFailure::WrongParent
                | MountFailure::TopmostResidual
                | MountFailure::NotVisible
                | MountFailure::CacheStale
                | MountFailure::GeometryChangedAfterMount
        )
    }

    /// 是否为环境性问题（重试无意义）。
    pub fn is_environmental(self) -> bool {
        matches!(self, MountFailure::NoProgman | MountFailure::NoDefView)
    }
}

/// 失败清理的单个步骤。顺序有意义：必须先摘父链再回滚样式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CleanupStep {
    /// 把窗口从 Progman 摘出（`SetParent(None)`）。
    DetachParent,
    /// 恢复 `GWL_STYLE`。
    RestoreStyle,
    /// 恢复 `GWL_EXSTYLE`。
    RestoreExStyle,
    /// 无移动/无改尺寸地重算非客户区。
    FrameChanged,
    /// 绝不在失败路径上调用 `ShowWindow` 让它浮出来。
    RefuseShow,
}

/// 生成失败清理计划。
///
/// - `mounted`：窗口是否**已经成为** Progman 的子窗口。
/// - `styles_changed`：是否已经改过样式位。
///
/// 两条硬约束：
/// 1. 摘父链必须早于回滚样式——否则回滚后窗口仍是 `WS_CHILD`，不再显示；
/// 2. 任何失败路径都以 `RefuseShow` 收尾——绝不用"普通顶层/置顶"兜底。
pub fn cleanup_plan(mounted: bool, styles_changed: bool) -> Vec<CleanupStep> {
    let mut steps = Vec::new();
    if mounted {
        steps.push(CleanupStep::DetachParent);
    }
    if styles_changed {
        steps.push(CleanupStep::RestoreStyle);
        steps.push(CleanupStep::RestoreExStyle);
        steps.push(CleanupStep::FrameChanged);
    }
    steps.push(CleanupStep::RefuseShow);
    steps
}

/// 一次挂载的回读快照。全部来自 `GetParent` / `GetWindow` / 样式位读取。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountReadback {
    pub parent: isize,
    pub progman: isize,
    pub defview: isize,
    pub dock_is_above_icons: bool,
    pub topmost: bool,
    pub visible: bool,
    pub style: isize,
    pub ex_style: isize,
}

/// 回读判据：父链、兄弟序、TOPMOST、可见性。
///
/// 只做判定，不修状态——修状态在 `win32` 里，按 [`cleanup_plan`] 执行。
pub fn verify_readback(
    mode: DesktopLayerMode,
    expected_progman: isize,
    readback: &MountReadback,
    expect_visible: bool,
) -> Result<(), MountFailure> {
    if readback.parent != expected_progman {
        return Err(MountFailure::WrongParent);
    }
    if readback.dock_is_above_icons != mode.dock_above_icons() {
        return Err(MountFailure::OrderUnverified);
    }
    if readback.topmost {
        return Err(MountFailure::TopmostResidual);
    }
    if expect_visible && !readback.visible {
        return Err(MountFailure::NotVisible);
    }
    Ok(())
}

/// 按实例的窗口登记。同一块屏换窗口后旧代次必须失效，
/// 不同屏之间互不影响。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstanceRegistry {
    entries: Vec<InstanceEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InstanceEntry {
    instance: String,
    hwnd: isize,
    generation: u64,
}

/// 登记结果：`Replaced` 表示该实例换过窗口（旧窗口应视为失效）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Registration {
    First,
    Replaced,
    Unchanged,
}

impl InstanceRegistry {
    pub fn record(&mut self, instance: &str, hwnd: isize, generation: u64) -> Registration {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.instance == instance) {
            if entry.hwnd == hwnd && entry.generation == generation {
                return Registration::Unchanged;
            }
            entry.hwnd = hwnd;
            entry.generation = generation;
            return Registration::Replaced;
        }
        self.entries.push(InstanceEntry {
            instance: instance.to_string(),
            hwnd,
            generation,
        });
        Registration::First
    }

    /// 这个 (实例, 窗口, 代次) 三元组是否仍是当前有效登记。
    ///
    /// 旧窗口（被替换的 hwnd）与新实例都会返回 false。
    pub fn is_current(&self, instance: &str, hwnd: isize, generation: u64) -> bool {
        self.entries
            .iter()
            .any(|e| e.instance == instance && e.hwnd == hwnd && e.generation == generation)
    }

    /// 这块屏当前登记的窗口。
    pub fn current_hwnd(&self, instance: &str) -> Option<isize> {
        self.entries
            .iter()
            .find(|e| e.instance == instance)
            .map(|e| e.hwnd)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 已登记的实例名（排序后，便于日志比对）。
    pub fn instances(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.entries.iter().map(|e| e.instance.as_str()).collect();
        names.sort_unstable();
        names
    }
}

/// 物理矩形（虚拟桌面坐标，可为负）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl MonitorRect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    /// 点是否落在该显示器内。负原点（副屏在主屏左侧/上方）必须成立。
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// 把窗口居中放进该显示器的工作区（物理像素）。
    pub fn center_in(&self, w: i32, h: i32) -> (i32, i32) {
        let x = self.left + (self.width() - w) / 2;
        let y = self.top + (self.height() - h) / 2;
        (x, y)
    }
}


#[cfg(windows)]
pub mod win32 {
    //! 真正调用 Win32 的薄壳。顺序与归档实现一致（顺序是载荷性的）。
    //!
    //! 只操作**自己的**窗口：`SetParent` / `SetWindowPos` 的目标句柄全部
    //! 来自调用方传入的本实例 hwnd。不改 Shell 的样式、层级或全局配置。

    use super::{
        cleanup_plan, verify_readback, CleanupStep, DesktopLayerMode, MountFailure, MountReadback,
        MAX_CHILD_WALK, WM_SPAWN_WORKERW, WS_EX_TOPMOST_BIT,
    };
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetClassNameW, GetParent, GetShellWindow, GetWindow, GetWindowLongPtrW,
        IsWindow, IsWindowVisible, SendMessageTimeoutW, SetParent, SetWindowLongPtrW, SetWindowPos,
        ShowWindow, GWL_EXSTYLE, GWL_STYLE, GW_CHILD, GW_HWNDNEXT, GW_HWNDPREV, HWND_TOP,
        SMTO_NORMAL, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
        SW_HIDE, SW_SHOWNOACTIVATE, WS_CHILD, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    };

    use crate::windows::input_region;

    fn hwnd(raw: isize) -> HWND {
        input_region::win32::hwnd_from_raw(raw)
    }

    fn raw(h: HWND) -> isize {
        h.0 as isize
    }

    fn class_name(h: HWND) -> String {
        if h.0.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 256];
        let n = unsafe { GetClassNameW(h, &mut buf) };
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }

    pub fn alive(h: isize) -> bool {
        h != 0 && unsafe { IsWindow(Some(hwnd(h))).as_bool() }
    }

    pub fn visible(h: isize) -> bool {
        h != 0 && unsafe { IsWindowVisible(hwnd(h)).as_bool() }
    }

    pub fn parent_raw(h: isize) -> isize {
        if h == 0 {
            return 0;
        }
        unsafe { GetParent(hwnd(h)) }.map(raw).unwrap_or(0)
    }

    pub fn styles_of(h: isize) -> (isize, isize) {
        if h == 0 {
            return (0, 0);
        }
        let w = hwnd(h);
        unsafe { (GetWindowLongPtrW(w, GWL_STYLE), GetWindowLongPtrW(w, GWL_EXSTYLE)) }
    }

    /// 找 Progman。优先 `GetShellWindow()`，但**必须校验类名**。
    /// 刻意不判可见性：挂载不需要 Progman 可见，判可见反而会在
    /// 锁屏 / Win+D 过渡态误判为"找不到"。
    pub fn find_progman() -> Option<HWND> {
        unsafe {
            let shell = GetShellWindow();
            if !shell.0.is_null() && class_name(shell) == "Progman" {
                return Some(shell);
            }
            let cls: Vec<u16> = "Progman".encode_utf16().chain(std::iter::once(0)).collect();
            let by_name = FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null()).ok()?;
            if by_name.0.is_null() {
                return None;
            }
            Some(by_name)
        }
    }

    /// 在 Progman 的直接子窗口里找 `SHELLDLL_DefView`。
    pub fn find_defview(progman: HWND) -> Option<HWND> {
        unsafe {
            let mut cur = GetWindow(progman, GW_CHILD).ok()?;
            for _ in 0..MAX_CHILD_WALK {
                if cur.0.is_null() {
                    return None;
                }
                if class_name(cur) == "SHELLDLL_DefView" {
                    return Some(cur);
                }
                cur = GetWindow(cur, GW_HWNDNEXT).ok()?;
            }
        }
        None
    }

    /// `a` 是否在 `b` 上方（同一 z 序链里 a 更靠前）。从 b 向上走。
    fn is_strictly_above(a: HWND, b: HWND) -> bool {
        if a.0.is_null() || b.0.is_null() || a == b {
            return false;
        }
        let mut cur = b;
        for _ in 0..MAX_CHILD_WALK {
            match unsafe { GetWindow(cur, GW_HWNDPREV) } {
                Ok(h) if !h.0.is_null() => {
                    if h == a {
                        return true;
                    }
                    cur = h;
                }
                _ => return false,
            }
        }
        false
    }

    /// 挂载一份快照所需的最小上下文。
    pub struct MountContext {
        pub instance: String,
        pub dock: isize,
        pub mode: DesktopLayerMode,
        pub progman: isize,
        pub defview: isize,
        pub defview_above_dock: bool,
    }

    #[derive(Clone, Debug)]
    pub struct MountReport {
        pub ok: bool,
        pub failure: Option<MountFailure>,
        pub log: Vec<String>,
        pub readback: Option<MountReadback>,
        /// 失败后是否已按计划清理（成功后恒为 false）。
        pub cleaned: bool,
    }

    impl MountReport {
        fn failed(failure: MountFailure, log: Vec<String>) -> Self {
            Self {
                ok: false,
                failure: Some(failure),
                log,
                readback: None,
                cleaned: false,
            }
        }
    }

    /// 读取当前回读快照（不修改任何状态）。
    pub fn readback(dock: isize, mode: DesktopLayerMode) -> MountReadback {
        let (style, ex_style) = styles_of(dock);
        let parent = parent_raw(dock);
        let progman = find_progman().map(raw).unwrap_or(0);
        let defview = if progman != 0 {
            find_defview(hwnd(progman)).map(raw).unwrap_or(0)
        } else {
            0
        };
        let dock_is_above_icons = if defview != 0 {
            is_strictly_above(hwnd(dock), hwnd(defview))
        } else {
            false
        };
        let _ = mode;
        MountReadback {
            parent,
            progman,
            defview,
            dock_is_above_icons,
            topmost: ex_style & WS_EX_TOPMOST_BIT != 0,
            visible: visible(dock),
            style,
            ex_style,
        }
    }

    /// 按 [`cleanup_plan`] 执行失败清理。只操作本实例窗口。
    pub fn run_cleanup(dock: isize, mounted: bool, styles_changed: bool, original: (isize, isize), log: &mut Vec<String>) {
        for step in cleanup_plan(mounted, styles_changed) {
            match step {
                CleanupStep::DetachParent => unsafe {
                    let _ = SetParent(hwnd(dock), None);
                    log.push("cleanup: SetParent(NULL) 摘出父链".into());
                },
                CleanupStep::RestoreStyle => unsafe {
                    SetWindowLongPtrW(hwnd(dock), GWL_STYLE, original.0);
                    log.push(format!("cleanup: 恢复 style=0x{:X}", original.0));
                },
                CleanupStep::RestoreExStyle => unsafe {
                    SetWindowLongPtrW(hwnd(dock), GWL_EXSTYLE, original.1);
                    log.push(format!("cleanup: 恢复 exstyle=0x{:X}", original.1));
                },
                CleanupStep::FrameChanged => unsafe {
                    let _ = SetWindowPos(
                        hwnd(dock),
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                    log.push("cleanup: SWP_FRAMECHANGED 重算非客户区".into());
                },
                CleanupStep::RefuseShow => {
                    log.push("cleanup: 不调用 ShowWindow（不以普通顶层/置顶兜底）".into());
                }
            }
        }
    }

    /// 执行挂载。失败时按计划清理并把窗口保持隐藏。
    pub fn attach(dock: isize, mode: DesktopLayerMode, should_be_visible: bool) -> MountReport {
        let mut log = Vec::new();
        if !alive(dock) {
            return MountReport::failed(MountFailure::InvalidWindow, log);
        }

        // ① Progman（必须在 0x052C 之前）
        let progman = match find_progman() {
            Some(p) => p,
            None => return MountReport::failed(MountFailure::NoProgman, log),
        };
        log.push(format!("Progman=0x{:X}", raw(progman)));

        // ② 0x052C（必须在 find_defview 之前，它会重排子窗口）
        unsafe {
            let mut lresult: usize = 0;
            let _ = SendMessageTimeoutW(
                progman,
                WM_SPAWN_WORKERW,
                WPARAM(0),
                LPARAM(0),
                SMTO_NORMAL,
                1000,
                Some(&mut lresult),
            );
            log.push(format!("0x052C lresult={lresult}"));
        }

        // ③ DefView
        let defview = match find_defview(progman) {
            Some(d) => d,
            None => return MountReport::failed(MountFailure::NoDefView, log),
        };
        log.push(format!("DefView=0x{:X}", raw(defview)));

        let original = styles_of(dock);
        // ④⑤ 一定会改样式位；这里直接置 true，避免"赋值后从未读取"的死分支。
        let styles_changed = true;

        // ④ 清 TOPMOST（必须早于 SetParent）
        unsafe {
            let ex = GetWindowLongPtrW(hwnd(dock), GWL_EXSTYLE);
            if ex & WS_EX_TOPMOST_BIT != 0 {
                SetWindowLongPtrW(hwnd(dock), GWL_EXSTYLE, ex & !WS_EX_TOPMOST_BIT);
                log.push(format!("清 TOPMOST: 0x{ex:X} -> 0x{:X}", GetWindowLongPtrW(hwnd(dock), GWL_EXSTYLE)));
            } else {
                log.push(format!("本来不是 TOPMOST: 0x{ex:X}"));
            }
        }

        // ⑤ 转 WS_CHILD（必须早于 SetParent）
        unsafe {
            let before = GetWindowLongPtrW(hwnd(dock), GWL_STYLE);
            let want = (before | WS_CHILD.0 as isize | WS_VISIBLE.0 as isize) & !(WS_POPUP.0 as isize);
            SetWindowLongPtrW(hwnd(dock), GWL_STYLE, want);
            log.push(format!("转 WS_CHILD: 0x{before:X} -> 0x{want:X}"));
        }

        // ⑥ SetParent：**以真实父链为准**，不以 GetLastError 单独判败。
        //
        // SetParent 无论成功失败都返回"前一个父窗口"（原本无父时就是 NULL），
        // 所以返回值本身不能判定结果；而 GetLastError 也不可靠——系统在调用期间
        // 会跑同步的窗口回调，那些回调可以改写线程 LastError。实测挂载成功时
        // err 可能是 126(ERROR_MOD_NOT_FOUND) 或 6(ERROR_INVALID_HANDLE)，但窗口
        // 其实已经正确成为 Progman 的子窗口。
        //
        // 判据：GetParent(dock) 读回是否就是 Progman。
        //   - 是 → 成功（err 只记日志）；
        //   - 否 → 失败，err 作为诊断码保留（NULL 且无错误码时记 0）。
        unsafe {
            use windows::Win32::Foundation::{SetLastError, ERROR_SUCCESS};
            SetLastError(ERROR_SUCCESS);
            let prev = SetParent(hwnd(dock), Some(progman));
            let err = GetLastError();
            let actual = GetParent(hwnd(dock)).unwrap_or_default();
            log.push(format!(
                "SetParent(Progman): prev=0x{:X} err={} actual_parent=0x{:X}",
                prev.map(raw).unwrap_or(0),
                err.0,
                raw(actual)
            ));
            if raw(actual) != raw(progman) {
                let code = if err == ERROR_SUCCESS { 0 } else { err.0 as i32 };
                run_cleanup(dock, false, styles_changed, original, &mut log);
                let mut report =
                    MountReport::failed(MountFailure::ParentRejected { code }, log);
                report.cleaned = true;
                return report;
            }
            if err != ERROR_SUCCESS {
                log.push(format!(
                    "注意: 父链已是 Progman，线程 LastError={} 由同步窗口回调改写，按成功处理",
                    err.0
                ));
            }
        }

        // ⑦ 排兄弟序
        if let Err(message) = place_relative_to_defview(dock, defview, mode, &mut log) {
            log.push(message);
            run_cleanup(dock, true, styles_changed, original, &mut log);
            let mut report = MountReport::failed(MountFailure::OrderUnverified, log);
            report.cleaned = true;
            return report;
        }

        // ⑧ 显示（必须在排序之后）
        let command = if should_be_visible { SW_SHOWNOACTIVATE } else { SW_HIDE };
        unsafe {
            let _ = ShowWindow(hwnd(dock), command);
        }

        // ⑨ 回读核验
        let snapshot = readback(dock, mode);
        let mode_ok = snapshot.dock_is_above_icons == mode.dock_above_icons();
        match verify_readback(mode, raw(progman), &snapshot, should_be_visible) {
            Ok(()) => {
                log.push("★ 挂载成功（父=Progman，顺序/TOPMOST/可见性均已回读）".into());
                MountReport {
                    ok: true,
                    failure: None,
                    log,
                    readback: Some(snapshot),
                    cleaned: false,
                }
            }
            Err(failure) => {
                let _ = mode_ok;
                log.push(format!("★ 回读失败: {failure:?}"));
                run_cleanup(dock, true, styles_changed, original, &mut log);
                let mut report = MountReport::failed(failure, log);
                report.cleaned = true;
                report.readback = Some(snapshot);
                report
            }
        }
    }

    fn place_relative_to_defview(
        dock: isize,
        defview: HWND,
        mode: DesktopLayerMode,
        log: &mut Vec<String>,
    ) -> Result<(), String> {
        // 唯一模式：插到 DefView 的**前一个**兄弟位，回读时至少比 DefView 高一层。
        let _ = mode;
        let mut insert_after = unsafe { GetWindow(defview, GW_HWNDPREV) }
            .ok()
            .unwrap_or(HWND_TOP);
        if raw(insert_after) == dock {
            insert_after = unsafe { GetWindow(hwnd(dock), GW_HWNDPREV) }
                .ok()
                .unwrap_or(HWND_TOP);
        }

        unsafe {
            SetWindowPos(
                hwnd(dock),
                Some(insert_after),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .map_err(|e| format!("SetWindowPos 排顺序失败: {e}"))?;
        }

        if !is_strictly_above(hwnd(dock), defview) {
            return Err(format!(
                "兄弟顺序回读不一致（期望 {:?}，dock=0x{dock:X} defview=0x{:X}）",
                mode,
                raw(defview)
            ));
        }
        log.push(format!("已排到 DefView {}", if mode == DesktopLayerMode::AboveIcons { "之前" } else { "之后" }));
        Ok(())
    }

    /// 从桌面层摘出并恢复成**隐藏**的普通窗口（原型退出/诊断用）。
    /// 不用于失败路径——失败路径走 [`run_cleanup`]。
    pub fn detach_to_hidden(dock: isize) -> bool {
        if !alive(dock) {
            return false;
        }
        let original = styles_of(dock);
        unsafe {
            let _ = SetParent(hwnd(dock), None);
            SetWindowLongPtrW(hwnd(dock), GWL_STYLE, original.0);
            SetWindowLongPtrW(hwnd(dock), GWL_EXSTYLE, original.1);
            let _ = SetWindowPos(
                hwnd(dock),
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            let _ = ShowWindow(hwnd(dock), SW_HIDE);
        }
        true
    }

    /// 让窗口带上 `WS_EX_TOOLWINDOW`（不产生任务栏按钮），回读确认。
    pub fn ensure_tool_window(dock: isize) -> Option<(isize, isize)> {
        if !alive(dock) {
            return None;
        }
        unsafe {
            let ex = GetWindowLongPtrW(hwnd(dock), GWL_EXSTYLE);
            let want = ex | WS_EX_TOOLWINDOW.0 as isize;
            SetWindowLongPtrW(hwnd(dock), GWL_EXSTYLE, want);
            let after = GetWindowLongPtrW(hwnd(dock), GWL_EXSTYLE);
            Some((ex, after))
        }
    }
}

/// 挂载后应当采用哪个比例来建几何。
///
/// 挂到 Progman 之后窗口是子窗口，DPI 感知上下文**继承父窗口**：
/// 250% 屏上的窗口会读取到 144（Progman 所在屏）。此时 GPUI 仍按创建时的
/// 2.5 渲染，两者在物理像素上自洽。所以：
/// - 渲染/几何比例 = GPUI 的 scale（不是声明的窗口 DPI）；
/// - 声明 DPI 只用于诊断"继承发生了"。
///
/// 返回 (采用的 scale, 是否继承了父窗口 DPI)。
pub fn scale_after_mount(gpui_scale: f32, declared_dpi: u32) -> Result<(f32, bool), &'static str> {
    if !(gpui_scale.is_finite() && gpui_scale > 0.0) {
        return Err("gpui scale unusable");
    }
    if declared_dpi == 0 {
        return Err("declared dpi zero");
    }
    let declared = declared_dpi as f32 / 96.0;
    let inherited = (declared - gpui_scale).abs() > 0.01;
    Ok((gpui_scale, inherited))
}

/// 窗口 DPI 与所属显示器 DPI 是否一致。
///
/// 子窗口的 DPI 感知上下文继承父窗口，**本来就可能不同**——
/// 所以这里只用于诊断记录，不作为挂载的硬判据。
pub fn dpi_pair(window_dpi: u32, monitor_dpi: u32) -> (u32, u32, bool) {
    (window_dpi, monitor_dpi, window_dpi == monitor_dpi)
}
