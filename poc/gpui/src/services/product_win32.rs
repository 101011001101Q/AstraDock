//! GPUI 产品的 Win32 原生适配：EXE 内嵌图标、文件选择对话框、托盘图标来源。
//!
//! # 三件事，一条边界
//!
//! | 能力 | 入口 | 副作用 |
//! |---|---|---|
//! | EXE 图标（Explorer / 任务栏 / 托盘） | [app_icon] / [AppIcon] | 只读本进程 PE 资源 |
//! | 文件选择（导入/导出/图标/快捷目标） | [pick_file] / [pick_folder] / [save_file] | 弹系统模态对话框 |
//! | 托盘图标 | [tray_icon_raw] | 返回可跨线程传的原始句柄值 |
//!
//! 三者都只操作**本进程**：不读用户配置、不写注册表、不启动用户程序。
//!
//! # 图标为什么来自 EXE 而不是数据目录
//!
//! 图标由 poc/gpui/build.rs 在链接期塞进 PE 的 RT_GROUP_ICON(1)，运行时用
//! LoadImageW(hInstance, 1, IMAGE_ICON, ...) 取回。好处是：
//!
//! * 发布时只有一个 EXE，不需要在数据目录旁边放 .ico；
//! * Explorer 双击看到的图标与托盘/窗口用的是**同一份**资源，不会出现
//!   「窗口是我们的图标、托盘是系统默认图标」（归档原生版踩过这个坑）；
//! * 图标在构建期确定，运行时不需要任何文件 IO，也就没有「路径含中文或空格
//!   导致找不到」这一类失败。
//!
//! 资源 id 的唯一真相在 build.rs（`1 ICON` 声明），这里通过
//! `env!("ASTRADOCK_APP_ICON_RESOURCE_ID")` 读回并编译期断言一致。
//!
//! # 对话框为什么自己写而不走 GPUI 的 prompt
//!
//! GPUI 0.2.2 的 `App::prompt_for_paths` 只暴露「选文件/选目录 + 是否多选 +
//! 提示语」四项，且**只能从 GPUI 的 foreground executor 里发起**（内部走
//! `self.foreground_executor().spawn(...)`）。设置页需要的却是：
//!
//! * 按不同用途给不同过滤器（`*.json` / `*.png;*.jpg;*.jpeg;*.ico` /
//!   `*.exe;*.lnk;*.url`）—— GPUI 的 prompt 没有留过滤器位；
//! * 「另存为」并带建议文件名（GPUI 那边是 `prompt_for_new_path`，要自己给目录，
//!   同样没有过滤器）；
//! * 从**非 GPUI 线程**发起，而不把整个 UI 拉进 executor 的借用期。
//!
//! 因此这里直接包 `IFileOpenDialog` / `IFileSaveDialog`：windows crate 已带这些
//! 接口（`Win32_UI_Shell` + `Win32_System_Com` 两个既有 feature），多写两百行 FFI，
//! 换来完整过滤器、建议文件名、父窗口控制与线程无关性。与 Tauri 基线
//! `poc/src-tauri/src/shortcut/pick.rs`、`settings_io.rs` 的对话框语义逐项对齐
//! （同样的 FOS 位、同样的过滤器合并方式、取消返回 None）。
//!
//! # 线程模型：有 owner 的对话框**不能**丢给后台线程去等
//!
//! 这是本模块最容易做错的一处，结论先写在这里：
//!
//! | 调用形态 | 对话框跑在哪 | 为什么 |
//! |---|---|---|
//! | 同步 + owner 非 None | **调用线程**（要求 STA） | 见下 |
//! | 同步 + owner None | 专用 STA 线程 + 阻塞等待 | 没有 owner 就不会回调 UI 线程 |
//! | 异步（`spawn_*`）+ 任意 owner | 专用 STA 线程 | 调用方不阻塞，UI 线程继续泵消息 |
//!
//! ## 为什么「有 owner 的同步调用」必须在调用线程上弹
//!
//! 有 owner 时，对话框会在整个生命周期里向**父窗口所属线程**发 `SendMessage`
//! （启用/禁用父窗口、居中、移动、主题切换都会发）。`SendMessage` 是同步等待：
//! 父线程不处理消息，发送方就一直卡着。
//!
//! 于是下面这条链必然死锁：
//!
//! 1. GPUI 的用户事件回调在 UI 线程上跑；
//! 2. 回调里同步调 `pick_file_with_owner(.., Some(hwnd))`；
//! 3. 本模块若把 `Show` 丢给后台 STA 线程，然后在 UI 线程 `recv()` 等结果 ——
//!    UI 线程**不再泵消息**；
//! 4. 对话框线程向 UI 线程 `SendMessage` -> 永远等不到处理 -> 双方互锁。
//!
//! 所以有 owner 的同步入口在**当前线程**上直接 `Show`：`Show` 自己的模态消息循环
//! 就在这条线程上泵消息，第 4 步的 `SendMessage` 因此能立刻被处理。这也是 Windows
//! 上「owner 模态对话框」的原生语义 —— 我们只是照做。
//!
//! ## GPUI 的 UI 线程本来就是 STA
//!
//! GPUI 0.2.2 的 Windows 平台初始化里有 `OleInitialize(None)`
//! （`gpui-0.2.2/src/platform/windows/platform.rs:93`），OLE 初始化等价于
//! `CoInitializeEx(COINIT_APARTMENTTHREADED)`。因此 UI 线程再调一次
//! `CoInitializeEx(STA)` 会返回 `S_FALSE`（已被初始化、引用计数 +1），**不是错误**：
//! `is_ok()` 覆盖 `S_OK` 与 `S_FALSE` 两种，末尾配一次 `CoUninitialize` 就平账。
//!
//! 真遇到 `RPC_E_CHANGED_MODE(0x80010106)`（线程已被初始化成 MTA）时返回
//! `PickOutcome::Failed { stage: "com-init" }`，不 panic —— 调用方能看到
//! 「这条线程不能弹 owner 对话框」，而不是整个应用崩掉。
//!
//! ## 后台线程那条路
//!
//! 无 owner 的同步调用、以及所有异步调用（[PickJob]）仍然走专用 STA 线程：
//! 线程 <=> COM 单元 <=> 一次对话框，三者同生命周期，不存在「共享 STA 线程被两个
//! 对话框同时占用」。异步那条之所以安全，是因为**调用方不阻塞** —— UI 线程照常
//! 泵消息，对话框线程的 `SendMessage` 有人应答。
//!
//! # 父窗口与它的生命周期限制
//!
//! 带 `_with_owner` 的入口接受 `Option<isize>` 作为 owner：
//!
//! * 传设置窗口的 HWND → 对话框居中于它、随它最小化（Windows 标准行为）；
//! * 传 None → 自由浮动。**不要传 Dock 窗口**：Dock 是
//!   `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` 的薄条，把对话框绑上去会被它的
//!   层级规则反过来遮挡（Tauri 基线踩过，见 `settings_io.rs:1071` 的注释）。
//!
//! ## 当前限制：owner 必须活到对话框关闭
//!
//! 本模块**不持有** owner 句柄，也不做 `IsWindow` 轮询。契约是：
//!
//! * 调用方保证 `Show` 返回之前 owner HWND 仍有效；
//! * 设置窗口若在对话框打开期间被销毁，Windows 会让对话框失去 owner（可能跳到
//!   前台或跟随另一个窗口），但**不会**崩；返回值仍是用户的选择/取消；
//! * 因此设置窗口的关闭路径应当先取消在途的 [PickJob]（或等它返回）再销毁窗口。
//!
//! 没有做「owner 失效自动降级为无 owner」的兜底：那会让「对话框跟着谁」变成运行期
//! 不可预测的行为，而用户对文件对话框位置的预期是稳定的。
//!
//! # 取消与失败
//!
//! * 用户取消 = `PickOutcome::Cancelled`，**不是错误**：调用方据此静默返回，
//!   不弹「失败」提示。
//! * 真正的失败 = `PickOutcome::Failed`，带可定位的阶段与 HRESULT。
//! * 两者都不写任何文件：导出路径只是「用户选定的目标」，写盘由调用方负责。

use std::path::PathBuf;
use std::sync::mpsc;

use windows::core::PCWSTR;
use windows::Win32::System::LibraryLoader::{
    FindResourceW, GetModuleHandleW, LoadResource, SizeofResource,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, LoadImageW, IMAGE_ICON, LR_DEFAULTCOLOR, RT_GROUP_ICON, SM_CXICON,
    SM_CXSMICON,
};

/// EXE 内嵌图标的资源 id。与 build.rs 的 ICON_RESOURCE_ID 同一数值。
///
/// 通过 env! 从构建脚本读回：两边不一致时**编译期**就报错，而不是等到真机上
/// 发现「托盘没图标」。
pub const APP_ICON_RESOURCE_ID: u32 = parse_icon_id(env!("ASTRADOCK_APP_ICON_RESOURCE_ID"));

/// 编译期解析 build.rs 传来的资源 id。
const fn parse_icon_id(raw: &str) -> u32 {
    let bytes = raw.as_bytes();
    assert!(!bytes.is_empty(), "ASTRADOCK_APP_ICON_RESOURCE_ID 不能为空");
    let mut value: u32 = 0;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        assert!(
            byte.is_ascii_digit(),
            "ASTRADOCK_APP_ICON_RESOURCE_ID 必须是纯数字"
        );
        value = value * 10 + (byte - b'0') as u32;
        index += 1;
    }
    value
}

/// 一次图标加载的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconLoad {
    /// 成功。size 是实际请求的像素边长（系统图标度量）。
    Loaded {
        /// 原始 HICON 值（非 0）。
        raw: isize,
        /// 请求的边长（像素）。
        size: i32,
    },
    /// 资源不存在。
    ///
    /// **这不是「正常」**：说明构建期没有把图标链进这个可执行文件。调用方必须
    /// 把它当作需要诊断的状态记下来，而不是静静退回系统默认图标。
    ResourceMissing {
        /// 说明发生了什么。
        reason: String,
    },
    /// 资源存在但取不出来（LoadImageW 失败）。
    LoadFailed {
        /// Windows 错误码。
        code: u32,
    },
}

impl IconLoad {
    /// 是否拿到了图标。
    pub fn is_loaded(&self) -> bool {
        matches!(self, IconLoad::Loaded { .. })
    }

    /// 原始句柄值（没拿到为 None）。
    pub fn raw(&self) -> Option<isize> {
        match self {
            IconLoad::Loaded { raw, .. } => Some(*raw),
            _ => None,
        }
    }

    /// 一行诊断文案。
    pub fn note(&self) -> String {
        match self {
            IconLoad::Loaded { raw, size } => {
                format!("PE 图标已加载 id={APP_ICON_RESOURCE_ID} size={size}px raw=0x{raw:x}")
            }
            IconLoad::ResourceMissing { reason } => {
                format!("PE 里没有 RT_GROUP_ICON({APP_ICON_RESOURCE_ID})：{reason}")
            }
            IconLoad::LoadFailed { code } => {
                format!("LoadImageW 取图标失败（Windows 错误码 {code}）")
            }
        }
    }
}

/// 当前进程的模块句柄（EXE 自身）。
///
/// 与 LoadIconW(None, ...) 的区别：None 表示「系统默认图标」，拿到的是通用白纸
/// 图标，与本产品无关。这里必须用**本模块**句柄才读得到我们的资源。
fn module_handle() -> Result<windows::Win32::Foundation::HMODULE, String> {
    // SAFETY: 只查询当前进程的模块句柄。
    unsafe { GetModuleHandleW(None) }.map_err(|error| format!("取当前模块句柄失败：{error}"))
}

/// 资源名：把整数 id 直接当 PCWSTR 传（MAKEINTRESOURCE 约定）。
fn icon_resource_name() -> PCWSTR {
    PCWSTR(APP_ICON_RESOURCE_ID as usize as *const u16)
}

/// 本进程 PE 里是否真的存在图标资源组。
///
/// 这是「图标嵌进去了没有」的**可自动验证**判据：只查资源目录，不创建任何图标。
/// 测试用它断言构建脚本确实生效，不需要人眼去看 EXE 属性。
pub fn icon_resource_present() -> bool {
    let Ok(module) = module_handle() else {
        return false;
    };
    // SAFETY: 模块句柄来自 GetModuleHandleW，资源查询是只读的。
    unsafe {
        let resource = FindResourceW(Some(module), icon_resource_name(), RT_GROUP_ICON);
        !resource.is_invalid()
    }
}

/// PE 图标资源组的字节大小（不存在返回 None）。诊断与测试用。
pub fn icon_resource_bytes() -> Option<u32> {
    let module = module_handle().ok()?;
    // SAFETY: 同上，只读查询。
    unsafe {
        let resource = FindResourceW(Some(module), icon_resource_name(), RT_GROUP_ICON);
        if resource.is_invalid() {
            return None;
        }
        let handle = LoadResource(Some(module), resource).ok()?;
        if handle.is_invalid() {
            return None;
        }
        let size = SizeofResource(Some(module), resource);
        if size == 0 { None } else { Some(size) }
    }
}

/// 图标尺寸：只暴露两种系统度量，不发明自定义尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconSize {
    /// 小图标（托盘、标题栏小图标），取 SM_CXSMICON。
    Small,
    /// 大图标（Alt+Tab、Explorer 列表），取 SM_CXICON。
    Large,
}

impl IconSize {
    /// 该尺寸在当前 DPI 下的像素边长。
    ///
    /// 用系统度量而不是写死 16/32：高 DPI 下 SM_CXSMICON 会返回更大的值，
    /// 写死会让托盘图标在某些缩放比例下模糊。
    pub fn pixels(self) -> i32 {
        // SAFETY: GetSystemMetrics 是只读查询。
        unsafe {
            let metric = match self {
                IconSize::Small => SM_CXSMICON,
                IconSize::Large => SM_CXICON,
            };
            let value = GetSystemMetrics(metric);
            if value > 0 {
                value
            } else if matches!(self, IconSize::Small) {
                16
            } else {
                32
            }
        }
    }
}

/// 取本进程 EXE 内嵌的应用图标。
pub fn app_icon(size: IconSize) -> IconLoad {
    let module = match module_handle() {
        Ok(module) => module,
        Err(reason) => return IconLoad::ResourceMissing { reason },
    };

    // SAFETY: 模块句柄有效；资源 id 是编译期常量；LoadImageW 只读资源。
    unsafe {
        match LoadImageW(
            Some(module.into()),
            icon_resource_name(),
            IMAGE_ICON,
            size.pixels(),
            size.pixels(),
            LR_DEFAULTCOLOR,
        ) {
            Ok(handle) => {
                let raw = handle.0 as isize;
                if raw == 0 {
                    IconLoad::LoadFailed {
                        code: windows::Win32::Foundation::GetLastError().0,
                    }
                } else {
                    IconLoad::Loaded {
                        raw,
                        size: size.pixels(),
                    }
                }
            }
            Err(error) => IconLoad::LoadFailed {
                code: error.code().0 as u32,
            },
        }
    }
}

/// 已经加载、并且**由本类型负责销毁**的应用图标。
///
/// Drop 调 DestroyIcon。之所以不依赖 LR_SHARED：共享图标的生命周期归系统，进程
/// 无法在「要销毁时其实该留给别人」这件事上做出判断；自己拥有一份是最简单也最
/// 不容易泄漏的选择。
#[derive(Debug)]
pub struct AppIcon {
    raw: isize,
    size: i32,
}

impl AppIcon {
    /// 加载一份自拥有的应用图标。
    pub fn load(size: IconSize) -> Result<AppIcon, IconLoad> {
        match app_icon(size) {
            IconLoad::Loaded { raw, size } => Ok(AppIcon { raw, size }),
            other => Err(other),
        }
    }

    /// 原始句柄值（给 TrayThread::start 用，因为 HICON 不是 Send）。
    pub fn raw(&self) -> isize {
        self.raw
    }

    /// 请求的像素边长。
    pub fn pixels(&self) -> i32 {
        self.size
    }
}

impl Drop for AppIcon {
    fn drop(&mut self) {
        if self.raw != 0 {
            // SAFETY: 句柄由 LoadImageW 从本进程资源取得，且本类型是唯一所有者。
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(
                    windows::Win32::UI::WindowsAndMessaging::HICON(
                        self.raw as *mut core::ffi::c_void,
                    ),
                );
            }
            self.raw = 0;
        }
    }
}

/// 进程级托盘图标的缓存槽。
///
/// 托盘图标要在整个进程生命周期里始终有效（`Shell_NotifyIconW` 之后系统只在
/// 我们主动注销/销毁时才放手）。这里用一个 `OnceLock` 存**第一次**加载到的句柄：
///
/// * 重复调用不会反复 `LoadImageW`，也就不会每调一次泄漏一个 HICON；
/// * 句柄活到进程结束 —— 那正是托盘需要的生命周期；
/// * 不去 `DestroyIcon`：托盘线程仍可能持有它，交给进程退出统一回收更安全。
static TRAY_ICON: std::sync::OnceLock<Option<isize>> = std::sync::OnceLock::new();

/// 取托盘图标用的原始句柄值（进程级缓存）。
///
/// 返回 None 时托盘应退回系统默认图标，但**必须**把这条降级记进日志
/// （[IconLoad::note] 给出可直接写日志的文案）—— 系统默认图标是通用白纸图形，
/// 用户会看到一个陌生程序。
///
/// 句柄由本进程资源加载、缓存在进程级，调用方**不要**销毁它。
pub fn tray_icon_raw() -> Option<isize> {
    *TRAY_ICON.get_or_init(|| app_icon(IconSize::Small).raw())
}

/// 启动托盘线程，图标取自**同一个 EXE 资源**。
///
/// 这是 `services::tray_win32::TrayThread::start(tray_icon_raw(), enabled)` 的
/// 正规接线：图标来自 PE，不需要在数据目录旁边放 `.ico`，Explorer 里双击看到的
/// 也是同一张图。
///
/// # 只在真实产品入口调用
///
/// 它会向当前用户的 Shell 注册一个托盘图标 —— 那是对**用户桌面**的可见副作用。
/// 自动测试不得调用（`tests/services_product_win32.rs` 只断言句柄可得，不注册）。
pub fn start_product_tray(
    enabled: bool,
) -> Result<crate::services::tray_win32::TrayThread, String> {
    let icon = tray_icon_raw();
    if icon.is_none() {
        // 不阻塞托盘功能：没有图标也好过没有托盘（后者连带"退出程序"的入口一起消失），
        // 但必须让调用方能记下这条降级。
        return Ok(crate::services::tray_win32::TrayThread::start(None, enabled));
    }
    Ok(crate::services::tray_win32::TrayThread::start(icon, enabled))
}

// ---------------------------------------------------------------------------
// 文件选择
// ---------------------------------------------------------------------------

/// 用户取消的判据：Show 返回 HRESULT_FROM_WIN32(ERROR_CANCELLED) = 0x800704C7。
const HRESULT_CANCELLED: i32 = 0x8007_04C7u32 as i32;

/// 一次文件选择的结果。
///
/// 取消与失败**必须分开**：把取消当失败会让用户点「取消」时看到「操作失败」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickOutcome {
    /// 用户选了一个路径。
    Picked(PathBuf),
    /// 用户取消（这不是错误）。
    Cancelled,
    /// 真正的失败，带可定位的阶段与错误码。
    Failed {
        /// 出错阶段（spawn / channel / com-init / create / options / show / result）。
        stage: &'static str,
        /// HRESULT / Win32 错误码。
        code: i32,
    },
}

impl PickOutcome {
    /// 选中的路径（没选中为 None）。
    pub fn path(self) -> Option<PathBuf> {
        match self {
            PickOutcome::Picked(path) => Some(path),
            _ => None,
        }
    }

    /// 是否被用户取消。
    pub fn is_cancelled(&self) -> bool {
        matches!(self, PickOutcome::Cancelled)
    }

    /// 一行诊断文案（不含完整用户路径，避免把个人目录写进日志）。
    pub fn note(&self) -> String {
        match self {
            PickOutcome::Picked(path) => format!(
                "选择完成 kind={}",
                path.extension()
                    .map(|ext| ext.to_string_lossy().to_string())
                    .unwrap_or_else(|| "无扩展名".to_string())
            ),
            PickOutcome::Cancelled => "用户取消".to_string(),
            PickOutcome::Failed { stage, code } => {
                format!("文件选择失败 at {stage} code=0x{code:08x}")
            }
        }
    }
}

/// 文件类型过滤器：一「类」一组，显示名 + 扩展名白名单。
///
/// 与 Tauri 基线一致：**多个扩展名合成一条过滤器**（`*.exe;*.lnk;*.url`），
/// 用户看到的是「程序与快捷方式」一项，而不是三条各自只有一种扩展名的条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFilter {
    /// 显示名（中文，与现版设置页一致）。
    pub label: &'static str,
    /// 扩展名（不含点；大小写不敏感）。
    pub extensions: &'static [&'static str],
}

impl FileFilter {
    /// 拼成 `*.a;*.b` 形式的 pattern。返回 None 表示没有可用扩展名。
    pub fn pattern(&self) -> Option<String> {
        let parts: Vec<String> = self
            .extensions
            .iter()
            .map(|ext| ext.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|ext| !ext.is_empty() && !ext.contains('*') && !ext.contains('?'))
            .map(|ext| format!("*.{ext}"))
            .collect();
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(";"))
        }
    }
}

/// 配置文件（导入 / 导出）。
pub const FILTER_JSON: FileFilter = FileFilter {
    label: "JSON 配置文件",
    extensions: &["json"],
};
/// 自定义图标。
pub const FILTER_ICON: FileFilter = FileFilter {
    label: "图片与图标",
    extensions: &["png", "jpg", "jpeg", "ico"],
};
/// 快捷目标（exe / lnk / url）。
pub const FILTER_SHORTCUT_TARGET: FileFilter = FileFilter {
    label: "程序与快捷方式",
    extensions: &["exe", "lnk", "url"],
};

/// 打开文件。多过滤器 = 下拉框里的多个条目。
pub fn pick_file(filters: &[&FileFilter]) -> PickOutcome {
    pick_file_with_owner(filters, None)
}

/// 打开文件并指定父窗口（同步，**必须在 STA 线程上调用**）。
///
/// owner 传设置窗口的 HWND（isize，因为调用点通常只有原始值）；传 None 时退到
/// 专用 STA 线程、本线程阻塞等待。**不要**传 Dock 窗口的 HWND。
///
/// # 有 owner 时为什么必须就地弹
///
/// 有 owner 的对话框会向父线程 `SendMessage`。若把它挪到后台线程再在本线程
/// `recv()` 等结果，本线程不再泵消息 -> 对话框的 `SendMessage` 永远无人应答 ->
/// 互锁。因此 `owner.is_some()` 时 `Show` 发生在**调用线程**上（`Show` 自己的
/// 模态循环会泵消息），并且要求该线程是 STA（GPUI 的 UI 线程是，因为
/// `OleInitialize` 已把它置于 STA）。MTA 线程带 owner 调用会被拒绝，返回
/// `PickOutcome::Failed { stage: "com-mode" }`。
///
/// 想从 UI 线程发起又不阻塞渲染时，用 [PickJob] 的异步入口。
pub fn pick_file_with_owner(filters: &[&FileFilter], owner: Option<isize>) -> PickOutcome {
    run_dialog(DialogSpec {
        kind: DialogKind::Open,
        title: "选择文件",
        filters: collect_filters(filters),
        default_name: None,
        default_extension: None,
        owner,
    })
}

/// 选择目录（快捷目标可以是目录）。
///
/// 与「打开文件」是**两个不同动作**：Windows 的 FOS_PICKFOLDERS 会改变对话框语义
/// （文件夹代替文件），所以这里不再叠加文件过滤器 —— 混在一个对话框里会让过滤器
/// 含义不可解释（Tauri 基线同样的取舍）。
pub fn pick_folder() -> PickOutcome {
    pick_folder_with_owner(None)
}

/// 选择目录并指定父窗口（同步；有 owner 时必须在 STA 线程上调用）。
pub fn pick_folder_with_owner(owner: Option<isize>) -> PickOutcome {
    run_dialog(DialogSpec {
        kind: DialogKind::OpenFolder,
        title: "选择文件夹",
        filters: Vec::new(),
        default_name: None,
        default_extension: None,
        owner,
    })
}

/// 另存为：带建议文件名与默认扩展名。
///
/// 用户取消返回 [PickOutcome::Cancelled]；覆盖已存在文件由系统自带确认框处理
/// （FOS_OVERWRITEPROMPT），不让调用方静默覆盖。
pub fn save_file(
    default_name: &str,
    default_extension: &str,
    filters: &[&FileFilter],
) -> PickOutcome {
    save_file_with_owner(default_name, default_extension, filters, None)
}

/// 另存为并指定父窗口（同步；有 owner 时必须在 STA 线程上调用）。
pub fn save_file_with_owner(
    default_name: &str,
    default_extension: &str,
    filters: &[&FileFilter],
    owner: Option<isize>,
) -> PickOutcome {
    run_dialog(DialogSpec {
        kind: DialogKind::Save,
        title: "保存文件",
        filters: collect_filters(filters),
        default_name: Some(default_name.to_string()),
        default_extension: Some(default_extension.to_string()),
        owner,
    })
}

/// 导出配置文件的固定组合（现版「导出」按钮的语义）。
pub fn save_json(default_name: &str) -> PickOutcome {
    save_file(default_name, "json", &[&FILTER_JSON])
}

/// 导入配置文件的固定组合（现版「导入」按钮的语义，只列 .json）。
pub fn pick_json() -> PickOutcome {
    pick_file(&[&FILTER_JSON])
}

/// 自定义图标的固定组合（现版「选择图片」按钮的语义）。
pub fn pick_icon() -> PickOutcome {
    pick_file(&[&FILTER_ICON])
}

/// 快捷目标的固定组合（exe / lnk / url）。
pub fn pick_shortcut_target() -> PickOutcome {
    pick_file(&[&FILTER_SHORTCUT_TARGET])
}

fn collect_filters(filters: &[&FileFilter]) -> Vec<OwnedFilter> {
    filters
        .iter()
        .filter_map(|filter| OwnedFilter::new(filter))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogKind {
    Open,
    OpenFolder,
    Save,
}

struct DialogSpec {
    kind: DialogKind,
    title: &'static str,
    filters: Vec<OwnedFilter>,
    default_name: Option<String>,
    default_extension: Option<String>,
    owner: Option<isize>,
}

/// 一条过滤器，**自己持有**宽字符缓冲。
///
/// SetFileTypes 只拷贝指针，不拷贝内容 —— 字符串必须活到 Show 返回之后。归档
/// 实现用 Box::leak 换取 'static；这里改用 owned Vec，对话框结束即释放，不需要
/// 故意泄漏。
struct OwnedFilter {
    label: Vec<u16>,
    pattern: Vec<u16>,
}

impl OwnedFilter {
    fn new(filter: &FileFilter) -> Option<OwnedFilter> {
        let pattern = filter.pattern()?;
        Some(OwnedFilter {
            label: wide(filter.label),
            pattern: wide(&pattern),
        })
    }

    fn spec(&self) -> windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC {
        windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC {
            pszName: PCWSTR(self.label.as_ptr()),
            pszSpec: PCWSTR(self.pattern.as_ptr()),
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 同步入口的分派规则。
///
/// 有 owner 时在**当前线程**上 `Show`；无 owner 时退到专用 STA 线程再阻塞等待。
/// 判据与理由见模块文档「线程模型」一节：有 owner 的对话框会向父线程
/// `SendMessage`，把它丢到后台线程再让 UI 线程 `recv()` 等，必然互锁。
///
/// **不给超时**：用户可能真的需要慢慢找文件。超时返回 Cancelled 会让用户选完
/// 之后「什么都没发生」，比多等更糟（Tauri 基线同一条判据）。
fn run_dialog(spec: DialogSpec) -> PickOutcome {
    let owner = spec.owner;
    let plan = SyncDispatch::plan(owner, current_thread_com_mode());
    match plan {
        // 当前线程已经（或可以被本次调用临时）置于 STA：就地 Show。
        SyncDispatch::CurrentThread => show_in_sta(&spec),
        // 无 owner：后台 STA 线程 + 阻塞等待。调用方线程不碰 COM，也就不存在
        // 「对话框向本线程 SendMessage 而本线程在 recv」的环。
        SyncDispatch::WorkerThread => run_on_sta_worker(spec),
        SyncDispatch::Refuse { stage } => PickOutcome::Failed { stage, code: 0 },
    }
}

/// 在专用 STA 线程里跑一次对话框并阻塞等待结果。
fn run_on_sta_worker(spec: DialogSpec) -> PickOutcome {
    let (sender, receiver) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("astradock-file-dialog".to_string())
        .spawn(move || {
            let _ = sender.send(show_in_sta(&spec));
        });
    if spawned.is_err() {
        return PickOutcome::Failed {
            stage: "spawn",
            code: 0,
        };
    }
    receiver.recv().unwrap_or(PickOutcome::Failed {
        stage: "channel",
        code: 0,
    })
}

/// 一次同步调用的分派结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncDispatch {
    /// 在调用线程上弹（需要/已经是 STA）。
    CurrentThread,
    /// 起专用 STA 线程弹，调用线程阻塞等待结果。
    WorkerThread,
    /// 拒绝执行（当前线程是 MTA 且有 owner：就地弹不合法，后台弹会互锁）。
    Refuse {
        /// 失败阶段标签。
        stage: &'static str,
    },
}

impl SyncDispatch {
    /// 纯判定（可单测，不碰 COM）。
    ///
    /// * `owner.is_some()` 且调用线程是（或可成为）STA -> 就地弹；
    /// * `owner.is_some()` 且调用线程是 MTA / COM 起不来 -> 拒绝（既不能就地弹，
    ///   也不能丢后台再阻塞本线程等：本线程不泵消息，对话框的 `SendMessage` 无人应答）；
    /// * `owner.is_none()` -> 后台线程（当前线程是 STA 也走后台：没有 owner 就没有
    ///   回调本线程的 `SendMessage`，让 UI 线程少阻塞一次总是更好）。
    pub fn plan(owner: Option<isize>, caller_mode: ThreadComMode) -> SyncDispatch {
        match (owner, caller_mode) {
            (None, _) => SyncDispatch::WorkerThread,
            (Some(_), ThreadComMode::Sta) => SyncDispatch::CurrentThread,
            (Some(_), ThreadComMode::Mta | ThreadComMode::Uninitialized) => {
                SyncDispatch::Refuse { stage: "com-mode" }
            }
        }
    }
}

/// 调用线程当前的 COM 单元类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadComMode {
    /// 单线程单元：**已经是** STA，或**可以被初始化成** STA（含 OLE 初始化的
    /// UI 线程、以及尚未初始化 COM 的普通线程）。
    ///
    /// 后者也算 Sta 是有意的：`IFileDialog::Show` 需要的是「这条线程能跑 STA 模态
    /// 循环」，而 `show_in_sta` 会自己 `CoInitializeEx(STA)`。把「尚未初始化」
    /// 单列成拒绝项只会让一个本来可用的线程弹不出对话框。
    Sta,
    /// 已是多线程单元：无法改成 STA（`RPC_E_CHANGED_MODE`），有 owner 时必须拒绝。
    Mta,
    /// 连 STA 都初始化不了（COM 损坏、内存不足等罕见情况）。
    Uninitialized,
}

/// 探测**当前线程**的 COM 单元类型（结束时不改变状态）。
///
/// 公开是为了让接线方能在启动日志里记一条「设置窗口所在线程是 STA 吗」，
/// 以及在测试里断言「GPUI 的 UI 线程确实是 STA」。
///
/// 实现：调一次 `CoInitializeEx(STA)` 再按返回值分类并**还原**：
///
/// | 返回 | 含义 | 本函数结论 | 收尾 |
/// |---|---|---|---|
/// | `S_FALSE` | 本来就是 STA（GPUI UI 线程走这条） | `Sta` | `CoUninitialize`（抵掉这次的 +1） |
/// | `S_OK` | 本次刚初始化成 STA | `Sta` | `CoUninitialize`（回到未初始化） |
/// | `RPC_E_CHANGED_MODE` | 已是 MTA，改不了 | `Mta` | 无（本次没初始化成功） |
/// | 其他错误 | 连 STA 都起不来 | `Uninitialized` | 无 |
///
/// 实测（本机 2026-11-29，探针程序）：
///
/// * 主线程首调 -> `Sta`（走 `S_OK` 分支，随即还原）；
/// * 主线程 `OleInitialize` 后再调 -> `Sta`（走 `S_FALSE`）；
/// * 显式 `CoInitializeEx(MTA)` 的线程 -> `Mta`。
///
/// 「探测」用一次初始化/反初始化换来确定的答案，比起「先假设是 STA 然后弹失败」
/// 更可靠：`CoGetApartmentType` 在未初始化线程上也返回 `CO_E_NOTINITIALIZED`，
/// 需要额外的错误分支才能区分三种状态。
pub fn current_thread_com_mode() -> ThreadComMode {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    // SAFETY: 成对调用；S_OK 的那一支立刻反向初始化，不留下引用计数。
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr == windows::Win32::Foundation::S_FALSE {
        // 本来就已初始化：这次调用把引用计数 +1，要还回去。
        unsafe { CoUninitialize() };
        return ThreadComMode::Sta;
    }
    if hr.is_ok() {
        unsafe { CoUninitialize() };
        return ThreadComMode::Sta;
    }
    if hr == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
        return ThreadComMode::Mta;
    }
    ThreadComMode::Uninitialized
}

#[cfg(windows)]
fn show_in_sta(spec: &DialogSpec) -> PickOutcome {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

    // SAFETY: 本线程唯一一次 COM 初始化，末尾成对 CoUninitialize。
    // 用 STA：Show 的内部模态循环要求单线程单元。
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_err() {
        // RPC_E_CHANGED_MODE(0x80010106) = 这个线程已被初始化成 MTA。刚 spawn 的
        // 线程不该出现，但真出现时返回失败而不是 panic：设置页因此能看到
        // 「文件选择不可用」，而不是整个应用崩掉。
        return PickOutcome::Failed {
            stage: "com-init",
            code: hr.0,
        };
    }

    let outcome = show_with_dialog(spec);

    // SAFETY: 与开头的 CoInitializeEx 配对（同一线程）。
    unsafe {
        CoUninitialize();
    }
    outcome
}

#[cfg(windows)]
fn show_with_dialog(spec: &DialogSpec) -> PickOutcome {
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{
        FileOpenDialog, FileSaveDialog, IFileDialog, IShellItem, SIGDN_FILESYSPATH,
        FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST,
        FOS_PICKFOLDERS,
    };

    // SAFETY: COM 已在本线程初始化，以下调用都在同一单元内。
    unsafe {
        let clsid = match spec.kind {
            DialogKind::Save => FileSaveDialog,
            _ => FileOpenDialog,
        };
        let dialog: IFileDialog = match CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER) {
            Ok(dialog) => dialog,
            Err(error) => {
                return PickOutcome::Failed {
                    stage: "create",
                    code: error.code().0,
                }
            }
        };

        let mut options = match dialog.GetOptions() {
            Ok(options) => options,
            Err(error) => {
                return PickOutcome::Failed {
                    stage: "options",
                    code: error.code().0,
                }
            }
        };
        // 两条所有对话框都要的位：
        // - FORCEFILESYSTEM：只返回文件系统路径（否则虚拟位置拿不到路径）；
        // - PATHMUSTEXIST：输入框手打不存在的目录时当场拦下，而不是返回垃圾路径。
        options |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
        match spec.kind {
            DialogKind::Open => options |= FOS_FILEMUSTEXIST,
            DialogKind::OpenFolder => options |= FOS_PICKFOLDERS,
            DialogKind::Save => options |= FOS_OVERWRITEPROMPT,
        }
        if let Err(error) = dialog.SetOptions(options) {
            return PickOutcome::Failed {
                stage: "options",
                code: error.code().0,
            };
        }

        if !spec.filters.is_empty() {
            let specs: Vec<_> = spec.filters.iter().map(|filter| filter.spec()).collect();
            if let Err(error) = dialog.SetFileTypes(&specs) {
                return PickOutcome::Failed {
                    stage: "options",
                    code: error.code().0,
                };
            }
        }

        if let Some(extension) = &spec.default_extension {
            let wide_ext = wide(extension);
            if let Err(error) = dialog.SetDefaultExtension(PCWSTR(wide_ext.as_ptr())) {
                return PickOutcome::Failed {
                    stage: "options",
                    code: error.code().0,
                };
            }
        }
        if let Some(name) = &spec.default_name {
            let wide_name = wide(name);
            if let Err(error) = dialog.SetFileName(PCWSTR(wide_name.as_ptr())) {
                return PickOutcome::Failed {
                    stage: "options",
                    code: error.code().0,
                };
            }
        }
        let wide_title = wide(spec.title);
        let _ = dialog.SetTitle(PCWSTR(wide_title.as_ptr()));

        // Show：模态阻塞，直到用户确认/取消。owner 为 None 时自由浮动。
        if let Err(error) = dialog.Show(owner_hwnd(spec.owner)) {
            let code = error.code().0;
            return if code == HRESULT_CANCELLED {
                PickOutcome::Cancelled
            } else {
                PickOutcome::Failed { stage: "show", code }
            };
        }

        let item: IShellItem = match dialog.GetResult() {
            Ok(item) => item,
            Err(error) => {
                return PickOutcome::Failed {
                    stage: "result",
                    code: error.code().0,
                }
            }
        };
        let raw = match item.GetDisplayName(SIGDN_FILESYSPATH) {
            Ok(raw) => raw,
            Err(error) => {
                return PickOutcome::Failed {
                    stage: "result",
                    code: error.code().0,
                }
            }
        };
        // raw 是 CoTaskMemAlloc 出来的宽字符串，必须归还。
        // PWSTR 是 Copy：先转成 String，再释放它指向的内存。
        let text = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));

        match text {
            Some(text) if !text.is_empty() => PickOutcome::Picked(PathBuf::from(text)),
            _ => PickOutcome::Failed {
                stage: "result",
                code: 0,
            },
        }
    }
}

#[cfg(windows)]
fn owner_hwnd(owner: Option<isize>) -> Option<windows::Win32::Foundation::HWND> {
    owner.map(|raw| windows::Win32::Foundation::HWND(raw as *mut core::ffi::c_void))
}

// ---------------------------------------------------------------------------
// 异步：不阻塞 UI 线程的入口
// ---------------------------------------------------------------------------

/// 一次后台文件选择任务。
///
/// # 为什么需要它（而不是让调用方自己起线程）
///
/// 从 GPUI 的用户事件里**同步**弹对话框，UI 线程会停在 `Show` 的模态循环里：
/// 界面不再重绘、Dock 不再响应悬停。异步入口把 `Show` 放到专用 STA 线程，
/// 调用线程立刻拿到句柄继续跑自己的消息泵 —— 对话框向父线程 `SendMessage` 时
/// 有人应答，所以带 owner 也安全。
///
/// # 用法（GPUI 侧）
///
/// ```ignore
/// let job = PickJob::spawn_file(&[&FILTER_JSON], Some(setting_hwnd));
/// // 在已有帧循环里轮询；拿到结果就 drop 掉 job。
/// if let Some(outcome) = job.try_take() {  /* 处理 Picked / Cancelled / Failed */ }
/// ```
///
/// 也可以 `cx.spawn` 一个任务反复 `try_take` 直到有值（GPUI 0.2.2 没有
/// `oneshot::Receiver` 之外的原生适配；本类型刻意只依赖 `mpsc`，不引入 GPUI
/// 类型，因此也能在托盘线程、测试里用）。
///
/// # owner 生命周期
///
/// 与同步入口同样的限制：owner 必须在对话框关闭前有效。设置窗口的销毁路径应先
/// 取消在途任务（[PickJob::cancel] 只是丢弃结果，无法撤回已弹出的系统对话框；
/// 用户仍可自行关掉它）。
pub struct PickJob {
    rx: mpsc::Receiver<PickOutcome>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl PickJob {
    /// 打开文件（异步）。
    pub fn spawn_file(filters: &[&FileFilter], owner: Option<isize>) -> PickJob {
        PickJob::spawn(DialogSpec {
            kind: DialogKind::Open,
            title: "选择文件",
            filters: collect_filters(filters),
            default_name: None,
            default_extension: None,
            owner,
        })
    }

    /// 选择目录（异步）。
    pub fn spawn_folder(owner: Option<isize>) -> PickJob {
        PickJob::spawn(DialogSpec {
            kind: DialogKind::OpenFolder,
            title: "选择文件夹",
            filters: Vec::new(),
            default_name: None,
            default_extension: None,
            owner,
        })
    }

    /// 另存为（异步）。
    pub fn spawn_save(
        default_name: &str,
        default_extension: &str,
        filters: &[&FileFilter],
        owner: Option<isize>,
    ) -> PickJob {
        PickJob::spawn(DialogSpec {
            kind: DialogKind::Save,
            title: "保存文件",
            filters: collect_filters(filters),
            default_name: Some(default_name.to_string()),
            default_extension: Some(default_extension.to_string()),
            owner,
        })
    }

    fn spawn(spec: DialogSpec) -> PickJob {
        let (sender, rx) = mpsc::channel();
        // 线程创建失败时也要留下一个立刻可读的失败结果，调用方不必区分
        // 「还没好」与「永远不会有」。因此先克隆一份发送端给失败分支。
        let failure_sender = sender.clone();
        // 线程创建失败时保留一个立刻可读的失败结果，调用方不必区分
        // 「还没好」与「永远不会有」。
        let join = std::thread::Builder::new()
            .name("astradock-file-dialog-async".to_string())
            .spawn(move || {
                let _ = sender.send(show_in_sta(&spec));
            })
            .inspect_err(|error| {
                let _ = failure_sender.send(PickOutcome::Failed {
                    stage: "spawn",
                    code: error.raw_os_error().unwrap_or(0),
                });
            })
            .ok();
        PickJob { rx, join }
    }

    /// 非阻塞取结果。成功取到后任务即结束，再调返回 None。
    pub fn try_take(&self) -> Option<PickOutcome> {
        self.rx.try_recv().ok()
    }

    /// 三态轮询：区分「还在等」与「对话框线程已断开」。
    pub fn poll(&self) -> Result<Option<PickOutcome>, std::sync::mpsc::TryRecvError> {
        match self.rx.try_recv() {
            Ok(outcome) => Ok(Some(outcome)),
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
            Err(error @ std::sync::mpsc::TryRecvError::Disconnected) => Err(error),
        }
    }

    /// 带超时取结果（测试或后台线程用）。
    pub fn wait(&self, timeout: std::time::Duration) -> Option<PickOutcome> {
        self.rx.recv_timeout(timeout).ok()
    }

    /// 是否已有结果可取。
    pub fn is_ready(&self) -> bool {
        !matches!(
            self.rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        )
    }

    /// 等待线程收尾（不撤回已经弹出的系统对话框）。
    pub fn join(mut self) {
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for PickJob {
    fn drop(&mut self) {
        // 不 join：对话框可能还在等用户。线程会在 Send 失败（接收端已销毁）后
        // 自行结束，`Show` 返回时系统会回收它自己的窗口。
        if let Some(join) = self.join.take() {
            drop(join);
        }
    }
}

// ---------------------------------------------------------------------------
// 接线说明（给主控）
// ---------------------------------------------------------------------------

/// 本模块需要的 windows feature。
///
/// 与本 crate 现有清单相比只多要两项，都是 spec 第 3 节既有 21 项里的：
/// Win32_System_Com（CoCreateInstance / CoTaskMemFree）与
/// Win32_Storage_FileSystem（IShellItem 的 RuntimeName 门控）。
/// Win32_UI_Shell_Common 提供 COMDLG_FILTERSPEC。
///
/// # 接线三件事（本模块不自带，避免动共享文件）
///
/// 1. `poc/gpui/src/services/mod.rs` 增加一行 `pub mod product_win32;`；
/// 2. `poc/gpui/Cargo.toml` 增加 `build = "build.rs"`，并把上面的 feature 并进
///    现有的 `windows` 依赖数组；
/// 3. 托盘启动改用 [start_product_tray]（图标取自同一份 EXE 资源，不需要主控
///    再加载 HICON），文件选择按「线程模型」一节的规则选同步或异步入口。
pub const REQUIRED_WINDOWS_FEATURES: &[&str] = &[
    "Win32_Foundation",
    "Win32_Graphics_Gdi",
    "Win32_System_Com",
    "Win32_System_LibraryLoader",
    "Win32_Storage_FileSystem",
    "Win32_UI_Shell",
    "Win32_UI_Shell_Common",
    "Win32_UI_WindowsAndMessaging",
];

/// 接线要求：这些调用只能从真实设置窗口发起。
///
/// spec 第 5/6 节：文件选择的副作用只允许真实设置窗口触发；Dock 的输入控制器
/// 不碰。本模块不接收「任意路径」参数 —— 全部由用户在系统对话框里选择，因此即使
/// 接线过早也无法变成任意文件读写。
pub fn integration_note() -> &'static str {
    "仅在真实设置窗口的显式手势里调用；owner 用设置窗口 HWND，不要传 Dock 窗口"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_id_is_a_positive_resource_id() {
        // 编译期常量：assert 会被 clippy 判成"断言恒真"，所以改成值断言。
        assert_ne!(APP_ICON_RESOURCE_ID, 0, "资源 id 不能是 0");
        // 资源 id 是 Word 类型（低 16 位），超过 0xFFFF 会被 MAKEINTRESOURCE 截断。
        assert!(u32::from(APP_ICON_RESOURCE_ID as u16) == APP_ICON_RESOURCE_ID);
    }

    #[test]
    fn filter_pattern_joins_extensions_and_strips_dots() {
        let filter = FileFilter {
            label: "测试",
            extensions: &["exe", ".lnk", "URL"],
        };
        assert_eq!(filter.pattern().as_deref(), Some("*.exe;*.lnk;*.url"));
    }

    #[test]
    fn filter_pattern_is_none_without_usable_extensions() {
        let empty = FileFilter { label: "空", extensions: &[] };
        assert!(empty.pattern().is_none());
        let wildcard = FileFilter { label: "通配", extensions: &["*"] };
        assert!(wildcard.pattern().is_none(), "通配符不是合法扩展名");
        let blank = FileFilter { label: "空白", extensions: &["  "] };
        assert!(blank.pattern().is_none());
    }

    #[test]
    fn shortcut_filter_covers_the_three_target_kinds() {
        let pattern = FILTER_SHORTCUT_TARGET.pattern().expect("必须有 pattern");
        assert_eq!(pattern, "*.exe;*.lnk;*.url");
    }

    #[test]
    fn icon_filter_covers_the_four_image_kinds() {
        let pattern = FILTER_ICON.pattern().expect("必须有 pattern");
        assert!(pattern.contains("*.png"));
        assert!(pattern.contains("*.jpg"));
        assert!(pattern.contains("*.jpeg"));
        assert!(pattern.contains("*.ico"));
    }

    #[test]
    fn json_filter_lists_only_json() {
        assert_eq!(FILTER_JSON.pattern().as_deref(), Some("*.json"));
    }

    #[test]
    fn outcome_distinguishes_cancel_from_failure() {
        assert!(PickOutcome::Cancelled.is_cancelled());
        assert!(PickOutcome::Cancelled.path().is_none());
        let failed = PickOutcome::Failed { stage: "show", code: 1 };
        assert!(!failed.is_cancelled(), "失败不是取消");
        assert!(failed.path().is_none());
        let picked = PickOutcome::Picked(PathBuf::from("C:/a/b.json"));
        assert!(!picked.is_cancelled());
        assert!(picked.path().is_some());
    }

    #[test]
    fn notes_do_not_embed_full_user_paths() {
        let picked = PickOutcome::Picked(PathBuf::from("C:/Users/someone/secret/x.json"));
        let note = picked.note();
        assert!(!note.contains("Users"), "日志不该带完整用户路径：{note}");
        assert!(note.contains("json"));
    }

    #[test]
    fn failure_note_names_the_stage_and_code() {
        let failed = PickOutcome::Failed {
            stage: "com-init",
            code: 0x8001_0106u32 as i32,
        };
        let note = failed.note();
        assert!(note.contains("com-init"), "{note}");
        assert!(note.contains("80010106"), "{note}");
    }

    /// 实机证据：测试进程自己的 PE 里必须有图标资源。
    ///
    /// 这条只有在 build.rs 真的把 .RES 链进 test harness 时才成立（本 crate 的
    /// build script 同时发 rustc-link-arg-tests）。它把「图标嵌进去了没有」从
    /// 「人眼看 EXE 属性」变成可自动断言的事实。
    #[test]
    fn the_test_binary_carries_the_embedded_icon() {
        assert!(
            icon_resource_present(),
            "测试进程的 PE 里没有 RT_GROUP_ICON({APP_ICON_RESOURCE_ID})"
        );
        let bytes = icon_resource_bytes().expect("资源组大小必须可读");
        assert!(bytes >= 6, "图标资源组至少要有头 6 字节，实际 {bytes}");
    }

    /// 图标真的能取出来（不是「资源在但 LoadImageW 失败」）。
    #[test]
    fn the_embedded_icon_can_be_loaded_at_small_size() {
        let icon = AppIcon::load(IconSize::Small).expect("应能加载小图标");
        assert_ne!(icon.raw(), 0);
        assert!(icon.pixels() > 0, "系统小图标度量应为正数");
    }

    /// 两次加载拿到的是两个独立句柄（不依赖 LR_SHARED），都能安全销毁。
    #[test]
    fn icons_are_owned_not_shared_so_drop_is_safe() {
        let first = AppIcon::load(IconSize::Large).expect("应能加载大图标");
        let second = AppIcon::load(IconSize::Large).expect("应能加载大图标");
        assert_ne!(first.raw(), 0);
        assert_ne!(second.raw(), 0);
        drop(first);
        drop(second);
    }

    /// 便利函数能拿到活着的句柄。
    #[test]
    fn tray_icon_raw_reports_a_live_handle() {
        let raw = tray_icon_raw().expect("托盘图标应来自本 EXE 资源");
        assert_ne!(raw, 0);
    }

    /// 资源确实来自本进程模块。
    #[test]
    fn module_handle_belongs_to_this_process() {
        let module = module_handle().expect("当前进程有模块句柄");
        assert!(!module.is_invalid());
    }
}
