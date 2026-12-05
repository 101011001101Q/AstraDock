//! 纯数据模型：`AppKind` / `ShortcutEntry` / 启动结果 / 图标请求。
//!
//! # 为什么单独一层
//!
//! 这些类型同时出现在三处：Win32 解析层、启动层、以及由配置模块负责的落盘
//! JSON。它们必须逐字段一致，否则序列化会静默丢字段，而表现只是
//! 「某个功能没反应」。所以本层零 Win32、零 IO、零 GPUI —— 可以纯逻辑单测。
//!
//! # 「解析成功但目标已失效」
//!
//! 用户卸载了软件，绑定还在配置里。这里刻意**不**丢弃记录，而是保留并标记
//! `target_exists: false`：UI 灰化、点击时给出明确原因。删掉记录会让用户
//! 重装软件后发现图标消失、还得重新添加。
//!
//! # 与 Tauri 基线的关系
//!
//! 行为逐条对齐 `poc/src-tauri/src/shortcut/model.rs`：
//! `id_for` 的归一化规则、`kind_str` 字面量、`persistent_target` 的三条
//! 不可信告警前缀、`compute_target_exists` 的五类判据。字段名与取值必须
//! 逐字一致，否则读同一份配置会得到两种解释。

use std::path::PathBuf;

/// 一个可启动目标。
///
/// 五类目标没有共同的启动 API，所以必须分类建模，而不是统一成一个路径：
///
/// | 类别 | 启动方式 |
/// |---|---|
/// | `Exe` | `CreateProcessW`（不经 shell） |
/// | `Lnk` | `ShellExecuteExW`（`.lnk` 不是 PE 映像） |
/// | `AppsFolder` | `IApplicationActivationManager`（UWP 无可靠路径） |
/// | `Url` | `ShellExecuteExW` + `open`（尊重默认浏览器） |
/// | `Folder` | `ShellExecuteExW` + `explore` |
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppKind {
    /// 直接指向一个可执行文件。
    Exe {
        target: PathBuf,
        args: Vec<String>,
        cwd: Option<PathBuf>,
    },

    /// Windows 快捷方式（`.lnk`）。
    ///
    /// 存**解析结果**而不只是 `.lnk` 路径：`.lnk` 可能被用户删掉，但已经
    /// 解析出来的 `target` 仍然可以启动（F25「已保存目标」语义）。
    Lnk {
        path: PathBuf,
        target: PathBuf,
        args: Vec<String>,
        cwd: Option<PathBuf>,
        /// `IShellLinkW::GetIconLocation` 的结果。
        ///
        /// **index 可能是负数**（实测 `-114`）：负数表示「按资源 ID 而非
        /// 序号取图标」。用 `i32` 承载就是为了能原样存下来。
        icon_location: Option<(PathBuf, i32)>,
    },

    /// UWP / Microsoft Store 应用，用 AppUserModelID 而不是路径。
    AppsFolder { app_user_model_id: String },

    /// 网址（`.url` 文件或用户直接填的）。
    Url { url: String },

    /// 文件夹（资源管理器打开）。
    Folder { path: PathBuf },
}

impl AppKind {
    /// 这台目标「本体」的路径，用于存在性检查与缓存键。
    ///
    /// 返回 `None` 表示这类目标没有对应的文件系统路径（UWP / URL）。
    pub fn primary_path(&self) -> Option<&PathBuf> {
        match self {
            AppKind::Exe { target, .. } => Some(target),
            AppKind::Lnk { target, .. } => Some(target),
            AppKind::AppsFolder { .. } => None,
            AppKind::Url { .. } => None,
            AppKind::Folder { path } => Some(path),
        }
    }

    /// 序列化用的 `kind` 判别值。
    ///
    /// 单独提供一份是为了让落盘层在**只存了 kind 字符串**的降级路径上也能
    /// 用同一份字面量，避免两处手写字符串漂移。
    pub fn kind_str(&self) -> &'static str {
        match self {
            AppKind::Exe { .. } => "exe",
            AppKind::Lnk { .. } => "lnk",
            AppKind::AppsFolder { .. } => "appsFolder",
            AppKind::Url { .. } => "url",
            AppKind::Folder { .. } => "folder",
        }
    }

    /// 面向用户的「实际启动了什么」。UWP 没有路径，用 AUMID；URL 用 URL。
    pub fn display_target(&self, source: &str) -> String {
        match self {
            AppKind::AppsFolder { app_user_model_id } => app_user_model_id.clone(),
            AppKind::Url { url } => url.clone(),
            other => other
                .primary_path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| source.to_string()),
        }
    }
}

/// 解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutEntry {
    /// 稳定 id：`sha256(归一化 source)` 前 16 位十六进制。
    ///
    /// **用 id 而不是槽位号做主键**：拖动排序后槽位号会变，用槽位号做键
    /// 会让「拖一下图标，绑定的程序全错位」。
    pub id: String,

    /// 用户可见名。默认取文件基名（去掉扩展名），用户可改。
    pub name: String,

    pub kind: AppKind,

    /// 添加时的来源路径（.lnk 路径 / exe 路径 / shell:AppsFolder 形式）。
    ///
    /// 与 `kind` 里的 `target` 不同：这个是「用户当初选了什么」，
    /// 那个是「解析出来要启动什么」。两者在 `.lnk` 上必然不同。
    pub source: String,

    /// 目标是否仍存在。`false` 时 UI 灰化，但**不删除记录**。
    pub target_exists: bool,

    /// 解析告警（空 = 完全正常）。
    ///
    /// 一条绑定「解析成功但有小问题」（图标取不到、参数读不到）时记在这里，
    /// 而不是让整个解析失败。
    pub warnings: Vec<String>,
}

/// 这三条告警说明「解析出来的 target 不可信」，落盘时必须丢掉它。
///
/// 依据 Tauri `model.ts::resolvedTargetOf`：带这三条前缀的解析结果不被当作
/// 可保存目标。存下来的残缺 target 会在用户双击图标时表现为「启动了一个
/// 没有参数的程序」，而配置文件里看不出哪里错了。
pub const UNRELIABLE_TARGET_WARNINGS: [&str; 3] = [
    "无法读取快捷方式启动参数",
    "无法读取快捷方式工作目录",
    "快捷方式需要原文件启动",
];

impl ShortcutEntry {
    /// 新建一条记录（自带 id 计算）。
    pub fn new(name: String, kind: AppKind, source: String, target_exists: bool) -> Self {
        let id = Self::id_for(&source);
        Self {
            id,
            name,
            kind,
            source,
            target_exists,
            warnings: Vec::new(),
        }
    }

    /// 从来源字符串构造稳定 id。
    ///
    /// 规则（**改这里会让所有已有配置的 id 失效**，属于破坏性变更）：
    /// 1. 正斜杠归一化为反斜杠
    /// 2. `trim` 两端空白
    /// 3. `sha256`，取前 16 位十六进制
    pub fn id_for(source: &str) -> String {
        crate::config::binding_id_for(source)
    }

    /// 一份可用于落盘的启动目标；不可信时 `None`。
    ///
    /// 三条不可信告警（参数/工作目录读不到、需要原文件启动）任一存在时不保存：
    /// 那份 target 是残缺的。
    pub fn persistent_target(&self) -> Option<AppKind> {
        if !self.target_exists
            || self
                .warnings
                .iter()
                .any(|w| UNRELIABLE_TARGET_WARNINGS.iter().any(|p| w.starts_with(p)))
        {
            return None;
        }
        let complete = match &self.kind {
            AppKind::Exe { target, .. } | AppKind::Lnk { target, .. } => {
                !target.as_os_str().is_empty()
            }
            AppKind::Folder { path } => !path.as_os_str().is_empty(),
            AppKind::AppsFolder { app_user_model_id } => !app_user_model_id.trim().is_empty(),
            AppKind::Url { url } => !url.trim().is_empty(),
        };
        complete.then(|| self.kind.clone())
    }

    /// 统一的「本条记录是否可点击启动」判据。
    ///
    /// 与 Tauri 基线一致：先看 `target_exists`。参数解析失败这类问题由
    /// `warnings` + `persistent_target()` 在**保存**时处理，不在点击时
    /// 二次猜测 —— 两处判据漂移会让「能启动但被宣判不可启动」。
    pub fn is_launchable(&self) -> bool {
        self.target_exists
    }
}

/// 图标提取请求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IconRequest {
    /// 目标画布边长（像素）。`IShellItemImageFactory` 原生上限 256。
    pub size: u32,
    /// DPI 桶：`round(dpi / 96 * 100)`，例如 150% 得到 150。
    ///
    /// 实测 `IShellItemImageFactory` 的内容**不受**进程 DPI 影响；保留在
    /// 缓存键里是保险：将来若换用读 `SM_CXICON` 的 API，同一路径在不同
    /// DPI 下会给出不同内容，届时没有这个桶就会静默取到错尺寸。
    pub dpi_bucket: u32,
}

impl IconRequest {
    /// 常见请求：256 画布 + 给定 DPI 桶。
    pub fn standard(dpi_bucket: u32) -> Self {
        Self {
            size: 256,
            dpi_bucket,
        }
    }
}

/// 启动结果。字段与 Tauri 基线 `LaunchOutcome` 逐字段一致：
/// `ok` / `error` / `path` / `pid` / `us`，前端契约与落盘日志都读它。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOutcome {
    pub ok: bool,
    pub error: Option<String>,
    /// 实际启动的路径或 AUMID。
    pub path: Option<String>,
    /// 子进程 pid（UWP 走 COM 激活时通常拿不到；shell 交给已有进程时为 None）。
    pub pid: Option<u32>,
    /// 从收到请求到 spawn 返回的耗时（µs）。
    pub us: u64,
}

impl LaunchOutcome {
    /// 构造一次失败结果。
    pub fn fail(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(error.into()),
            path: None,
            pid: None,
            us: 0,
        }
    }
}

/// 目标是不是 shell 命名空间路径（形如 ::{CLSID} 或 ::{CLSID} 加子项）。
///
/// 这类「路径」不是文件系统对象，`Path::exists()` 必然为 `false`。
/// 用它做存在性检查会把**能正常启动**的 shell 对象（文件资源管理器等）
/// 全判成失效。
pub fn is_shell_namespace_path(p: &std::path::Path) -> bool {
    let s = p.to_string_lossy();
    s.starts_with("::") || s.contains("::{")
}

/// 判断一条记录的目标是否「仍然可用」。
///
/// # 为什么不等于字面上的「target 文件存在」
///
/// 三类目标根本没有可检查的文件：
///
/// | kind | 为什么不能 `Path::exists()` |
/// |---|---|
/// | `AppsFolder` | AUMID 不是路径。判 false 会让所有 UWP 应用灰化 |
/// | `Url` | URL 离线不可验证。判 false 会让所有网址灰化 |
/// | `Lnk` 的 shell 命名空间目标 | target 是 CLSID 串，判 false 会让「文件资源管理器」灰化 |
///
/// 这三类一律按**可用**处理 —— 宁可让 UI 显示正常、点击时由启动层给出
/// 明确失败原因，也不要预先灰化一个其实能用的图标。
///
/// `.lnk` 的 target 为空或为 shell 命名空间时，退回「快捷方式本身在不在」。
pub fn compute_target_exists(kind: &AppKind) -> bool {
    match kind {
        AppKind::Exe { target, .. } => target.exists(),
        AppKind::Folder { path } => path.is_dir(),
        AppKind::AppsFolder { .. } => true,
        AppKind::Url { .. } => true,
        AppKind::Lnk { path, target, .. } => {
            let target_unknown = target.as_os_str().is_empty() || is_shell_namespace_path(target);
            if target_unknown {
                path.exists()
            } else {
                target.exists()
            }
        }
    }
}

pub use crate::config::sha256_hex;
