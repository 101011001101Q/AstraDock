//! F01 单实例：同一登录会话最多一个 GPUI 进程，且**不与正式旧版互撞**。
//!
//! # 为什么是命名互斥体
//!
//! 找窗口依赖窗口类名/标题（会随产品与探针漂移），找进程依赖映像名（旧版
//! `we-dock.exe` 与新版会互相误认）。命名互斥体是唯一由内核原子保证的判据：
//! `CreateMutexW` + `ERROR_ALREADY_EXISTS` 没有"检查-然后-创建"的窗口期。
//!
//! # `Local` 而不是 `Global`
//!
//! spec F01 的措辞是"同一登录会话"。`Global` 是跨会话命名空间，会让另一个
//! 用户登录后无法启动自己的 Dock，而那两个实例本应互不相干。`Local` 在单
//! 会话下与 `Global` 等价，只在多会话场景下有区别——那正是我们要的区别。
//!
//! # 不撞正式旧版
//!
//! 旧版（Tauri 1.12.2）与归档原生版都使用 `Local\\we-dock-single-instance`。
//! GPUI 迁移期必须能与旧版并存（旧版仍是当前发布版），所以本模块使用
//! [`PRODUCT_KEY`] = `we-dock-gpui`，互斥体名为
//! `Local\\we-dock-gpui-single-instance`。迁移完成、旧版下线后若要把名字改回
//! 正式值，只改这一个常量——[`mutex_name`] 与所有调用点都不含字面量。
//!
//! # 失败时降级而不是拒绝启动
//!
//! 建互斥体失败（配额、权限）不应让产品起不来：退化成"可能多开一个"，与没有
//! 单实例逻辑时行为一致，但必须留下可定位的告警。真正会伤害用户的是
//! **静默**多开：两个进程同时写同一份配置。

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HANDLE,
};
use windows::Win32::System::Threading::CreateMutexW;

/// GPUI 版的产品标识（互斥体名前缀）。**不是**旧版的 `we-dock`。
pub const PRODUCT_KEY: &str = "we-dock-gpui";

/// 正式旧版 / 归档原生版使用的产品标识。只用于对照与测试断言，绝不用来加锁。
pub const LEGACY_PRODUCT_KEY: &str = "we-dock";

/// 退出码：正常（含"已有实例，本次不再启动"）。
pub const EXIT_OK: i32 = 0;
/// 退出码：真正的启动失败（配置不可读、窗口建不出来）。
pub const EXIT_FAILURE: i32 = 2;

/// 构造命名互斥体名。
///
/// 抽成函数是为了能单测前缀与拼接，而不是把字符串散在调用点。
pub fn mutex_name(product: &str) -> String {
    format!("Local\\{product}-single-instance")
}

/// 一次 [`acquire`] 的结果。
#[derive(Debug)]
pub enum Acquire {
    /// 本进程是唯一实例，持有互斥体直到 guard 被 drop。
    Acquired(InstanceGuard),
    /// 已有实例在跑。
    AlreadyRunning,
    /// 建互斥体本身失败（Win32 错误码）。调用方**不应**因此退出。
    Failed(u32),
}

impl Acquire {
    /// 是否拿到了锁（含降级之外的正常分支）。
    pub fn is_acquired(&self) -> bool {
        matches!(self, Acquire::Acquired(_))
    }
}

/// 持有命名互斥体的句柄。drop 即释放锁。
#[derive(Debug)]
pub struct InstanceGuard {
    handle: HANDLE,
}

impl InstanceGuard {
    /// 句柄是否有效（诊断用）。
    pub fn is_valid(&self) -> bool {
        !self.handle.is_invalid()
    }

    /// 原始句柄值（只用于日志，不交给其他模块操作）。
    pub fn raw(&self) -> isize {
        self.handle.0 as isize
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: 句柄由 acquire 从 CreateMutexW 取得，这里只关一次。
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// 建命名互斥体；`ERROR_ALREADY_EXISTS` 说明已有实例。
///
/// # `SetLastError(0)` 必须前置
///
/// `CreateMutexW` 在"新建成功"时并不保证清零 LastError。不先清零的话，读到
/// 的可能是上一次无关调用的残留，于是"本进程是唯一实例"被误判成"已有实例在跑"，
/// 表现为**启动后立刻退出、什么都不显示**。这类错误没有崩溃、没有日志、只剩
/// 进程号消失。
pub fn acquire(product: &str) -> Acquire {
    let name = mutex_name(product);
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: 名字缓冲区在调用期间存活；默认安全属性用 None。
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let result = CreateMutexW(None, true, PCWSTR(wide.as_ptr()));
        let error = GetLastError();
        match result {
            Ok(handle) => {
                if error == ERROR_ALREADY_EXISTS {
                    // 拿到的是"已存在"的那一个句柄，语义上没抢到锁；必须关掉，
                    // 否则每多开一次漏一个句柄。
                    let _ = CloseHandle(handle);
                    Acquire::AlreadyRunning
                } else {
                    Acquire::Acquired(InstanceGuard { handle })
                }
            }
            Err(error) => Acquire::Failed(error.code().0 as u32),
        }
    }
}

/// 用产品身份加锁。
pub fn acquire_product() -> Acquire {
    acquire(PRODUCT_KEY)
}

/// 启动判定的结果。
#[derive(Debug)]
pub enum StartupOutcome {
    /// 继续启动。`guard` 为 `None` 表示锁机制故障、已降级（附告警）。
    Run {
        guard: Option<InstanceGuard>,
        warning: Option<String>,
    },
    /// 已有实例在跑：本次进程应立刻退出（退出码 0，不是错误）。
    AlreadyRunning,
}

impl StartupOutcome {
    /// 本次进程是否应继续启动流程。
    pub fn should_run(&self) -> bool {
        matches!(self, StartupOutcome::Run { .. })
    }

    /// 应该使用的进程退出码。
    ///
    /// "因已运行而退出"是**正常**结果：用户从开始菜单双击两次不该看到错误，
    /// 脚本也不该把 1 当成失败。真正失败由调用方用 [`EXIT_FAILURE`] 表达。
    pub fn exit_code(&self) -> i32 {
        EXIT_OK
    }

    /// 是否处于降级（锁机制故障但仍继续）。
    pub fn is_degraded(&self) -> bool {
        matches!(self, StartupOutcome::Run { guard: None, .. })
    }

    /// 需要写进诊断日志的告警。
    pub fn warning(&self) -> Option<&str> {
        match self {
            StartupOutcome::Run { warning, .. } => warning.as_deref(),
            StartupOutcome::AlreadyRunning => None,
        }
    }
}

/// 生产入口：用 [`PRODUCT_KEY`] 走一次启动判定。
pub fn start() -> StartupOutcome {
    start_with(PRODUCT_KEY)
}

/// 可注入产品名的启动判定（测试与隔离验收用）。
pub fn start_with(product: &str) -> StartupOutcome {
    match acquire(product) {
        Acquire::Acquired(guard) => StartupOutcome::Run {
            guard: Some(guard),
            warning: None,
        },
        Acquire::AlreadyRunning => StartupOutcome::AlreadyRunning,
        Acquire::Failed(code) => StartupOutcome::Run {
            guard: None,
            warning: Some(degraded_warning(code)),
        },
    }
}

// ---------------------------------------------------------------------------
// 已有实例的尽力而为：把它的窗口带到前台
// ---------------------------------------------------------------------------

/// 一次“把已有窗口带到前台”的尝试结果。
///
/// 分三档而不是 `Option`：调用方需要区分“找到了并激活”与“找到了但激活失败”——
/// 前者什么都不用做，后者值得记日志；两者都**不影响**退出码。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusAttempt {
    /// 找到窗口并成功请求前台。
    Focused {
        /// 窗口句柄原始值。
        hwnd: isize,
    },
    /// 找到窗口，但激活请求失败（Windows 的前台锁会拒绝）。
    FoundButNotFocused {
        /// 窗口句柄原始值。
        hwnd: isize,
    },
    /// 没找到窗口。**这不是失败**：进程在跑而窗口还没建好是合法中间态。
    NotFound,
}

impl FocusAttempt {
    /// 是否找到了窗口（不论有没有成功激活）。
    pub fn found(self) -> bool {
        !matches!(self, FocusAttempt::NotFound)
    }

    /// 找到的窗口句柄（没找到为 None）。
    pub fn hwnd(self) -> Option<isize> {
        match self {
            FocusAttempt::Focused { hwnd } | FocusAttempt::FoundButNotFocused { hwnd } => Some(hwnd),
            FocusAttempt::NotFound => None,
        }
    }
}

/// 标题匹配：trim 后**精确**相等，空标题一律不匹配。
///
/// 不用前缀/包含匹配：产品名可能是诊断程序标题的前缀，模糊匹配会把探针窗口误认成
/// 主窗口，于是“再启动一次”把已经开着的 Dock 当成“已有实例”而静默退出。
/// 空与空也不成立：GetWindowTextW 对无标题窗口返回空串，若空匹配空，枚举会命中
/// 一大堆无名系统窗口。
pub fn title_matches(actual: &str, want: &str) -> bool {
    let want = want.trim();
    !want.is_empty() && actual.trim() == want
}

/// 找已运行实例的主窗口。
///
/// 类名是**加分项而不是必要条件**：产品可能换类名，但标题是用户可见的身份。
/// `class_name` 为空串时只按标题匹配。返回 None 不是失败（见 [FocusAttempt::NotFound]）。
///
/// 只做**只读**枚举（IsWindowVisible / GetWindowTextW / GetClassNameW），不改任何
/// 窗口属性。
pub fn find_existing_window(class_name: &str, title: &str) -> Option<isize> {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowTextW, IsWindowVisible,
    };
    use windows::core::BOOL;

    struct Context<'a> {
        class_name: &'a str,
        title: &'a str,
        found: Option<isize>,
    }

    unsafe extern "system" fn enum_proc(
        hwnd: windows::Win32::Foundation::HWND,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: data 是调用方栈上的 &mut Context，生命周期覆盖整个枚举。
        let context = &mut *(data.0 as *mut Context<'_>);
        // 不可见窗口不认：Dock 可能被隐藏（用户取消了“启用 Dock”），那时把它当
        // “已运行实例”带出来，用户会看到“启动了但什么都没发生”。
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        let mut title_buffer = [0u16; 512];
        let count = unsafe { GetWindowTextW(hwnd, &mut title_buffer) };
        if count <= 0 {
            return BOOL(1);
        }
        let text = String::from_utf16_lossy(&title_buffer[..count as usize]);
        if !title_matches(&text, context.title) {
            return BOOL(1);
        }
        if !context.class_name.is_empty() {
            let mut class_buffer = [0u16; 256];
            let class_count = unsafe { GetClassNameW(hwnd, &mut class_buffer) };
            let actual = String::from_utf16_lossy(&class_buffer[..class_count.max(0) as usize]);
            if actual != context.class_name {
                return BOOL(1);
            }
        }
        context.found = Some(hwnd.0 as isize);
        BOOL(0) // 找到就停
    }

    let mut context = Context {
        class_name,
        title,
        found: None,
    };
    // SAFETY: 回调只在本次调用期间被同步调用，context 活得比它久。
    let ok = unsafe {
        EnumWindows(
            Some(enum_proc),
            LPARAM(&mut context as *mut Context<'_> as isize),
        )
    };
    if ok.is_err() {
        return None;
    }
    context.found
}

/// 尽力把已有实例的窗口带到前台。**只影响观感，不影响退出码**。
///
/// 只调用 `ShowWindow(SW_RESTORE)` + `SetForegroundWindow`：两者都走几何/z 序路径，
/// 不重建窗口样式。返回真实结果，不把“激活被前台锁拒绝”说成成功。
pub fn focus_existing_window(class_name: &str, title: &str) -> FocusAttempt {
    use windows::Win32::UI::WindowsAndMessaging::{SetForegroundWindow, ShowWindow, SW_RESTORE};

    let Some(raw) = find_existing_window(class_name, title) else {
        return FocusAttempt::NotFound;
    };
    // SAFETY: raw 由 EnumWindows 取得，是枚举期间存活的窗口句柄；即使窗口在枚举后
    // 销毁，下面两个调用也只会返回失败，不会崩溃。
    let hwnd = windows::Win32::Foundation::HWND(raw as *mut core::ffi::c_void);
    let restored = unsafe { ShowWindow(hwnd, SW_RESTORE) }.as_bool();
    let foreground = unsafe { SetForegroundWindow(hwnd) }.as_bool();
    if restored && foreground {
        FocusAttempt::Focused { hwnd: raw }
    } else {
        FocusAttempt::FoundButNotFocused { hwnd: raw }
    }
}

/// 降级告警文案。必须能定位（带错误码）并说明影响。
pub fn degraded_warning(code: u32) -> String {
    format!(
        "单实例互斥体创建失败（Windows 错误码 {code}），本次启动可能与其他实例并存。\
         这不阻止使用，但同一份配置可能被两个进程同时写。"
    )
}
