//! F18a「超 20 槽旧配置」裁定通道的**正式后端**（纯 Rust，无 Tauri IPC）。
//!
//! # 这个模块负责什么
//!
//! 上限由 99/17 收紧到 20 之后（spec v1.15 F18a），config::io 已经有一条完整的
//! 保护链：载入时一旦发现某屏超限，先把原文备份成 settings.pre-cap.json，然后
//! save_to_dir 一律拒写。保护是对的，但保护本身没有「用户裁定」的出口 —— 超限
//! 配置会永远只读。本模块补的就是那条受控写入通道：
//!
//! | 入口 | 作用 |
//! |---|---|
//! | inspect_dir | 读磁盘原文，列出全部屏的每个位置与真实绑定，给出快照标识 |
//! | preview_in_dir | 按候选选择算出「裁定后会是什么样」，一个字节都不写 |
//! | apply_in_dir | 按用户选择重写一块屏，其余屏逐字段不动 |
//! | restore_in_dir | 把某份受控备份完整还原回 settings.json |
//!
//! 这与 Tauri 1.12.2 的 poc/src-tauri/src/cap_resolve.rs 是同一套判定与同一套
//! 拒绝条件，但不再经过 IPC：参数是 Rust 类型、路径由调用方显式传入，设置页与
//! app_state 可以直接调用。
//!
//! # 安全不变量（每一条都有定向测试钉住，且不得放宽）
//!
//! 1. 只碰显式配置目录：所有入口都接收 dir 参数，只读写 settings_path(dir) 与
//!    同目录下固定形态的备份名（见 validate_backup_name）。没有任意路径读写 API，
//!    备份名必须是纯文件名。
//! 2. 不提供绕过确认的写入：apply_in_dir 与 restore_in_dir 都要求请求里
//!    confirm 恰为 true；候选预览 preview_in_dir 不写盘，因此不要求确认。
//! 3. 快照标识 + 写入前复核：inspect 给出的 baseline_of 是磁盘原文的 CAS 令牌；
//!    apply 在备份之前先比对一次，备份之后再读一次磁盘并逐字节比对，任一步不符
//!    都拒绝，磁盘一字不改。
//! 4. 只在「schema 恰为 4 + 未降级」时可用：未来版本、坏 JSON、降级配置、正常
//!    配置一律给出 applicable=false 与一句人读原因。绝不把「降级」当「超限」。
//! 5. 不静默截断：被放弃的绑定 id 必须由调用方显式列出，且与实际放弃集合完全
//!    相等（多一个少一个都拒）。有绑定的条目不会被程序自动删除。
//! 6. 无损备份：写入前把原文完整备份并读回逐字节核验，失败即中止；备份文件名
//!    带时间戳且重名追加序号，永不覆盖已有备份。
//!
//! # 为什么核心逻辑基于原始 JSON 而不是 Settings
//!
//! 反序列化链会把 slotCount 夹到 20、把越界绑定按 slot 排序、把未知字段收进
//! unknown 再写回 —— 而裁定必须看见磁盘原文（40 就是 40，i37 就是 i37），且写回
//! 时其余屏必须逐字段不动（包括本版本不认识的字段、成员的 resolvedTarget、
//! userIconOverride）。所以这里只用两次 parse：判定「是否降级」（可用性）与
//! 「新文档自检」。
//!
//! # 主控接线（共享文件，本模块不改）
//!
//! 1. poc/gpui/src/config/mod.rs 增加一行 pub mod cap_resolve;
//! 2. 设置页 / app_state 按「inspect → 用户勾选 → preview → apply」调用：
//!
//! ```ignore
//! let snapshot = cap_resolve::inspect_dir(&dir)?;
//! if let Some(note) = snapshot.read_only_note() { /* 只读横幅 */ }
//! let request = cap_resolve::CapApplyRequest::confirmed(
//!     screen, keep, dropped, snapshot.baseline.clone(),
//! );
//! let preview = cap_resolve::preview_in_dir(&dir, &request)?; // 不写盘
//! let result = cap_resolve::apply_in_dir(&dir, &request)?;    // 备份 → CAS → 原子写
//! ```
//!
//! 3. 锁归属：本模块不取任何进程级锁（std::sync::Mutex 不可重入，内部再取一次会
//!    把调用方锁死）。配置唯一所有者由应用层保证（spec §4「配置权威」：GPUI 与
//!    Tauri 不得同时写入同一配置）。
//! 4. 原子写复用 super::io::write_bytes_atomic；备份命名沿用 settings.pre-cap*.json
//!    体系（与 super::io::cap_backup_path 同目录同前缀）。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::io::{settings_path, write_bytes_atomic};
use super::parse::parse;
use super::types::{slot_index_of_id, MAX_SLOT_COUNT, SCHEMA_VERSION};

/* ==========================================================================
 * 常量
 * ========================================================================== */

/// 载入边界写出的固定名超限备份（config::io::load_from_dir* 产出，恒不覆盖）。
///
/// 裁定通道读取它来告诉界面「载入时的原文备份在哪」，但自己写备份时用带时间戳
/// 的名字 —— 固定名那份是「最早的原文」，比这次操作更值得留。
pub const FIXED_BACKUP_NAME: &str = "settings.pre-cap.json";

/// 裁定写入前的本次备份前缀（settings.pre-cap-<stamp>.json）。
pub const PRE_CAP_PREFIX: &str = "settings.pre-cap";

/// 还原当前配置前的备份前缀（settings.pre-restore-<stamp>.json）。
pub const PRE_RESTORE_PREFIX: &str = "settings.pre-restore";

/// slots 列表的防御性上限。
///
/// 手改出来的 slotCount: 1000000000 若照单全收，slots 会在内存里铺出十亿个条目
/// —— 裁定页只需要前 20 个位置，所以列表按本常量截断，而 declaredSlotCount 仍
/// 原样上报；池外那些真实绑定作为追加条目一条不漏地列出（数据也仍在原文与备份
/// 里）。
pub const MAX_LISTED_SLOTS: usize = 1024;

/* ==========================================================================
 * 错误
 * ========================================================================== */

/// 裁定通道的拒绝原因。每一种都对应一个真实的拒绝路径，不是通用错误包。
///
/// 用枚举而不是裸 String：调用方（设置页）需要按类别决定展示方式（例如
/// CapError::StaleSnapshot 要重读快照，而不是弹一个通用失败），测试也要能精确
/// 断言「是哪一条守卫拦住的」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapError {
    /// 请求本身不合法（缺字段、confirm 不是 true、keep 形状不对等）。
    BadRequest(String),
    /// 这份配置不能走裁定通道（不存在 / 未来版本 / 旧版本 / 坏 JSON / 已降级）。
    NotApplicable(String),
    /// 快照标识与磁盘现状不符 —— 界面手上的那份已经过期。
    StaleSnapshot {
        /// 磁盘当前的基线（界面应据此重读一次 inspect）。
        current: String,
    },
    /// keep 里的位置号越界。
    KeepOutOfRange {
        /// 越界的位置号。
        index: usize,
        /// 本屏实际列举出的位置数。
        positions: usize,
    },
    /// screenIndex 越界。
    ScreenOutOfRange {
        /// 请求里的屏下标。
        index: usize,
        /// 配置里真实的屏数。
        screens: usize,
    },
    /// 被放弃的绑定集合与请求不一致（两侧都是排序后的 id）。
    DroppedMismatch {
        /// 本屏实际会放弃的绑定 id。
        actual: Vec<String>,
        /// 请求里声称要放弃的绑定 id。
        claimed: Vec<String>,
    },
    /// 备份文件名不在白名单内（含路径成分、形态不对、以点开头等）。
    BackupNameRejected(String),
    /// 备份写进去了但读回来不一致 —— 没有回退点，必须中止。
    BackupVerifyFailed(String),
    /// 当前配置不能作为还原的基座（不存在 / 非 UTF-8 / 非 schema 4 / 已降级）。
    BaseNotHealthy(String),
    /// 磁盘读写失败（含原子写替换失败）。
    Io(String),
    /// 新文档自检失败（生成逻辑写错了，不是用户文件的问题）。
    SelfCheckFailed(String),
}

impl std::fmt::Display for CapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(message)
            | Self::NotApplicable(message)
            | Self::BackupNameRejected(message)
            | Self::BackupVerifyFailed(message)
            | Self::BaseNotHealthy(message)
            | Self::Io(message)
            | Self::SelfCheckFailed(message) => f.write_str(message),
            Self::StaleSnapshot { current } => write!(
                f,
                "配置在裁定期间已被外部修改（基线不匹配：当前 {current}），未写入任何内容"
            ),
            Self::KeepOutOfRange { index, positions } => write!(
                f,
                "keep 里有越界下标（{index}）：本屏只有 {positions} 个位置，磁盘未改动"
            ),
            Self::ScreenOutOfRange { index, screens } => write!(
                f,
                "screenIndex {index} 越界（配置里有 {screens} 块屏），磁盘未改动"
            ),
            Self::DroppedMismatch { actual, claimed } => write!(
                f,
                "被放弃的绑定 id 与请求不一致：本屏实际放弃 {} 条，请求列出 {} 条 —— 有绑定的条目不能被自动删除，请显式勾选要放弃的绑定（磁盘未改动）",
                actual.len(),
                claimed.len()
            ),
        }
    }
}

impl std::error::Error for CapError {}

/// 本模块的 Result 别名。
pub type CapResult<T> = Result<T, CapError>;

/* ==========================================================================
 * 基线（CAS 令牌）
 * ========================================================================== */

/// 磁盘原文的 CAS 令牌：v1:字节数:fnv1a64（16 位小写十六进制）。
///
/// # 为什么不是整份原文
///
/// settings.json 可能有几十 KB，且含用户的全部路径。长度 + 64 位哈希足以发现
/// 任何一次外部改写；而真正决定能否写入的是「写之前再读一次磁盘、和刚才读到的
/// 字节逐字节比」—— 哈希只是让界面能提前知道自己的选择还对应磁盘现状。
///
/// 选择 FNV-1a 64 而不是引入新依赖：这是一次本地一致性校验，不是防攻击的口令。
/// 有人能改你的 settings.json 就已经能直接改内容，不需要伪造这个令牌。
pub fn baseline_of(bytes: &[u8]) -> String {
    baseline_chunks(&[bytes])
}

fn baseline_chunks(chunks: &[&[u8]]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in chunks.iter().flat_map(|chunk| chunk.iter()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let length: usize = chunks.iter().map(|chunk| chunk.len()).sum();
    format!("v1:{length}:{hash:016x}")
}

/* ==========================================================================
 * 原始槽位模型（inspect / preview / apply 共用同一份解释，避免三处漂移）
 * ========================================================================== */

/// 一个位置在磁盘原文里的真实状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SlotEntry {
    /// 0 基位置下标（显示编号是 index + 1）。
    index: usize,
    /// 这一位置上的绑定在 bindings 里的下标；None = 空槽。
    binding: Option<usize>,
    /// 该位置被多条绑定占用时，这是「挤不进去」的追加条目。
    duplicate: bool,
}

/// 一块屏按原始 JSON 解释出来的槽位清单。
#[derive(Debug, Clone)]
struct ScreenModel {
    monitor_id: String,
    /// 原文件声明的槽位数（不夹取）。
    declared: u32,
    /// 原文件的绑定条数。
    binding_count: u32,
    /// 绑定里出现的最大槽位号（-1 = 没有绑定）。
    max_slot: i64,
    /// 本屏是否超出当前上限。判据与 config::parse::detect_cap_exceeded_raw 同形。
    over: bool,
    /// 覆盖 max(declared, maxSlot+1, bindingCount) 个位置，后面接畸形追加条目。
    entries: Vec<SlotEntry>,
    /// 原始绑定对象（保留全部未知字段）。
    bindings: Vec<Value>,
}

impl ScreenModel {
    /// 未保留的绑定 id（按 id 排序，用于与 droppedBindingIds 比对）。
    fn dropped_ids(&self, keep: &[usize]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for entry in &self.entries {
            if keep.contains(&entry.index) {
                continue;
            }
            if let Some(bi) = entry.binding {
                out.push(binding_id(&self.bindings[bi]).to_string());
            }
        }
        out.sort();
        out
    }

    /// 未保留的空槽条数。
    fn dropped_empty(&self, keep: &[usize]) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.binding.is_none() && !keep.contains(&entry.index))
            .count()
    }
}

/// 从原始 JSON 解释一块屏。不修改任何东西。
fn build_screen_model(raw_screen: &Value) -> ScreenModel {
    let monitor_id = raw_screen
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let declared = raw_screen
        .get("slotCount")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let bindings: Vec<Value> = raw_screen
        .get("shortcuts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let binding_count = bindings.len() as u32;

    let slots_of: Vec<u32> = bindings
        .iter()
        .map(|binding| binding.get("slot").and_then(Value::as_u64).unwrap_or(0) as u32)
        .collect();
    let max_slot = slots_of
        .iter()
        .copied()
        .max()
        .map(|n| n as i64)
        .unwrap_or(-1);

    let over = declared > MAX_SLOT_COUNT
        || binding_count > MAX_SLOT_COUNT
        || slots_of.iter().any(|slot| *slot >= MAX_SLOT_COUNT);

    /*
     * 位置池的宽度 = max(声明槽位数, 最大槽位号 + 1, 绑定条数)。
     *
     * 三个来源缺一不可：
     * - 只按 declared：slotCount 12 却有一条 slot 25 的畸形绑定时，那条绑定的
     *   位置不存在，它会被静默丢掉 —— 正是 F18a 禁止的形态。
     * - 只按绑定数：40 槽 15 绑定的配置会被显示成 15 个位置，用户看不到「原来的
     *   40 个位置已收为 20」这件事。
     * - 上限截断：见 MAX_LISTED_SLOTS 的注释。
     */
    let base_total = (declared as usize)
        .max((max_slot + 1).max(0) as usize)
        .max(bindings.len());
    let base_total = base_total.min(MAX_LISTED_SLOTS);

    /*
     * 每个 slot 号只认第一条绑定；其余进追加区（绝不丢弃）。
     *
     * 追加区同时兜住第二种情况：slot 号超出被列举的位置池。正常配置不会出现
     * （位置池按 maxSlot + 1 撑开），但 MAX_LISTED_SLOTS 的截断会让「声明四十亿个
     * 位置」的畸形文件里那几条真实绑定落在池外 —— 它们同样是用户数据，必须一条
     * 不漏地出现在清单里（只是没有「原来的位置」）。
     */
    let mut first_of_slot: std::collections::BTreeMap<usize, usize> =
        std::collections::BTreeMap::new();
    let mut appended: Vec<usize> = Vec::new();
    for (bi, slot) in slots_of.iter().enumerate() {
        let key = *slot as usize;
        if key >= base_total || first_of_slot.contains_key(&key) {
            appended.push(bi);
        } else {
            first_of_slot.insert(key, bi);
        }
    }

    let mut entries: Vec<SlotEntry> = Vec::with_capacity(base_total + appended.len());
    for index in 0..base_total {
        entries.push(SlotEntry {
            index,
            binding: first_of_slot.get(&index).copied(),
            duplicate: false,
        });
    }
    for bi in appended {
        let index = entries.len();
        entries.push(SlotEntry {
            index,
            binding: Some(bi),
            duplicate: true,
        });
    }

    ScreenModel {
        monitor_id,
        declared,
        binding_count,
        max_slot,
        over,
        entries,
        bindings,
    }
}

fn binding_str<'a>(binding: &'a Value, key: &str) -> &'a str {
    binding.get(key).and_then(Value::as_str).unwrap_or("")
}

fn binding_id(binding: &Value) -> &str {
    binding_str(binding, "id")
}

/// 某位置已保存的文字外观文本（None = 没有，或不是文字外观）。
fn appearance_text(screen: &Value, index: usize) -> Option<String> {
    let entry = screen
        .get("slotAppearance")
        .and_then(Value::as_object)
        .and_then(|map| map.get(&format!("i{}", index + 1)))?;
    if entry.get("kind").and_then(Value::as_str) != Some("text") {
        return None;
    }
    entry
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/* ==========================================================================
 * 公开投影（camelCase，与 Tauri 1.12.2 的 IPC 形状逐字段一致）
 * ========================================================================== */

/// 一条绑定的投影。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapBinding {
    /// 稳定绑定 id（跨裁定保持不变）。
    pub id: String,
    /// 显示名（缺省回落到 id）。
    pub name: String,
    /// 添加来源。
    pub source: String,
    /// 目标类型。
    pub kind: String,
    /// 程序组成员数（旧绑定按单程序计）。
    pub program_count: u32,
}

/// 一个位置在磁盘原文里的投影。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapSlot {
    /// 0 基位置下标。
    pub index: usize,
    /// 槽位身份（i1 起）。
    pub slot_id: String,
    /// 是否是「同一 slot 的第二条及以后绑定」的追加条目。
    pub duplicate: bool,
    /// 该位置的绑定；None = 空槽。
    pub binding: Option<CapBinding>,
    /// 该位置已保存的文字外观（仅当它是文字外观时）。
    pub appearance_text: Option<String>,
}

/// 一块屏的投影。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapScreen {
    /// 屏下标。
    pub index: usize,
    /// 显示器稳定 id。
    pub monitor_id: String,
    /// 原文件声明的槽位数（不夹取）。
    pub declared_slot_count: u32,
    /// 原文件的绑定条数。
    pub binding_count: u32,
    /// 绑定里出现的最大槽位号（-1 = 没有绑定）。
    pub max_slot: i64,
    /// 本屏是否超出当前上限。
    pub over_capacity: bool,
    /// 全部位置（含空槽与追加条目）。
    pub slots: Vec<CapSlot>,
}

impl CapScreen {
    fn from_raw(model: &ScreenModel, raw_screen: &Value, index: usize) -> Self {
        let slots = model
            .entries
            .iter()
            .map(|entry| CapSlot {
                index: entry.index,
                slot_id: format!("i{}", entry.index + 1),
                duplicate: entry.duplicate,
                binding: entry.binding.map(|bi| binding_of(&model.bindings[bi])),
                appearance_text: appearance_text(raw_screen, entry.index),
            })
            .collect();
        Self {
            index,
            monitor_id: model.monitor_id.clone(),
            declared_slot_count: model.declared,
            binding_count: model.binding_count,
            max_slot: model.max_slot,
            over_capacity: model.over,
            slots,
        }
    }
}

fn binding_of(binding: &Value) -> CapBinding {
    let id = binding_id(binding);
    let name = binding
        .get("name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(id);
    let program_count = binding
        .get("programs")
        .and_then(Value::as_array)
        .map(|items| items.len() as u32)
        // 缺省 = 单程序（旧绑定的构造）。
        .unwrap_or(1)
        .max(1);
    CapBinding {
        id: id.to_string(),
        name: name.to_string(),
        source: binding_str(binding, "source").to_string(),
        kind: binding_str(binding, "kind").to_string(),
        program_count,
    }
}

/// 读磁盘原文后的裁定快照（before）。
///
/// applicable 为 false 时 screens 仍可能非空（例如「没有任何屏超限」），此时
/// baseline 为空串 —— 界面不应拿它去 apply。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapInspect {
    /// 这份配置能否走裁定通道。
    pub applicable: bool,
    /// 不能时的原因（可直接显示）。
    pub reason: Option<String>,
    /// 当前槽位上限。
    pub limit: u32,
    /// 磁盘原文的 schema 版本（读不出时为 0）。
    pub schema_version: u32,
    /// settings.json 的完整路径。
    pub config_path: String,
    /// 载入边界写出的固定名备份（只在它确实等于当前原文时给出）。
    pub backup_path: Option<String>,
    /// 快照标识；applicable 为 false 时为空串。
    pub baseline: String,
    /// 全部屏（before）。
    pub screens: Vec<CapScreen>,
    /// 当前配置此刻能否作为「还原」的基座。
    pub restore_usable: bool,
    /// 不能还原时的原因。
    pub restore_reason: Option<String>,
}

impl CapInspect {
    /// 能否对这份快照发起 apply。
    pub fn can_apply(&self) -> bool {
        self.applicable && !self.baseline.is_empty()
    }

    /// 给设置页直接显示的一句只读说明（spec F18a ③ 的措辞）。
    ///
    /// applicable 为 false 时回落为拒绝原因（不含原因时不返回文案）。
    pub fn read_only_note(&self) -> Option<String> {
        if !self.applicable {
            return self.reason.clone();
        }
        let worst = self
            .screens
            .iter()
            .filter(|screen| screen.over_capacity)
            .map(|screen| {
                i64::from(screen.declared_slot_count.max(screen.binding_count))
                    .max(screen.max_slot.saturating_add(1))
            })
            .max()
            .unwrap_or(0);
        let protection = if self.backup_path.is_some() {
            "已保留原配置备份"
        } else {
            "确认裁定前会先备份原文件"
        };
        Some(format!(
            "本屏共有 {worst} 个槽位，超出当前上限 {}。{protection}，请选择要保留的槽位。",
            self.limit
        ))
    }

    /// 超限屏的下标（按配置顺序）。
    pub fn over_capacity_screens(&self) -> Vec<usize> {
        self.screens
            .iter()
            .filter(|screen| screen.over_capacity)
            .map(|screen| screen.index)
            .collect()
    }

    /// 在某屏的投影里按位置号取一个位置（越界返回 None）。
    pub fn slot_at(&self, screen_index: usize, position: usize) -> Option<&CapSlot> {
        self.screens
            .get(screen_index)
            .and_then(|screen| screen.slots.iter().find(|slot| slot.index == position))
    }
}

/* ==========================================================================
 * 请求 / 结果
 * ========================================================================== */

/// apply / preview 的请求（camelCase，与 Tauri CapApplyRequest 逐字段一致）。
///
/// 每个字段都是 Option：缺字段与写错字段都要能被区分地说出来，而不是悄悄用
/// 默认值（screenIndex 缺失当成 0 会改错屏）。
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct CapApplyRequest {
    /// 要裁定的屏下标。
    pub screen_index: Option<i64>,
    /// 要保留的位置列表（顺序即裁定后的新顺序）。
    pub keep: Option<Vec<i64>>,
    /// 显式放弃的绑定 id 集合（必须与实际放弃集合完全相等）。
    pub dropped_binding_ids: Option<Vec<String>>,
    /// inspect 给出的快照标识。
    pub expected_baseline: Option<String>,
    /// 显式确认；写入类入口必须为 true。
    pub confirm: Option<bool>,
}

impl CapApplyRequest {
    /// 构造一份已确认的请求（写入路径唯一推荐入口）。
    pub fn confirmed(
        screen_index: usize,
        keep: Vec<usize>,
        dropped_binding_ids: Vec<String>,
        expected_baseline: impl Into<String>,
    ) -> Self {
        Self {
            screen_index: Some(screen_index as i64),
            keep: Some(keep.into_iter().map(|index| index as i64).collect()),
            dropped_binding_ids: Some(dropped_binding_ids),
            expected_baseline: Some(expected_baseline.into()),
            confirm: Some(true),
        }
    }
}

/// 候选预览结果：写盘之前就能看到的裁定结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapPreview {
    /// 被裁定的屏下标。
    pub screen_index: usize,
    /// 裁定后的位置数（= keep 的长度）。
    pub slot_count: u32,
    /// 保留的绑定条数。
    pub kept_bindings: usize,
    /// 将被放弃的绑定 id（排序）。
    pub dropped_bindings: Vec<String>,
    /// 将被放弃的空槽条数。
    pub dropped_empty: usize,
    /// 裁定后仍超限的其他屏数。
    pub remaining_over_capacity: usize,
    /// 理论上写入后的快照标识（界面可据此判断有没有别人插队）。
    pub baseline_after: String,
    /// 裁定后的全部屏（after）。
    pub screens_after: Vec<CapScreen>,
}

/// 裁定写入结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapApplyResult {
    /// 恒为 true（失败走 Err）。
    pub ok: bool,
    /// 本次写入前原文的完整备份路径。
    pub backup_path: String,
    /// 保留的位置数。
    pub kept: usize,
    /// 放弃的绑定条数。
    pub dropped_bindings: usize,
    /// 放弃的空槽条数。
    pub dropped_empty: usize,
    /// 落盘的 slotCount。
    pub slot_count: u32,
    /// 仍超限的其他屏数（0 = 全部裁定完毕）。
    pub remaining_over_capacity: usize,
    /// 写入后的磁盘基线。
    pub baseline_after: String,
    /// 写入后的全部屏（after）。
    pub screens_after: Vec<CapScreen>,
}

/// restore 的请求（camelCase，与 Tauri CapRestoreRequest 逐字段一致）。
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct CapRestoreRequest {
    /// 备份文件名（纯文件名，必须命中白名单）。
    pub backup_name: Option<String>,
    /// 显式确认；必须为 true。
    pub confirm: Option<bool>,
}

impl CapRestoreRequest {
    /// 构造一份已确认的还原请求。
    pub fn confirmed(backup_name: impl Into<String>) -> Self {
        Self {
            backup_name: Some(backup_name.into()),
            confirm: Some(true),
        }
    }
}

/// 还原结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapRestoreResult {
    /// 恒为 true（失败走 Err）。
    pub ok: bool,
    /// 写入的目标路径。
    pub path: String,
    /// 还原前对当前配置做的备份（还原也可回退）。
    pub pre_restore_backup: String,
}

/* ==========================================================================
 * 备份名与备份写入
 * ========================================================================== */

/// 备份名是不是本模块允许的三种形态之一。
///
/// 允许：
/// - settings.pre-cap.json（载入边界写出的固定名原文备份）
/// - settings.pre-cap-日期-时间.json（本次裁定前的备份）
/// - settings.pre-restore-日期-时间.json（还原前对当前配置的备份）
///
/// 另外允许末尾多一段序号：重名时追加的 -1 / -2。不认这一段，本模块自己写出的
/// 第二份备份就永远还原不回去 —— 那是「备份存在但用不了」，比没有备份更坏。
///
/// 拒绝一切路径成分：分隔符、上跳、盘符、以点开头。这条是「不提供任意路径读写
/// API」的落点 —— 备份名来自界面，必须当成外部输入对待。
pub fn validate_backup_name(name: &str) -> CapResult<()> {
    if name.is_empty() {
        return Err(CapError::BackupNameRejected("备份文件名为空".to_string()));
    }
    if name.len() > 128 {
        return Err(CapError::BackupNameRejected("备份文件名过长".to_string()));
    }
    if name.contains('/') || name.contains('\\') {
        return Err(CapError::BackupNameRejected(format!(
            "备份文件名不能包含路径分隔符：{name}"
        )));
    }
    if name.contains("..") || name.starts_with('.') {
        return Err(CapError::BackupNameRejected(format!(
            "备份文件名不能包含上跳或以点开头：{name}"
        )));
    }
    if name.contains(':') {
        return Err(CapError::BackupNameRejected(format!(
            "备份文件名不能包含盘符或流分隔符：{name}"
        )));
    }
    if name == FIXED_BACKUP_NAME {
        return Ok(());
    }
    for prefix in [
        format!("{PRE_CAP_PREFIX}-"),
        format!("{PRE_RESTORE_PREFIX}-"),
    ] {
        let Some(rest) = name.strip_prefix(prefix.as_str()) else {
            continue;
        };
        let Some(rest) = rest.strip_suffix(".json") else {
            return Err(CapError::BackupNameRejected(format!(
                "备份文件名缺少 .json 后缀：{name}"
            )));
        };
        let parts: Vec<&str> = rest.split('-').collect();
        // 日期-时间 或 日期-时间-序号。
        if parts.len() != 2 && parts.len() != 3 {
            return Err(CapError::BackupNameRejected(format!(
                "备份文件名不是允许的形态：{name}"
            )));
        }
        if parts[0].len() != 8 {
            return Err(CapError::BackupNameRejected(format!(
                "备份文件名里的日期不是 8 位：{name}"
            )));
        }
        if !parts.iter().all(|part| {
            !part.is_empty() && part.len() <= 12 && part.bytes().all(|b| b.is_ascii_digit())
        }) {
            return Err(CapError::BackupNameRejected(format!(
                "备份文件名里的时间戳不是数字：{name}"
            )));
        }
        return Ok(());
    }
    Err(CapError::BackupNameRejected(format!(
        "备份文件名不在允许范围内（只允许 settings.pre-cap*.json / settings.pre-restore*.json）：{name}"
    )))
}

/// 备份文件是否「写进去的就是读回来的」。
///
/// 这条核验是「原文已完整备份」这句话的唯一证据。备份写完却读回不一致（杀毒
/// 软件改写、磁盘满截断、并发写入者换了目标文件）时，必须拒绝继续，否则接下来
/// 那次覆盖就没有回退点了。
pub fn verify_backup(written: &[u8], readback: &[u8]) -> CapResult<()> {
    if written.len() != readback.len() {
        return Err(CapError::BackupVerifyFailed(format!(
            "备份读回校验失败：写入 {} 字节，读回 {} 字节",
            written.len(),
            readback.len()
        )));
    }
    if written != readback {
        let at = written
            .iter()
            .zip(readback.iter())
            .position(|(a, b)| a != b)
            .unwrap_or(0);
        return Err(CapError::BackupVerifyFailed(format!(
            "备份读回校验失败：第 {at} 字节起内容不一致"
        )));
    }
    Ok(())
}

/// 同目录下的唯一备份路径：前缀-时间戳.json，重名追加 -1、-2…
fn unique_backup_path(dir: &Path, prefix: &str, stamp: &str) -> PathBuf {
    let first = dir.join(format!("{prefix}-{stamp}.json"));
    if !first.exists() {
        return first;
    }
    for n in 1..10_000u32 {
        let candidate = dir.join(format!("{prefix}-{stamp}-{n}.json"));
        if !candidate.exists() {
            return candidate;
        }
    }
    // 极端情况（一万份同名备份）：退到进程 id，仍然不覆盖任何东西。
    dir.join(format!("{prefix}-{stamp}-{}", std::process::id()))
}

/// 把 bytes 完整写进一份新的备份文件，并读回逐字节核验。
///
/// 失败时删掉那份半成品（它不完整，留着只会被当成可用备份），并返回人读原因。
fn write_verified_backup(dir: &Path, prefix: &str, bytes: &[u8]) -> CapResult<PathBuf> {
    let stamp = now_stamp();
    let path = unique_backup_path(dir, prefix, &stamp);
    std::fs::create_dir_all(dir)
        .map_err(|e| CapError::Io(format!("创建配置目录 {} 失败：{e}", dir.display())))?;
    write_bytes_atomic(&path, bytes)
        .map_err(|e| CapError::Io(format!("写入备份 {} 失败：{e}", path.display())))?;
    let readback = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            return Err(CapError::Io(format!(
                "读回备份 {} 失败：{e}",
                path.display()
            )));
        }
    };
    if let Err(error) = verify_backup(bytes, &readback) {
        let _ = std::fs::remove_file(&path);
        return Err(CapError::BackupVerifyFailed(format!(
            "{error}（已删除这份不完整的备份，未写入任何内容）"
        )));
    }
    Ok(path)
}

/// 文件名时间戳：YYYYMMDD-HHMMSS（UTC）。
///
/// 只用于备份名唯一性与人工辨认，不参与任何业务判定；UTC 让同一台机器上的名字
/// 天然单调递增，不依赖系统区域设置（本地时区格式会随用户环境变化）。
pub fn stamp_of_unix_secs(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let (hh, mm, ss) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    format!("{year:04}{month:02}{day:02}-{hh:02}{mm:02}{ss:02}")
}

fn now_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    stamp_of_unix_secs(secs)
}

/// 1970-01-01 起的天数 → (年, 月, 日)。Howard Hinnant 的 civil_from_days 算法。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/* ==========================================================================
 * inspect
 * ========================================================================== */

fn inapplicable(
    config_path: String,
    schema_version: u32,
    backup_path: Option<String>,
    reason: String,
) -> CapInspect {
    CapInspect {
        applicable: false,
        reason: Some(reason),
        limit: MAX_SLOT_COUNT,
        schema_version,
        config_path,
        backup_path,
        baseline: String::new(),
        screens: Vec::new(),
        restore_usable: false,
        restore_reason: None,
    }
}

/// 读磁盘原文并回答「这块配置能不能走裁定通道、每个位置上有什么」。
///
/// dir 是配置目录（生产路径由应用层用 app_config_dir() 解析后传入，测试路径由
/// 调用方给）。本函数只做纯目录操作，不取锁、不猜路径。
pub fn inspect_dir(dir: &Path) -> CapResult<CapInspect> {
    inspect_dir_with_primary(dir, None)
}

pub fn inspect_dir_with_primary(dir: &Path, primary: Option<&str>) -> CapResult<CapInspect> {
    let mut value = inspect_dir_inner(dir, primary)?;
    // 「能不能恢复」与「要不要裁定」读的是同一份磁盘原文，所以由同一条调用一并
    // 回答；分成两条入口会出现「按钮亮着、点下去被拒」的一瞬分歧。
    match check_healthy_base(dir) {
        Ok(_) => {
            value.restore_usable = true;
            value.restore_reason = None;
        }
        Err(error) => {
            value.restore_usable = false;
            value.restore_reason = Some(error.to_string());
        }
    }
    Ok(value)
}

fn inspect_dir_inner(dir: &Path, primary: Option<&str>) -> CapResult<CapInspect> {
    let path = settings_path(dir);
    let config_path = path.display().to_string();

    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(inapplicable(
                config_path,
                0,
                None,
                "配置文件不存在（还没有需要裁定的超限配置）".to_string(),
            ))
        }
        Err(error) => {
            return Err(CapError::Io(format!(
                "读取配置 {} 失败：{error}",
                path.display()
            )))
        }
    };

    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(_) => {
            return Ok(inapplicable(
                config_path,
                0,
                None,
                "配置文件不是 UTF-8 文本，无法解析".to_string(),
            ))
        }
    };

    let raw: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => {
            return Ok(inapplicable(
                config_path,
                0,
                None,
                format!("配置文件无法解析：{error}"),
            ))
        }
    };

    let version = raw
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    if version > SCHEMA_VERSION {
        return Ok(inapplicable(
            config_path,
            version,
            None,
            format!("配置版本 {version} 高于本程序支持的 {SCHEMA_VERSION}，不能裁定"),
        ));
    }
    if version == 0 {
        return Ok(inapplicable(config_path, version, None, "不支持裁定此配置格式".into()));
    }

    /*
     * 降级判定必须早于一切「超限」判定。
     *
     * 一份坏 JSON 也可能被 detect_cap_exceeded_raw 读出一个「超限」事实（它有独立
     * 的宽松解析）。若把它当超限放进来，用户就能对一份读不懂的文件走裁定写入
     * —— 那是在覆盖一份我们并不理解的内容。
     */
    let outcome = super::parse::parse_with_primary(text, primary);
    if outcome.degraded {
        let reason = outcome
            .reason
            .clone()
            .unwrap_or_else(|| "原因不明".to_string());
        return Ok(inapplicable(
            config_path,
            version,
            None,
            format!("配置读取已降级：{reason}"),
        ));
    }

    let (raw, legacy_target) = match capacity_document(raw, version, primary) {
        Ok(projected) => projected,
        Err(error) => return Ok(inapplicable(config_path, version, None, error.to_string())),
    };
    let monitors: Vec<Value> = raw
        .get("monitors")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut screens: Vec<CapScreen> = Vec::with_capacity(monitors.len());
    let mut any_over = false;
    for (index, monitor) in monitors.iter().enumerate() {
        let model = build_screen_model(monitor);
        any_over |= model.over;
        screens.push(CapScreen::from_raw(&model, monitor, index));
    }

    // 载入边界写出的固定名备份：只有它确实等于当前原文时才报路径。一份与当前
    // 文件不一致的旧备份不足以支撑「原文已保护」这句话。
    let fixed_backup = dir.join(FIXED_BACKUP_NAME);
    let backup_path = match std::fs::read(&fixed_backup) {
        Ok(existing) if existing == bytes => Some(fixed_backup.display().to_string()),
        _ => None,
    };

    if !any_over {
        let mut value = inapplicable(
            config_path,
            version,
            backup_path,
            format!("没有任何屏超出上限 {MAX_SLOT_COUNT}，无需裁定"),
        );
        value.screens = screens;
        return Ok(value);
    }

    Ok(CapInspect {
        applicable: true,
        reason: None,
        limit: MAX_SLOT_COUNT,
        schema_version: version,
        config_path,
        backup_path,
        baseline: capacity_baseline(&bytes, legacy_target.as_deref()),
        screens,
        restore_usable: false,
        restore_reason: None,
    })
}

/* ==========================================================================
 * 请求解析
 * ========================================================================== */

/// 请求里 keep 的校验结果：已转成 usize 且确认无重复、无越界。
struct KeepPlan {
    screen_index: usize,
    keep: Vec<usize>,
    dropped_ids: Vec<String>,
    expected_baseline: String,
}

fn parse_apply_request(request: &CapApplyRequest, require_confirm: bool) -> CapResult<KeepPlan> {
    // 防御：写入类入口没有显式确认就不写。界面本来就要勾一次，这一条防的是将来
    // 某个「顺手调用」的新入口把裁定变成默认动作。
    if require_confirm && request.confirm != Some(true) {
        return Err(CapError::BadRequest(
            "没有显式确认（confirm 必须为 true），未写入任何内容".to_string(),
        ));
    }
    let expected_baseline = request
        .expected_baseline
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CapError::BadRequest("缺少 baseline（expectedBaseline），未写入任何内容".to_string())
        })?
        .to_string();

    let screen_index = request
        .screen_index
        .ok_or_else(|| CapError::BadRequest("缺少 screenIndex，未写入任何内容".to_string()))?;
    if screen_index < 0 {
        return Err(CapError::BadRequest(format!(
            "screenIndex 不能为负数（{screen_index}）"
        )));
    }

    let keep_raw = request
        .keep
        .as_ref()
        .ok_or_else(|| CapError::BadRequest("缺少 keep（要保留的位置列表）".to_string()))?;
    if keep_raw.is_empty() {
        return Err(CapError::BadRequest(
            "keep 为空：至少要保留 1 个位置".to_string(),
        ));
    }
    if keep_raw.len() > MAX_SLOT_COUNT as usize {
        return Err(CapError::BadRequest(format!(
            "keep 有 {} 项，超过上限 {MAX_SLOT_COUNT}",
            keep_raw.len()
        )));
    }
    let mut keep: Vec<usize> = Vec::with_capacity(keep_raw.len());
    for item in keep_raw {
        if *item < 0 {
            return Err(CapError::BadRequest(format!(
                "keep 里有负数下标（{item}）"
            )));
        }
        let index = *item as usize;
        if keep.contains(&index) {
            return Err(CapError::BadRequest(format!(
                "keep 里有重复下标（{index}）"
            )));
        }
        keep.push(index);
    }

    /*
     * droppedBindingIds 允许缺省（= 空数组）：没有放弃任何绑定时前端不必传它。
     * 有值时不允许重复 —— 重复 id 会让「集合相等」这条判定失去意义，也说明调用
     * 方在拼请求时已经出了错。
     */
    let dropped_ids = request.dropped_binding_ids.clone().unwrap_or_default();
    let mut seen: Vec<&str> = Vec::with_capacity(dropped_ids.len());
    for id in &dropped_ids {
        if seen.contains(&id.as_str()) {
            return Err(CapError::BadRequest(format!(
                "droppedBindingIds 里有重复的 id：{id}"
            )));
        }
        seen.push(id.as_str());
    }

    Ok(KeepPlan {
        screen_index: screen_index as usize,
        keep,
        dropped_ids,
        expected_baseline,
    })
}

/* ==========================================================================
 * 共用准备：读原文 → 校验 → 生成新文档（不写盘）
 * ========================================================================== */

struct Prepared {
    before: Vec<u8>,
    legacy_target: Option<String>,
    new_doc: Value,
    new_text: String,
    model: ScreenModel,
    plan: KeepPlan,
    dropped_actual: Vec<String>,
}

impl Prepared {
    fn kept_bindings(&self) -> usize {
        self.plan
            .keep
            .iter()
            .filter(|index| self.model.entries[**index].binding.is_some())
            .count()
    }
}

fn capacity_document(
    raw: Value,
    version: u32,
    primary: Option<&str>,
) -> CapResult<(Value, Option<String>)> {
    let legacy_target = if version == 1 {
        let target = super::migrate::resolve_legacy_monitor_id(raw.get("layout"), primary)
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| CapError::NotApplicable("无法确定旧单屏配置的目标显示器".into()))?;
        Some(target)
    } else {
        None
    };
    let document = super::migrate::migrate(raw, version, primary);
    Ok((document, legacy_target))
}

fn capacity_baseline(bytes: &[u8], legacy_target: Option<&str>) -> String {
    let Some(target) = legacy_target else { return baseline_of(bytes); };
    baseline_chunks(&[bytes, b"\0", target.as_bytes()])
}

fn prepare(
    dir: &Path,
    request: &CapApplyRequest,
    require_confirm: bool,
    primary: Option<&str>,
) -> CapResult<Prepared> {
    let plan = parse_apply_request(request, require_confirm)?;
    let path = settings_path(dir);

    let before = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(CapError::NotApplicable(
                "配置文件不存在，没有可裁定的内容".to_string(),
            ))
        }
        Err(error) => {
            return Err(CapError::Io(format!(
                "读取配置 {} 失败：{error}",
                path.display()
            )))
        }
    };
    let before_text = std::str::from_utf8(&before)
        .map_err(|_| CapError::NotApplicable("配置文件不是 UTF-8 文本，不能裁定".to_string()))?;
    let before_doc: Value = serde_json::from_str(before_text)
        .map_err(|e| CapError::NotApplicable(format!("配置文件无法解析（{e}），不能裁定")))?;

    let version = before_doc
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    if version > SCHEMA_VERSION {
        return Err(CapError::NotApplicable(format!(
            "配置版本 {version} 高于本程序支持的 {SCHEMA_VERSION}，不能裁定（磁盘未改动）"
        )));
    }
    if version == 0 {
        return Err(CapError::NotApplicable("不支持裁定此配置格式（磁盘未改动）".into()));
    }
    let outcome = super::parse::parse_with_primary(before_text, primary);
    if outcome.degraded {
        return Err(CapError::NotApplicable(format!(
            "配置读取已降级（{}），不能裁定（磁盘未改动）",
            outcome.reason.unwrap_or_else(|| "原因不明".to_string())
        )));
    }

    let (before_doc, legacy_target) = capacity_document(before_doc, version, primary)?;
    let monitors = before_doc
        .get("monitors")
        .and_then(Value::as_array)
        .ok_or_else(|| CapError::NotApplicable("配置缺少 monitors 数组，不能裁定".to_string()))?;
    let screen_count = monitors.len();
    if plan.screen_index >= screen_count {
        return Err(CapError::ScreenOutOfRange {
            index: plan.screen_index,
            screens: screen_count,
        });
    }
    let raw_screen = monitors[plan.screen_index].clone();
    let model = build_screen_model(&raw_screen);

    /*
     * 早一次的 CAS：先确认「用户看到的那份」还是磁盘上这份。
     *
     * 放在备份之前是有意的：基线不匹配时既不该写盘，也不该凭空多出一份「本次
     * 裁定前」的备份（它对应的是一次永远不会发生的写入，只会让备份目录变得难以
     * 辨认）。真正的权威 CAS 在备份之后再读一次磁盘做。
     */
    let current_baseline = capacity_baseline(&before, legacy_target.as_deref());
    if current_baseline != plan.expected_baseline {
        return Err(CapError::StaleSnapshot {
            current: current_baseline,
        });
    }

    for index in &plan.keep {
        if *index >= model.entries.len() {
            return Err(CapError::KeepOutOfRange {
                index: *index,
                positions: model.entries.len(),
            });
        }
    }

    /*
     * 不静默截断：被放弃的绑定集合必须与调用方显式列出的完全相等。
     *
     * 两个方向都拒：
     * - 少列（漏了某条被放弃的绑定）→ 等于让程序替用户决定「这条去死」；
     * - 多列（列了一条其实保留下来的、或不存在的 id）→ 说明界面算错了，而它
     *   算错的那一次很可能也少算了别人。
     */
    let dropped_actual = model.dropped_ids(&plan.keep);
    let mut claimed = plan.dropped_ids.clone();
    claimed.sort();
    if dropped_actual != claimed {
        return Err(CapError::DroppedMismatch {
            actual: dropped_actual,
            claimed,
        });
    }

    let (new_doc, new_text, _) = build_new_document(&before_doc, &model, &plan)?;

    Ok(Prepared {
        before,
        legacy_target,
        new_doc,
        new_text,
        model,
        plan,
        dropped_actual,
    })
}

/// 候选预览：把「按这一组 keep 裁定之后是什么样」算出来，一个字节都不写。
///
/// 设置页在用户勾选时调用它，判定与 apply_in_dir 完全同源（同一个 prepare），
/// 所以「预览能过、apply 过不了」只可能是磁盘被外部改动（此时 apply 返回
/// CapError::StaleSnapshot，界面重读一次即可）。
pub fn preview_in_dir(dir: &Path, request: &CapApplyRequest) -> CapResult<CapPreview> {
    preview_in_dir_with_primary(dir, request, None)
}

pub fn preview_in_dir_with_primary(
    dir: &Path, request: &CapApplyRequest, primary: Option<&str>,
) -> CapResult<CapPreview> {
    let prepared = prepare(dir, request, false, primary)?;
    Ok(CapPreview {
        screen_index: prepared.plan.screen_index,
        slot_count: prepared.plan.keep.len() as u32,
        kept_bindings: prepared.kept_bindings(),
        dropped_bindings: prepared.dropped_actual.clone(),
        dropped_empty: prepared.model.dropped_empty(&prepared.plan.keep),
        remaining_over_capacity: count_over_capacity(&prepared.new_doc),
        baseline_after: baseline_of(prepared.new_text.as_bytes()),
        screens_after: screens_of(&prepared.new_doc),
    })
}

/// apply 的核心：读原文 → 校验 → 生成新文档 → 备份 → CAS → 原子写。
pub fn apply_in_dir(dir: &Path, request: &CapApplyRequest) -> CapResult<CapApplyResult> {
    apply_in_dir_with_primary(dir, request, None)
}

pub fn apply_in_dir_with_primary(
    dir: &Path, request: &CapApplyRequest, primary: Option<&str>,
) -> CapResult<CapApplyResult> {
    let prepared = prepare(dir, request, true, primary)?;
    let path = settings_path(dir);

    // ① 原文完整备份 + 读回逐字节核验
    let backup_path = write_verified_backup(dir, PRE_CAP_PREFIX, &prepared.before)?;
    // ② 备份之后再读一次磁盘：它同时是权威 CAS 与「备份期间没被改」
    let current = std::fs::read(&path).map_err(|e| {
        CapError::Io(format!(
            "备份后重读配置失败（{e}）；原文备份在 {}，磁盘未改动",
            backup_path.display()
        ))
    })?;
    if current != prepared.before {
        return Err(CapError::Io(format!(
            "配置在备份与写入之间被外部修改，未写入任何内容（原文备份在 {}）",
            backup_path.display()
        )));
    }
    let current_baseline = capacity_baseline(&current, prepared.legacy_target.as_deref());
    if current_baseline != prepared.plan.expected_baseline {
        return Err(CapError::StaleSnapshot {
            current: current_baseline,
        });
    }
    // ③ 原子写 + 读回
    write_bytes_atomic(&path, prepared.new_text.as_bytes())
        .map_err(|e| CapError::Io(format!("{e}（原文备份在 {}）", backup_path.display())))?;
    let after = std::fs::read(&path).map_err(|e| {
        CapError::Io(format!(
            "写入后重读配置失败（{e}）；原文备份在 {}",
            backup_path.display()
        ))
    })?;
    if after != prepared.new_text.as_bytes() {
        return Err(CapError::Io(format!(
            "写入后读回校验失败（磁盘内容与预期不一致）；原文备份在 {}",
            backup_path.display()
        )));
    }

    Ok(CapApplyResult {
        ok: true,
        backup_path: backup_path.display().to_string(),
        kept: prepared.plan.keep.len(),
        dropped_bindings: prepared.dropped_actual.len(),
        dropped_empty: prepared.model.dropped_empty(&prepared.plan.keep),
        slot_count: prepared.plan.keep.len() as u32,
        remaining_over_capacity: count_over_capacity(&prepared.new_doc),
        baseline_after: baseline_of(&after),
        screens_after: screens_of(&prepared.new_doc),
    })
}

/// 全部屏的投影（after）。
fn screens_of(doc: &Value) -> Vec<CapScreen> {
    doc.get("monitors")
        .and_then(Value::as_array)
        .map(|monitors| {
            monitors
                .iter()
                .enumerate()
                .map(|(index, monitor)| {
                    let model = build_screen_model(monitor);
                    CapScreen::from_raw(&model, monitor, index)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 生成新文档并自检。返回 (new_doc, pretty_json, new_shortcuts)。
///
/// # 新位置怎么分配
///
/// 按 keep 的原顺序：keep[0] → 新位置 i1、keep[1] → i2……顺序即裁定页上用户看到
/// 的顺序（按位置升序下发时，它就是 Dock 上的显示顺序）。空槽也占一个位置 ——
/// 它同样是用户的选择（「这个位置留着」），只是没有绑定。
///
/// # 只改这一屏
///
/// 其余 monitor 的对象原样 clone（Value 级别的深拷贝），连键顺序都不动 ——
/// 包括本版本不认识的字段、成员的 resolvedTarget、userIconOverride。
fn build_new_document(
    before_doc: &Value,
    model: &ScreenModel,
    plan: &KeepPlan,
) -> CapResult<(Value, String, Vec<Value>)> {
    let mut new_doc = before_doc.clone();
    let monitors = new_doc
        .get_mut("monitors")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| CapError::NotApplicable("配置缺少 monitors 数组，不能裁定".to_string()))?;
    let screen_count = monitors.len();
    let screen = monitors
        .get_mut(plan.screen_index)
        .ok_or(CapError::ScreenOutOfRange {
            index: plan.screen_index,
            screens: screen_count,
        })?;
    let screen_obj = screen
        .as_object_mut()
        .ok_or_else(|| CapError::NotApplicable("该屏配置不是对象，不能裁定".to_string()))?;

    // 旧位置 → 新位置（None = 被放弃）。
    let mut old_to_new: Vec<Option<usize>> = vec![None; model.entries.len()];
    for (new_pos, old) in plan.keep.iter().enumerate() {
        old_to_new[*old] = Some(new_pos);
    }

    // shortcuts：按 keep 顺序取原对象（保留全部未知字段），只改 slot。
    let mut new_shortcuts: Vec<Value> = Vec::with_capacity(model.entries.len());
    for (new_pos, old) in plan.keep.iter().enumerate() {
        let Some(bi) = model.entries[*old].binding else {
            continue;
        };
        let mut binding = model.bindings[bi].clone();
        // 防御：不是对象的条目根本不可能是一条绑定（parse 会先降级拦住这条路），
        // 这里只是不给 panic 留口子。
        let Some(obj) = binding.as_object_mut() else {
            continue;
        };
        obj.insert("slot".into(), json!(new_pos));
        new_shortcuts.push(binding);
    }
    screen_obj.insert("shortcuts".into(), Value::Array(new_shortcuts.clone()));

    /*
     * slotAppearance：键随位置一起搬。
     *
     * 外观与绑定互相独立（空槽也能有文字），所以映射按位置而不是按绑定走 ——
     * 被放弃位置的外观条目丢弃（原文在备份里，且界面已预演过）。
     */
    let old_appearance = screen_obj
        .get("slotAppearance")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut new_appearance = Map::new();
    for (old_pos, mapped) in old_to_new.iter().enumerate() {
        let Some(new_pos) = mapped else {
            continue;
        };
        if let Some(entry) = old_appearance.get(&format!("i{}", old_pos + 1)) {
            new_appearance.insert(format!("i{}", new_pos + 1), entry.clone());
        }
    }
    if new_appearance.is_empty() {
        screen_obj.remove("slotAppearance");
    } else {
        screen_obj.insert("slotAppearance".into(), Value::Object(new_appearance));
    }

    // layout.iconOrder：iN 跟位置一起搬；指向未保留位置的项丢弃。
    if let Some(layout) = screen_obj.get_mut("layout").and_then(Value::as_object_mut) {
        if let Some(items) = layout.get("iconOrder").and_then(Value::as_array).cloned() {
            let mut order: Vec<Value> = Vec::with_capacity(items.len());
            for item in &items {
                let Some(name) = item.as_str() else {
                    continue;
                };
                let Some(old_pos) = slot_index_of_id(name).map(|n| n as usize) else {
                    continue;
                };
                let Some(Some(new_pos)) = old_to_new.get(old_pos) else {
                    continue;
                };
                let new_name = format!("i{}", new_pos + 1);
                if !order
                    .iter()
                    .any(|value| value.as_str() == Some(new_name.as_str()))
                {
                    order.push(json!(new_name));
                }
            }
            if order.is_empty() {
                layout.remove("iconOrder");
            } else {
                layout.insert("iconOrder".into(), Value::Array(order));
            }
        }
    }

    /*
     * scroll：锚点跟着它的位置搬；锚点指向未保留位置 → 删掉整个 scroll 键（滚动
     * 回退到显示顺序首项，与归一化的降级语义一致）。
     *
     * 为什么保留时也要重映射：位置重排之后 i<old+1> 已经是另一个槽的身份了。原地
     * 不动等于把用户「从这里继续滚」的意图指向别处，而不会有任何报错。锚点形状
     * 不认识（i0 之类）时不动它 —— 归一化本来就会丢弃它。
     */
    match screen_obj.get("scroll").cloned() {
        None => {}
        Some(mut scroll) => {
            let anchor = scroll
                .get("anchorSlotId")
                .and_then(Value::as_str)
                .map(str::to_string);
            match anchor {
                Some(name) => {
                    let old_pos = slot_index_of_id(&name).map(|n| n as usize);
                    let mapped = old_pos.and_then(|pos| old_to_new.get(pos).copied().flatten());
                    match mapped {
                        Some(new_pos) => {
                            scroll["anchorSlotId"] = json!(format!("i{}", new_pos + 1));
                            screen_obj.insert("scroll".into(), scroll);
                        }
                        None => {
                            screen_obj.remove("scroll");
                        }
                    }
                }
                None => {
                    // 形状不认识：原样留着（归一化会丢弃），不算数据丢失。
                    screen_obj.insert("scroll".into(), scroll);
                }
            }
        }
    }

    // 派生键绝不落盘：它们描述的是「读进来的文件超限」，不是用户意图。
    screen_obj.remove("capExceededMarker");
    screen_obj.remove("capReducedSlots");
    // 声明的槽位数 = 保留的位置数（用户裁定的结果）。
    screen_obj.insert("slotCount".into(), json!(plan.keep.len()));

    let text = serde_json::to_string_pretty(&new_doc)
        .map_err(|e| CapError::Io(format!("序列化新配置失败：{e}")))?;

    self_check(&new_doc, &text, model, plan, &new_shortcuts)?;
    Ok((new_doc, text, new_shortcuts))
}

/// 落盘前的自检。任何一条不过 → Err（磁盘一字不改）。
///
/// 这里复查的是「生成逻辑有没有写错」，而不是「用户的文件对不对」：新文档必须
/// 能被本版本正常解析、该屏必须不再超限、保留下来的绑定条数与 slot 编号必须与
/// 保留位置一一对应。
fn self_check(
    new_doc: &Value,
    new_text: &str,
    model: &ScreenModel,
    plan: &KeepPlan,
    new_shortcuts: &[Value],
) -> CapResult<()> {
    let reparsed = parse(new_text);
    if reparsed.degraded {
        return Err(CapError::SelfCheckFailed(format!(
            "新配置自检失败：解析降级（{}），未写入任何内容",
            reparsed.reason.unwrap_or_else(|| "原因不明".to_string())
        )));
    }

    let screen = new_doc
        .get("monitors")
        .and_then(Value::as_array)
        .and_then(|items| items.get(plan.screen_index))
        .ok_or_else(|| CapError::SelfCheckFailed("新配置缺少目标屏（自检失败）".to_string()))?;
    let rebuilt = build_screen_model(screen);
    if rebuilt.over {
        return Err(CapError::SelfCheckFailed(format!(
            "新配置自检失败：该屏仍超出上限 {MAX_SLOT_COUNT}（声明 {} 槽 / {} 绑定），未写入任何内容",
            rebuilt.declared, rebuilt.binding_count
        )));
    }

    let expected_bindings = plan
        .keep
        .iter()
        .filter(|index| model.entries[**index].binding.is_some())
        .count();
    if new_shortcuts.len() != expected_bindings {
        return Err(CapError::SelfCheckFailed(format!(
            "新配置自检失败：保留绑定 {} 条，期望 {} 条，未写入任何内容",
            new_shortcuts.len(),
            expected_bindings
        )));
    }
    /*
     * 槽位号必须是「保留位置里的绑定位置」映射出的那一组，而不是 0..绑定条数。
     *
     * 为什么不能用连续区间：build_new_document 按 keep 的顺序分配新位置
     * （keep[0] → i1、keep[1] → i2……），空槽也占一个位置。所以「保留了空槽」或
     * 「中间有空格」时，绑定拿到的槽位号天然是带空洞的：
     *
     *     keep      = [0(空), 1(绑定), 2(空), 3(绑定)]
     *     绑定 slot = [1, 3]   ← 正确（Dock 上第 2、4 格有图标）
     *     旧期望    = [0, 1]   ← 自检会误报失败，把一次合法裁定拒掉
     *
     * 21 槽只绑了第 6 位的配置走默认选择（保留 0..19）更是必翻：绑定落在 slot=5，
     * 而旧代码要看 0..0。用户会看到一个「什么都对但就是存不了」的错误 —— 那比
     * 不做裁定更糟。
     *
     * 判据因此直接由计划本身算出：对 keep 里每个位置按下标取新位置号，只有它有
     * 绑定才计入期望。两边都排序后逐项比对。
     */
    let mut expected_slots: Vec<u64> = Vec::with_capacity(expected_bindings);
    for (new_pos, old) in plan.keep.iter().enumerate() {
        if model.entries[*old].binding.is_some() {
            expected_slots.push(new_pos as u64);
        }
    }
    expected_slots.sort_unstable();
    let mut slots: Vec<u64> = new_shortcuts
        .iter()
        .filter_map(|binding| binding.get("slot").and_then(Value::as_u64))
        .collect();
    slots.sort_unstable();
    if slots != expected_slots {
        return Err(CapError::SelfCheckFailed(format!(
            "新配置自检失败：保留绑定的 slot 与保留位置不匹配（期望 {expected_slots:?}，实际 {slots:?}），未写入任何内容"
        )));
    }
    Ok(())
}

/// 统计仍超限的屏数。
fn count_over_capacity(doc: &Value) -> usize {
    doc.get("monitors")
        .and_then(Value::as_array)
        .map(|monitors| {
            monitors
                .iter()
                .filter(|monitor| build_screen_model(monitor).over)
                .count()
        })
        .unwrap_or(0)
}

/* ==========================================================================
 * restore
 * ========================================================================== */

/// 当前配置能否作为「恢复」的基座；不可用时返回可直接展示的原因。
///
/// ## 为什么要一个独立的共享函数
///
/// 恢复入口与 inspect 的 restoreUsable 必须是同一套判定。各写一遍的症状是「按钮
/// 亮着、点下去被拒」或者反过来「明明可以却永远点不动」—— 而两条规则一旦分叉，
/// 谁也不知道哪一条才是真的。
///
/// ## 四条前置（缺一条就是把保护变成逃生口）
///
/// 1. 文件存在（不存在不是「随便写」，先弄清发生了什么）
/// 2. 是 UTF-8 且能解析成 JSON
/// 3. schemaVersion 恰为 4（未来版本 / 旧版本都拒）
/// 4. 解析不降级（坏字段、认不识的结构同样拒）
///
/// 这些都在备份与写入之前完成 —— 拒绝时磁盘一字不改，也不会多出备份。
pub fn check_healthy_base(dir: &Path) -> CapResult<Vec<u8>> {
    let target = settings_path(dir);
    let current = match std::fs::read(&target) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(CapError::BaseNotHealthy(format!(
                "当前配置 {} 不存在；不能直接写回一份备份。请先让程序正常启动一次，再确认配置文件位置后重试（磁盘未改动）",
                target.display()
            )))
        }
        Err(error) => {
            return Err(CapError::BaseNotHealthy(format!(
                "读取当前配置 {} 失败：{error}（磁盘未改动）",
                target.display()
            )))
        }
    };
    let current_text = String::from_utf8(current.clone()).map_err(|_| {
        CapError::BaseNotHealthy(format!(
            "当前配置不是 UTF-8 文本，拒绝还原（磁盘未改动）。若需要修复，请手工检查 {} 或使用配置目录里的备份",
            target.display()
        ))
    })?;
    let current_doc: Value = serde_json::from_str(&current_text).map_err(|e| {
        CapError::BaseNotHealthy(format!(
            "当前配置无法解析（{e}），拒绝还原（磁盘未改动）"
        ))
    })?;
    let current_version = current_doc
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    if current_version != SCHEMA_VERSION {
        return Err(CapError::BaseNotHealthy(format!(
            "当前配置版本是 {current_version}，不是本程序支持的 {SCHEMA_VERSION}；此时不能覆盖它（磁盘未改动）"
        )));
    }
    let current_outcome = parse(&current_text);
    if current_outcome.degraded {
        return Err(CapError::BaseNotHealthy(format!(
            "当前配置读取已降级（{}），不能覆盖它（磁盘未改动）。请先处理这份配置本身的问题，而不是用恢复按钮盖过去",
            current_outcome
                .reason
                .unwrap_or_else(|| "原因不明".to_string())
        )));
    }
    Ok(current)
}

/// 把一份白名单内的备份完整还原回 settings.json。
///
/// # 语义
///
/// 让用户能把裁定前的原始配置（含全部绑定）完整恢复回来。备份本身允许超限
/// —— 那正是「还原原始未裁定状态」；只要求它能被本版本解析（不降级）。
///
/// # 为什么还原也要先备份当前配置
///
/// 还原本身是一次覆盖。用户点「恢复」的那一刻，磁盘上可能有他刚刚裁好的结果，
/// 也可能有一份刚被外部工具改过的文件。把当前内容先备份再覆盖，让「还原」本身
/// 也是一次可回退的操作 —— 否则「试一下还原看看」就成了一条单向路。
///
/// # 守卫：只允许「当前基座本身健康（schema 4、未降级）」时还原
///
/// 还原会把一份备份盖到当前配置上。若当前文件是未来 schema、损坏、读不懂，那它
/// 就不是一份「可以放心的基座」：覆盖它等于让用户用一个刚打开的恢复按钮绕过
/// inspect_dir 的守卫，把「未来版本 / 坏配置只读」变成一条全局只读逃生口。
pub fn restore_in_dir(dir: &Path, request: &CapRestoreRequest) -> CapResult<CapRestoreResult> {
    if request.confirm != Some(true) {
        return Err(CapError::BadRequest(
            "没有显式确认（confirm 必须为 true），未写入任何内容".to_string(),
        ));
    }
    let name = request
        .backup_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| CapError::BadRequest("缺少 backupName".to_string()))?
        .to_string();
    validate_backup_name(&name)?;

    let backup_path = dir.join(&name);
    // 防御：拼出来的路径必须仍然直属于配置目录（validate_backup_name 已拒绝分隔
    // 符，这里再核一次父目录，避免将来白名单放宽时留下越界口子）。
    if backup_path.parent() != Some(dir) {
        return Err(CapError::BackupNameRejected(format!(
            "备份路径越界：{name}"
        )));
    }

    // 当前配置的守卫（在备份与写入之前）—— 与 inspect 的 restoreUsable 共用同一
    // 份判定（check_healthy_base）。
    let target = settings_path(dir);
    let current = check_healthy_base(dir)?;

    let bytes = std::fs::read(&backup_path).map_err(|e| {
        CapError::Io(format!(
            "读取备份 {} 失败：{e}（该备份可能已被移动或删除）",
            backup_path.display()
        ))
    })?;
    let text = String::from_utf8(bytes.clone())
        .map_err(|_| CapError::NotApplicable("备份文件不是 UTF-8 文本，拒绝还原".to_string()))?;
    let backup_doc: Value = serde_json::from_str(&text)
        .map_err(|e| CapError::NotApplicable(format!("备份内容无法解析（{e}），拒绝还原")))?;
    let backup_version = backup_doc
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    if !(1..=SCHEMA_VERSION).contains(&backup_version) {
        return Err(CapError::NotApplicable(format!(
            "不支持备份的配置版本 {backup_version}，拒绝还原"
        )));
    }
    let parsed = parse(&text);
    if parsed.degraded {
        return Err(CapError::NotApplicable(format!(
            "备份内容无法解析（{}），拒绝还原",
            parsed.reason.unwrap_or_else(|| "原因不明".to_string())
        )));
    }

    // ① 当前配置先备份 + 读回核验
    let pre_restore = write_verified_backup(dir, PRE_RESTORE_PREFIX, &current)?;
    // ② CAS：刚才读到的那份必须还是磁盘上这份
    let now = std::fs::read(&target).map_err(|e| {
        CapError::Io(format!(
            "备份后重读配置失败（{e}）；当前配置备份在 {}",
            pre_restore.display()
        ))
    })?;
    if now != current {
        return Err(CapError::Io(format!(
            "配置在还原过程中被外部修改，未写入任何内容（当前配置备份在 {}）",
            pre_restore.display()
        )));
    }

    // ③ 原子写 + 读回
    write_bytes_atomic(&target, &bytes)
        .map_err(|e| CapError::Io(format!("{e}（原文备份为 {name}）")))?;
    let after = std::fs::read(&target)
        .map_err(|e| CapError::Io(format!("还原写入后重读配置失败：{e}（原文备份为 {name}）")))?;
    if after != bytes {
        return Err(CapError::Io(format!(
            "还原写入后读回校验失败（磁盘内容与备份 {name} 不一致）"
        )));
    }

    Ok(CapRestoreResult {
        ok: true,
        path: target.display().to_string(),
        pre_restore_backup: pre_restore.display().to_string(),
    })
}
