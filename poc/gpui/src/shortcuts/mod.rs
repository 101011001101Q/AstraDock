//! 快捷方式服务：解析、启动、图标与程序组编排（批次 2 的独立 Win32 模块）。
//!
//! # 模块分工（写入范围互斥）
//!
//! | 文件 | 职责 | 碰 Win32 |
//! |---|---|---|
//! | model.rs | 纯数据：AppKind / ShortcutEntry / 启动结果 / 图标请求 | 否 |
//! | resolve.rs | 路径到 ShortcutEntry（IShellLinkW / .url INI / AppsFolder） | 是 |
//! | launcher.rs | 启动决策：分流、参数引号、740 回退、失败归因 | 否（可注入） |
//! | launch_win32.rs | 上述决策的 Win32 实现（CreateProcessW / ShellExecuteExW / UWP） | 是 |
//! | icon.rs | 路径到 RGBA 图标（四级降级链）与纯像素工具 | 是 |
//! | group.rs | 单/多成员快照、顺序派发、逐项结果、队列去重 | 否 |
//! | launch_plan.rs | 一次点击的完整编排（读一次配置、逐项聚合） | 否 |
//!
//! **model / launcher / group / launch_plan 故意不碰 Win32**：它们承载最容易出错的
//! 逻辑（id 生成、引号规则、回退判据、顺序与失败语义），纯函数与注入点才能把这些
//! 边界穷举覆盖，而 Win32 那层只能靠受控 fixture 与实机探针。
//!
//! # 接线边界（主控负责）
//!
//! 本模块**不**读用户配置、**不**解析真实用户绑定、**不**启动真实应用。调用方需要：
//!
//! 1. 在 GPUI 的 lib.rs 中声明 mod shortcuts;（整合入口，本批不写）；
//! 2. 在 Cargo.toml 的 windows 依赖中启用本节报告列出的 feature（本批不写）；
//! 3. 由配置模块提供 ConfigLoader 的本地设置实现；
//! 4. 由主控把点击事件接到 launch_plan::execute_launch。
//!
//! # 线程模型
//!
//! COM 相关入口（解析 .lnk / ShellExecuteExW / UWP 激活）都在**调用线程**上自己进
//! 出 ComScope，不假设上层初始化过，也不把别人的 MTA 计数减掉。执行编排是同步的：
//! 调用方负责把它放到 UI 线程之外。

pub mod group;
pub mod icon;
pub mod launch_plan;
pub mod launch_win32;
pub mod launcher;
pub mod model;
pub mod resolve;

pub use group::{
    canonical_guard_instance, guard_instance_for, GroupDispatch, GroupLaunchCoordinator,
    GroupLaunchResult, GroupQueueSnapshot, GroupSnapshotError, GroupMember, LaunchBackend,
    MemberOutcome, TargetProvenance, MAX_GROUP_MEMBERS,
};
pub use icon::{
    bgra_to_rgba_in_place, clamp_size, extract_icon, extract_icon_at_native_size, mask_to_alpha,
    normalize_path, ExtractError, ExtractMethod, ExtractOutcome, ForceMethod, RgbaImage,
    MAX_NATIVE_SIZE,
};
pub use launch_plan::{
    aggregate, execute_launch, ConfigLoader, EntryResolver, LaunchResult, MemberResult, PlanBinding,
    PlanMember,
};
pub use launcher::{
    build_command_line, build_shell_parameters, classify_create_failure, launch, launch_exe,
    launch_exe_with, launch_resolved, needs_quoting, quote_arg, shell_exec_err_text,
    shell_failure_text, CreateFailure, ProcessBackend,
    ELEVATION_REQUIRED_HRESULT, UAC_CANCELLED_HRESULT,
};
pub use model::{
    compute_target_exists, is_shell_namespace_path, sha256_hex, AppKind, IconRequest, LaunchOutcome,
    ShortcutEntry, UNRELIABLE_TARGET_WARNINGS,
};
pub use resolve::{
    classify_by_string, default_name, expand_env_vars, format_hresult, normalize_source,
    parse_url_file, resolve, resolve_many, split_command_line_args, to_windows_path,
    url_from_bytes, ComScope, SourceKind,
};
