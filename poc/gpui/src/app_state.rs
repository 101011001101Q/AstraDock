//! 配置的**应用状态与编辑事务**：GPUI 版唯一可写的配置持有者。
//!
//! `config` 层回答「这一份 JSON 是什么」（schema、迁移、归一化、原子写）。本层回答
//! 「**现在能不能改、改了怎么安全落盘、落盘成功后谁该看到新快照**」。
//!
//! # 为什么要有这一层
//!
//! 1.12.2 把这套语义放在 `settings/store.ts`（内存模型 + 保存队列 + 并发合并）与
//! `settings_merge.rs`（三方合并）。GPUI 版把两边合起来，做成一个不依赖 GPUI 的
//! Rust 类型：Dock 与设置页**共享同一个实例**的只读快照，编辑只经这一个入口。
//!
//! # 三条硬规矩
//!
//! | 规矩 | 不这么做的后果 |
//! |---|---|
//! | **写盘成功才发布快照** | Dock 显示一份从没落盘成功的配置，重启后「自己变了」 |
//! | **失败保留旧状态 + 错误** | 失败后界面显示一份半成品，用户以为已经生效 |
//! | **编辑按稳定身份限定** | 改「第 3 个槽」时用户正好在另一屏 → 写进错屏/错槽 |
//!
//! # 并发保护
//!
//! 每次提交前重读磁盘：
//!
//! ```text
//! 磁盘文本 == 本实例基线  -> 直接写（没有别人改过）
//! 否则                    -> merge_for_save(基线, 候选, 磁盘)
//!                            冲突 -> 拒绝并保留状态（不写盘）
//!                            合并 -> 写合并结果
//! ```
//!
//! 这条路径与 1.12.2 `settings_save` 的「先判冲突、再合并」完全一致，规则本体在
//! [`merge`] 里逐条移植，没有另造一套。
//!
//! # 只读保护
//!
//! 载入结果是坏文件、高版本或**超限未裁定**（spec F18a）时，整个实例进入只读：
//! 所有编辑与导入都返回错误，磁盘原文件一个字节不动。

pub mod backfill;
pub mod merge;
pub mod programs;
pub mod slot_ops;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config::{
    canonical_rgba, parse, parse_dock_style, parse_slot_appearance, settings_have_excess,
    to_pretty, AppKind, ImportError, ImportPayload, LoadOutcome, MonitorProfile, ProgramMode,
    Settings, SlotAppearance, SlotBinding, SoundSettings, DEFAULT_SLOT_COUNT, MAX_SLOT_COUNT,
};
use crate::windows::monitor_identity::{
    match_monitor_id, model_match_count, ConnectedMonitor, IdMatch, MonitorIdSource,
};

pub use merge::{check_shortcut_conflicts, merge, merge_for_save};

/// Apply the same unique monitor resolution to the Dock and the settings editor.
pub fn configured_profile_on_screen<'a>(
    settings: &'a Settings,
    id: &str,
    connected: &[ConnectedMonitor],
) -> Option<&'a MonitorProfile> {
    if id.is_empty() || connected.iter().filter(|screen| screen.id.eq_ignore_ascii_case(id)).count() != 1 {
        return None;
    }
    let mut exact = settings.monitors.iter().filter(|profile| profile.id.eq_ignore_ascii_case(id));
    if let Some(profile) = exact.next() {
        return exact.next().is_none().then_some(profile);
    }
    let mut model = settings.monitors.iter().filter(|profile| {
        match_monitor_id(&profile.id, id) == Some(IdMatch::Model)
            && !connected.iter().any(|screen| screen.id.eq_ignore_ascii_case(&profile.id))
            && model_match_count(connected, &profile.id) == 1
    });
    let profile = model.next()?;
    model.next().is_none().then_some(profile)
}

/// 一次编辑的失败原因。`Display` 直接可显示给用户。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditError {
    pub kind: EditKind,
    pub message: String,
}

/// 失败类别。UI 据此决定提示语气（不是按文案匹配）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    /// 实例当前只读（坏文件 / 高版本 / 超限未裁定）。
    ReadOnly,
    /// 没有确定编辑对象（还没选屏，或给了未知屏）。
    NoScreen,
    /// 参数不合法（槽位越界、成员不存在、颜色非法…）。
    Invalid,
    /// 与别的窗口并发修改冲突，需要用户重试。
    Conflict,
    /// 写盘失败。磁盘原文件未改动。
    Write,
}

impl EditError {
    pub fn new(kind: EditKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn read_only(message: impl Into<String>) -> Self {
        Self::new(EditKind::ReadOnly, message)
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(EditKind::Invalid, message)
    }
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for EditError {}

/// 图标草稿的键：**屏幕 + 槽位身份**。切屏/切槽都不会把草稿写进别处。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftKey {
    pub monitor_id: String,
    pub slot_id: String,
}

/// 正在编辑、尚未应用的图标草稿。
#[derive(Debug, Clone, PartialEq)]
pub struct IconDraft {
    pub key: DraftKey,
    /// 文字（`None` = 不是文字草稿）。
    pub text: Option<String>,
    /// 字色（已规范化）。
    pub foreground: Option<String>,
    /// 底色。
    pub background: Option<String>,
    /// 自定义图标路径（图片模式）。
    pub user_icon_override: Option<Option<String>>,
    /// 最近一次校验失败的原因（草稿保留，不写回配置）。
    pub error: Option<String>,
}

/// 配置的当前状态：只读快照 + 编辑事务。
pub struct AppState {
    config_dir: PathBuf,
    primary_id: Option<String>,
    /// 已发布快照。**只有写盘成功才会替换**。
    published: Arc<Settings>,
    /// 本实例读到的磁盘基线（合并用）。
    base_json: serde_json::Value,
    base_text: String,
    /// 编辑版本号：每次成功提交 +1。
    revision: u64,
    /// 只读原因（`None` = 可写）。
    read_only: Option<String>,
    /// 最近一次失败的原因（成功后清空）。
    last_error: Option<String>,
    /// 当前编辑对象（稳定显示器 id）。
    current_screen: Option<String>,
    /// 未应用的图标草稿。
    draft: Option<IconDraft>,
    /// 写盘/冲突失败时保留的待重试候选（不发布）。
    pending: Option<Settings>,
    /// 主控喂入的**已连接**显示器（本层不枚举、不探测）。
    connected: Vec<ConnectedMonitor>,
    /// 供渲染的派生视图：published + 未配置新屏的**内存占位**。
    ///
    /// **不落盘、不替换 published、不推进编辑版本号** —— 它只回答「这块屏现在
    /// 该按什么形状渲染」。新屏默认关闭（spec F07），因此占位 profile 的
    /// `enabled=false`；用户显式启用时才走真正的编辑提交。
    view: Arc<Settings>,
    /// 视图代次（与编辑 revision 分开计数）。
    view_revision: u64,
}

impl AppState {
    /// 用**显式配置目录**与主屏身份构建。绝不解析 `%APPDATA%`。
    ///
    /// `primary_id` 只在 v1→v2 迁移时用到（旧配置的「跟随主屏」意图需要翻成
    /// 具体屏 id）；拿不到时传 `None`，迁移会保留空 id 的待续项而不是猜一块屏。
    pub fn open(config_dir: impl Into<PathBuf>, primary_id: Option<String>) -> Self {
        let config_dir = config_dir.into();
        let outcome =
            crate::config::load_from_dir_with_primary(&config_dir, primary_id.as_deref());
        Self::from_load_outcome(config_dir, primary_id, outcome)
    }

    /// 用一份已拿到的载入结果构建（测试与「先加载后建实例」的调用方用）。
    pub fn from_load_outcome(
        config_dir: impl Into<PathBuf>,
        primary_id: Option<String>,
        outcome: LoadOutcome,
    ) -> Self {
        let config_dir = config_dir.into();
        let read_only = if outcome.degraded {
            Some(
                outcome
                    .reason
                    .clone()
                    .unwrap_or_else(|| "配置无法使用（详见载入原因），已进入只读".to_string()),
            )
        } else {
            outcome.cap_exceeded.as_ref().map(|info| {
                let protection = if outcome.cap_backup.is_some() {
                    "已保留原配置备份"
                } else {
                    "确认裁定前会先备份原文件"
                };
                format!(
                    "配置超出当前上限 {}（{} 槽 / {} 个绑定）。{protection}，请选择要保留的槽位。",
                    info.limit, info.original_slot_count, info.original_binding_count
                )
            })
        };
        // 基线取磁盘原文；不可读时用当前配置的序列化结果（只读实例不会写盘）。
        let disk_text = std::fs::read_to_string(crate::config::settings_path(&config_dir))
            .unwrap_or_else(|_| to_pretty(&outcome.settings));
        let base_json = serde_json::from_str(&disk_text).unwrap_or_else(|_| {
            serde_json::to_value(&outcome.settings).unwrap_or(serde_json::Value::Null)
        });
        // 视图初值 = published（还没有任何「新屏占位」需要叠加）。
        let view_seed = outcome.settings.clone();
        let mut state = Self {
            config_dir,
            primary_id,
            published: Arc::new(outcome.settings),
            base_json,
            base_text: disk_text,
            revision: 0,
            read_only,
            last_error: None,
            current_screen: None,
            draft: None,
            pending: None,
            connected: Vec::new(),
            view: Arc::new(view_seed),
            view_revision: 0,
        };
        // 默认编辑对象 = 主屏（若它在配置里存在）；否则交给调用方显式选择。
        if let Some(primary) = state.primary_id.clone() {
            if state.published.profile(&primary).is_some() {
                state.current_screen = Some(primary);
            }
        }
        state
    }

    // ---- 只读视图：Dock 与设置页共享 ----

    /// 已发布快照。**只在写盘成功后变化**。
    pub fn snapshot(&self) -> &Arc<Settings> {
        &self.published
    }

    /// 编辑版本号（每次成功提交 +1）。
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// 当前是否只读，以及原因。
    pub fn read_only(&self) -> Option<&str> {
        self.read_only.as_deref()
    }

    /// 最近一次失败原因（成功后清空）。
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 清空错误提示（UI 关闭横幅时调用）。
    pub fn clear_error(&mut self) {
        self.last_error = None;
    }

    /// 配置目录（显式，不解析环境）。
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// The same primary identity used by the initial legacy migration.
    pub fn primary_id(&self) -> Option<&str> {
        self.primary_id.as_deref()
    }

    /// 当前编辑屏（稳定 id）。
    pub fn current_screen(&self) -> Option<&str> {
        self.current_screen.as_deref()
    }

    /// 切换编辑对象。只影响后续编辑，**不写盘**。
    pub fn select_screen(&mut self, monitor_id: impl Into<String>) -> Result<(), EditError> {
        let id = monitor_id.into();
        if self.published.profile(&id).is_none() {
            return Err(EditError::new(
                EditKind::NoScreen,
                format!("显示器 {id} 不在当前配置里，身份不能唯一匹配时不猜测"),
            ));
        }
        self.current_screen = Some(id);
        // 草稿属于旧屏：切屏即丢弃（切屏不得把草稿写进别的屏）。
        self.draft = None;
        Ok(())
    }

    /// 当前编辑屏的配置（只读）。
    pub fn current_profile(&self) -> Result<&MonitorProfile, EditError> {
        let id = self.current_screen.clone().ok_or_else(|| {
            EditError::new(EditKind::NoScreen, "尚未确定编辑哪块显示器")
        })?;
        self.published.profile(&id).ok_or_else(|| {
            EditError::new(EditKind::NoScreen, format!("显示器 {id} 不在当前配置里"))
        })
    }

    /// 屏幕的显示顺序（稳定身份）。Dock 与设置页必须用同一份。
    pub fn display_order(&self, monitor_id: &str) -> Result<Vec<String>, EditError> {
        let profile = self.published.profile(monitor_id).ok_or_else(|| {
            EditError::new(EditKind::NoScreen, format!("显示器 {monitor_id} 不在当前配置里"))
        })?;
        Ok(slot_ops::normalized_display_order(profile))
    }

    // ---- 编辑入口 ----

    /// 修改当前屏的一个视觉参数（`params` 覆盖层）。
    pub fn set_param(&mut self, key: &str, value: serde_json::Value) -> Result<u64, EditError> {
        if key.trim().is_empty() {
            return Err(EditError::invalid("参数名不能为空"));
        }
        let key = key.to_string();
        self.edit_current(move |profile| {
            profile.params.insert(key, value);
            Ok(())
        })
    }

    /// 删除一个视觉参数覆盖（回落到原版缺省）。
    pub fn clear_param(&mut self, key: &str) -> Result<u64, EditError> {
        let key = key.to_string();
        self.edit_current(move |profile| {
            profile.params.remove(&key);
            Ok(())
        })
    }

    /// 选择 Dock 样式（`original` / `orbit` / `eightway`）。
    pub fn set_dock_style(&mut self, style: Option<&str>) -> Result<u64, EditError> {
        let normalized = match style {
            None => None,
            Some(raw) => {
                let value = serde_json::Value::String(raw.to_string());
                Some(parse_dock_style(Some(&value)).ok_or_else(|| {
                    EditError::invalid(format!("不认识的 Dock 样式：{raw}"))
                })?)
            }
        };
        self.edit_current(move |profile| {
            profile.layout.dock_style = normalized;
            Ok(())
        })
    }

    /// 设置声音。音量夹到 0–100，声音名只认 bright / soft / deep。
    pub fn set_sound(&mut self, sound: Option<SoundSettings>) -> Result<u64, EditError> {
        let normalized = sound.map(|mut s| {
            s.volume = if s.volume.is_finite() {
                s.volume.clamp(0.0, 100.0)
            } else {
                50.0
            };
            s.name = match s.name.to_ascii_lowercase().as_str() {
                "soft" => "soft".to_string(),
                "deep" => "deep".to_string(),
                _ => "bright".to_string(),
            };
            s
        });
        self.edit_current(move |profile| {
            profile.sound = normalized;
            Ok(())
        })
    }

    /// 新增空槽（到末尾）。达到 20 上限时拒绝，**不挤掉**任何绑定。
    pub fn append_slot(&mut self) -> Result<u64, EditError> {
        self.edit_current(|profile| slot_ops::append_empty_slot(profile).map(|_| ()))
    }

    /// 删除一个槽位（连带身份重映射）。至少保留 1 个。
    pub fn remove_slot(&mut self, slot: u32) -> Result<u64, EditError> {
        self.edit_current(|profile| slot_ops::remove_slot(profile, slot))
    }

    /// 上移/下移一个槽位的显示位置。
    pub fn move_slot(&mut self, slot: u32, direction: i32) -> Result<u64, EditError> {
        self.edit_current(|profile| slot_ops::move_slot(profile, slot, direction))
    }

    /// 用稳定身份整次重排。
    pub fn reorder_slots(&mut self, order: &[String]) -> Result<u64, EditError> {
        let order = order.to_vec();
        self.edit_current(move |profile| slot_ops::reorder_slots(profile, &order))
    }

    /// 在空槽上新增绑定。
    pub fn add_binding(
        &mut self,
        slot: u32,
        name: String,
        source: String,
        kind: String,
        resolved: Option<AppKind>,
    ) -> Result<u64, EditError> {
        self.edit_current(move |profile| {
            slot_ops::add_binding(profile, slot, name, source, kind, resolved)
        })
    }

    /// 移除一个槽位上的绑定（不删槽位）。
    pub fn remove_binding(&mut self, slot: u32) -> Result<u64, EditError> {
        self.edit_current(|profile| slot_ops::remove_binding(profile, slot))
    }

    /// 修改绑定的名称 / 图标覆盖 / 来源。
    pub fn update_binding(
        &mut self,
        slot: u32,
        name: Option<String>,
        icon: Option<Option<String>>,
        source: Option<String>,
    ) -> Result<u64, EditError> {
        self.edit_current(move |profile| {
            slot_ops::update_binding(profile, slot, name, icon, source)
        })
    }

    /// 切换某槽位绑定的单/多程序模式。
    pub fn set_program_mode(&mut self, slot: u32, mode: ProgramMode) -> Result<u64, EditError> {
        self.edit_current(move |profile| {
            let binding = slot_binding_mut(profile, slot)?;
            programs::set_program_mode(binding, mode)
        })
    }

    /// 在某槽位的程序组末尾追加一名成员，返回 (版本号, 成员 id)。
    pub fn add_member(
        &mut self,
        slot: u32,
        name: String,
        source: String,
        kind: String,
        resolved: Option<AppKind>,
    ) -> Result<(u64, String), EditError> {
        self.edit_current_with(move |profile| {
            let binding = slot_binding_mut(profile, slot)?;
            programs::add_member(binding, name, source, kind, resolved)
        })
    }

    /// 删除一名组成员；删除末成员时绑定被清空（文字外观保留）。
    pub fn remove_member(&mut self, slot: u32, member_id: &str) -> Result<u64, EditError> {
        let member_id = member_id.to_string();
        self.edit_current(move |profile| {
            let binding = slot_binding_mut(profile, slot)?;
            let cleared = programs::remove_member(binding, &member_id)?;
            if cleared {
                // 末成员被删 = 绑定被清空：槽位回到「空槽」，文字外观独立保留。
                // 留一个 id/source 都为空的绑定会让「程序组至少 1 名成员」的校验
                // 把它判成畸形组，从而整份配置无法保存。
                profile.shortcuts.retain(|b| b.slot != slot);
            }
            Ok(())
        })
    }

    /// 上移/下移一名组成员。
    pub fn move_member(
        &mut self,
        slot: u32,
        member_id: &str,
        direction: i32,
    ) -> Result<u64, EditError> {
        let member_id = member_id.to_string();
        self.edit_current(move |profile| {
            let binding = slot_binding_mut(profile, slot)?;
            programs::move_member(binding, &member_id, direction)
        })
    }

    // ---- 图标草稿（不落盘，直到 apply） ----

    /// 为某槽位开启草稿。切屏/切槽不会把草稿带到别处。
    pub fn start_icon_draft(&mut self, slot_id: &str) -> Result<(), EditError> {
        let monitor_id = self.require_screen()?;
        let profile = self.published.profile(&monitor_id).ok_or_else(|| {
            EditError::new(EditKind::NoScreen, format!("显示器 {monitor_id} 不在当前配置里"))
        })?;
        let index = crate::config::slot_index_of_id(slot_id)
            .ok_or_else(|| EditError::invalid(format!("不是合法槽位身份：{slot_id}")))?;
        if index >= profile.slot_count {
            return Err(EditError::invalid(format!(
                "槽位 {slot_id} 超出当前槽位数 {}",
                profile.slot_count
            )));
        }
        let existing = profile.slot_appearance.get(slot_id);
        self.draft = Some(IconDraft {
            key: DraftKey {
                monitor_id,
                slot_id: slot_id.to_string(),
            },
            text: existing.map(|a| a.text.clone()),
            foreground: existing.map(|a| a.foreground.clone()),
            background: existing.map(|a| a.background.clone()),
            user_icon_override: None,
            error: None,
        });
        Ok(())
    }

    /// 更新草稿的文字与颜色。非法颜色**保留草稿最后有效值**并记录原因，不写回配置。
    pub fn update_icon_draft(
        &mut self,
        text: Option<String>,
        foreground: Option<String>,
        background: Option<String>,
    ) -> Result<(), EditError> {
        let draft = self
            .draft
            .as_mut()
            .ok_or_else(|| EditError::invalid("没有正在编辑的图标草稿"))?;
        if let Some(text) = text {
            draft.text = Some(text);
        }
        if let Some(fg) = foreground {
            match canonical_rgba(&fg) {
                Some(canonical) => draft.foreground = Some(canonical),
                None => {
                    let message = format!("字色无法识别：{fg}（保留最后有效值）");
                    draft.error = Some(message.clone());
                    return Err(EditError::invalid(message));
                }
            }
        }
        if let Some(bg) = background {
            match canonical_rgba(&bg) {
                Some(canonical) => draft.background = Some(canonical),
                None => {
                    let message = format!("底色无法识别：{bg}（保留最后有效值）");
                    draft.error = Some(message.clone());
                    return Err(EditError::invalid(message));
                }
            }
        }
        draft.error = None;
        Ok(())
    }

    /// 草稿（只读）。
    pub fn draft(&self) -> Option<&IconDraft> {
        self.draft.as_ref()
    }

    /// 放弃草稿。配置不受影响。
    pub fn cancel_icon_draft(&mut self) {
        self.draft = None;
    }

    /// 应用草稿：校验通过才合并进槽位外观并提交。
    pub fn apply_icon_draft(&mut self) -> Result<u64, EditError> {
        let draft = self
            .draft
            .clone()
            .ok_or_else(|| EditError::invalid("没有正在编辑的图标草稿"))?;
        let monitor_id = draft.key.monitor_id.clone();
        let slot_id = draft.key.slot_id.clone();
        let appearance = build_appearance(&draft)?;
        self.select_screen(monitor_id)?;
        let revision = self.edit_current(move |profile| {
            match appearance {
                Some(appearance) => {
                    profile.slot_appearance.insert(slot_id, appearance);
                }
                None => {
                    profile.slot_appearance.remove(&slot_id);
                }
            }
            Ok(())
        })?;
        self.draft = None;
        Ok(revision)
    }

    // ---- 重置与导入 ----

    /// 恢复当前屏默认：12 个空槽，清滚动、文字与显示顺序，关闭运行提醒。
    ///
    /// 只动「快捷方式区」四样（对照 `reset-icons.ts` 的 `ResetAreaSummary`）：
    /// `slotCount` / `shortcuts` / `slotAppearance` / `layout.iconOrder`，外加
    /// spec F18 明文的 `scroll` 与本屏运行提醒开关。
    ///
    /// **不动**其他屏幕、全局热键，以及本屏的 `params` 与 `layout` 其余字段
    /// （位置、桌面层级、样式是用户摆好的，不属于「重置图标」）。
    pub fn reset_current_screen(&mut self) -> Result<u64, EditError> {
        self.edit_current(|profile| {
            profile.slot_count = DEFAULT_SLOT_COUNT;
            profile.shortcuts.clear();
            profile.slot_appearance.clear();
            profile.layout.icon_order = None;
            profile.scroll = None;
            profile.running_indicator_enabled = false;
            profile.enabled = true;
            Ok(())
        })
    }

    /// 导入一份配置文件（**兼容入口**）：等价于 `import_for_screen(source, stamp, None)`，
    /// 返回值保持既有形状 `Result<u64, EditError>`（成功时为导入后的编辑版本号）。
    ///
    /// 语义已修正（spec F18）：不再先 `ensure_writable`。原因：损坏的配置会把这些实例
    /// 标成只读，而「用一份合法配置修复损坏」正是 F18 明确要求的合法路径 —— 在入口处
    /// 拦一道会让这条路径永远走不通。真正的守卫在 `config::import_from_path` 内部，
    /// 且顺序正确：先备份当前原文，再校验（高版本/超限/坏形状一律拒绝且不写盘），
    /// 最后原子替换。
    pub fn import(&mut self, source: &Path, stamp: &str) -> Result<u64, EditError> {
        self.import_for_screen(source, stamp, None).map(|_| self.revision)
    }

    /// 导入一份配置文件，并**显式指定 schema 1 旧文件的落点屏**。
    ///
    /// `target` 取调用方**当前明确选中的屏**（设置窗的编辑对象）；本方法**不读也不改**
    /// 实例的 `current_screen` —— 导入不得偷偷切换设置窗正在编辑的屏幕。
    ///
    /// ## 与普通编辑不同的只读判定
    ///
    /// | 磁盘状态 | `apply_settings_edit` / 普通编辑 | 本导入 |
    /// |---|---|---|
    /// | Healthy | 允许 | 允许 |
    /// | Oversized（超限未裁定） | 拒绝 | 拒绝（由 `import_from_path` 的超限守卫拒绝，原文不动） |
    /// | Unreadable（坏 JSON 等） | 拒绝 | **允许**（F18「用合法配置修复损坏」，先备份原文） |
    /// | 高版本 schema | 拒绝 | 拒绝（`validate_import_text` 的版本守卫） |
    ///
    /// 超限源文件也不会被「清掉」：拒绝发生在写盘之前，原有 `cap_backup` 与原文都保持原样。
    ///
    /// 成功时返回**真实的** `config::ImportOutcome`（含 summary / backup / source），
    /// 并把实例刷新到导入结果（发布快照 + 重建视图 + 清空错误与待重试）。
    pub fn import_for_screen(
        &mut self,
        source: &Path,
        stamp: &str,
        target: Option<&str>,
    ) -> Result<crate::config::ImportOutcome, EditError> {
        let disk = crate::config::io::classify_disk_state(&self.config_dir);
        if matches!(disk, crate::config::io::DiskState::Oversized(_) | crate::config::io::DiskState::FutureVersion(_)) {
            let reason = crate::config::io::read_only_guard_note(&disk).unwrap_or_default();
            return Err(EditError::read_only(reason));
        }

        // 目标屏：调用方显式给就用它；没给则退到「当前选中屏」给 schema 1 当落点，
        // 但**不修改** current_screen 本身。
        let target_owned = target
            .map(str::to_string)
            .or_else(|| self.current_screen.clone());

        match crate::config::import_from_path(
            &self.config_dir,
            source,
            stamp,
            target_owned.as_deref(),
        ) {
            Ok(outcome) => {
                // 导入成功后清除旧配置的只读状态。
                self.refresh_from_disk(outcome.settings.clone());
                self.last_error = None;
                self.pending = None;
                Ok(outcome)
            }
            Err(error) => {
                let edit = import_error_to_edit(error);
                self.last_error = Some(edit.message.clone());
                Err(edit)
            }
        }
    }

    /// 重新读盘（外部改动后刷新）。只读实例不会尝试写。
    pub fn reload(&mut self) -> Result<u64, EditError> {
        let outcome = crate::config::load_from_dir_with_primary(
            &self.config_dir,
            self.primary_id.as_deref(),
        );
        if outcome.degraded {
            self.last_error = outcome.reason.clone();
            return Err(EditError::read_only(
                outcome
                    .reason
                    .unwrap_or_else(|| "配置无法使用".to_string()),
            ));
        }
        if outcome.cap_exceeded.is_some() {
            let mut replacement = Self::from_load_outcome(
                self.config_dir.clone(),
                self.primary_id.clone(),
                outcome,
            );
            let reason = replacement.read_only.clone().unwrap_or_default();
            replacement.revision = self.revision + 1;
            replacement.view_revision = self.view_revision;
            replacement.current_screen = self.current_screen.clone();
            replacement.set_connected_monitors(self.connected.clone());
            *self = replacement;
            return Err(EditError::read_only(reason));
        }
        self.refresh_from_disk(outcome.settings);
        Ok(self.revision)
    }

    /// 重试上一次失败的提交（成功则发布，失败保留状态与错误）。
    pub fn retry(&mut self) -> Result<u64, EditError> {
        let Some(candidate) = self.pending.clone() else {
            return Err(EditError::invalid("没有待重试的保存"));
        };
        self.commit(candidate)
    }


    // ---- 与真实设置编辑器接线（主控已整合的 settings 模块） ----

    /// 把一份**设置窗口的编辑结果**应用进配置。
    ///
    /// `baseline` 是这个窗口开始编辑时读到的整份配置，`candidate` 是它改完的整份结果。
    /// 本方法做三件事，顺序不可换：
    ///
    /// 1. **先用既有三方合并判冲突**（`merge_for_save(baseline 与磁盘取交集部分, ...)`）：
    ///    较旧的设置窗不能覆盖 Dock 或其他屏已经落盘的更新；冲突直接返回 `Conflict`，
    ///    **不写盘、不改已发布快照**。
    /// 2. 合并结果再与**内部当前快照**对齐一次：合并只保证「别人的改动不丢」，而调用方
    ///    的候选可能基于更旧的基线 —— 两次对齐后取到的才是「这批改动 + 磁盘最新」的并集。
    /// 3. 走与内部编辑**同一条** [`Self::commit`]：超限守卫、原子写、写盘成功才发布。
    ///
    /// 返回**真正发布的那份**配置（不是候选、也不是合并中间态）。
    pub fn apply_settings_edit(
        &mut self,
        baseline: &Settings,
        candidate: &Settings,
    ) -> Result<Arc<Settings>, EditError> {
        self.ensure_writable()?;

        // ① 先用磁盘最新内容与调用方基线判冲突 + 合并。
        let disk_text = match std::fs::read_to_string(crate::config::settings_path(&self.config_dir)) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.base_text.clone(),
            Err(e) => {
                let message = format!("读取磁盘配置失败：{e}（本次未写入）");
                self.last_error = Some(message.clone());
                return Err(EditError::new(EditKind::Write, message));
            }
        };
        let current_json: serde_json::Value = match serde_json::from_str(&disk_text) {
            Ok(v) => v,
            Err(e) => {
                let message = format!("磁盘配置已不是合法 JSON（{e}），本次未写入");
                self.last_error = Some(message.clone());
                return Err(EditError::new(EditKind::Write, message));
            }
        };
        let baseline_json = to_value(baseline)?;
        let candidate_json = to_value(candidate)?;

        // 与磁盘完全一致 = 这个窗口没有改动，直接回已发布快照（不写盘）。
        if baseline_json == candidate_json {
            return Ok(self.published.clone());
        }

        let merged_json = match merge::merge_for_save(&baseline_json, &candidate_json, &current_json) {
            Ok(v) => v,
            Err(error) => {
                // 冲突：不写盘、不发布；错误如实返回给设置窗（它据此提示重试）。
                self.last_error = Some(error.clone());
                return Err(EditError::new(EditKind::Conflict, error));
            }
        };

        // ② 与内部当前快照对齐：调用方基线可能比本实例的 published 还旧。
        //    这里用「published vs 合并结果」再做一次同规则合并，保证 Dock 侧
        //    （或另一个窗口）已发布的改动不会被设置窗的旧快照压掉。
        let published_json = to_value(self.published.as_ref())?;
        let reconciled = if merged_json == baseline_json {
            // 磁盘与基线一致：合并结果就是候选，直接进下一步。
            merged_json
        } else {
            match merge::merge_for_save(&baseline_json, &merged_json, &published_json) {
                Ok(v) => v,
                Err(error) => {
                    self.last_error = Some(error.clone());
                    return Err(EditError::new(EditKind::Conflict, error));
                }
            }
        };

        let reconciled_text = match serde_json::to_string(&reconciled) {
            Ok(t) => t,
            Err(e) => {
                let message = format!("合并结果无法序列化：{e}");
                self.last_error = Some(message.clone());
                return Err(EditError::new(EditKind::Write, message));
            }
        };
        let parsed = parse(&reconciled_text);
        if parsed.degraded {
            let message = format!(
                "与磁盘/当前快照合并后的配置无法解析（{}），本次未写入",
                parsed.reason.unwrap_or_default()
            );
            self.last_error = Some(message.clone());
            return Err(EditError::new(EditKind::Write, message));
        }

        // ③ 统一提交：超限守卫、原子写、成功才发布。
        self.commit(parsed.settings)?;
        Ok(self.published.clone())
    }

    /// Publish target metadata with the same disk baseline as the rest of this store.
    pub fn apply_target_patches(&mut self, patches: &[backfill::TargetPatch]) -> Result<usize, EditError> {
        self.ensure_writable()?;
        if patches.is_empty() {
            return Ok(0);
        }
        let (candidate, changed) = backfill::apply_patches(self.snapshot(), patches);
        if changed != 0 {
            // The saved JSON can omit defaults present in this normalized snapshot.
            // commit compares the actual startup bytes before checking for conflicts.
            self.commit(candidate)?;
        }
        Ok(changed)
    }

    /// 只读预览：这份候选**如果**现在提交，会不会冲突（不写盘、不改状态）。
    ///
    /// 设置页在点保存之前用它给「别的窗口已改动」的提示，避免用户白改一遍。
    pub fn preview_settings_edit(
        &self,
        baseline: &Settings,
        candidate: &Settings,
    ) -> Result<(), EditError> {
        let disk_text = std::fs::read_to_string(crate::config::settings_path(&self.config_dir))
            .unwrap_or_else(|_| self.base_text.clone());
        let current_json: serde_json::Value = match serde_json::from_str(&disk_text) {
            Ok(v) => v,
            Err(e) => {
                return Err(EditError::new(
                    EditKind::Write,
                    format!("磁盘配置已不是合法 JSON（{e}）"),
                ))
            }
        };
        merge::merge_for_save(&to_value(baseline)?, &to_value(candidate)?, &current_json)
            .map(|_| ())
            .map_err(|error| EditError::new(EditKind::Conflict, error))
    }

    // ---- 已连接显示器与「新屏占位」（内存视图，不落盘） ----

    /// 主控把**已连接**显示器喂进来（本层不枚举、不探测，也不解析 EDID）。
    ///
    /// `connected` 只用来算「哪些屏还没配置过」与「哪些已配置的屏当前断开」。
    /// 它**不写盘**，也不改变 `snapshot()`；要读渲染视图用 [`Self::view`]。
    ///
    /// ## 断屏与重连的语义（spec F07）
    ///
    /// - 断开：已配置的 profile **原样保留**（不删除、不改 enabled、不迁移到别的屏）；
    /// - 重连：id 精确命中时恢复原配置；身份不能唯一匹配时**不猜**（见
    ///   `monitor_identity::resolve_target` 的 `ambiguous`）；
    /// - 两条路径都**不改变当前编辑对象**（[`Self::select_screen`] 才改）。
    pub fn set_connected_monitors(&mut self, connected: Vec<ConnectedMonitor>) {
        self.connected = connected;
        self.rebuild_view();
    }

    /// 已连接显示器（主控喂入的最后一份）。
    pub fn connected_monitors(&self) -> &[ConnectedMonitor] {
        &self.connected
    }

    /// 供 Dock 与设置页渲染的**派生视图**：published + 未配置新屏的内存占位。
    ///
    /// 与 `snapshot()` 的区别是这里可能含有**没有落盘**的占位 profile；
    /// 凡是「要不要保存」的判断都必须用 `snapshot()`，不能用这个。
    pub fn view(&self) -> &Arc<Settings> {
        &self.view
    }

    /// 视图代次：只在 [`Self::set_connected_monitors`] 引起视图变化时 +1。
    pub fn view_revision(&self) -> u64 {
        self.view_revision
    }

    /// 刷新连接拓扑并按需重建视图。等价于 `set_connected_monitors` 的语义入口。
    ///
    /// 返回**本次新加入占位的屏 id**（首次出现的未配置屏）。它们只存在于视图里，
    /// `enabled=false`（spec F07 新屏默认关闭）；要不要真正启用由用户显式操作。
    pub fn refresh_connected_profiles(&mut self, connected: Vec<ConnectedMonitor>) -> Vec<String> {
        self.connected = connected;
        let before: std::collections::BTreeSet<String> = self
            .view
            .monitors
            .iter()
            .map(|m| m.id.to_lowercase())
            .collect();
        self.rebuild_view();
        self.view
            .monitors
            .iter()
            .filter(|m| !before.contains(&m.id.to_lowercase()))
            .filter(|m| self.published.profile(&m.id).is_none())
            .map(|m| m.id.clone())
            .collect()
    }

    /// 当前**已连接但未配置**的屏（不占位、不落盘，只是清单）。
    pub fn unconfigured_connected(&self) -> Vec<String> {
        self.connected
            .iter()
            .filter(|m| !m.id.is_empty() && configured_profile_on_screen(
                &self.published, &m.id, &self.connected,
            ).is_none())
            .map(|m| m.id.clone())
            .collect()
    }

    /// 已配置但**当前断开**的屏（配置保留，只是不建窗口）。
    pub fn disconnected_configured(&self) -> Vec<String> {
        self.published
            .monitors
            .iter()
            .filter(|p| !p.id.is_empty())
            .filter(|profile| !self.connected.iter().any(|m| {
                configured_profile_on_screen(&self.published, &m.id, &self.connected)
                    .is_some_and(|resolved| resolved.id == profile.id)
            }))
            .map(|p| p.id.clone())
            .collect()
    }

    /// 按**明确 id** 原子地启用/禁用一块屏（Dock 侧唯一需要写的操作）。
    ///
    /// 这是给 Dock/托盘用的窄接口：只动目标屏的 `enabled`，**不切换设置窗的编辑
    /// 对象**（[`Self::current_screen`] 不变），也不新建 profile。
    ///
    /// 目标屏还没配置过时返回 `NoScreen`：新屏默认关闭，启用它属于「添加配置」
    /// 这个显式操作，应由调用方先走 `ensure_profile_for_screen`。
    pub fn set_screen_enabled(&mut self, monitor_id: &str, enabled: bool) -> Result<Arc<Settings>, EditError> {
        if monitor_id.trim().is_empty() {
            return Err(EditError::invalid("显示器 id 不能为空"));
        }
        if self.published.profile(monitor_id).is_none() {
            return Err(EditError::new(
                EditKind::NoScreen,
                format!("显示器 {monitor_id} 还没有配置，启用前请先创建它的配置"),
            ));
        }
        self.ensure_writable()?;
        let mut candidate = (*self.published).clone();
        let profile = candidate
            .monitors
            .iter_mut()
            .find(|m| m.id.eq_ignore_ascii_case(monitor_id))
            .ok_or_else(|| EditError::new(EditKind::NoScreen, format!("显示器 {monitor_id} 不在配置里")))?;
        if profile.enabled == enabled {
            return Ok(self.published.clone());
        }
        profile.enabled = enabled;
        candidate.schema_version = crate::config::SCHEMA_VERSION;
        self.commit(candidate)?;
        Ok(self.published.clone())
    }

    /// 为一块**已连接**屏创建 profile（默认关闭、默认 12 槽），不动其他屏。
    ///
    /// 只在用户显式「添加这块屏」时调用；新屏默认 `enabled=false`（spec F07）。
    pub fn ensure_profile_for_screen(&mut self, monitor_id: &str) -> Result<Arc<Settings>, EditError> {
        if monitor_id.trim().is_empty() {
            return Err(EditError::invalid("显示器 id 不能为空"));
        }
        if self.published.profile(monitor_id).is_some() {
            return Ok(self.published.clone());
        }
        self.ensure_writable()?;
        if !self.connected.iter().any(|m| m.id.eq_ignore_ascii_case(monitor_id)) {
            return Err(EditError::new(
                EditKind::NoScreen,
                format!("显示器 {monitor_id} 当前不在已连接列表里，不创建配置"),
            ));
        }
        let mut candidate = (*self.published).clone();
        candidate.monitors.push(connected_default_profile(monitor_id));
        candidate.schema_version = crate::config::SCHEMA_VERSION;
        self.commit(candidate)?;
        Ok(self.published.clone())
    }

    /// 重建视图：published 的屏幕顺序不变，未配置的已连接屏追加在后。
    fn rebuild_view(&mut self) {
        let mut view = (*self.published).clone();
        for monitor in &self.connected {
            if monitor.id.is_empty()
                || view.profile(&monitor.id).is_some()
                || configured_profile_on_screen(&self.published, &monitor.id, &self.connected).is_some()
            {
                continue;
            }
            // 新屏默认关闭（spec F07）：占位 enabled=false，别的字段用默认 12 槽。
            view.monitors.push(connected_default_profile(&monitor.id));
        }
        let changed = view != *self.view;
        self.view = Arc::new(view);
        if changed {
            self.view_revision += 1;
        }
    }
    // ---- 内部：编辑 → 提交 ----

    fn require_screen(&self) -> Result<String, EditError> {
        self.current_screen
            .clone()
            .ok_or_else(|| EditError::new(EditKind::NoScreen, "尚未确定编辑哪块显示器"))
    }

    fn ensure_writable(&self) -> Result<(), EditError> {
        if let Some(reason) = &self.read_only {
            return Err(EditError::read_only(reason.clone()));
        }
        Ok(())
    }

    /// 在一次「当前屏」编辑上跑闭包，然后提交。闭包失败 → 不产生任何写入。
    fn edit_current<F>(&mut self, change: F) -> Result<u64, EditError>
    where
        F: FnOnce(&mut MonitorProfile) -> Result<(), String>,
    {
        self.edit_current_with(change).map(|(revision, ())| revision)
    }

    /// 与 [`Self::edit_current`] 相同，但还能把闭包产出的值带出来（如新成员 id）。
    fn edit_current_with<T, F>(&mut self, change: F) -> Result<(u64, T), EditError>
    where
        F: FnOnce(&mut MonitorProfile) -> Result<T, String>,
    {
        self.ensure_writable()?;
        let monitor_id = self.require_screen()?;
        let mut candidate = (*self.published).clone();
        let profile = candidate
            .monitors
            .iter_mut()
            .find(|m| m.id.eq_ignore_ascii_case(&monitor_id))
            .ok_or_else(|| {
                EditError::new(
                    EditKind::NoScreen,
                    format!("显示器 {monitor_id} 不在当前配置里"),
                )
            })?;
        let value = change(profile).map_err(EditError::invalid)?;
        // 归一化：编辑入口产出的形状必须与读盘一致（槽位越界、程序组投影等）。
        crate::config::normalize_profile_slots(profile);
        crate::config::normalize_profile_programs(profile);
        crate::config::normalize_profile_appearance(profile);
        if let Some(error) = crate::config::first_program_group_error(&candidate) {
            return Err(EditError::invalid(error));
        }
        candidate.schema_version = crate::config::SCHEMA_VERSION;
        let revision = self.commit(candidate)?;
        Ok((revision, value))
    }

    /// 提交一份候选配置：并发合并 → 原子写 → **成功才发布**。
    fn commit(&mut self, candidate: Settings) -> Result<u64, EditError> {
        self.ensure_writable()?;
        if settings_have_excess(&candidate) {
            return Err(EditError::invalid(format!(
                "配置包含超出上限 {} 的槽位，需先裁定",
                MAX_SLOT_COUNT
            )));
        }

        // 读磁盘：没有文件 = 首次写入，磁盘基线视为 base。
        let disk_text =
            match std::fs::read_to_string(crate::config::settings_path(&self.config_dir)) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.base_text.clone(),
                Err(e) => {
                    let message = format!("读取磁盘配置失败：{e}（本次未写入）");
                    self.last_error = Some(message.clone());
                    return Err(EditError::new(EditKind::Write, message));
                }
            };

        let mut merged = candidate.clone();
        if disk_text != self.base_text {
            // 别人改过磁盘：先判冲突，再合并。规则本体在 merge（逐条移植 1.12.2）。
            let current_json: serde_json::Value = match serde_json::from_str(&disk_text) {
                Ok(v) => v,
                Err(e) => {
                    let message = format!("磁盘配置已不是合法 JSON（{e}），本次未写入");
                    self.last_error = Some(message.clone());
                    return Err(EditError::new(EditKind::Write, message));
                }
            };
            let candidate_json = match serde_json::to_value(&candidate) {
                Ok(v) => v,
                Err(e) => {
                    let message = format!("候选配置无法序列化：{e}");
                    self.last_error = Some(message.clone());
                    return Err(EditError::new(EditKind::Write, message));
                }
            };
            let merged_json = match merge::merge_for_save(&self.base_json, &candidate_json, &current_json)
            {
                Ok(v) => v,
                Err(error) => {
                    // 冲突：不写盘、不发布；保留待重试候选与错误原因。
                    self.pending = Some(candidate);
                    self.last_error = Some(error.clone());
                    return Err(EditError::new(EditKind::Conflict, error));
                }
            };
            let merged_text = match serde_json::to_string(&merged_json) {
                Ok(t) => t,
                Err(e) => {
                    let message = format!("合并结果无法序列化：{e}");
                    self.last_error = Some(message.clone());
                    return Err(EditError::new(EditKind::Write, message));
                }
            };
            let parsed = parse(&merged_text);
            if parsed.degraded {
                let message = format!(
                    "与磁盘合并后的配置无法解析（{}），本次未写入",
                    parsed.reason.unwrap_or_default()
                );
                self.last_error = Some(message.clone());
                return Err(EditError::new(EditKind::Write, message));
            }
            merged = parsed.settings;
        }

        // 原子写。失败：磁盘原文件不变，不发布快照。
        if let Err(error) = crate::config::save_to_dir(&self.config_dir, &merged) {
            self.pending = Some(candidate);
            self.last_error = Some(error.clone());
            return Err(EditError::new(EditKind::Write, error));
        }

        let written_text = std::fs::read_to_string(crate::config::settings_path(&self.config_dir))
            .unwrap_or_else(|_| to_pretty(&merged));
        self.base_json = serde_json::from_str(&written_text).unwrap_or_else(|_| {
            serde_json::to_value(&merged).unwrap_or(serde_json::Value::Null)
        });
        self.base_text = written_text;
        self.published = Arc::new(merged);
        self.revision += 1;
        self.last_error = None;
        self.pending = None;
        // 发布后重建视图：新落盘的 profile 取代同名占位，已断开的配置原样保留。
        self.rebuild_view();
        Ok(self.revision)
    }

    fn refresh_from_disk(&mut self, settings: Settings) {
        let text = std::fs::read_to_string(crate::config::settings_path(&self.config_dir))
            .unwrap_or_else(|_| to_pretty(&settings));
        self.base_json = serde_json::from_str(&text).unwrap_or_else(|_| {
            serde_json::to_value(&settings).unwrap_or(serde_json::Value::Null)
        });
        self.base_text = text;
        self.published = Arc::new(settings);
        self.revision += 1;
        self.read_only = None;
        // 视图必须跟着发布快照走：导入/重载后若只换 published 不重建 view，
        // Dock 会继续渲染导入前那份配置（且没有任何报错）。
        self.rebuild_view();
    }
}

fn slot_binding_mut(profile: &mut MonitorProfile, slot: u32) -> Result<&mut SlotBinding, String> {
    profile
        .shortcuts
        .iter_mut()
        .find(|b| b.slot == slot)
        .ok_or_else(|| format!("槽位 {} 上没有绑定", slot + 1))
}

/// 草稿 → 落盘外观。文字为空 = 清除该条（`None`）。
fn build_appearance(draft: &IconDraft) -> Result<Option<SlotAppearance>, EditError> {
    let text = draft.text.as_deref().unwrap_or("").trim();
    if text.is_empty() {
        return Ok(None);
    }
    let foreground = draft
        .foreground
        .as_deref()
        .and_then(canonical_rgba)
        .ok_or_else(|| EditError::invalid("字色尚未设置或无法识别"))?;
    let background = draft
        .background
        .as_deref()
        .and_then(canonical_rgba)
        .ok_or_else(|| EditError::invalid("底色尚未设置或无法识别"))?;
    let value = serde_json::json!({
        "kind": "text",
        "text": text,
        "foreground": foreground,
        "background": background,
        "unknownExtraProbe": 1,
    });
    let mut appearance =
        parse_slot_appearance(&value).ok_or_else(|| EditError::invalid("图标外观不合法"))?;
    // 探针键不是用户数据：清掉。
    appearance.unknown.remove("unknownExtraProbe");
    Ok(Some(appearance))
}

/// 配置 → JSON 值。失败带可定位原因（配置里出现不可序列化值属于编程错误）。
fn to_value(settings: &Settings) -> Result<serde_json::Value, EditError> {
    serde_json::to_value(settings).map_err(|e| {
        EditError::new(EditKind::Write, format!("配置无法序列化：{e}"))
    })
}

/// 一块「已连接但还没配置」的屏的**占位** profile。
///
/// 与 TS `createDefaultProfile` / legacy `MonitorProfile::default()` 同形：
/// 默认关闭（spec F07「新屏默认关闭」）、默认 12 槽、空绑定、默认锚点、
/// 空视觉覆盖层。**不写 `dockStyle` / `desktopLayer` 等可选字段** ——
/// 「没配过」不该假装用户配过什么。
fn connected_default_profile(monitor_id: &str) -> MonitorProfile {
    MonitorProfile {
        id: monitor_id.to_string(),
        enabled: false,
        slot_count: DEFAULT_SLOT_COUNT,
        ..MonitorProfile::default()
    }
}

/// 只读判断：这块屏的 id 来自哪种身份（供 UI 提示「值不值得长期保存」）。
///
/// 传 `None` 表示「不在已连接列表里」；`Some(Device)` 是设备名兜底身份。
pub fn id_source_of(
    connected: &[ConnectedMonitor],
    monitor_id: &str,
) -> Option<MonitorIdSource> {
    connected
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(monitor_id))
        .map(|m| m.id_source)
}

fn import_error_to_edit(error: ImportError) -> EditError {
    let kind = match error.stage {
        crate::config::ImportStage::Write => EditKind::Write,
        _ => EditKind::Invalid,
    };
    EditError::new(kind, error.message())
}

/// 供测试与调用方判断「导入载荷会不会被接受」而不落盘。
pub fn preview_import(text: &str) -> Result<Settings, ImportError> {
    match crate::config::validate_import_text(text)? {
        ImportPayload::Full(settings) => Ok(*settings),
        ImportPayload::LegacySingleProfile(profile) => {
            let mut settings = Settings::default();
            settings.monitors.push(*profile);
            Ok(settings)
        }
    }
}
