//! F26 运行状态判定与限频策略（纯状态机，不含 Win32 调用）。
//!
//! # 判定语义（spec F26）
//!
//! * 只按**规范化完整镜像路径**判定：同名文件在别的目录**不算**运行。
//! * 组内任一成员明确运行 → Running。
//! * 否则只要还有无法确认的候选（URL / 目录 / UWP、路径读不到、快照失败）
//!   → Unknown。**不冒充** NotRunning，也不点亮。
//! * 否则 NotRunning。
//! * 不做后代/启动器猜测，不终止进程，不记录敏感路径日志。
//!
//! # 限频与生命周期
//!
//! * 共享快照每 [SNAPSHOT_MIN_INTERVAL_MS] 最多一次（由
//!   [SharedSnapshot] 负责），重复轮询只会得到 [PollOutcome::RateLimited]。
//! * 所有需求实例关闭或隐藏时：不枚举、不排期（`next_wake_ms` 为 `None`），
//!   旧结论立即作废。
//! * 代次（generation）或可见性/成员变化的旧结果一律丢弃，重新展开后才刷新，
//!   且刷新同样受 1000ms 上限约束。
//!
//! # 消费者
//!
//! 直接用 [RunningStatusService]（当前线程渲染循环里按 `next_wake_ms` 排期），
//! 或用 [RunningStatusSampler] 把采样放到可解绑的后台线程。

use std::collections::BTreeMap;

use super::job::CancelToken;
use super::process_snapshot::{
    normalize_image_path, wanted_basenames, Clock, ProcessSnapshot, ProcessSnapshotBackend,
    SharedSnapshot, SnapshotQuery,
};

/// 单个程序成员的检测需求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberDemand {
    /// 成员稳定身份（本模块不解释其含义，只保证结果可回溯）。
    pub member_id: String,
    /// 成员目标的检测形态。
    pub target: TargetSpec,
}

/// 成员目标的检测能力分类。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetSpec {
    /// 已解析到可执行文件的完整镜像路径（`.exe` 或解析后的 `.lnk` 目标）。
    Executable {
        /// 完整镜像路径。
        image_path: String,
    },
    /// 无法可靠匹配的目标，只能给出 Unknown。
    Unsupported {
        /// 目标类别，仅用于让 UI 说明“为什么无法确认”。
        kind: UnsupportedTarget,
    },
}

/// 无法可靠匹配的目标类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsupportedTarget {
    /// `.url` 网络快捷方式。
    Url,
    /// 目录目标。
    Folder,
    /// UWP / Microsoft Store 应用。
    Uwp,
    /// 快捷方式无法解析出可执行目标。
    Unresolved,
}

impl UnsupportedTarget {
    /// UI 说明文案。
    pub fn describe(self) -> &'static str {
        match self {
            UnsupportedTarget::Url => "网址快捷方式无法确认是否运行",
            UnsupportedTarget::Folder => "文件夹目标无法确认是否运行",
            UnsupportedTarget::Uwp => "应用商店应用无法确认是否运行",
            UnsupportedTarget::Unresolved => "目标无法解析，无法确认是否运行",
        }
    }
}

/// 一个“屏 + 绑定”的运行检测需求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupDemand {
    /// 显示器身份。
    pub monitor_id: String,
    /// 绑定身份（同一绑定在不同屏是两条独立需求）。
    pub binding_id: String,
    /// 配置代次。代次变化意味着旧结论作废。
    pub generation: u64,
    /// 该屏运行提醒开关。默认关闭。
    pub enabled: bool,
    /// 该组当前是否展开可见。
    pub visible: bool,
    /// 程序组成员。
    pub members: Vec<MemberDemand>,
}

impl GroupDemand {
    /// 是否应参与采样：开关打开且展开可见。
    pub fn is_active(&self) -> bool {
        self.enabled && self.visible
    }
}

/// 有效运行状态。Unknown 不等于未运行，UI 不得把它当作未运行处理。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunningStatus {
    /// 明确在运行。
    Running,
    /// 明确未运行。
    NotRunning,
    /// 无法确认（不点亮，也不冒充未运行）。
    Unknown,
}

impl RunningStatus {
    /// 是否应点亮运行装饰：只有明确运行才点亮。
    pub fn lights_up(self) -> bool {
        matches!(self, RunningStatus::Running)
    }
}

/// 一次采样产出的结论，携带产出它的配置代次。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusSnapshot {
    /// 产出该结论时的配置代次。
    pub generation: u64,
    /// 结论。
    pub status: RunningStatus,
}

/// 需求更新的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemandUpdate {
    /// 已应用。`total` 为当前需求总数，`purged` 为本次作废的旧结论数。
    Applied {
        /// 当前需求总数。
        total: usize,
        /// 作废的旧结论数。
        purged: usize,
    },
}

/// 一次采样的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollOutcome {
    /// 没有需要采样的需求，或没有可枚举的候选：未发生枚举。
    Idle,
    /// 完成一次枚举（含复用），更新了 `groups` 条结论。
    Enumerated {
        /// 更新的组数。
        groups: usize,
        /// 本轮候选 basename 数。
        candidates: usize,
    },
    /// 距上次枚举不足最小间隔，本次未枚举。
    RateLimited,
}

/// 编译后的成员目标。
#[derive(Clone, Debug, PartialEq, Eq)]
enum CompiledTarget {
    /// 完整镜像路径（已规范化）与其小写 basename。
    Executable {
        image_path: String,
        basename: String,
    },
    /// 无法确认的目标。
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CompiledGroup {
    generation: u64,
    members: Vec<CompiledTarget>,
}

/// 需求身份：屏 + 绑定。
pub type DemandKey = (String, String);

fn compile_group(demand: &GroupDemand) -> CompiledGroup {
    let members = demand
        .members
        .iter()
        .map(|member| match &member.target {
            TargetSpec::Executable { image_path } => {
                match super::process_snapshot::basename_of_image_path(image_path) {
                    Some(basename) => CompiledTarget::Executable {
                        image_path: normalize_image_path(image_path),
                        basename,
                    },
                    // 不是完整的绝对 exe 路径：按无法确认处理，不猜。
                    None => CompiledTarget::Unsupported,
                }
            }
            TargetSpec::Unsupported { .. } => CompiledTarget::Unsupported,
        })
        .collect();
    CompiledGroup {
        generation: demand.generation,
        members,
    }
}

fn wanted_for(groups: impl IntoIterator<Item = CompiledGroup>) -> Vec<String> {
    let owned = groups.into_iter().collect::<Vec<_>>();
    let mut paths: Vec<&str> = Vec::new();
    for group in &owned {
        for member in &group.members {
            if let CompiledTarget::Executable { image_path, .. } = member {
                paths.push(image_path.as_str());
            }
        }
    }
    wanted_basenames(paths)
}

/// 单成员判定。
fn evaluate_member(target: &CompiledTarget, snapshot: &ProcessSnapshot) -> RunningStatus {
    let (image_path, basename) = match target {
        CompiledTarget::Executable {
            image_path,
            basename,
        } => (image_path, basename),
        CompiledTarget::Unsupported => return RunningStatus::Unknown,
    };

    let mut saw_inaccessible = false;
    for entry in &snapshot.entries {
        if !entry.basename.eq_ignore_ascii_case(basename) {
            continue;
        }
        match &entry.image_path {
            Some(path) => {
                if normalize_image_path(path) == *image_path {
                    return RunningStatus::Running;
                }
            }
            None => saw_inaccessible = true,
        }
    }

    if saw_inaccessible {
        RunningStatus::Unknown
    } else {
        RunningStatus::NotRunning
    }
}

/// 组判定：任一明确运行 → Running；否则有无法确认 → Unknown；否则 NotRunning。
fn evaluate_group(group: &CompiledGroup, snapshot: &ProcessSnapshot) -> RunningStatus {
    if group.members.is_empty() {
        // 空成员组：没有可运行的东西，也没有无法确认的候选。
        return RunningStatus::NotRunning;
    }
    let mut any_unknown = false;
    for member in &group.members {
        match evaluate_member(member, snapshot) {
            RunningStatus::Running => return RunningStatus::Running,
            RunningStatus::Unknown => any_unknown = true,
            RunningStatus::NotRunning => {}
        }
    }
    if any_unknown {
        RunningStatus::Unknown
    } else {
        RunningStatus::NotRunning
    }
}

/// 运行检测服务：持有当前需求、限频状态与最近结论。
///
/// 全部状态在进程内、单线程即可（`&mut self`）；不创建线程、不注册系统服务。
pub struct RunningStatusService<B: ProcessSnapshotBackend, C: Clock> {
    snapshot: SharedSnapshot<B, C>,
    demands: BTreeMap<DemandKey, GroupDemand>,
    compiled: BTreeMap<DemandKey, CompiledGroup>,
    results: BTreeMap<DemandKey, StatusSnapshot>,
}

impl<B: ProcessSnapshotBackend, C: Clock> RunningStatusService<B, C> {
    /// 构造。
    pub fn new(backend: B, clock: C) -> Self {
        Self {
            snapshot: SharedSnapshot::new(backend, clock),
            demands: BTreeMap::new(),
            compiled: BTreeMap::new(),
            results: BTreeMap::new(),
        }
    }

    /// 全量替换需求集合（幂等）。
    ///
    /// 与旧需求相比 `generation` / `enabled` / `visible` / 成员目标任一项变化，
    /// 该组的旧结论立即作废（计入 `purged`）。无需采样的需求也在这里被清掉，
    /// 保证“关闭后旧结论作废”。
    pub fn update_demands(&mut self, demands: Vec<GroupDemand>) -> DemandUpdate {
        let mut next_demands: BTreeMap<DemandKey, GroupDemand> = BTreeMap::new();
        let mut next_compiled: BTreeMap<DemandKey, CompiledGroup> = BTreeMap::new();
        for demand in demands {
            let key = (demand.monitor_id.clone(), demand.binding_id.clone());
            next_compiled.insert(key.clone(), compile_group(&demand));
            next_demands.insert(key, demand);
        }

        let mut purged = 0usize;
        let stale: Vec<DemandKey> = self
            .results
            .keys()
            .filter(|key| match next_demands.get(*key) {
                Some(demand) if demand.is_active() => {
                    match (self.compiled.get(*key), next_compiled.get(*key)) {
                        (Some(old), Some(new)) => old != new,
                        _ => true,
                    }
                }
                _ => true,
            })
            .cloned()
            .collect();
        for key in stale {
            self.results.remove(&key);
            purged += 1;
        }

        let total = next_demands.len();
        self.demands = next_demands;
        self.compiled = next_compiled;

        if self.demands.values().all(|demand| !demand.is_active()) {
            // 所有实例关闭/隐藏：停止后续采样，缓存也没有复用价值。
            self.snapshot.invalidate();
        }

        DemandUpdate::Applied { total, purged }
    }

    /// 下一次应当采样的时间点（同一时钟源）。
    ///
    /// `None` 表示当前无需任何后续采样——所有需求关闭/隐藏，或没有可枚举的候选。
    pub fn next_wake_ms(&self) -> Option<u64> {
        let active: Vec<CompiledGroup> = self
            .demands
            .iter()
            .filter(|(_, demand)| demand.is_active())
            .filter_map(|(key, _)| self.compiled.get(key).cloned())
            .collect();
        if active.is_empty() {
            return None;
        }
        if wanted_for(active).is_empty() {
            return None;
        }
        Some(self.snapshot.next_due_ms().unwrap_or(0))
    }

    /// 取某屏某绑定的最近结论。`None` = 尚无有效结论。
    pub fn status(&self, monitor_id: &str, binding_id: &str) -> Option<StatusSnapshot> {
        self.results
            .get(&(monitor_id.to_string(), binding_id.to_string()))
            .copied()
    }

    /// 执行一次采样（受限频与重入保护）。
    pub fn poll(&mut self) -> PollOutcome {
        let active_keys: Vec<DemandKey> = self
            .demands
            .iter()
            .filter(|(key, demand)| demand.is_active() && self.compiled.contains_key(*key))
            .map(|(key, _)| key.clone())
            .collect();

        if active_keys.is_empty() {
            return PollOutcome::Idle;
        }

        let active_groups: Vec<CompiledGroup> = active_keys
            .iter()
            .filter_map(|key| self.compiled.get(key).cloned())
            .collect();
        let wanted = wanted_for(active_groups.clone());

        if wanted.is_empty() {
            // 没有可执行候选：纯逻辑判定（全部 Unknown / NotRunning），无需枚举。
            let snapshot = ProcessSnapshot::default();
            for key in &active_keys {
                if let Some(group) = self.compiled.get(key) {
                    self.results.insert(
                        key.clone(),
                        StatusSnapshot {
                            generation: group.generation,
                            status: evaluate_group(group, &snapshot),
                        },
                    );
                }
            }
            return PollOutcome::Idle;
        }

        match self.snapshot.query(&wanted) {
            SnapshotQuery::Enumerated(snapshot) | SnapshotQuery::Reused(snapshot) => {
                self.apply(&active_keys, &snapshot);
                PollOutcome::Enumerated {
                    groups: active_keys.len(),
                    candidates: wanted.len(),
                }
            }
            SnapshotQuery::RateLimited => PollOutcome::RateLimited,
            SnapshotQuery::Failed(_failure) => {
                // 快照失败：所有候选都无法确认，不冒充未运行。
                for key in &active_keys {
                    if let Some(group) = self.compiled.get(key) {
                        self.results.insert(
                            key.clone(),
                            StatusSnapshot {
                                generation: group.generation,
                                status: RunningStatus::Unknown,
                            },
                        );
                    }
                }
                PollOutcome::Enumerated {
                    groups: active_keys.len(),
                    candidates: wanted.len(),
                }
            }
        }
    }

    fn apply(&mut self, keys: &[DemandKey], snapshot: &ProcessSnapshot) {
        for key in keys {
            if let Some(group) = self.compiled.get(key) {
                self.results.insert(
                    key.clone(),
                    StatusSnapshot {
                        generation: group.generation,
                        status: evaluate_group(group, snapshot),
                    },
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 可解绑的采样线程
// ---------------------------------------------------------------------------

/// 发给采样线程的命令。
#[derive(Debug)]
pub enum SamplerCommand {
    /// 全量替换需求。
    Update(Vec<GroupDemand>),
    /// 执行一次采样。
    Poll,
    /// 退出线程。
    Shutdown,
}

/// 采样线程回传的事件。
#[derive(Debug)]
pub enum SamplerEvent {
    /// 需求更新结果。
    Demands(DemandUpdate),
    /// 一次采样结果。
    Polled {
        outcome: PollOutcome,
        statuses: BTreeMap<DemandKey, StatusSnapshot>,
    },
}

/// 把 [RunningStatusService] 放到一个可关闭后台线程里。
///
/// 不自行计时：UI 线程按 `next_wake_ms` 决定何时 `poll()`。这样“所有实例关闭
/// 或隐藏后停止采样”就退化成“没有人再发 Poll”，不需要额外的唤醒逻辑，也不会
/// 留下一个空转线程。
pub struct RunningStatusSampler {
    tx: std::sync::mpsc::Sender<SamplerCommand>,
    rx: std::sync::mpsc::Receiver<SamplerEvent>,
    join: Option<std::thread::JoinHandle<()>>,
    cancel: CancelToken,
}

impl RunningStatusSampler {
    /// 启动线程。
    pub fn start<B, C>(backend: B, clock: C) -> Self
    where
        B: ProcessSnapshotBackend + Send + 'static,
        C: Clock + Send + 'static,
    {
        use std::sync::mpsc;
        let (tx, command_rx) = mpsc::channel::<SamplerCommand>();
        let (event_tx, rx) = mpsc::channel::<SamplerEvent>();
        let cancel = CancelToken::shared();
        let worker_cancel = cancel.clone();
        let join = std::thread::Builder::new()
            .name("astradock-running-status".to_string())
            .spawn(move || {
                let mut service = RunningStatusService::new(backend, clock);
                loop {
                    if worker_cancel.is_cancelled() {
                        break;
                    }
                    let command = match command_rx.recv() {
                        Ok(command) => command,
                        Err(_) => break,
                    };
                    match command {
                        SamplerCommand::Update(demands) => {
                            let outcome = service.update_demands(demands);
                            if event_tx.send(SamplerEvent::Demands(outcome)).is_err() {
                                break;
                            }
                        }
                        SamplerCommand::Poll => {
                            let outcome = service.poll();
                            if event_tx.send(SamplerEvent::Polled {
                                outcome,
                                statuses: service.results.clone(),
                            }).is_err() {
                                break;
                            }
                        }
                        SamplerCommand::Shutdown => break,
                    }
                }
            })
            .expect("无法创建运行状态采样线程");
        Self {
            tx,
            rx,
            join: Some(join),
            cancel,
        }
    }

    /// 发送命令。线程已退出时返回 false。
    pub fn send(&self, command: SamplerCommand) -> bool {
        self.tx.send(command).is_ok()
    }

    /// 非阻塞取事件。
    pub fn try_recv(&self) -> Option<SamplerEvent> {
        self.rx.try_recv().ok()
    }

    /// 带超时取事件。
    pub fn recv_timeout(&self, timeout: std::time::Duration) -> Option<SamplerEvent> {
        self.rx.recv_timeout(timeout).ok()
    }

    /// 是否仍在运行。
    pub fn is_running(&self) -> bool {
        self.join
            .as_ref()
            .map(|join| !join.is_finished())
            .unwrap_or(false)
    }

    /// 请求退出并等待线程结束（幂等）。
    pub fn shutdown(&mut self) {
        self.cancel.cancel();
        let _ = self.tx.send(SamplerCommand::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for RunningStatusSampler {
    fn drop(&mut self) {
        self.shutdown();
    }
}
