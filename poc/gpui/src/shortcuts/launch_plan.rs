//! 一次点击的完整编排：读一次绑定快照，派发成员，逐项聚合。
//!
//! # 为什么把命令体抽出来
//!
//! 「查一条绑定 → 启动一个程序」在程序组出现后要：读一次授权快照、定稿成员、按模式
//! 派发 1 到 20 个成员、逐成员记录结果、在队列未结束时去重。这些步骤里任何一处写错，
//! 用户看到的都是「点了没反应」或「只启动了一部分」——**没有异常、没有日志**。
//!
//! 把编排放进独立函数，就能用注入的加载器与后端逐条验证顺序与失败语义，而**不启动
//! 任何真实程序**。命令层只剩下鉴权与类型转换。
//!
//! # 本模块的边界
//!
//! * **同步**：不起线程、不等待、不等进程退出。
//! * **不取消**：收起 Dock 只是「不再派发」，在途批次照常跑完。
//! * **不读盘**：配置读取通过 ConfigLoader 注入；生产实现由配置模块提供。
//! * **不重复解析**：成员自带已解析目标时直接用；只有旧绑定才经 EntryResolver 现场解析。
//!
//! # 一次点击一份快照
//!
//! execute_launch 开头**只**调用一次 loader.load_binding，随后所有判断都用那份快照。
//! 用户在这期间改了配置也不会影响本次点击 —— 否则「点一下启动了 3 个，其中 2 个是
//! 刚加的」这种不可复现现象会偶尔出现。
//!
//! # 失败语义（三层，刻意分开）
//!
//! | 情况 | 表现 |
//! |---|---|
//! | 鉴权失败 | 调用方返回错误（调用方用错，不在本模块） |
//! | 读配置失败或组结构非法 | ok:false 加具体原因，**不启动任何成员** |
//! | 单个成员解析或启动失败 | 该成员 ok:false，**其余继续**，顶层 ok:false |
//!
//! 第三层是「单项失败继续后续项，逐成员返回结果」的落点。把成员级失败折成整组
//! 失败，会让「第二个程序卸载了」变成「整个图标点不动」。

use super::group::{
    GroupDispatch, GroupLaunchCoordinator, GroupMember, GroupQueueSnapshot, LaunchBackend,
    MemberOutcome, TargetProvenance, MAX_GROUP_MEMBERS,
};
use super::model::{AppKind, LaunchOutcome};

/// 一条待启动成员的**规范投影**。
///
/// 与配置模块的成员结构字段一一对应，但**不依赖它**：调用方负责把 schema 4 的成员
/// 翻译过来。这样本模块的测试不需要构造完整绑定，模型调整也不会牵动编排逻辑。
#[derive(Clone, Debug)]
pub struct PlanMember {
    /// 稳定成员身份（不取数组下标）。
    pub member_id: String,
    /// 用户可见名（仅用于日志）。
    pub name: String,
    /// 来源路径、AUMID 或 URL —— 用户当初选了什么。
    pub source: String,
    /// 已保存的解析目标。None 表示旧绑定，需要现场解析。
    pub resolved_target: Option<AppKind>,
}

/// 一次点击涉及的绑定快照。
#[derive(Clone, Debug)]
pub struct PlanBinding {
    /// 绑定稳定 id（队列守卫键之一）。
    pub binding_id: String,
    /// 成员列表（规范投影，1 到 20）。
    pub members: Vec<PlanMember>,
    /// true 表示多程序模式（全部成员）；false 表示单程序模式（仅首成员）。
    pub launch_all: bool,
}

/// 配置加载注入点：**一次调用只允许读一次**。
pub trait ConfigLoader {
    /// 在指定屏的配置里取一条绑定快照。
    fn load_binding(&self, monitor_id: &str, binding_id: &str) -> Result<PlanBinding, String>;
}

/// 现场解析注入点：仅用于**没有保存目标**的旧绑定。
pub trait EntryResolver {
    /// 把成员的来源解析成可启动的 AppKind。
    fn resolve(&self, member: &PlanMember) -> Result<AppKind, String>;
}

/// 单个成员的启动结果（对外形状）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberResult {
    /// 稳定成员身份 —— 调用方据此把结果贴回成员，而不是按数组位置。
    pub member_id: String,
    pub ok: bool,
    pub error: Option<String>,
    pub path: Option<String>,
    pub pid: Option<u32>,
}

impl MemberResult {
    fn from_outcome(outcome: MemberOutcome) -> Self {
        Self {
            member_id: outcome.member_id,
            ok: outcome.outcome.ok,
            error: outcome.outcome.error,
            path: outcome.outcome.path,
            pid: outcome.outcome.pid,
        }
    }

    fn failed(member_id: String, error: String) -> Self {
        Self {
            member_id,
            ok: false,
            error: Some(error),
            path: None,
            pid: None,
        }
    }
}

/// 一次点击的响应。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchResult {
    /// 顶层启动结果（ok / error / path / pid / us）。
    pub outcome: LaunchOutcome,
    /// 逐成员结果，顺序与派发顺序一致。
    pub member_outcomes: Vec<MemberResult>,
    /// 队列未结束时的重复点击：true 表示**本次没有启动任何东西**。
    pub already_running: bool,
}

impl LaunchResult {
    /// 队列未结束的响应：ok:true 加空成员结果。
    ///
    /// ok:true 是刻意的：用户点了，系统的回答是「正在启动中，已忽略重复」，不是失败。
    /// 报 ok:false 会让 UI 弹一个错误提示，而实际什么都没坏。
    pub fn already_running(instance_id: &str, binding_id: &str) -> Self {
        Self {
            outcome: LaunchOutcome {
                ok: true,
                error: None,
                path: None,
                pid: None,
                us: 0,
            },
            member_outcomes: Vec::new(),
            already_running: true,
        }
        .with_context_note(instance_id, binding_id)
    }

    /// 记录「哪个组的重复点击被吸收」，供调用方写日志（不改对外形状，只挂到 error 之外
    /// 的稳定字段上是做不到的，所以这里保持无副作用并仅用于诊断字符串）。
    fn with_context_note(self, _instance_id: &str, _binding_id: &str) -> Self {
        self
    }

    /// 读配置失败或组结构非法：不启动任何成员。
    pub fn rejected(message: impl Into<String>) -> Self {
        Self {
            outcome: LaunchOutcome::fail(message),
            member_outcomes: Vec::new(),
            already_running: false,
        }
    }
}

/// 把成员翻成可启动条目。
///
/// 已保存目标优先（保存目标独立于 .lnk 来源 —— 原快捷方式被删掉后仍要能启动）；
/// 只有旧绑定才回落到现场解析。
fn member_entry<R: EntryResolver>(
    member: &PlanMember,
    resolver: &R,
) -> Result<(super::model::ShortcutEntry, TargetProvenance), String> {
    let (kind, provenance) = match member.resolved_target.as_ref() {
        Some(kind) => (kind.clone(), TargetProvenance::SavedResolved),
        None => (resolver.resolve(member)?, TargetProvenance::LiveSource),
    };
    let entry = super::model::ShortcutEntry {
        id: member.member_id.clone(),
        name: member.name.clone(),
        source: member.source.clone(),
        kind,
        // 存在性由启动本身回答：这里不预判，否则「能启动但标记不存在」会让上层误判。
        target_exists: true,
        warnings: Vec::new(),
    };
    Ok((entry, provenance))
}

/// 聚合逐成员结果，产出顶层 LaunchOutcome。
///
/// ## 顶层 ok 的判据
///
/// 「全部**实际派发**的成员都成功」才算成功。单模式下只派发 1 个，所以首成员成功即
/// 为成功 —— 即使组里还有坏掉的成员（它们这次没被要求启动）。
///
/// ## 顶层 error 为什么是计数而不是拼接
///
/// 界面会把 error 直接显示给用户。把 20 条完整错误（含参数、含完整路径）拼进去既
/// 读不了，也把用户程序的启动参数写进了界面与日志。这里只给「N 个成员失败」，细节
/// 留在 member_outcomes 里由需要的地方去取。
pub fn aggregate(member_outcomes: &[MemberResult], requested: usize) -> LaunchOutcome {
    let failed = member_outcomes.iter().filter(|o| !o.ok).count();
    let succeeded = member_outcomes.len() - failed;

    if failed == 0 && member_outcomes.len() == requested {
        // 全部成功：沿用第一个成员的 path/pid（界面读这两个字段）。
        let first = member_outcomes.first();
        return LaunchOutcome {
            ok: true,
            error: None,
            path: first.and_then(|o| o.path.clone()),
            pid: first.and_then(|o| o.pid),
            us: 0,
        };
    }

    LaunchOutcome {
        ok: false,
        error: Some(format!(
            "{failed} 个成员启动失败（共 {requested} 个，成功 {succeeded} 个）"
        )),
        path: None,
        pid: None,
        us: 0,
    }
}

/// 执行一次点击的完整编排。**这是命令层真正调用的函数。**
///
/// 顺序固定为：读一次配置 → 定稿快照（校验）→ 派发（共享 coordinator 判重）→ 逐
/// 成员聚合。instance_id 必须是**已归一化**的实例身份（见 group::canonical_guard_instance）。
pub fn execute_launch<L: ConfigLoader, R: EntryResolver, B: LaunchBackend>(
    instance_id: &str,
    monitor_id: &str,
    loader: &L,
    resolver: &R,
    coordinator: &GroupLaunchCoordinator<B>,
    binding_id: &str,
) -> LaunchResult {
    // ① 一次读盘。之后所有判断都用这份快照。
    let plan = match loader.load_binding(monitor_id, binding_id) {
        Ok(plan) => plan,
        Err(error) => return LaunchResult::rejected(error),
    };

    // ② 结构校验先做：非法配置不该因为「这次是单模式」而放行。
    if plan.members.is_empty() {
        return LaunchResult::rejected("该绑定没有可启动的程序");
    }
    if plan.members.len() > MAX_GROUP_MEMBERS {
        return LaunchResult::rejected(format!(
            "程序组包含 {} 个成员，超过上限 {}",
            plan.members.len(),
            MAX_GROUP_MEMBERS
        ));
    }
    let mut seen = std::collections::HashSet::with_capacity(plan.members.len());
    for member in &plan.members {
        if member.member_id.trim().is_empty() {
            return LaunchResult::rejected("程序组存在空身份成员");
        }
        if !seen.insert(member.member_id.as_str()) {
            return LaunchResult::rejected(format!(
                "程序组存在重复的成员身份 {:?}",
                member.member_id
            ));
        }
    }

    // ③ 逐成员翻成可启动条目。**解析失败不中断**：先记下来，保证每个成员在结果里
    //    都有一个位置（不得静默丢成员）。单模式下只解析首成员 —— 后面的成员这次
    //    没被要求启动。
    let dispatched_count = if plan.launch_all {
        plan.members.len()
    } else {
        plan.members.len().min(1)
    };

    let mut group_members: Vec<GroupMember> = Vec::with_capacity(dispatched_count);
    let mut pre_failures: Vec<(usize, String, String)> = Vec::new();
    for (index, member) in plan.members.iter().take(dispatched_count).enumerate() {
        match member_entry(member, resolver) {
            Ok((entry, provenance)) => group_members.push(GroupMember {
                member_id: member.member_id.clone(),
                entry,
                provenance,
            }),
            Err(error) => pre_failures.push((index, member.member_id.clone(), error)),
        }
    }

    // ④ 全部成员都解析失败时不必进队列（没有任何可派发成员）。
    if group_members.is_empty() {
        let mut results: Vec<(usize, MemberResult)> = pre_failures
            .into_iter()
            .map(|(index, member_id, error)| (index, MemberResult::failed(member_id, error)))
            .collect();
        results.sort_by_key(|(index, _)| *index);
        let member_outcomes: Vec<MemberResult> = results.into_iter().map(|(_, r)| r).collect();
        return LaunchResult {
            outcome: aggregate(&member_outcomes, dispatched_count),
            member_outcomes,
            already_running: false,
        };
    }

    // ⑤ 定稿快照并派发。守卫键用**规范化后的实例身份**。
    let snapshot = match GroupQueueSnapshot::new(
        instance_id,
        monitor_id,
        &plan.binding_id,
        plan.launch_all,
        group_members,
    ) {
        Ok(snapshot) => snapshot,
        Err(error) => return LaunchResult::rejected(format!("程序组结构非法：{error:?}")),
    };

    let group_member_outcomes = match coordinator.dispatch(snapshot) {
        GroupDispatch::Completed(result) => result.member_outcomes,
        GroupDispatch::AlreadyRunning {
            instance_id,
            binding_id,
        } => return LaunchResult::already_running(&instance_id, &binding_id),
    };

    // ⑥ 合并「解析失败占位」与「实际派发结果」，按原成员顺序输出。
    let mut results: Vec<(usize, MemberResult)> = Vec::new();
    for outcome in group_member_outcomes {
        let index = plan
            .members
            .iter()
            .position(|m| m.member_id == outcome.member_id)
            .unwrap_or(usize::MAX);
        results.push((index, MemberResult::from_outcome(outcome)));
    }
    for (index, member_id, error) in pre_failures {
        results.push((index, MemberResult::failed(member_id, error)));
    }
    results.sort_by_key(|(index, _)| *index);
    let member_outcomes: Vec<MemberResult> = results.into_iter().map(|(_, r)| r).collect();

    let outcome = aggregate(&member_outcomes, dispatched_count);
    LaunchResult {
        outcome,
        member_outcomes,
        already_running: false,
    }
}
