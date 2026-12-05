//! 单/多程序成员编排：顺序、逐项结果、重复点击去重。
//!
//! # 这一层在整条链路里的位置
//!
//! 配置模块负责把 schema 4 的绑定翻译成「已授权的成员快照」，本模块只做三件事：
//! 定稿一份**不可变**快照、按模式顺序派发、逐成员归因结果。它**不读盘、不解析、
//! 不起线程、不终止进程**，也因此可以在不碰任何真实应用的前提下被完整单测。
//!
//! # 一次点击只用一份快照
//!
//! 快照在构造时就定稿（校验 1 到 20 项、身份非空且唯一），之后不可变。派发时只读
//! 这一份快照，绝不按成员逐个回读配置或磁盘 —— 否则成员数越多，一次点击的 IO
//! 越多，而且「快照被读了两遍」会让前后两份内容不一致成为可能（用户恰好在两次读
//! 之间改了配置）。
//!
//! # 单/多模式
//!
//! launch_all 对应多程序模式（全部成员）与单程序模式（仅首成员）。单模式**只派发
//! 首成员**，但快照本身**不截断** —— 多转单时其余成员必须留着，否则用户切回多模式
//! 就丢了数据。
//!
//! # 失败与继续
//!
//! 单个成员失败**不中断**批次：结果按 member_id 逐条记录，既不等前项进程退出，也
//! 没有任何可配置延时。把成员级失败折成整组失败，会让「第二个程序卸载了」变成
//! 「整个图标点不动」。
//!
//! # 队列守卫
//!
//! 守卫按「实例 ID + 绑定 ID」双键持有，用标准库 Arc 加 Mutex 实现。队列进行中：
//!
//! * 同一组的重复点击 → AlreadyRunning，**不另建队列**；
//! * 不同实例或不同绑定 → 互不阻塞（两块屏各点各的）；
//! * 成功、失败、以及 unwind（panic）都会释放守卫（见 QueueGuard 的 Drop）。
//!
//! 「收起 Dock」不属于本模块的状态：收起时调用方不派发即可，**不得**取消在途批次。

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};

use super::model::{LaunchOutcome, ShortcutEntry};

/// 一个程序组的成员上限（每组 1 到 20 项）。
pub const MAX_GROUP_MEMBERS: usize = 20;

/// 成员目标的可信来源。
///
/// 「已解析目标」独立保存、原 .lnk 被删也能启动。这个标记让编排层**显式**选择启动
/// 入口，而不是让后端自己去猜 —— 猜错的症状是「快捷方式源文件还在时能启动、删了
/// 就不能」，只在用户清理桌面之后才出现。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetProvenance {
    /// 目标来自当前来源（按来源启动）。
    LiveSource,
    /// 目标来自配置里**已落盘**的解析结果：即使原始 .lnk 已删除也照样启动。
    SavedResolved,
}

/// 一个可派发的组成员。
///
/// member_id 是**稳定身份**（创建时分配并落盘，不得用数组下标）：结果归因、守卫与
/// 日志都以它为准，而不是位置。
#[derive(Clone, Debug)]
pub struct GroupMember {
    pub member_id: String,
    /// 完整条目：参数、工作目录、图标来源等全部随快照一起带过去。
    pub entry: ShortcutEntry,
    pub provenance: TargetProvenance,
}

/// 快照构造失败的原因。全部是**结构性**问题，不含任何用户数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupSnapshotError {
    /// 成员列表为空。
    EmptyMembers,
    /// 超过每组上限。
    TooManyMembers { count: usize, max: usize },
    /// 某个成员身份为空或全空白。
    BlankMemberId { index: usize },
    /// 成员身份组内重复。
    DuplicateMemberId { member_id: String },
}

/// 一次点击对应的**完整且不可变**的程序组快照。
///
/// 字段一律私有：只能经 new 构造，从而保证「非空、不超上限、身份非空且唯一」这三条
/// 不变量在任何时刻都成立 —— 编排函数因此不需要再写防御性分支。
#[derive(Clone, Debug)]
pub struct GroupQueueSnapshot {
    instance_id: String,
    monitor_id: String,
    binding_id: String,
    launch_all: bool,
    members: Vec<GroupMember>,
}

impl GroupQueueSnapshot {
    /// 定稿一份快照。校验全部在这里完成，之后快照不可变。
    pub fn new(
        instance_id: impl Into<String>,
        monitor_id: impl Into<String>,
        binding_id: impl Into<String>,
        launch_all: bool,
        members: Vec<GroupMember>,
    ) -> Result<Self, GroupSnapshotError> {
        if members.is_empty() {
            return Err(GroupSnapshotError::EmptyMembers);
        }
        if members.len() > MAX_GROUP_MEMBERS {
            return Err(GroupSnapshotError::TooManyMembers {
                count: members.len(),
                max: MAX_GROUP_MEMBERS,
            });
        }

        let mut seen: HashSet<&str> = HashSet::with_capacity(members.len());
        for (index, member) in members.iter().enumerate() {
            if member.member_id.trim().is_empty() {
                return Err(GroupSnapshotError::BlankMemberId { index });
            }
            if !seen.insert(member.member_id.as_str()) {
                return Err(GroupSnapshotError::DuplicateMemberId {
                    member_id: member.member_id.clone(),
                });
            }
        }

        Ok(Self {
            instance_id: instance_id.into(),
            monitor_id: monitor_id.into(),
            binding_id: binding_id.into(),
            launch_all,
            members,
        })
    }

    /// 本应用实例 ID（队列守卫的键之一）。
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    /// 显示器 ID（仅用于结果回传与排查，**不**参与守卫判决）。
    pub fn monitor_id(&self) -> &str {
        &self.monitor_id
    }

    /// 绑定 ID（队列守卫的键之一）。
    pub fn binding_id(&self) -> &str {
        &self.binding_id
    }

    /// 多程序模式为 true；单程序模式为 false。
    pub fn launch_all(&self) -> bool {
        self.launch_all
    }

    /// **完整**成员列表，多转单时也不截断。
    pub fn members(&self) -> &[GroupMember] {
        &self.members
    }

    /// 本次实际要派发的成员：单模式只取首成员。
    pub fn dispatched_members(&self) -> &[GroupMember] {
        if self.launch_all {
            &self.members
        } else {
            &self.members[..1.min(self.members.len())]
        }
    }
}

/// 单个成员的启动结果。
#[derive(Clone, Debug)]
pub struct MemberOutcome {
    /// 稳定成员身份 —— 调用方据此把结果贴回成员，而不是按数组位置。
    pub member_id: String,
    pub outcome: LaunchOutcome,
}

/// 一次队列的完整结果。
#[derive(Clone, Debug)]
pub struct GroupLaunchResult {
    pub instance_id: String,
    pub monitor_id: String,
    pub binding_id: String,
    /// 实际派发的成员数（单模式恒为 1）。
    pub requested: usize,
    /// 明确成功的成员数。
    pub succeeded: usize,
    /// 明确失败的成员数。
    pub failed: usize,
    /// 逐成员结果，顺序与派发顺序一致。
    pub member_outcomes: Vec<MemberOutcome>,
}

/// 派发结果。
#[derive(Clone, Debug)]
pub enum GroupDispatch {
    /// 本次点击真正建了一个队列并跑完。
    Completed(GroupLaunchResult),
    /// 同一组已有队列在跑：本次点击**不**另建队列。
    AlreadyRunning {
        instance_id: String,
        binding_id: String,
    },
}

/// 原生启动后端。
///
/// 生产实现把两个方法分别转给 shortcut launcher 的 launch 与 launch_resolved。用
/// 引用而非可变引用：这两个既有入口都是无状态纯函数，要求可变引用会凭空制造出
/// 「后端有状态」的假象，也会让测试里的并发断言变得别扭。
pub trait LaunchBackend {
    /// 按来源启动。
    fn launch_source(&self, entry: &ShortcutEntry) -> LaunchOutcome;
    /// 按**已落盘**的解析目标启动，不回读原始 .lnk。
    fn launch_resolved(&self, entry: &ShortcutEntry) -> LaunchOutcome;
}

/// 队列守卫：持有期间该组的重复点击会被拒。
///
/// 用 Drop 释放而不是在正常路径末尾手动删 key —— 后者漏掉 unwind 分支，而「后端
/// panic 一次之后这个绑定永远点不动」是极难排查的故障（重启才恢复，且日志里什么
/// 都没有）。
struct QueueGuard {
    active: Arc<Mutex<HashSet<(String, String)>>>,
    key: (String, String),
}

impl Drop for QueueGuard {
    fn drop(&mut self) {
        let mut active = lock_ignoring_poison(&self.active);
        active.remove(&self.key);
    }
}

/// 取锁并把「锁被毒化」当成正常情况处理。
///
/// 守卫只在**极短**的临界区里持锁，里面不会 panic；但即便如此，一旦别处 panic 把锁
/// 毒化，解包失败会让此后每一次点击都 panic —— 于是症状从「一次异常」放大成「该
/// 绑定永久不可用」。这里选择恢复而不是放大。
fn lock_ignoring_poison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 组启动编排器：持有后端与队列守卫表。
pub struct GroupLaunchCoordinator<B: LaunchBackend> {
    backend: B,
    active: Arc<Mutex<HashSet<(String, String)>>>,
}

impl<B: LaunchBackend> GroupLaunchCoordinator<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            active: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// 取后端的只读句柄（测试与诊断用）。
    pub fn backend_handle(&self) -> &B {
        &self.backend
    }

    /// 当前是否有队列在跑（诊断与测试用）。
    pub fn is_queue_active(&self, instance_id: &str, binding_id: &str) -> bool {
        let active = lock_ignoring_poison(&self.active);
        active.contains(&(instance_id.to_string(), binding_id.to_string()))
    }

    /// 派发一次点击。
    ///
    /// 同一组已有队列时立即返回 AlreadyRunning，不派发任何成员。整个批次在**调用
    /// 线程**上顺序执行：不起线程、不排后台任务、不等进程退出。调用方负责把它放到
    /// UI 线程之外。
    pub fn dispatch(&self, snapshot: GroupQueueSnapshot) -> GroupDispatch {
        let key = (
            snapshot.instance_id().to_string(),
            snapshot.binding_id().to_string(),
        );

        // 判重与占位必须在**同一个**临界区里完成，否则两次点击可能同时通过检查。
        {
            let mut active = lock_ignoring_poison(&self.active);
            if active.contains(&key) {
                return GroupDispatch::AlreadyRunning {
                    instance_id: key.0,
                    binding_id: key.1,
                };
            }
            active.insert(key.clone());
        }

        // 从这里开始，任何退出路径（正常返回或 unwind）都会经 Drop 释放守卫。
        let _guard = QueueGuard {
            active: Arc::clone(&self.active),
            key,
        };

        let mut member_outcomes = Vec::with_capacity(snapshot.dispatched_members().len());
        for member in snapshot.dispatched_members() {
            let outcome = match member.provenance {
                TargetProvenance::SavedResolved => self.backend.launch_resolved(&member.entry),
                TargetProvenance::LiveSource => self.backend.launch_source(&member.entry),
            };
            // 单项失败照常记录并继续：不 break、不提前返回。
            member_outcomes.push(MemberOutcome {
                member_id: member.member_id.clone(),
                outcome,
            });
        }

        let requested = member_outcomes.len();
        let succeeded = member_outcomes.iter().filter(|o| o.outcome.ok).count();

        GroupDispatch::Completed(GroupLaunchResult {
            instance_id: snapshot.instance_id().to_string(),
            monitor_id: snapshot.monitor_id().to_string(),
            binding_id: snapshot.binding_id().to_string(),
            requested,
            succeeded,
            failed: requested - succeeded,
            member_outcomes,
        })
    }
}

/// 把规则化的实例身份归一成**唯一的**队列守卫键。
///
/// # 为什么必须只有一个归一化入口
///
/// 守卫键是「实例 ID + 绑定 ID」。实例身份有两个来源：dock 记录的实例、以及授权
/// 回落时给出的 monitor 字符串。这两个来源**可能描述同一块屏**而写法不同（大小写、
/// 两端空白）。若各自直接当键，就会得到两个队列键 —— 同一块屏上「Dock 点击 + 设置
/// 页触发」于是能并发各起一批重复组，而判重逻辑本身看起来完全正确。
///
/// # 归一化规则
///
/// 1. trim：去掉两端空白（含制表符/换行）。
/// 2. 统一大写：Windows 的设备名与路径不区分大小写。
///
/// **不**做别的变换（不替换分隔符、不裁剪内部空白）：显示器稳定标识的内部结构是
/// 既有约定，改动它会让历史配置的键全部漂移。
pub fn canonical_guard_instance(raw: &str) -> String {
    raw.trim().to_ascii_uppercase()
}

/// 从**两个来源**里决定实例身份并归一，产出队列守卫键。
///
/// 缺陷正是这样产生的：一边「有 dock 记录就直接返回原值」，另一边「回落时才归一」。
/// 两个分支各自看起来都合理，合起来就让**同一块屏**得到两个键。把「选哪个来源」
/// 也收进这个纯函数后，调用方只能表达「dock 记录是 Some 还是 None」，**结构上再也
/// 没有绕过归一化的分支**。
pub fn guard_instance_for(dock_instance: Option<&str>, authorized_monitor: &str) -> String {
    match dock_instance {
        Some(instance) => canonical_guard_instance(instance),
        None => canonical_guard_instance(authorized_monitor),
    }
}
