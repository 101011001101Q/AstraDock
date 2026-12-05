//! F26 的共享全路径进程快照（纯数据 + 一个只读的 Windows 后端）。
//!
//! # 为什么快照必须“共享”且“限频”
//!
//! spec F26 要求“进程内共享快照每 1000ms 最多一次，不逐图标枚举、不重入”。
//! 逐图标枚举的代价不是 20 次 syscall，而是 20 组 `CreateToolhelp32Snapshot` +
//! `OpenProcess`，在低配机器上会明显拖慢展开动画。共享快照把所有图标的需求
//! 合并成一次枚举：先把候选 basename 去重，再只对命中候选的进程读完整路径。
//!
//! # 为什么只读完整路径
//!
//! F26 的判据是“规范化完整镜像路径”——同名不同目录的 `app.exe` 不算运行。
//! 但完整路径读取会失败（受保护进程、已退出、拒绝访问），这时只能给出
//! “无法确认”，**不能**退化成按 basename 匹配。因此快照条目里 `image_path`
//! 是 `Option`，`None` 是有意义的信息，不是错误。
//!
//! # 线程
//!
//! 本模块不创建线程。[SharedSnapshot] 需要 `&mut self`，静态地禁止重入；
//! 真要跨线程时由 [crate::services::running_status::RunningStatusSampler] 在
//! 单独线程里持有它，并用 channel 解绑。

use std::sync::Arc;

/// 共享进程快照的最小间隔（毫秒）。spec F26 冻结为 1000。
pub const SNAPSHOT_MIN_INTERVAL_MS: u64 = 1000;

/// 规范化完整镜像路径，用于大小写不敏感、分隔符不敏感的可靠比较。
///
/// 处理：去首尾空白 → `/` 统一成 `\` → 去掉 `\\?\` / `\??\` 前缀并还原
/// `\\?\UNC\` 为真实 UNC → 折叠重复分隔符 → 去掉尾部反斜杠 → 转大写。
pub fn normalize_image_path(input: &str) -> String {
    let slashed: String = input
        .trim()
        .chars()
        .map(|c| if c == '/' { '\\' } else { c })
        .collect();

    // 前缀与主体分开处理，避免 UNC 的双反斜杠被折叠成一个。
    let (prefix, body) = if let Some(rest) = slashed.strip_prefix(r"\\?\UNC\") {
        (r"\\", rest)
    } else if let Some(rest) = slashed.strip_prefix(r"\\?\") {
        ("", rest)
    } else if let Some(rest) = slashed.strip_prefix(r"\??\") {
        ("", rest)
    } else if let Some(rest) = slashed.strip_prefix(r"\\") {
        (r"\\", rest)
    } else {
        ("", slashed.as_str())
    };

    let mut collapsed = String::with_capacity(body.len());
    let mut prev_sep = false;
    for ch in body.chars() {
        if ch == '\\' {
            if !prev_sep {
                collapsed.push('\\');
            }
            prev_sep = true;
        } else {
            collapsed.push(ch);
            prev_sep = false;
        }
    }

    let mut result = String::with_capacity(prefix.len() + collapsed.len());
    result.push_str(prefix);
    result.push_str(&collapsed);

    while result.len() > prefix.len() && result.ends_with('\\') {
        result.pop();
    }

    result.to_uppercase()
}

/// 是否为可检测的**完整**可执行镜像路径。
///
/// 只接受绝对路径（盘符或 UNC）且扩展名为 `.exe`；相对路径、URL、目录、
/// 其它扩展名一律判否——它们无法与进程映像做可靠匹配。
pub fn is_supported_executable_path(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.contains("://") {
        return false;
    }

    let normalized = normalize_image_path(trimmed);
    let body = normalized.strip_prefix(r"\\").unwrap_or(&normalized);

    let has_root = match body.as_bytes() {
        [drive, b':', b'\\', ..] if drive.is_ascii_uppercase() => true,
        _ => normalized.starts_with(r"\\"),
    };
    if !has_root {
        return false;
    }

    let file_name = body.rsplit('\\').next().unwrap_or("");
    if file_name.is_empty() || file_name.ends_with(':') {
        return false;
    }
    match file_name.strip_suffix(".EXE") {
        Some(stem) => !stem.is_empty(),
        None => false,
    }
}

/// 取完整镜像路径的文件名部分（小写）。不支持的路径返回 `None`。
pub fn basename_of_image_path(path: &str) -> Option<String> {
    if !is_supported_executable_path(path) {
        return None;
    }
    let normalized = normalize_image_path(path);
    let name = normalized.rsplit('\\').next().unwrap_or("");
    if name.is_empty() {
        None
    } else {
        Some(name.to_lowercase())
    }
}

/// 把一组完整镜像路径编译成“要问快照的 basename”（小写、去重、保序）。
pub fn wanted_basenames<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut wanted: Vec<String> = Vec::new();
    for path in paths {
        let Some(basename) = basename_of_image_path(path) else {
            continue;
        };
        if !wanted.iter().any(|existing| existing == &basename) {
            wanted.push(basename);
        }
    }
    wanted
}

/// 快照里的一条记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotEntry {
    /// 进程 id（只用于诊断，不暴露给 UI）。
    pub pid: u32,
    /// 映像文件名（小写），来自 ToolHelp 的 `szExeFile`。
    pub basename: String,
    /// 规范化后的完整镜像路径；`None` = 进程存在但路径不可读。
    pub image_path: Option<String>,
}

/// 一次进程快照。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessSnapshot {
    /// 只包含候选 basename 命中的记录。
    pub entries: Vec<SnapshotEntry>,
}

/// 快照失败分类。刻意保持粗粒度：日志只需说明“无法确认”。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotFailureCode {
    /// `CreateToolhelp32Snapshot` 失败。
    Snapshot,
    /// 枚举过程中出错。
    Enumerate,
    /// 其它未分类失败。
    Other,
}

impl SnapshotFailureCode {
    /// 诊断日志用的一句话。
    pub fn describe(self) -> &'static str {
        match self {
            SnapshotFailureCode::Snapshot => "创建进程快照失败",
            SnapshotFailureCode::Enumerate => "枚举进程失败",
            SnapshotFailureCode::Other => "进程快照出现未分类失败",
        }
    }
}

/// 快照失败（不含任何进程细节，便于安全记录）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotFailure {
    /// 失败分类。
    pub code: SnapshotFailureCode,
}

/// 一次快照调用的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotResult {
    /// 成功（可能为空表）。
    Ok(ProcessSnapshot),
    /// 失败：所有候选都只能算“无法确认”。
    Failed(SnapshotFailure),
}

/// 单调时钟（毫秒）。注入以便确定性测试限频。
pub trait Clock {
    /// 当前读数。
    fn now_ms(&self) -> u64;
}

/// 系统单调时钟（进程启动起算）。
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        use std::sync::OnceLock;
        use std::time::Instant;
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }
}

/// 进程采样后端。注入以便在无真实进程的环境下测试判定与限频。
pub trait ProcessSnapshotBackend {
    /// 取一次共享快照。`wanted` 内的 basename 已小写。
    ///
    /// 实现只应解析 `wanted` 命中的候选进程的完整路径，不得返回全量进程路径
    /// —— 那会把无关进程信息带出本模块。
    fn snapshot(&mut self, wanted: &[String]) -> SnapshotResult;
}

/// 一次共享快照查询的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotQuery {
    /// 本次真的枚举了。
    Enumerated(Arc<ProcessSnapshot>),
    /// 距上次枚举不足 [SNAPSHOT_MIN_INTERVAL_MS] 且候选集合未变：复用上次结果。
    Reused(Arc<ProcessSnapshot>),
    /// 距上次枚举不足，且候选集合变了：本次不枚举，稍后再来。
    RateLimited,
    /// 枚举失败。
    Failed(SnapshotFailure),
}

impl SnapshotQuery {
    /// 是否拿到了可用的快照（新枚举或复用）。
    pub fn snapshot(&self) -> Option<&Arc<ProcessSnapshot>> {
        match self {
            SnapshotQuery::Enumerated(snapshot) | SnapshotQuery::Reused(snapshot) => Some(snapshot),
            _ => None,
        }
    }
}

/// 最近一次成功枚举的缓存。
#[derive(Clone, Debug)]
pub struct CachedSnapshot {
    /// 枚举开始时刻（同一时钟源）。
    pub at_ms: u64,
    /// 当时的候选集合（已排序，便于比较）。
    pub wanted: Vec<String>,
    /// 快照本体。
    pub snapshot: Arc<ProcessSnapshot>,
}

/// 共享快照：限频、去重、不重入。
///
/// 需要 `&mut self` 是刻意的：它在类型层面就禁止了“采样中再次采样”，因此
/// 没有运行期重入标志，也没有“Busy”分支——那种分支只会在多线程接线时出现，
/// 而本模块明确不提供共享引用。
#[derive(Debug)]
pub struct SharedSnapshot<B, C> {
    backend: B,
    clock: C,
    cache: Option<CachedSnapshot>,
}

impl<B: ProcessSnapshotBackend, C: Clock> SharedSnapshot<B, C> {
    /// 构造。
    pub fn new(backend: B, clock: C) -> Self {
        Self {
            backend,
            clock,
            cache: None,
        }
    }

    /// 最近一次成功枚举。
    pub fn last(&self) -> Option<&CachedSnapshot> {
        self.cache.as_ref()
    }

    /// 下一次允许枚举的时刻（毫秒）。`None` = 从未枚举，随时可以。
    pub fn next_due_ms(&self) -> Option<u64> {
        self.cache
            .as_ref()
            .map(|cache| cache.at_ms.saturating_add(SNAPSHOT_MIN_INTERVAL_MS))
    }

    /// 丢弃缓存（所有需求实例关闭或隐藏时调用）。
    pub fn invalidate(&mut self) {
        self.cache = None;
    }

    /// 查询一次快照。
    ///
    /// 限频窗口内：候选集合未变则复用，变了则返回 [SnapshotQuery::RateLimited]
    /// 让调用方按 [SharedSnapshot::next_due_ms] 重新排期。**不会**为了新候选
    /// 提前枚举——那正是“每 1000ms 最多一次”要挡的。
    pub fn query(&mut self, wanted: &[String]) -> SnapshotQuery {
        let mut sorted: Vec<String> = wanted.to_vec();
        sorted.sort();
        sorted.dedup();

        let now = self.clock.now_ms();
        if let Some(cache) = &self.cache {
            if now.saturating_sub(cache.at_ms) < SNAPSHOT_MIN_INTERVAL_MS {
                if cache.wanted == sorted {
                    return SnapshotQuery::Reused(cache.snapshot.clone());
                }
                return SnapshotQuery::RateLimited;
            }
        }

        let outcome = self.backend.snapshot(&sorted);

        match outcome {
            SnapshotResult::Ok(snapshot) => {
                let shared = Arc::new(snapshot);
                self.cache = Some(CachedSnapshot {
                    at_ms: self.clock.now_ms(),
                    wanted: sorted,
                    snapshot: shared.clone(),
                });
                SnapshotQuery::Enumerated(shared)
            }
            SnapshotResult::Failed(failure) => SnapshotQuery::Failed(failure),
        }
    }
}

/// 空后端：没有可枚举的候选时使用（也用于测试“不该出枚举”）。
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopBackend;

impl ProcessSnapshotBackend for NoopBackend {
    fn snapshot(&mut self, _wanted: &[String]) -> SnapshotResult {
        SnapshotResult::Ok(ProcessSnapshot::default())
    }
}
