//! GPUI 迁移的 Windows 平台服务层（F01 / F19 / F26 与系统托盘）。
//!
//! # 范围
//!
//! 本目录只实现"平台服务"：单实例锁、托盘图标与菜单、开机自启、进程快照与
//! 运行状态限频策略。它**不**读配置、**不**建窗口、**不**驱动渲染，也不做
//! 快捷方式解析与程序启动。所有用户可见的决定（是否启用 Dock、恢复哪一屏、
//! 是否打开设置）都以纯数据（[`tray::TrayEffect`]）交回应用层执行。
//!
//! | 模块 | 对应功能 | 副作用 |
//! |---|---|---|
//! | [`instance`] | F01 单实例 | 命名互斥体（会话内，进程退出即释放） |
//! | [`tray`] / [`tray_win32`] | 托盘菜单 | 托盘图标注册（仅在产品进程里调用） |
//! | [`autostart`] | F19 开机自启 | 仅在显式 `set_enabled` 时写 HKCU Run 值 |
//! | [`process_snapshot`] | F26 共享全路径快照 | 只读进程枚举 |
//! | [`running_status`] | F26 运行状态判定 | 无（纯状态机） |
//! | [`job`] | 线程解绑 | 可取消的后台任务 |
//! | [`harness`] | 测试替身 | 全部在内存里，无系统副作用 |
//!
//! # 接入约定（主控接线）
//!
//! 1. `poc/gpui/src/lib.rs` 增加 `pub mod services;`。
//! 2. `poc/gpui/Cargo.toml` 的 `windows` 依赖把版本钉到 **0.61**，并补齐
//!    [`REQUIRED_WINDOWS_FEATURES`] 中列出的 feature。全部是 spec §3 "既有
//!    21 项" 里本来就有的项，不新增 crate、不升级版本。
//! 3. 根 `AstraDock.ico` 由主控在应用启动时载入，作为 `HICON` 传给
//!    [`tray_win32::TrayIcon::create`]（本模块不读图标文件）。
//!
//! # 测试边界
//!
//! 单元/集成测试只使用 [`harness`] 里的内存替身：不枚举用户进程、不写真实
//! 注册表、不注册托盘图标。唯一会碰系统的是 F01 的命名互斥体测试——它只创建
//! 当前会话内的内核对象并在 drop 时释放，不产生持久状态。
//!
//! # 线程与资源
//!
//! * [`job::Job`]：可取消的后台任务，Drop 时先置取消位再 join。
//! * [`tray_win32::TrayThread`]：托盘线程 + 消息泵，`shutdown()` 投递
//!   `WM_QUIT` 并 join；Drop 同样收尾。
//! * [`running_status::RunningStatusSampler`]：进程内采样线程（不是系统服务，
//!   不生成外部进程），收到关闭命令或 Drop 时退出。
//! * 同步 API（[`instance::acquire`]、[`autostart::status`] 等）保持无隐藏
//!   线程；需要异步时用 [`autostart::AutostartJob`]。

pub mod activation;
pub mod autostart;
pub mod click_sound;
pub mod harness;
pub mod icon_art;
pub mod instance;
pub mod job;
pub mod process_snapshot;
pub mod process_snapshot_win32;
pub mod product_startup;
pub mod product_win32;
pub mod running_status;
pub mod shortcut_runtime;
pub mod summon_runtime;
pub mod tray;
pub mod tray_win32;

/// 本目录编译所需的 `windows` 0.61 feature（由主控写进 `poc/gpui/Cargo.toml`）。
///
/// 这一组是**按实际调用面实测**的结果（`cargo check` 逐项删减验证）：
///
/// * `Win32_Foundation`：HANDLE/HWND/LPARAM/WPARAM/WIN32_ERROR。
/// * `Win32_Graphics_Gdi`：`WNDCLASSEXW` 的 `hbrBackground: HBRUSH` 字段把
///   `RegisterClassExW` 整体门控在这里——没有它连托盘消息窗都注册不了。
/// * `Win32_Security`：`CreateMutexW` 的 `SECURITY_ATTRIBUTES` 参数。
/// * `Win32_System_Diagnostics_ToolHelp`：F26 进程快照。
/// * `Win32_System_LibraryLoader`：`GetModuleHandleW`。
/// * `Win32_System_Registry`：F19 自启的 Run 值读写。
/// * `Win32_System_Threading`：互斥体、进程路径查询、线程 id。
/// * `Win32_UI_Shell`：`Shell_NotifyIconW` / `NOTIFYICONDATAW`。
/// * `Win32_UI_WindowsAndMessaging`：窗口、菜单、消息泵。
///
/// 全部在 spec §3 的“既有 21 项”清单内，不新增 crate、不升级版本。
pub const REQUIRED_WINDOWS_FEATURES: &[&str] = &[
    "Win32_Foundation",
    "Win32_Graphics_Gdi",
    "Win32_Security",
    "Win32_System_Diagnostics_ToolHelp",
    "Win32_System_LibraryLoader",
    "Win32_System_Registry",
    "Win32_System_Threading",
    "Win32_UI_Shell",
    "Win32_UI_WindowsAndMessaging",
];
