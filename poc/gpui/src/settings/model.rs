//! 设置窗口的数据模型：编辑会话、草稿、保存与错误回执。
//!
//! ## 边界（本批次硬约束）
//!
//! 1. **只经 ConfigSource 读写配置。** 生产实现是主控提供的服务（最终落到
//!    config::io）；测试与预览用隔离夹具。设置窗口自己**不**解析 %APPDATA%、
//!    不默认写真实 settings.json。
//! 2. **平台副作用全部走 SettingsHost 的显式 callback。** 快捷方式的解析/启动、
//!    图标取图、打开所在位置、注册表（开机自启）、热键登记、导入/导出对话框、
//!    预览宿主都只是「请求」；本模块没有 Win32 调用、没有 std::process::Command、
//!    没有注册表访问。
//! 3. **保存语义**：普通编辑只写回**当前编辑屏**，其余屏原样保留
//!    （spec F13「普通编辑保留其他窗口的独立变更」）；恢复默认只重置当前屏
//!    （F13/F14）；超限屏（F18a）只读。
//!
//! ## 不变式
//!
//! - dirty() 只在草稿与「进入编辑时的基线」不同时为真。
//! - 任何失败都不改变基线；失败回执写入 last_error()，成功回执写入
//!   last_saved()，二者互斥。
//! - 槽位身份（SlotBinding::slot）是落盘身份；删除槽位（F17a）后必须整体
//!   重映射并同步 slotAppearance / anchorSlotId，不得错位。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::config::io::{save_to_dir, settings_path};
use crate::config::{
    binding_id_for, member_key_of, normalize_settings, parse_dock_style, write_bytes_atomic,
    Anchor, GroupIcon, GroupIconField, ImportSummary, LoadOutcome, MonitorProfile, ProgramMember,
    ProgramMode, QuickSummonSettings, Settings, SlotAppearance, SlotBinding, SoundSettings,
    MAX_PROGRAMS_PER_GROUP, MAX_SLOT_COUNT,
};

use super::params::{self, Page, ParamSpec, ParamValue};
use super::shortcuts::{self, Hotkey};

/// 配置来源：设置窗口唯一的读写通道。
pub trait ConfigSource {
    /// 读一份当前配置。
    fn load(&self) -> LoadOutcome;
    /// 写回配置（只写当前屏，其余屏由调用方保留）。
    fn save(&self, settings: &Settings) -> Result<(), String>;
    /// 人类可读的位置描述（隔离夹具会显示 fixture: 前缀）。
    fn location(&self) -> String;

    /// The saved configuration, independent of a window's editable draft.
    fn export_bytes(&self) -> Result<Vec<u8>, String> {
        Ok(crate::config::to_pretty(&self.load().settings).into_bytes())
    }

    /// 以「编辑前基线 + 编辑后候选」为一次事务提交。
    ///
    /// 默认实现（夹具/测试）就是普通 save，成功后把 candidate 原样回传，
    /// 因此**既有夹具与测试行为不变**。生产实现由主控提供：它需要在同一次
    /// 事务里合并其他窗口的独立变更、做并发检测与备份，并返回**实际落盘**
    /// 的配置 —— 返回的不是 candidate 时，会话必须采用返回值并刷新基线，
    /// 否则界面会显示一份磁盘上不存在的配置。
    ///
    /// 失败时由本方法负责「什么都不改」：调用方收到 Err 就保留草稿与旧基线。
    fn save_edit(&self, baseline: &Settings, candidate: &Settings) -> Result<Settings, String> {
        let _ = baseline;
        self.save(candidate)?;
        Ok(candidate.clone())
    }

    /// 导入的事务入口：把已校验的文本交给来源，由它备份 + 原子替换。
    ///
    /// 默认实现返回 None = 「本来源不提供导入事务」，会话据此走**只改内存**
    /// 的降级路径（旧行为：导入后 UI 再普通保存）。生产实现返回 Some，
    /// 导入就在一步里完成备份 + 落盘，不会出现「内存改了、磁盘没改、
    /// 随后一次普通 save 又把基线冲掉」的窗口。
    ///
    /// 参数是**已校验**的导入文本与当前编辑屏 id，实现不必再解析一遍。
    fn import_transaction(
        &self,
        text: &str,
        target_monitor: Option<&str>,
    ) -> Option<Result<Settings, String>> {
        let _ = (text, target_monitor);
        None
    }

    fn inspect_capacity(&self) -> Result<crate::config::cap_resolve::CapInspect, String> {
        Err("当前配置来源不支持槽位裁定".into())
    }

    fn preview_capacity(&self, _request: &crate::config::cap_resolve::CapApplyRequest)
        -> Result<crate::config::cap_resolve::CapPreview, String> {
        Err("当前配置来源不支持槽位裁定".into())
    }

    fn apply_capacity(&self, _request: &crate::config::cap_resolve::CapApplyRequest) -> Result<(), String> {
        Err("当前配置来源不支持槽位裁定".into())
    }

    fn write_theme(&self, _choice: crate::config::WindowThemeChoice) -> Result<(), String> {
        Ok(())
    }

    fn restore_capacity(&self, _backup: &std::path::Path) -> Result<(), String> {
        Err("当前配置来源不支持还原超限备份".into())
    }
}

/// 读取磁盘配置目录的服务（主控提供 app_config_dir() 后再注入）。
#[derive(Debug, Clone)]
pub struct DirectoryConfigSource {
    pub config_dir: std::path::PathBuf,
    pub primary_monitor_id: Option<String>,
}

impl DirectoryConfigSource {
    pub fn new(
        config_dir: impl Into<std::path::PathBuf>,
        primary_monitor_id: Option<String>,
    ) -> Self {
        Self {
            config_dir: config_dir.into(),
            primary_monitor_id,
        }
    }
}

impl ConfigSource for DirectoryConfigSource {
    fn load(&self) -> LoadOutcome {
        crate::config::io::load_from_dir_with_primary(
            &self.config_dir,
            self.primary_monitor_id.as_deref(),
        )
    }

    fn save(&self, settings: &Settings) -> Result<(), String> {
        save_to_dir(&self.config_dir, settings)
    }

    fn location(&self) -> String {
        self.config_dir.display().to_string()
    }
}

pub type SettingsFeedback = std::sync::mpsc::Receiver<Result<String, String>>;

/// 异步文件选择结果：Ok(Some(path)) 表示选中，Ok(None) 表示取消。
pub type PickResult<T> = Result<Option<T>, String>;

/// 由平台线程在对话框结束后回传的非阻塞结果通道。
///
/// 持有一个取消回调，Drop 时通知平台丢弃在途的 PickJob；这样关闭设置窗口
/// 或替换编辑对象后，晚到的路径不会继续被应用，也不会留下一天等待线程。
pub struct PickReceiver<T> {
    receiver: std::sync::mpsc::Receiver<PickResult<T>>,
    cancel: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl<T> PickReceiver<T> {
    pub fn new(
        receiver: std::sync::mpsc::Receiver<PickResult<T>>,
        cancel: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self { receiver, cancel: Some(Arc::new(cancel)) }
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        let (tx, receiver) = std::sync::mpsc::channel();
        let _ = tx.send(Err(message.into()));
        Self { receiver, cancel: None }
    }

    pub fn try_recv(&self) -> Result<PickResult<T>, std::sync::mpsc::TryRecvError> {
        self.receiver.try_recv()
    }

    pub fn cancel(&self) {
        if let Some(cancel) = &self.cancel {
            cancel();
        }
    }
}

impl<T> Drop for PickReceiver<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// 设置窗口需要的平台副作用。**全部是请求，不是执行。**
///
/// 每个方法都必须能返回失败原因：设置窗口会把它显示成可定位的错误，
/// 不吞掉、不伪装成功（spec §6）。
pub trait SettingsHost {
    // ---- 快捷方式（F04/F05/F17/F21/F25） ----
    /// 解析一个用户选择的目标（exe/lnk/url/目录/UWP），返回成员草稿。
    fn resolve_shortcut(&mut self, source: &str) -> Result<ProgramMember, String>;
    /// 请求真实启动（Dock 使用同一入口；设置页只在「测试启动」时请求）。
    fn request_launch(&mut self, binding_id: &str) -> Result<(), String>;
    fn request_launch_feedback(&mut self, binding_id: &str) -> Result<Option<SettingsFeedback>, String> {
        self.request_launch(binding_id).map(|_| None)
    }
    /// 打开所在位置（F17）：选中文件或打开文件夹，不启动程序。
    fn reveal_in_explorer(&mut self, binding_id: &str) -> Result<(), String>;
    /// 异步打开所在位置：UI 线程只取目标快照，Shell COM 在工作线程执行。
    fn reveal_in_explorer_async(&mut self, _binding_id: &str) -> Option<SettingsFeedback> { None }
    /// 取图标（默认/自定义/成员图标）。返回可绘制句柄，失败不伪造。
    fn request_icon(&mut self, binding_id: &str, scope: IconScope) -> Result<IconHandle, String>;
    /// 选择自定义图标文件（F05/F21）。用户取消返回 Ok(None)。
    fn pick_icon_file(&mut self) -> Result<Option<std::path::PathBuf>, String>;
    fn pick_icon_file_async(&mut self) -> Option<PickReceiver<PathBuf>> { None }

    // ---- 系统副作用（F19/F27） ----
    /// 查询「开机自启」的**真实**登记状态（不读配置副本）。
    fn autostart_state(&mut self) -> Result<AutostartState, String>;
    /// 请求登记/移除开机自启；失败必须保留真实状态。
    fn set_autostart(&mut self, enabled: bool) -> Result<AutostartState, String>;
    /// 查询快捷唤出热键的**实际登记状态**。
    fn hotkey_state(&mut self) -> HotkeyState;
    /// 请求登记/注销热键。冲突要如实返回，并保留原有效登记。
    fn request_hotkey(&mut self, hotkey: Option<&Hotkey>) -> Result<HotkeyState, String>;

    // ---- 快捷方式浏览入口（F04/F17/F25：真实文件/文件夹选择） ----
    //
    // 手动输入与 UWP/AUMID 仍可直接给定字符串；这两个入口只是把「浏览」
    // 这条常见路径接上真实对话框。默认实现返回 Ok(None) = 宿主没有提供
    // 浏览器，会话据此保留手动输入，不报错、不伪造路径。

    /// 选择一个快捷方式/程序/URL 文件（.lnk/.url/.exe）。
    fn pick_shortcut_file(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// 异步版本：平台在自己的 STA 线程弹框，GPUI 线程只轮询结果。
    /// 默认返回 None，旧宿主继续走同步兼容路径。
    fn pick_shortcut_file_async(&mut self) -> Option<PickReceiver<String>> { None }

    /// 选择一个文件夹作为启动目标。
    fn pick_shortcut_folder(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn pick_shortcut_folder_async(&mut self) -> Option<PickReceiver<String>> { None }

    // ---- 音效试听（F11） ----
    //
    // 只**试听**，不写配置、不改运行状态。默认实现什么都不做：
    // 没有音频宿主的夹具与测试不需要因此改代码。

    /// 试听一次点击音效（按给定音量与音色）。
    fn preview_sound(&mut self, sound: &SoundSettings) -> Result<(), String> {
        let _ = sound;
        Ok(())
    }

    fn preview_sound_feedback(&mut self, sound: &SoundSettings) -> Result<Option<SettingsFeedback>, String> {
        self.preview_sound(sound).map(|_| None)
    }

    // ---- 编辑对象上报（F07） ----
    //
    // 设置窗口在**开启**与**换屏**时上报当前编辑的显示器。宿主据此把
    // 「绑定展开 / 图标预览」这类后续查询限定在这一屏，避免跨屏取错数据。
    // 默认实现是空操作：没有这个概念的宿主不必实现。

    /// 上报当前编辑的显示器稳定 id。
    fn set_editor_monitor(&mut self, monitor_id: &str) {
        let _ = monitor_id;
    }

    fn set_reveal_preview(&mut self, _enabled: bool) {}

    // ---- 配置文件管理（F13/F18） ----
    fn pick_import_file(&mut self) -> Result<Option<std::path::PathBuf>, String>;
    fn pick_import_file_async(&mut self) -> Option<PickReceiver<PathBuf>> { None }
    fn pick_export_file(&mut self, suggested: &str) -> Result<Option<std::path::PathBuf>, String>;
    fn pick_export_file_async(&mut self, _suggested: &str) -> Option<PickReceiver<PathBuf>> { None }

    // ---- 预览（F13/F13a/F28g） ----
    /// 把当前草稿交给预览宿主；宿主只画，不写配置、不启动程序、不改变 Dock 状态。
    fn preview_snapshot(&mut self, snapshot: &PreviewSnapshot) -> Result<(), String>;

    // ---- 诊断（F16） ----
    /// 外部拖入等操作的诊断日志。默认丢弃；生产宿主写入应用日志。
    fn log_diagnostics(&mut self, _message: &str) {}
}

/// 图标请求的范围（F25 多程序图片模式）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconScope {
    /// 绑定当前展示的图标（自定义 > 组图标 > 首成员）。
    Binding,
    /// 指定成员的图标。
    Member(String),
    /// 全部成员等分拼图。
    AllMembers,
    /// 忽略覆盖，取原始应用图标（F21 ignoreOverride）。
    OriginalApp,
}

/// 不透明的图标句柄。真实实现由主控决定（纹理 id / 路径 / RGBA 缓冲）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconHandle(pub String);

/// 开机自启的真实状态（F19）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartState {
    Enabled {
        target: String,
    },
    Disabled,
    Unknown {
        detail: String,
    },
    /// 已登记但指向别的路径（例如程序被移动），界面要能提示。
    Mismatched {
        target: String,
    },
}

impl AutostartState {
    pub fn is_enabled(&self) -> bool {
        matches!(self, AutostartState::Enabled { .. })
    }
}

/// 热键的真实登记状态（F27）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyState {
    /// 未登记。
    Unregistered,
    /// 已登记并生效。
    Registered { hotkey: String },
    /// 冲突：想要的组合被别的程序占用，原登记仍有效。
    Conflict { hotkey: String, detail: String },
}

impl HotkeyState {
    pub fn effective(&self) -> Option<&str> {
        match self {
            HotkeyState::Registered { hotkey } => Some(hotkey),
            _ => None,
        }
    }
}

/// 交给预览宿主的只读快照。
///
/// 主控接正式渲染时读这些字段（而不是重新读配置）：预览与编辑草稿必须
/// 同帧一致，否则「调参数看不到效果」或「看到的效果不是保存后的」。
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewSnapshot {
    pub monitor_id: String,
    pub dock_style: String,
    pub slot_count: u32,
    pub vertical: bool,
    /// 当前样式**实际使用**的位置锚点。
    ///
    /// 标准样式栈是 layout.anchor（用户摆好的位置）；标志簇是
    /// layout.clusterAnchor（F28f：默认屏幕中央）。预览必须跟着样式走，
    /// 否则切样式后看到的位置与 Dock 不一致。
    pub anchor: Anchor,
    /// 标准样式的位置（恒为 layout.anchor），供宿主并排展示两种样式。
    pub dock_anchor: Anchor,
    /// 标志簇的原始配置值（None = 没配过，按屏幕中央处理）。
    pub cluster_anchor: Option<Anchor>,
    /// 参数生效值（已归一，越界/坏值不会泄进预览）。
    pub params: BTreeMap<String, f64>,
    /// 槽位，**按显示顺序**排列（layout.iconOrder 规范化后的顺序）。
    ///
    /// 注意：`PreviewSlot::slot` 仍是稳定槽位下标，不是这里的数组下标。
    /// 宿主按顺序绘制、按 slot 回读配置，两者不能混用（F17「槽位身份与
    /// 数组下标解耦」）。
    pub slots: Vec<PreviewSlot>,
    /// 显示顺序本身（稳定槽位下标序列），便于宿主做命中换算。
    pub display_order: Vec<u32>,
    /// 当前选中槽位（稳定下标，0 基）。
    pub selected_slot: Option<u32>,
    /// 预览只为展示；宿主不得据此写配置。
    pub read_only: bool,
}

/// 预览里的一个槽。
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewSlot {
    /// **稳定槽位下标**（落盘身份，不是数组下标）。
    pub slot: u32,
    /// 预览要显示的名字：自定义文字外观优先，其次绑定名，最后「槽位 N」。
    ///
    /// 文字空槽（F21：有文字外观但没绑定）也走这一条 —— 它在 Dock 上是
    /// 一个真实可见的图标，预览不能把它画成默认圆环。
    pub label: String,
    pub binding_id: Option<String>,
    pub appearance: Option<SlotAppearance>,
    pub program_mode: Option<ProgramMode>,
    pub member_count: usize,
    /// 空槽（没有绑定）。文字空槽仍是空槽：不启动任何程序。
    pub empty: bool,
    /// 该槽实际展示的图标来源（F25）；None = 首成员/应用原图。
    pub group_icon: Option<GroupIconChoice>,
}

/// F25 的图标来源选择（多程序图片模式）。
///
/// 与「启动模式」和「图片/文字」是三条独立的轴：本枚举只表达「多程序时
/// 用哪个图」，切换它不得改动成员、启动顺序或文字外观。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum GroupIconChoice {
    /// 没选过：用首成员图标（F25「未设置时使用首成员图标」）。
    #[default]
    Primary,
    /// 指定成员的图标。
    Member { member_id: String },
    /// 全部成员等分拼图。
    All,
}

impl GroupIconChoice {
    /// 读绑定的已存选择。读不懂的原始值不算「已选」（回落首成员）。
    pub fn of(binding: &SlotBinding) -> Self {
        match binding.group_icon.known.as_ref() {
            Some(GroupIcon::Member { member_id, .. }) => GroupIconChoice::Member {
                member_id: member_id.clone(),
            },
            Some(GroupIcon::All { .. }) => GroupIconChoice::All,
            None => GroupIconChoice::Primary,
        }
    }

    pub fn member_id(&self) -> Option<&str> {
        match self {
            GroupIconChoice::Member { member_id } => Some(member_id.as_str()),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotIconMode {
    Image,
    Text,
}

/// An editable copy of one slot's appearance, isolated from the saved configuration.
#[derive(Clone, Debug)]
pub struct SlotIconDraft {
    monitor_id: String,
    slot: u32,
    binding: Option<SlotBinding>,
    appearance: Option<SlotAppearance>,
    image_path: Option<String>,
    group_choice: Option<GroupIconChoice>,
    pub mode: SlotIconMode,
    pub text: String,
    pub foreground: String,
    pub background: String,
}

impl SlotIconDraft {
    pub fn image_path(&self) -> Option<&str> {
        self.image_path.as_deref()
    }

    pub fn group_icon(&self) -> GroupIconChoice {
        self.group_choice.clone().unwrap_or_else(|| {
            self.binding.as_ref().map(GroupIconChoice::of).unwrap_or_default()
        })
    }

    pub fn choose_image(&mut self, path: &str) -> Result<(), String> {
        if self.binding.is_none() {
            return Err("请先绑定程序再选择自定义图片".into());
        }
        let image_path = checked_icon_path(Some(path))?
            .ok_or_else(|| "自定义图片路径不能为空".to_owned())?;
        self.image_path = Some(image_path);
        self.mode = SlotIconMode::Image;
        Ok(())
    }

    pub fn choose_group_icon(&mut self, choice: GroupIconChoice) -> Result<(), String> {
        let mut binding = self.binding.clone()
            .ok_or_else(|| "该槽位没有可选择的程序图标".to_owned())?;
        update_group_icon(&mut binding, choice.clone())?;
        self.group_choice = Some(choice);
        self.image_path = None;
        self.mode = SlotIconMode::Image;
        Ok(())
    }

    pub fn reset(&mut self) {
        self.mode = SlotIconMode::Image;
        self.image_path = None;
        self.group_choice = Some(GroupIconChoice::Primary);
        self.text.clear();
        self.foreground = "#FFFFFFFF".into();
        self.background = "#333333FF".into();
    }

    fn slot_id(&self) -> String {
        format!("i{}", self.slot + 1)
    }

    fn matches(&self, profile: &MonitorProfile) -> bool {
        profile.id == self.monitor_id
            && self.slot < profile.slot_count
            && bound_slot(profile, self.slot) == self.binding.as_ref()
            && profile.slot_appearance.get(&self.slot_id()) == self.appearance.as_ref()
    }

    fn apply_to(&self, profile: &mut MonitorProfile) -> Result<(), String> {
        if !self.matches(profile) {
            return Err("槽位的绑定或外观已变化，请重新打开图标编辑".into());
        }
        let id = self.slot_id();
        match self.mode {
            SlotIconMode::Image => {
                profile.slot_appearance.remove(&id);
            }
            SlotIconMode::Text => {
                let text = self.text.trim();
                if text.is_empty() {
                    return Err("文字不能为空".into());
                }
                let foreground = super::colors::parse_color_input(&self.foreground)
                    .map_err(|error| format!("字色：{error}"))?;
                let background = super::colors::parse_color_input(&self.background)
                    .map_err(|error| format!("底色：{error}"))?;
                profile.slot_appearance.insert(id, SlotAppearance {
                    kind: "text".into(),
                    text: text.into(),
                    foreground,
                    background,
                    unknown: self.appearance.as_ref().map(|item| item.unknown.clone()).unwrap_or_default(),
                });
            }
        }
        if let Some(binding) = profile.shortcuts.iter_mut().find(|binding| {
            binding.slot == self.slot && !binding.source.trim().is_empty()
        }) {
            binding.user_icon_override = self.image_path.clone();
            if let Some(choice) = self.group_choice.clone() {
                update_group_icon(binding, choice)?;
            }
        }
        Ok(())
    }
}

fn bound_slot(profile: &MonitorProfile, slot: u32) -> Option<&SlotBinding> {
    profile.shortcuts.iter().find(|binding| binding.slot == slot && !binding.source.trim().is_empty())
}

fn checked_icon_path(path: Option<&str>) -> Result<Option<String>, String> {
    let path = path.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
    if let Some(p) = &path {
        let lower = p.to_lowercase();
        if !lower.ends_with(".png")
            && !lower.ends_with(".jpg")
            && !lower.ends_with(".jpeg")
            && !lower.ends_with(".ico")
        {
            return Err(format!("自定义图标 {p} 不是 PNG/JPEG/ICO"));
        }
    }
    Ok(path)
}

fn update_group_icon(binding: &mut SlotBinding, choice: GroupIconChoice) -> Result<(), String> {
    let existing_unknown = match binding.group_icon.known.as_ref() {
        Some(GroupIcon::Member { unknown, .. }) => unknown.clone(),
        Some(GroupIcon::All { unknown }) => unknown.clone(),
        None => serde_json::Map::new(),
    };
    binding.group_icon = match choice {
        GroupIconChoice::Primary => {
            // 清成「没选过」。原始未知值也一起清：用户显式选了首成员，
            // 保留一份读不懂的旧值只会让回落判断反复打架。
            GroupIconField::default()
        }
        GroupIconChoice::All => GroupIconField {
            known: Some(GroupIcon::All {
                unknown: existing_unknown,
            }),
            raw: None,
        },
        GroupIconChoice::Member { member_id } => {
            let id = member_id.trim();
            if id.is_empty() {
                return Err("成员图标缺少成员 ID".to_string());
            }
            let members = binding
                .programs
                .as_deref()
                .filter(|list| !list.is_empty())
                .map(|list| list.to_vec())
                .unwrap_or_else(|| legacy_member_of(binding));
            if !members.iter().any(|m| m.member_id == id) {
                return Err(format!(
                    "成员 {id} 不在该槽位的程序组里：图标来源只能在本槽位内选择"
                ));
            }
            GroupIconField {
                known: Some(GroupIcon::Member {
                    member_id: id.to_string(),
                    unknown: existing_unknown,
                }),
                raw: None,
            }
        }
    };
    Ok(())
}

fn after_slot_deletion(mut profile: MonitorProfile, slot: u32) -> Result<(MonitorProfile, u32), String> {
    let position = super::reset::display_slots(&profile).iter().position(|item| *item == slot);
    crate::app_state::slot_ops::remove_slot(&mut profile, slot)?;
    let order = super::reset::display_slots(&profile);
    let selection = order[position.unwrap_or(0).min(order.len() - 1)];
    Ok((profile, selection))
}

/// 保存结果回执（成功）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedReceipt {
    pub at_seq: u64,
    pub monitor_id: String,
    pub location: String,
}

/// 导出回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReceipt {
    pub path: String,
    pub bytes: usize,
}

/// 导入回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReceipt {
    pub path: String,
    pub summary: ImportSummary,
}

/// 当前编辑页（导航状态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Navigation {
    pub page: Page,
    pub appearance_group: params::AppearanceGroup,
    pub behavior_group: params::BehaviorGroup,
}

impl Default for Navigation {
    fn default() -> Self {
        Self {
            page: Page::Overview,
            appearance_group: params::AppearanceGroup::IconLayout,
            behavior_group: params::BehaviorGroup::Basic,
        }
    }
}

/// 设置窗口的一次编辑会话。
pub struct SettingsSession {
    /// 全局配置（含全部屏；只回写当前屏）。
    settings: Settings,
    /// 当前编辑屏 id（F07：切屏只切换编辑对象）。
    monitor_id: String,
    /// 进入编辑时的基线（用于 dirty 判定与失败回滚）。
    baseline: Option<MonitorProfile>,
    navigation: Navigation,
    /// 当前选中的槽位（0 基）。
    selected_slot: Option<u32>,
    /// 保存中标记（页脚状态）。
    saving: bool,
    saving_seq: u64,
    last_error: Option<String>,
    last_saved: Option<SavedReceipt>,
    /// 进入时加载过程的降级/告警（F13/F18a 展示用）。
    load_notes: Vec<String>,
    read_only_reason: Option<String>,
    source_read_only: Option<String>,
    /// 隔离夹具标记：None = 主控提供的服务；Some = 夹具。
    fixture_label: Option<String>,
    config_location: String,
    /// 快捷唤出的热键实际状态（由 host 查询后缓存，不落盘）。
    hotkey_state: HotkeyState,
    autostart: AutostartState,
    /// 热键输入框草稿文本。
    hotkey_draft: String,
    /// 设置窗口主题（F13d；本地偏好，不进 settings.json）。
    window_theme: super::theme::WindowThemeChoice,
    /// 最近一次交给预览宿主的快照序号。
    preview_seq: u64,
    /// 界面草稿（例如正在编辑但尚未保存的文字图标）。**不落盘、不参与
    /// dirty 判定**：只有点「保存文字图标」才会写进配置。
    drafts: BTreeMap<String, String>,
}

impl SettingsSession {
    /// 从配置来源与设备状态构造会话。
    ///
    /// monitor_ids 是当前可用（已连接）屏幕的稳定 id，按主控给的顺序；
    /// primary_id 用于缺省编辑对象。**不存在的屏幕不会被凭空创建。**
    pub fn open(
        source: &dyn ConfigSource,
        monitor_ids: &[String],
        primary_id: Option<&str>,
        fixture_label: Option<&str>,
    ) -> Self {
        let outcome = source.load();
        let mut settings = outcome.settings;
        normalize_settings(&mut settings);

        let mut notes: Vec<String> = Vec::new();
        if outcome.degraded {
            notes.push(match &outcome.reason {
                Some(reason) => format!("配置读取已降级：{reason}"),
                None => "配置读取已降级".to_string(),
            });
        }
        notes.extend(outcome.warnings.iter().cloned());
        if let Some(info) = &outcome.cap_exceeded {
            notes.push(format!(
                "本屏有 {} 个槽位超出当前上限 {}，已保留原配置备份，请裁定保留哪些",
                info.original_slot_count, info.limit
            ));
        }
        if let Some(backup) = &outcome.backup {
            notes.push(format!("原配置已备份到 {}", backup.display()));
        }

        let chosen = pick_monitor(&settings, monitor_ids, primary_id);
        let baseline = settings.profile(&chosen).cloned();
        let source_read_only = outcome.degraded
            .then(|| outcome.reason.clone().unwrap_or_else(|| "配置只能读取".into()));
        let read_only_reason = source_read_only.clone().or_else(|| read_only_reason_for(&settings, &chosen));

        Self {
            settings,
            monitor_id: chosen,
            baseline,
            navigation: Navigation::default(),
            selected_slot: None,
            saving: false,
            saving_seq: 0,
            last_error: None,
            last_saved: None,
            load_notes: notes,
            read_only_reason,
            source_read_only,
            fixture_label: fixture_label.map(|s| s.to_string()),
            config_location: source.location(),
            hotkey_state: HotkeyState::Unregistered,
            autostart: AutostartState::Unknown { detail: "尚未读取系统登记".into() },
            hotkey_draft: String::new(),
            window_theme: super::theme::WindowThemeChoice::System,
            preview_seq: 0,
            drafts: BTreeMap::new(),
        }
    }

    /// 用已有配置构造（测试与主控直接注入时用）。
    pub fn from_settings(
        settings: Settings,
        monitor_id: &str,
        fixture_label: Option<&str>,
    ) -> Self {
        let mut settings = settings;
        normalize_settings(&mut settings);
        let baseline = settings.profile(monitor_id).cloned();
        let read_only_reason = read_only_reason_for(&settings, monitor_id);
        Self {
            settings,
            monitor_id: monitor_id.to_string(),
            baseline,
            navigation: Navigation::default(),
            selected_slot: None,
            saving: false,
            saving_seq: 0,
            last_error: None,
            last_saved: None,
            load_notes: Vec::new(),
            read_only_reason,
            source_read_only: None,
            fixture_label: fixture_label.map(|s| s.to_string()),
            config_location: fixture_label.unwrap_or("fixture").to_string(),
            hotkey_state: HotkeyState::Unregistered,
            autostart: AutostartState::Unknown { detail: "尚未读取系统登记".into() },
            hotkey_draft: String::new(),
            window_theme: super::theme::WindowThemeChoice::System,
            preview_seq: 0,
            drafts: BTreeMap::new(),
        }
    }

    /// 读界面草稿（不落盘）。
    pub fn draft(&self, key: &str) -> Option<&str> {
        self.drafts.get(key).map(|s| s.as_str())
    }

    /// 写界面草稿（不落盘、不影响 dirty）。
    pub fn set_draft(&mut self, key: &str, value: &str) {
        self.drafts.insert(key.to_string(), value.to_string());
    }

    /// 清空界面草稿（切屏/重置后调用）。
    pub fn clear_drafts(&mut self) {
        self.drafts.clear();
    }

    // ---- 只读视图 ----

    pub fn monitor_id(&self) -> &str {
        &self.monitor_id
    }

    pub fn navigation(&self) -> &Navigation {
        &self.navigation
    }

    pub fn all_monitors(&self) -> &[MonitorProfile] {
        &self.settings.monitors
    }

    /// Refresh topology and other screen profiles without silently rebasing an
    /// in-flight edit of the current screen.
    pub fn refresh_external_settings(&mut self, outcome: LoadOutcome) -> bool {
        let mut settings = outcome.settings;
        normalize_settings(&mut settings);
        self.source_read_only = outcome.degraded
            .then(|| outcome.reason.unwrap_or_else(|| "配置只能读取".into()));
        let old_profile = self.settings.profile(&self.monitor_id).cloned();
        let preserve_local = self.dirty() || settings.profile(&self.monitor_id).is_none();
        if preserve_local {
            if let Some(profile) = old_profile.clone() {
                if let Some(current) = settings.profile_mut(&self.monitor_id) {
                    *current = profile;
                } else {
                    settings.monitors.push(profile);
                }
            }
        } else {
            self.baseline = settings.profile(&self.monitor_id).cloned();
        }
        let changed = settings.profile(&self.monitor_id).cloned() != old_profile;
        self.settings = settings;
        self.read_only_reason = self.source_read_only.clone()
            .or_else(|| read_only_reason_for(&self.settings, &self.monitor_id));
        changed
    }

    /// 当前编辑屏（不存在时用默认值，不往磁盘写空壳）。
    pub fn profile(&self) -> MonitorProfile {
        self.settings.profile_or_default(&self.monitor_id)
    }

    pub fn selected_slot(&self) -> Option<u32> {
        self.selected_slot
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn last_saved(&self) -> Option<&SavedReceipt> {
        self.last_saved.as_ref()
    }

    pub fn load_notes(&self) -> &[String] {
        &self.load_notes
    }

    pub fn fixture_label(&self) -> Option<&str> {
        self.fixture_label.as_deref()
    }

    pub fn config_location(&self) -> &str {
        &self.config_location
    }

    pub fn hotkey_state(&self) -> &HotkeyState {
        &self.hotkey_state
    }

    pub fn autostart(&self) -> &AutostartState {
        &self.autostart
    }

    pub fn hotkey_draft(&self) -> &str {
        &self.hotkey_draft
    }

    pub fn window_theme(&self) -> super::theme::WindowThemeChoice {
        self.window_theme
    }

    /// 是否只读，以及原因（超限待裁定 / 磁盘不可读）。
    pub fn read_only_reason(&self) -> Option<&str> {
        self.read_only_reason.as_deref()
    }

    /// 草稿与基线是否不同（页脚「待保存」）。全局配置（快捷唤出）的
    /// 改动同样算未保存 —— 否则「登记了热键但没保存」会静默丢失。
    pub fn dirty(&self) -> bool {
        match (&self.baseline, self.settings.profile(&self.monitor_id)) {
            (Some(base), Some(current)) => base != current,
            (None, Some(current)) => {
                *current
                    != MonitorProfile {
                        id: self.monitor_id.clone(),
                        ..Default::default()
                    }
            }
            _ => false,
        }
    }

    // ---- 编辑动作 ----

    pub fn navigate(&mut self, page: Page) {
        self.navigation.page = page;
    }

    pub fn set_appearance_group(&mut self, group: params::AppearanceGroup) {
        self.navigation.appearance_group = group;
    }

    pub fn set_behavior_group(&mut self, group: params::BehaviorGroup) {
        self.navigation.behavior_group = group;
    }

    /// 上报当前编辑的显示器给宿主（F07）。
    ///
    /// 设置窗口在**开启**与**换屏**时调用。宿主据此把后续「绑定展开 /
    /// 图标预览」限定在这一屏，避免跨屏取错数据；模型自己不跨屏取值。
    pub fn report_editor_monitor(&self, host: &mut dyn SettingsHost) {
        host.set_editor_monitor(&self.monitor_id);
    }

    /// 切换编辑屏幕（F07：只切换编辑对象，页面与选中槽位重置到安全值）。
    pub fn select_monitor(&mut self, monitor_id: &str) -> Result<(), String> {
        if monitor_id.is_empty() {
            return Err("不能选择空显示器 id：那是「目标未知」的保留项".to_string());
        }
        if self.dirty() {
            return Err(
                "当前屏幕有未保存修改：请先保存或放弃，再切换编辑屏幕（避免把草稿写到别的屏）"
                    .to_string(),
            );
        }
        if self.settings.profile(monitor_id).is_none() {
            return Err(format!("配置里没有显示器 {monitor_id} 的条目"));
        }
        self.monitor_id = monitor_id.to_string();
        self.baseline = self.settings.profile(monitor_id).cloned();
        self.selected_slot = None;
        self.read_only_reason = self.source_read_only.clone()
            .or_else(|| read_only_reason_for(&self.settings, monitor_id));
        self.last_error = None;
        Ok(())
    }

    /// 写一个参数（外观页/行为页/概览快速设置）。
    pub fn set_param(&mut self, key: &str, value: ParamValue) -> Result<(), String> {
        self.require_writable()?;
        let encoded = params::coerce_for_write(key, value)?;
        let mut profile = self.profile();
        if let Some(position) = encoded.as_f64().filter(|_| matches!(key, "defaultPositionX" | "defaultPositionY")) {
            Self::apply_position_param(&mut profile, key, position);
            // Keep both legacy axes in agreement with the absolute Dock position.
            profile.set_standard_anchor(profile.layout.anchor);
        } else {
            profile.params.insert(key.to_string(), encoded);
        }
        self.replace_profile(profile);
        Ok(())
    }

    /// 单项恢复默认（稀疏存储：删键即回落默认，与现版一致）。
    pub fn reset_param(&mut self, key: &str) -> Result<(), String> {
        self.require_writable()?;
        if params::spec(key).is_none() {
            return Err(format!("未知参数 {key}"));
        }
        let mut profile = self.profile();
        profile.params.remove(key);
        let value = params::effective_number(&profile.params, key);
        Self::apply_position_param(&mut profile, key, value);
        self.replace_profile(profile);
        Ok(())
    }

    fn apply_position_param(profile: &mut MonitorProfile, key: &str, percent: f64) {
        match key {
            "defaultPositionX" => profile.layout.anchor.x = percent / 100.0,
            "defaultPositionY" => profile.layout.anchor.y = 1.0 - percent / 100.0,
            _ => {}
        }
    }

    /// 恢复当前屏默认（F13/F14：只重置当前屏，不动其他屏与全局热键）。
    pub fn reset_current_monitor(&mut self) -> Result<(), String> {
        self.require_writable()?;
        let id = self.monitor_id.clone();
        let mut profile = MonitorProfile {
            id: id.clone(),
            enabled: true,
            ..Default::default()
        };
        profile.slot_count = crate::config::DEFAULT_SLOT_COUNT;
        // 保留屏级未知字段（不许因恢复默认丢未来字段）。
        if let Some(existing) = self.settings.profile(&id) {
            profile.unknown = existing.unknown.clone();
            profile.layout.unknown = existing.layout.unknown.clone();
        }
        self.replace_profile(profile);
        self.selected_slot = None;
        Ok(())
    }

    /// 切换 Dock 样式（original / orbit / eightway）。
    pub fn set_dock_style(&mut self, style: &str) -> Result<(), String> {
        self.require_writable()?;
        let normalized = parse_dock_style(Some(&Value::String(style.to_string())))
            .ok_or_else(|| format!("未知样式 {style}（只接受 original / orbit / eightway）"))?;
        let mut profile = self.profile();
        profile.layout.dock_style = Some(normalized);
        self.replace_profile(profile);
        Ok(())
    }

    pub fn set_monitor_enabled(&mut self, enabled: bool) -> Result<(), String> {
        self.require_writable()?;
        let mut profile = self.profile();
        profile.enabled = enabled;
        self.replace_profile(profile);
        Ok(())
    }

    /// F07: 只提交指定屏的 enabled，绝不切换编辑对象。
    ///
    /// 事务从 source.load() 的已提交配置出发，只改目标屏 enabled；提交结果
    /// 作为新的磁盘基线采用，但当前编辑屏草稿与全局草稿都留在内存里不落盘。
    /// 失败时内存状态完全不变，错误原因原样返回给界面显示。
    pub fn set_monitor_enabled_and_save(
        &mut self,
        monitor_id: &str,
        enabled: bool,
        source: &dyn ConfigSource,
    ) -> Result<(), String> {
        self.set_monitor_state_and_save(monitor_id, enabled, false, source)
    }

    /// Join the screen and turn its Dock on in one commit.
    ///
    /// The Runtime requires both the per-screen `enabled` flag and the legacy
    /// `enableDock` parameter. Every user-facing "enable" action goes through
    /// this transaction so an old `enableDock=true` can never leave a screen
    /// looking enabled while it stays outside the Runtime mount set.
    pub fn enable_dock_on_screen_and_save(
        &mut self,
        monitor_id: &str,
        source: &dyn ConfigSource,
    ) -> Result<(), String> {
        self.set_monitor_state_and_save(monitor_id, true, true, source)
    }

    fn set_monitor_state_and_save(
        &mut self,
        monitor_id: &str,
        enabled: bool,
        sync_enable_dock: bool,
        source: &dyn ConfigSource,
    ) -> Result<(), String> {
        if monitor_id.trim().is_empty() {
            let message = "显示器 id 不能为空".to_string();
            self.last_error = Some(message.clone());
            return Err(message);
        }
        self.require_writable()?;
        let editor_id = self.monitor_id.clone();
        let has_local_draft = self.dirty();
        let editor_draft = self.profile();
        let mut editor_previous = self.baseline.clone();
        let editor_is_target = editor_id == monitor_id;
        let committed_before = source.load().settings;
        let Some(target_before) = committed_before.profile(monitor_id).cloned() else {
            let message = format!("配置里没有显示器 {monitor_id} 的条目");
            self.last_error = Some(message.clone());
            return Err(message);
        };
        let enable_dock_same = !sync_enable_dock
            || params::effective_bool(&target_before.params, "enableDock") == enabled;
        if target_before.enabled == enabled && enable_dock_same {
            // 已等于请求值：不写盘，但把内存与基线同步到实际提交配置；
            // 有草稿时只同步对应 enabled，其他草稿与全局草稿保留。
            let mut committed = committed_before;
            normalize_settings(&mut committed);
            self.settings.quick_summon = committed.quick_summon.clone();
            // 目标屏状态无论本地有无草稿都必须同步。
            if let Some(slot) = self.settings.profile_mut(monitor_id) {
                slot.enabled = enabled;
            }
            if let Some(previous) = self.baseline.as_mut() {
                if previous.id == monitor_id {
                    previous.enabled = enabled;
                }
            }
            if has_local_draft && editor_is_target {
                if let Some(slot) = self.settings.profile_mut(&editor_id) {
                    slot.enabled = enabled;
                }
                if let Some(previous) = self.baseline.as_mut() {
                    previous.enabled = enabled;
                } else {
                    self.baseline = committed.profile(&editor_id).cloned();
                }
            } else if has_local_draft {
                if let Some(slot) = self.settings.profile_mut(&editor_id) {
                    *slot = editor_draft;
                }
                self.baseline = committed.profile(&editor_id).cloned();
            } else {
                self.settings = committed.clone();
                self.baseline = committed.profile(&editor_id).cloned();
            }
            self.last_error = None;
            return Ok(());
        }
        let mut candidate = committed_before.clone();
        let Some(next) = candidate.profile_mut(monitor_id) else {
            let message = format!("配置里没有显示器 {monitor_id} 的条目");
            self.last_error = Some(message.clone());
            return Err(message);
        };
        next.enabled = enabled;
        if sync_enable_dock {
            next.params
                .insert("enableDock".into(), serde_json::Value::Bool(enabled));
        }
        normalize_settings(&mut candidate);
        let mut baseline = committed_before;
        if let Some(slot) = baseline.profile_mut(monitor_id) {
            *slot = target_before.clone();
        }
        normalize_settings(&mut baseline);
        self.saving = true;
        self.saving_seq += 1;
        let result = source.save_edit(&baseline, &candidate);
        self.saving = false;
        match result {
            Ok(committed) => {
                let mut committed = committed;
                normalize_settings(&mut committed);
                self.settings = committed;
                if has_local_draft {
                    if editor_is_target {
                        // 启停当前屏：恢复完整草稿，只把 enabled 同步为已提交值；
                        // 基线也只同步这一项，避免误把其它草稿视为已保存。
                        if let Some(slot) = self.settings.profile_mut(&editor_id) {
                            *slot = editor_draft.clone();
                            slot.enabled = enabled;
                            if sync_enable_dock {
                                slot.params.insert(
                                    "enableDock".into(),
                                    serde_json::Value::Bool(enabled),
                                );
                            }
                        }
                        if let Some(previous) = editor_previous.as_mut() {
                            previous.enabled = enabled;
                            if sync_enable_dock {
                                previous.params.insert(
                                    "enableDock".into(),
                                    serde_json::Value::Bool(enabled),
                                );
                            }
                        }
                        self.baseline = editor_previous;
                    } else if let Some(draft) = self.settings.profile_mut(&editor_id) {
                        *draft = editor_draft;
                    }
                } else {
                    // clean 编辑屏：完全采用提交结果，不遮住并发更新。
                    self.baseline = self.settings.profile(&editor_id).cloned();
                }
                self.last_error = None;
                self.last_saved = Some(SavedReceipt {
                    at_seq: self.saving_seq,
                    monitor_id: monitor_id.to_string(),
                    location: source.location(),
                });
                Ok(())
            }
            Err(error) => {
                let message = format!("启停 {monitor_id} 失败：{error}");
                self.last_error = Some(message.clone());
                Err(message)
            }
        }
    }

    pub fn set_running_indicator(&mut self, enabled: bool) -> Result<(), String> {
        self.require_writable()?;
        let mut profile = self.profile();
        profile.running_indicator_enabled = enabled;
        self.replace_profile(profile);
        Ok(())
    }

    /// 停靠位置：九宫格写入锚点（F13b「点击整格设定位置」）。
    pub fn set_anchor_preset(&mut self, x_index: u8, y_index: u8) -> Result<(), String> {
        self.require_writable()?;
        if x_index > 2 || y_index > 2 {
            return Err("停靠位置只接受 0/1/2 三列三行".to_string());
        }
        let x = x_index as f64 / 2.0;
        let y = y_index as f64 / 2.0;
        let mut profile = self.profile();
        profile.set_standard_anchor(Anchor { x, y });
        self.replace_profile(profile);
        Ok(())
    }

    /// 横向/纵向切换（手动布局参数 layoutMode）。
    pub fn set_vertical(&mut self, vertical: bool) -> Result<(), String> {
        self.set_param(
            "layoutMode",
            ParamValue::Number(if vertical { 2.0 } else { 1.0 }),
        )
    }

    // ---- 槽位（F17 / F17a / F17b / F21 / F25） ----

    pub fn select_slot(&mut self, slot: Option<u32>) {
        self.selected_slot = slot;
    }

    // ---- 快捷方式区两种重置（F13c） ----

    /// 「仅重置图标数量」的**计划**（不执行；供确认文案与按钮门控）。
    pub fn plan_reset_icon_count(&self) -> super::reset::ResetCountPlan {
        super::reset::plan_reset_count(&self.profile(), super::reset::default_target())
    }

    /// 「重置整个快捷方式区」的摘要（不执行）。
    pub fn summarize_reset_icon_area(&self) -> super::reset::ResetAreaSummary {
        super::reset::summarize_reset_area(&self.profile(), super::reset::default_target())
    }

    pub fn reset_confirmation_is_current(
        &self,
        confirmed: &MonitorProfile,
        source: &dyn ConfigSource,
    ) -> bool {
        fn same_shortcuts(left: &MonitorProfile, right: &MonitorProfile) -> bool {
            left.id == right.id
                && left.slot_count == right.slot_count
                && left.shortcuts == right.shortcuts
                && left.slot_appearance == right.slot_appearance
                && left.layout.icon_order == right.layout.icon_order
                && left.scroll == right.scroll
        }

        if !same_shortcuts(confirmed, &self.profile()) {
            return false;
        }
        let saved = source.load();
        if saved.is_read_only() {
            return false;
        }
        match (self.baseline.as_ref(), saved.settings.profile(&confirmed.id)) {
            (Some(before), Some(now)) => same_shortcuts(before, now),
            (None, None) => true,
            _ => false,
        }
    }

    /// 执行「仅重置图标数量」。
    ///
    /// 失败必须回滚：这里先把旧 profile 留在栈上，替换失败就还原，
    /// 因此不存在半重置配置（F13c 末句）。
    pub fn apply_reset_icon_count(&mut self) -> Result<super::reset::ResetCountPlan, String> {
        self.reset_icon_count(None)
    }

    pub fn reset_icon_count(
        &mut self,
        source: Option<&dyn ConfigSource>,
    ) -> Result<super::reset::ResetCountPlan, String> {
        self.require_writable()?;
        let current = self.profile();
        let plan = super::reset::plan_reset_count(&current, super::reset::default_target());
        let next = super::reset::apply_reset_count(&current, &plan);
        self.apply_icon_reset(current, next, source)?;
        Ok(plan)
    }

    /// 执行「重置快捷方式区所有图标」（只动该区四项，其他一律不动）。
    pub fn apply_reset_icon_area(&mut self) -> Result<super::reset::ResetAreaSummary, String> {
        self.reset_icon_area(None)
    }

    pub fn reset_icon_area(
        &mut self,
        source: Option<&dyn ConfigSource>,
    ) -> Result<super::reset::ResetAreaSummary, String> {
        self.require_writable()?;
        let current = self.profile();
        let summary = super::reset::summarize_reset_area(&current, super::reset::default_target());
        let next = super::reset::apply_reset_area(&current, super::reset::default_target());
        self.apply_icon_reset(current, next, source)?;
        Ok(summary)
    }

    fn apply_icon_reset(
        &mut self,
        current: MonitorProfile,
        next: MonitorProfile,
        source: Option<&dyn ConfigSource>,
    ) -> Result<(), String> {
        self.replace_profile_checked(next.clone(), &current)?;
        if let Some(source) = source {
            let base = self.edit_baseline(&self.settings);
            let mut candidate = base.clone();
            let result = match candidate.profile_mut(&self.monitor_id) {
                Some(profile) => {
                    profile.slot_count = next.slot_count;
                    profile.shortcuts = next.shortcuts;
                    profile.slot_appearance = next.slot_appearance;
                    profile.layout.icon_order = next.layout.icon_order;
                    profile.scroll = next.scroll;
                    self.save_slot_edit(base, candidate, source).map(|_| ())
                }
                None => Err("无法定位要重置的显示器".into()),
            };
            if let Err(error) = result {
                self.restore_profile(current);
                return Err(format!("重置操作已回滚，保存失败：{error}"));
            }
        }
        self.selected_slot = None;
        self.drafts.retain(|key, _| !key.starts_with("slot-"));
        Ok(())
    }

    // ---- 快捷方式浏览（F04/F17/F25：真实文件/文件夹入口） ----

    /// 请求浏览一个快捷方式/程序/URL 文件。宿主没有提供浏览器时返回
    /// Ok(None)：调用方保留手动输入，不报错。
    pub fn browse_shortcut_file(
        &mut self,
        host: &mut dyn SettingsHost,
    ) -> Result<Option<String>, String> {
        host.pick_shortcut_file()
    }

    /// 请求浏览一个文件夹目标。
    pub fn browse_shortcut_folder(
        &mut self,
        host: &mut dyn SettingsHost,
    ) -> Result<Option<String>, String> {
        host.pick_shortcut_folder()
    }

    /// 新增空槽（F17：追加到末尾，总计最多 20）。
    pub fn add_empty_slot(&mut self) -> Result<u32, String> {
        self.require_writable()?;
        let mut profile = self.profile();
        if profile.slot_count >= MAX_SLOT_COUNT {
            return Err(format!(
                "槽位已达上限 {MAX_SLOT_COUNT}：不能再新增（spec F17 不提供扩容入口）"
            ));
        }
        let slot = profile.slot_count;
        profile.slot_count += 1;
        let mut binding = SlotBinding::default();
        binding.slot = slot;
        profile.shortcuts.push(binding);
        profile.shortcuts.sort_by_key(|b| b.slot);
        self.replace_profile(profile);
        Ok(slot)
    }

    /// 删除槽位（F17a），沿用主控的完整身份映射规则。
    pub fn delete_slot(&mut self, slot: u32) -> Result<(), String> {
        self.require_writable()?;
        let (next, selected) = after_slot_deletion(self.profile(), slot)?;
        self.adopt_slot_deletion(slot, next, selected);
        Ok(())
    }

    /// 只保存槽位删除；其他编辑草稿保留，保存失败时原编辑状态保持不变。
    pub fn delete_slot_and_save(
        &mut self,
        slot: u32,
        source: &dyn ConfigSource,
    ) -> Result<SavedReceipt, String> {
        self.require_writable()?;
        let (next, selected) = after_slot_deletion(self.profile(), slot)?;
        let base = self.edit_baseline(&self.settings);
        let mut candidate = base.clone();
        let profile = candidate.profile_mut(&self.monitor_id)
            .ok_or_else(|| "请先保存屏幕配置".to_owned())?;
        crate::app_state::slot_ops::remove_slot(profile, slot)?;
        let receipt = self.save_slot_edit(base, candidate, source)?;
        self.adopt_slot_deletion(slot, next, selected);
        Ok(receipt)
    }

    fn adopt_slot_deletion(&mut self, slot: u32, profile: MonitorProfile, selected: u32) {
        self.replace_profile(profile);
        self.selected_slot = Some(selected);
        // A numeric slot key at or after the deletion may now belong to a
        // different item. Keep unrelated drafts and unchanged earlier slots.
        self.drafts.retain(|key, _| !key.strip_prefix("slot-")
            .and_then(|tail| tail.split_once('-'))
            .and_then(|(index, _)| index.parse::<u32>().ok())
            .is_some_and(|index| index >= slot));
    }

    /// 拖动排序提交（F17b）：按稳定槽位身份一次提交新的显示顺序。
    ///
    /// 与 move_slot 的区别只在**入口**：拖拽算出 (from, to) 后调这里；
    /// 前移/后移按钮也走这里。两者共用同一套身份重映射，不存在第二条实现。
    ///
    /// 写入失败沿用现有失败回执（spec F17b 末句），且**不改基线**：
    /// 回滚到提交前的 profile，不留半排序配置。
    pub fn apply_drop(
        &mut self,
        from: u32,
        to: u32,
        source: Option<&dyn ConfigSource>,
    ) -> Result<bool, String> {
        let before = self.profile();
        let selected_before = self.selected_slot;
        if from == to {
            return Ok(false);
        }
        self.move_slot(from, to)?;
        if let Some(source) = source {
            let base = self.edit_baseline(&self.settings);
            let mut candidate = base.clone();
            let result = match candidate.profile_mut(&self.monitor_id) {
                Some(profile) if profile.slot_count == before.slot_count => {
                    profile.layout.icon_order = self.profile().layout.icon_order;
                    self.save_slot_edit(base, candidate, source).map(|_| ())
                }
                _ => Err("请先保存该槽位的增删".into()),
            };
            if let Err(e) = result {
                self.restore_profile(before);
                self.selected_slot = selected_before;
                return Err(e);
            }
        }
        Ok(true)
    }

    /// 移动槽位（F17b 的前移/后移键盘操作也走这里）。
    pub fn move_slot(&mut self, from: u32, to: u32) -> Result<(), String> {
        self.require_writable()?;
        let mut profile = self.profile();
        if from >= profile.slot_count || to >= profile.slot_count {
            return Err(format!(
                "槽位移动越界：{from} → {to}（当前 {} 个槽位）",
                profile.slot_count
            ));
        }
        if from == to {
            return Ok(());
        }
        let mut order = super::reset::display_slots(&profile);
        let moved = order.remove(from as usize);
        order.insert(to as usize, moved);
        let order: Vec<_> = order.into_iter().map(|slot| format!("i{}", slot + 1)).collect();
        crate::app_state::slot_ops::reorder_slots(&mut profile, &order)?;
        self.replace_profile(profile);
        self.selected_slot = Some(moved);
        Ok(())
    }

    /// 绑定目标到空槽（F04/F17）。source 由用户选择，解析交给 host。
    pub fn bind_slot(
        &mut self,
        slot: u32,
        source: &str,
        name: &str,
        kind: &str,
        host: &mut dyn SettingsHost,
    ) -> Result<(), String> {
        self.require_writable()?;
        if source.trim().is_empty() {
            return Err("绑定来源为空".to_string());
        }
        let member = host
            .resolve_shortcut(source)
            .map_err(|e| format!("解析 {source} 失败：{e}"))?;
        let mut profile = self.profile();
        if slot >= profile.slot_count {
            return Err(format!(
                "槽位 {slot} 不存在（当前 {} 个槽位）",
                profile.slot_count
            ));
        }
        if profile
            .shortcuts
            .iter()
            .any(|b| b.slot == slot && !b.source.trim().is_empty())
        {
            return Err(format!(
                "槽位 {slot} 已有绑定：请先移除再绑定（不替换已有绑定）"
            ));
        }
        let id = binding_id_for(source);
        let binding = SlotBinding {
            id,
            slot,
            name: if name.trim().is_empty() {
                member.name.clone()
            } else {
                name.trim().to_string()
            },
            source: source.trim().to_string(),
            kind: if kind.trim().is_empty() {
                member.kind.clone()
            } else {
                kind.trim().to_string()
            },
            resolved_target: member.resolved_target.clone(),
            program_mode: Some(ProgramMode::Single),
            programs: Some(vec![member]),
            ..SlotBinding::default()
        };
        profile.shortcuts.retain(|b| b.slot != slot);
        profile.shortcuts.push(binding);
        profile.shortcuts.sort_by_key(|b| b.slot);
        self.replace_profile(profile);
        self.selected_slot = Some(slot);
        Ok(())
    }

    /// F16：把设置窗口外部拖入的单个目标绑定到空槽，并纳入同一次保存事务。
    ///
    /// 解析/校验复用 `bind_slot`（F04 的真实目标、成员与名称）；保存复用
    /// `save_slot_binding`（只提交该槽位）。保存失败时把内存草稿回滚到拖入前，
    /// 磁盘由 `save_edit` 保证原子，因此不会留下半绑定配置，也不会顺带提交
    /// 同一窗口里其他未保存的编辑。
    pub fn bind_dropped_slot(
        &mut self,
        slot: u32,
        source: &str,
        host: &mut dyn SettingsHost,
        config_source: &dyn ConfigSource,
    ) -> Result<(), String> {
        self.require_writable()?;
        let source = source.trim();
        if source.is_empty() {
            return Err("拖入的目标路径为空".to_string());
        }
        let derived = binding_id_for(source);
        if self.profile().shortcuts.iter().any(|b| b.id == derived) {
            return Err(format!("该目标已绑定在别处（id {derived}）"));
        }
        let before = self.profile();
        self.bind_slot(slot, source, "", "", host)?;
        if let Err(error) = self.save_slot_binding(slot, config_source) {
            self.replace_profile(before);
            return Err(error);
        }
        Ok(())
    }

    /// F16 v1.27：左栏批量拖入。所有目标先解析、校验并去重，再一次性保存；
    /// 任一失败整批不写，也不替换已有绑定、不增加槽位。
    pub fn bind_dropped_slots(
        &mut self,
        assignments: &[(u32, String)],
        host: &mut dyn SettingsHost,
        config_source: &dyn ConfigSource,
    ) -> Result<(), String> {
        self.require_writable()?;
        if assignments.is_empty() {
            return Err("没有可绑定的拖入目标".to_string());
        }
        let before = self.profile();
        let mut slots = Vec::with_capacity(assignments.len());
        let mut seen_slots = std::collections::BTreeSet::new();
        let mut seen_ids = std::collections::BTreeSet::new();
        for (slot, source) in assignments {
            let source = source.trim();
            if source.is_empty() {
                return Err("拖入的目标路径为空".to_string());
            }
            if !seen_slots.insert(*slot) {
                return Err(format!("同一批拖入重复落到槽位 {slot}"));
            }
            let derived = binding_id_for(source);
            if !seen_ids.insert(derived.clone()) {
                return Err(format!("同一批拖入包含重复目标：{source}"));
            }
            if before.shortcuts.iter().any(|b| {
                !b.source.trim().is_empty()
                    && (b.id == derived || b.source.eq_ignore_ascii_case(source))
            }) {
                return Err(format!("该目标已绑定在别处（id {derived}）"));
            }
            slots.push(*slot);
        }
        for (slot, source) in assignments {
            if let Err(error) = self.bind_slot(*slot, source.trim(), "", "", host) {
                self.replace_profile(before);
                return Err(error);
            }
        }
        if let Err(error) = self.save_slot_bindings(&slots, config_source) {
            self.replace_profile(before);
            return Err(error);
        }
        Ok(())
    }

    /// F16 v1.27：右栏批量拖入。全部来源先解析并加入当前槽位的程序组，再一次性
    /// 保存；空槽直接以拖入项建组，已有首成员、顺序与图标外观保持不变。
    pub fn add_dropped_members(
        &mut self,
        slot: u32,
        sources: &[String],
        host: &mut dyn SettingsHost,
        config_source: &dyn ConfigSource,
    ) -> Result<(), String> {
        self.require_writable()?;
        if sources.is_empty() {
            return Err("没有可加入的程序".to_string());
        }
        let before = self.profile();
        if slot >= before.slot_count {
            return Err(format!("槽位 {slot} 不存在（当前 {} 个槽位）", before.slot_count));
        }
        // 本次是否在空槽上建组：只有新建组才生成新的唯一绑定 id，
        // 已有组（含其 id）一律不动。
        let new_group = before
            .shortcuts
            .iter()
            .find(|binding| binding.slot == slot)
            .is_none_or(|binding| {
                binding.source.trim().is_empty()
                    && binding.programs.as_ref().is_none_or(|members| members.is_empty())
            });
        // 空槽可能还没有 binding 条目：先补一条空绑定，add_member 才能落组。
        if !before.shortcuts.iter().any(|binding| binding.slot == slot) {
            let mut profile = before.clone();
            let mut binding = SlotBinding::default();
            binding.slot = slot;
            profile.shortcuts.push(binding);
            profile.shortcuts.sort_by_key(|binding| binding.slot);
            self.replace_profile(profile);
        }
        for source in sources {
            let source = source.trim();
            if source.is_empty() {
                self.replace_profile(before);
                return Err("拖入的目标路径为空".to_string());
            }
            if let Err(error) = self.add_member(slot, source, host) {
                self.replace_profile(before);
                return Err(error);
            }
        }
        // 空槽建组后补齐旧式单目标字段，界面与 Dock 都按「已绑定」识别；
        // 已有组的首成员与顺序不动。
        let mut profile = self.profile();
        // 新组的唯一 id 先按只读视图算好（需要看其它槽位是否已占用），
        // 再进可变借用写入。F25 允许同一程序作为不同组的首成员，
        // 因此不能直接沿用 binding_id_for(source)（Dock 按 id 启动/查图）。
        let unique_id = new_group.then(|| {
            let source = profile
                .shortcuts
                .iter()
                .find(|binding| binding.slot == slot)
                .and_then(|binding| binding.programs.as_ref().and_then(|members| members.first()))
                .map(|first| first.source.clone())
                .unwrap_or_default();
            Self::unique_binding_id(&source, &profile)
        });
        if let Some(binding) = profile.shortcuts.iter_mut().find(|binding| binding.slot == slot) {
            if let Some(id) = unique_id {
                binding.id = id;
            }
            binding.program_mode = Some(ProgramMode::Multiple);
        }
        self.replace_profile(profile);
        if let Err(error) = self.save_slot_bindings(&[slot], config_source) {
            self.replace_profile(before);
            return Err(error);
        }
        Ok(())
    }

    /// 新组的唯一持久绑定 id。
    ///
    /// 优先沿用 `binding_id_for`（既有稳定摘要）；该 id 已被本屏其他槽位占用时，
    /// 在来源后加序号再摘要，直到不冲突。结果只由来源与占用情况决定，重新打开
    /// 同一份配置不会漂移；已占用槽位的 id 一律不改。
    fn unique_binding_id(source: &str, profile: &MonitorProfile) -> String {
        let taken = |id: &str| {
            profile
                .shortcuts
                .iter()
                .any(|binding| !binding.id.is_empty() && binding.id == id)
        };
        let base = binding_id_for(source);
        if !taken(&base) {
            return base;
        }
        let mut attempt = 0u32;
        loop {
            let candidate = binding_id_for(&format!("{source}#{attempt}"));
            if !taken(&candidate) {
                return candidate;
            }
            attempt += 1;
        }
    }

    /// 移除绑定（F17：只清空绑定，不删除槽位；F21：移除绑定保留独立文字外观）。
    pub fn unbind_slot(&mut self, slot: u32) -> Result<(), String> {
        self.require_writable()?;
        let mut profile = self.profile();
        if !profile.shortcuts.iter().any(|b| b.slot == slot) {
            return Ok(());
        }
        let mut replacement = SlotBinding::default();
        replacement.slot = slot;
        profile.shortcuts.retain(|b| b.slot != slot);
        profile.shortcuts.push(replacement);
        profile.shortcuts.sort_by_key(|b| b.slot);
        self.replace_profile(profile);
        Ok(())
    }

    /// 修改绑定名称。
    pub fn rename_slot(&mut self, slot: u32, name: &str) -> Result<(), String> {
        self.require_writable()?;
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("名称不能为空".to_string());
        }
        let owned = trimmed.to_string();
        self.with_binding(slot, move |binding| {
            binding.name = owned.clone();
            Ok(())
        })
    }

    /// 切换单/多程序模式（F25：保留成员与外观）。
    pub fn set_program_mode(&mut self, slot: u32, mode: ProgramMode) -> Result<(), String> {
        self.require_writable()?;
        self.with_binding(slot, |binding| {
            binding.program_mode = Some(mode);
            if binding.programs.is_none() && !binding.source.trim().is_empty() {
                // 旧绑定转多程序时，原目标成为首成员。
                binding.programs = Some(legacy_member_of(binding));
            }
            // F25：模式切换**不清除**已存图标来源 —— 单程序只展示首成员，
            // 切回多程序时原来的 Member/All 选择仍然有效。
            Ok(())
        })
    }

    /// 组内追加成员（F25：每组 1–20 项，重复目标拒绝）。
    pub fn add_member(
        &mut self,
        slot: u32,
        source: &str,
        host: &mut dyn SettingsHost,
    ) -> Result<(), String> {
        self.require_writable()?;
        let member = host
            .resolve_shortcut(source)
            .map_err(|e| format!("解析 {source} 失败：{e}"))?;
        self.with_binding(slot, move |binding| {
            let mut members = binding
                .programs
                .clone()
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| legacy_member_of(binding));
            if members.len() >= MAX_PROGRAMS_PER_GROUP {
                return Err(format!("每组最多 {MAX_PROGRAMS_PER_GROUP} 项"));
            }
            // v1.27：组内按 config::member_key_of（目标 + 参数 + 工作目录，跨
            // .lnk/.exe 归一、路径大小写）判重，并保留按 source 与成员身份的
            // 既有安全校验（无解析数据时 source 就是唯一身份）。
            let key = member_key_of(&member);
            if members.iter().any(|m| {
                m.source.eq_ignore_ascii_case(member.source.trim())
                    || m.member_id == member.member_id
                    || member_key_of(m) == key
            }) {
                return Err(format!("组内已有同一目标 {}", member.source));
            }
            members.push(member);
            binding.programs = Some(members);
            binding.program_mode = Some(ProgramMode::Multiple);
            Ok(())
        })
    }

    /// 组内移除成员（F25：删除末成员后清空绑定并保留文字）。
    pub fn remove_member(&mut self, slot: u32, member_id: &str) -> Result<(), String> {
        self.require_writable()?;
        let target = member_id.to_string();
        self.with_binding(slot, move |binding| {
            let mut members = binding
                .programs
                .clone()
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| legacy_member_of(binding));
            members.retain(|m| m.member_id != target);
            if members.is_empty() {
                binding.programs = None;
                binding.program_mode = None;
                binding.group_icon = GroupIconField::default();
                binding.source.clear();
                binding.kind = "exe".to_string();
                binding.resolved_target = None;
            } else {
                // F25：删掉的正好是已选图标来源时回落到首成员；
                // 删别人则**保留**已存选择（不重置）。
                if matches!(
                    binding.group_icon.known.as_ref(),
                    Some(GroupIcon::Member { member_id, .. }) if *member_id == target
                ) {
                    binding.group_icon = GroupIconField::default();
                }
                binding.programs = Some(members);
            }
            Ok(())
        })
    }

    /// 组内上移/下移成员（F25）。
    pub fn move_member(&mut self, slot: u32, member_id: &str, delta: i32) -> Result<(), String> {
        self.require_writable()?;
        let target = member_id.to_string();
        self.with_binding(slot, move |binding| {
            let mut members = binding
                .programs
                .clone()
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| legacy_member_of(binding));
            let Some(index) = members.iter().position(|m| m.member_id == target) else {
                return Err(format!("成员 {target} 不在该槽位"));
            };
            let next = index as i32 + delta;
            if next < 0 || next as usize >= members.len() {
                return Ok(());
            }
            let moved = members.remove(index);
            members.insert(next as usize, moved);
            binding.programs = Some(members);
            Ok(())
        })
    }

    // ---- F25 图标来源选择（独立于模式与文字外观） ----

    /// 读某槽的图标来源选择（未选过 = 首成员）。
    pub fn group_icon_of(&self, slot: u32) -> GroupIconChoice {
        self.profile()
            .shortcuts
            .iter()
            .find(|b| b.slot == slot)
            .map(GroupIconChoice::of)
            .unwrap_or_default()
    }

    /// 设置某槽的图标来源选择。
    ///
    /// 三条约束：
    /// 1. `Member` 必须指向**该 binding 内**的稳定成员 ID（跨组/不存在一律拒绝）；
    /// 2. 已存的未知字段（groupIcon 对象里的额外键）原样保留；
    /// 3. 只改选择本身 —— 不动启动模式、不动成员、不动文字/图片外观，也不因为
    ///    当前是单程序模式而拒绝保存（切到多程序后选择仍然生效）。
    pub fn set_group_icon(&mut self, slot: u32, choice: GroupIconChoice) -> Result<(), String> {
        self.require_writable()?;
        self.with_binding(slot, |binding| update_group_icon(binding, choice))
    }

    pub fn begin_slot_icon_draft(&self, slot: u32) -> Result<SlotIconDraft, String> {
        let profile = self.profile();
        if slot >= profile.slot_count {
            return Err(format!("槽位 {} 不存在", slot + 1));
        }
        let binding = bound_slot(&profile, slot).cloned();
        let appearance = profile.slot_appearance.get(&format!("i{}", slot + 1)).cloned();
        Ok(SlotIconDraft {
            monitor_id: profile.id,
            slot,
            image_path: binding.as_ref().and_then(|binding| binding.user_icon_override.clone()),
            mode: if appearance.is_some() { SlotIconMode::Text } else { SlotIconMode::Image },
            text: appearance.as_ref().map(|item| item.text.clone()).unwrap_or_default(),
            foreground: appearance.as_ref().map(|item| item.foreground.clone())
                .unwrap_or_else(|| "#FFFFFFFF".into()),
            background: appearance.as_ref().map(|item| item.background.clone())
                .unwrap_or_else(|| "#333333FF".into()),
            binding,
            appearance,
            group_choice: None,
        })
    }

    /// The same slot projection is used for before-save rendering and commit.
    pub fn preview_slot_icon_draft(&self, draft: &SlotIconDraft) -> Result<MonitorProfile, String> {
        let mut profile = self.profile();
        draft.apply_to(&mut profile)?;
        Ok(profile)
    }

    pub fn save_slot_icon_draft(
        &mut self,
        draft: &SlotIconDraft,
        source: &dyn ConfigSource,
    ) -> Result<SavedReceipt, String> {
        self.require_writable()?;
        let latest = source.load();
        if latest.is_read_only() || !latest.settings.profile(&self.monitor_id)
            .is_some_and(|profile| draft.matches(profile))
        {
            return Err("已保存的槽位绑定或外观已变化，请重新打开图标编辑".into());
        }
        let previous = self.profile();
        let preview = self.preview_slot_icon_draft(draft)?;
        self.replace_profile(preview);
        match self.save_slot_icon(draft.slot, source) {
            Ok(receipt) => Ok(receipt),
            Err(error) => {
                self.restore_profile(previous);
                Err(error)
            }
        }
    }

    /// 写槽位文字外观（F21）。
    pub fn set_slot_text_appearance(
        &mut self,
        slot: u32,
        text: &str,
        foreground: &str,
        background: &str,
    ) -> Result<(), String> {
        self.require_writable()?;
        let foreground =
            super::colors::parse_color_input(foreground).map_err(|e| format!("字色：{e}"))?;
        let background =
            super::colors::parse_color_input(background).map_err(|e| format!("底色：{e}"))?;
        let text = text.trim();
        if text.is_empty() {
            return Err("文字不能为空：清空文字请用「恢复默认」".to_string());
        }
        if self.profile().slot_count <= slot {
            return Err(format!("槽位 {slot} 不存在"));
        }
        let mut profile = self.profile();
        profile.slot_appearance.insert(
            format!("i{}", slot + 1),
            SlotAppearance {
                kind: "text".to_string(),
                text: text.to_string(),
                foreground,
                background,
                unknown: serde_json::Map::new(),
            },
        );
        self.replace_profile(profile);
        Ok(())
    }

    /// 清除某槽的自定义外观（F21「恢复默认」/「重置图标」：只清当前槽）。
    pub fn clear_slot_appearance(&mut self, slot: u32) -> Result<(), String> {
        self.require_writable()?;
        let mut profile = self.profile();
        profile.slot_appearance.remove(&format!("i{}", slot + 1));
        if let Some(binding) = profile.shortcuts.iter_mut().find(|b| b.slot == slot) {
            binding.user_icon_override = None;
        }
        self.replace_profile(profile);
        Ok(())
    }

    // ---- F11 音效 ----

    /// 当前屏的音效设置。
    ///
    /// 没配过时返回**产品缺省**（关闭 / 音量 50 / bright），而不是 None：
    /// 界面需要一组可显示、可试听的值；落盘仍然只在用户改过时写
    /// （`MonitorProfile::sound` 是 Option，稀疏存储的语义不变）。
    pub fn sound(&self) -> SoundSettings {
        self.profile().sound.clone().unwrap_or_else(default_sound)
    }

    /// 写音效设置（启用、音量 0–100、音色只认 bright/soft/deep）。
    ///
    /// 音量越界会被夹取（与 config::parse_sound 同一区间），音色不认识则
    /// 直接拒绝 —— 静默改成 bright 会让用户以为选了别的声音。
    pub fn set_sound(&mut self, sound: SoundSettings) -> Result<(), String> {
        self.require_writable()?;
        let name = sound.name.trim().to_lowercase();
        if !matches!(name.as_str(), "bright" | "soft" | "deep") {
            return Err(format!(
                "未知音色 {}：只接受 bright / soft / deep",
                sound.name
            ));
        }
        if !sound.volume.is_finite() {
            return Err("音量必须是有限数值".to_string());
        }
        let mut profile = self.profile();
        profile.sound = Some(SoundSettings {
            enabled: sound.enabled,
            volume: sound.volume.clamp(0.0, 100.0).round(),
            name,
        });
        self.replace_profile(profile);
        self.last_error = None;
        Ok(())
    }

    /// 恢复默认音效（删键 = 回到产品缺省）。
    pub fn reset_sound(&mut self) -> Result<(), String> {
        self.require_writable()?;
        let mut profile = self.profile();
        profile.sound = None;
        self.replace_profile(profile);
        Ok(())
    }

    /// 试听音效：**只出声，不写配置、不改启用状态**。
    ///
    /// 失败不写 last_error：试听失败不该把页脚变成「保存失败」。
    pub fn preview_sound(&mut self, host: &mut dyn SettingsHost) -> Result<(), String> {
        let sound = self.sound();
        host.preview_sound(&sound)
    }

    /// 设置自定义图标路径（F05）。
    pub fn set_slot_icon_override(&mut self, slot: u32, path: Option<&str>) -> Result<(), String> {
        self.require_writable()?;
        let path = checked_icon_path(path)?;
        self.with_binding(slot, move |binding| {
            binding.user_icon_override = path.clone();
            Ok(())
        })
    }

    // ---- 全局操作（F19 / F27） ----

    /// 刷新外部真实状态（开机自启、热键）。失败只记录，不阻断编辑。
    pub fn refresh_host_state(&mut self, host: &mut dyn SettingsHost) {
        self.refresh_autostart(host);
        self.hotkey_state = host.hotkey_state();
        self.hotkey_draft = shortcuts::display_hotkey(
            self.settings
                .quick_summon
                .as_ref()
                .and_then(|q| q.shortcut.as_deref()),
        );
    }

    pub fn refresh_autostart(&mut self, host: &mut dyn SettingsHost) {
        self.autostart = match host.autostart_state() {
            Ok(state) => state,
            Err(detail) => AutostartState::Unknown { detail },
        };
    }

    /// 请求开关开机自启（F19）。失败保留真实状态并回执错误。
    pub fn request_autostart(
        &mut self,
        enabled: bool,
        host: &mut dyn SettingsHost,
    ) -> Result<(), String> {
        match host.set_autostart(enabled) {
            Ok(state) => {
                self.autostart = state;
                self.last_error = None;
                Ok(())
            }
            Err(e) => {
                self.last_error = Some(format!("开机自启操作失败：{e}"));
                // 失败时必须回到**真实**状态；查询失败就保留上一次确认过的值，
                // 绝不允许界面显示一个没发生过的切换。
                if let Ok(state) = host.autostart_state() {
                    self.autostart = state;
                }
                Err(e)
            }
        }
    }

    /// 设置热键草稿文本（不提交）。
    pub fn set_hotkey_draft(&mut self, text: &str) {
        self.hotkey_draft = text.to_string();
    }

    pub fn has_summon_configuration(&self) -> bool {
        self.settings.quick_summon.as_ref().is_some_and(|entry| entry.enabled || entry.shortcut.is_some())
    }

    /// 请求登记快捷唤出（F27）。失败保留原有效登记。
    pub fn apply_summon(
        &mut self,
        enabled: bool,
        host: &mut dyn SettingsHost,
    ) -> Result<(), String> {
        let hotkey = if enabled {
            match shortcuts::parse_hotkey(&self.hotkey_draft) {
                Ok(hotkey) => Some(hotkey),
                Err(e) => {
                    self.last_error = Some(e.clone());
                    return Err(e);
                }
            }
        } else {
            None
        };
        match host.request_hotkey(hotkey.as_ref()) {
            Ok(state) => {
                self.hotkey_state = state.clone();
                // 只有真正登记成功才把配置写成启用（不把「已登记」写进配置）。
                if let HotkeyState::Registered { hotkey: registered } = &state {
                    let mut settings = self.settings.clone();
                    let entry = settings
                        .quick_summon
                        .get_or_insert_with(QuickSummonSettings::default);
                    entry.enabled = true;
                    entry.shortcut = Some(registered.clone());
                    self.settings = settings;
                    self.last_error = None;
                } else if !enabled {
                    let mut settings = self.settings.clone();
                    if let Some(entry) = settings.quick_summon.as_mut() {
                        entry.enabled = false;
                        entry.shortcut = None;
                    }
                    self.settings = settings;
                    self.hotkey_draft.clear();
                    self.drafts.remove("hotkey");
                    self.last_error = None;
                }
                Ok(())
            }
            Err(e) => {
                self.last_error = Some(format!("快捷唤出热键登记失败：{e}"));
                self.hotkey_state = host.hotkey_state();
                Err(e)
            }
        }
    }

    // ---- 保存 ----

    /// 保存当前编辑屏。
    ///
    /// 成功：更新基线并写成功回执；失败：**不改变基线**，写错误回执，
    /// 草稿保留供用户重试（spec §6「不得留下虚假的已保存状态」）。
    pub fn save(&mut self, source: &dyn ConfigSource) -> Result<SavedReceipt, String> {
        if let Some(reason) = &self.read_only_reason {
            let message = format!("当前屏只读，无法保存：{reason}");
            self.last_error = Some(message.clone());
            return Err(message);
        }
        let Some(current) = self.settings.profile(&self.monitor_id).cloned() else {
            let message = "当前配置里没有这一屏的条目：不能凭空创建并保存".to_string();
            self.last_error = Some(message.clone());
            return Err(message);
        };
        // 只回写当前屏：其余屏原样。
        let mut next = self.settings.clone();
        if let Some(slot) = next.profile_mut(&self.monitor_id) {
            *slot = current;
        }
        normalize_settings(&mut next);
        // 编辑前基线：单屏视角用本屏基线，整份配置用「已加载/已提交」的那份。
        // 生产的 save_edit 用它做并发检测与合并；夹具默认实现忽略它。
        let baseline = self.edit_baseline(&next);
        self.saving = true;
        self.saving_seq += 1;
        let result = source.save_edit(&baseline, &next);
        self.saving = false;
        match result {
            Ok(committed) => {
                // 采用**实际落盘**的配置：生产事务可能因为合并其他窗口的
                // 独立变更而返回与 candidate 不同的结果。若在这里硬用 candidate，
                // 界面就会显示一份磁盘上不存在的配置。
                let mut committed = committed;
                normalize_settings(&mut committed);
                self.settings = committed;
                self.baseline = self.settings.profile(&self.monitor_id).cloned();
                let receipt = SavedReceipt {
                    at_seq: self.saving_seq,
                    monitor_id: self.monitor_id.clone(),
                    location: source.location(),
                };
                self.last_saved = Some(receipt.clone());
                self.last_error = None;
                Ok(receipt)
            }
            Err(e) => {
                self.last_error = Some(format!("保存失败：{e}"));
                Err(e)
            }
        }
    }

    /// Submit the edited icon without publishing other parameter, binding or
    /// layout drafts that are still open in the same Settings window.
    pub fn save_slot_icon(
        &mut self,
        slot: u32,
        source: &dyn ConfigSource,
    ) -> Result<SavedReceipt, String> {
        self.require_writable()?;
        let base = self.edit_baseline(&self.settings);
        let mut candidate = base.clone();
        let current = self.profile();
        let next = candidate.profile_mut(&self.monitor_id)
            .ok_or_else(|| "请先保存屏幕配置".to_owned())?;
        if slot >= current.slot_count || slot >= next.slot_count {
            return Err("请先保存该槽位的增删或排序".into());
        }
        let mut prior_binding = next.shortcuts.iter_mut().find(|binding| {
            binding.slot == slot && !binding.source.trim().is_empty()
        });
        let draft_binding = current.shortcuts.iter().find(|binding| {
            binding.slot == slot && !binding.source.trim().is_empty()
        });
        match (prior_binding.as_deref_mut(), draft_binding) {
            (Some(prior), Some(draft)) if prior.id == draft.id && prior.source == draft.source => {
                prior.user_icon_override = draft.user_icon_override.clone();
                prior.group_icon = draft.group_icon.clone();
            }
            (None, None) => {}
            _ => return Err("请先保存该槽位的绑定".into()),
        }
        let key = format!("i{}", slot + 1);
        if let Some(appearance) = current.slot_appearance.get(&key) {
            next.slot_appearance.insert(key, appearance.clone());
        } else {
            next.slot_appearance.remove(&key);
        }
        self.save_slot_edit(base, candidate, source)
    }

    /// 原子提交多个槽位的绑定：只把这些槽位从当前草稿复制进基线，其它未保存
    /// 编辑（参数、其它槽位）保持原样。
    pub fn save_slot_bindings(
        &mut self,
        slots: &[u32],
        source: &dyn ConfigSource,
    ) -> Result<SavedReceipt, String> {
        self.require_writable()?;
        let base = self.edit_baseline(&self.settings);
        let mut candidate = base.clone();
        let current = self.profile();
        let next = candidate.profile_mut(&self.monitor_id)
            .ok_or_else(|| "请先保存屏幕配置".to_owned())?;
        for slot in slots {
            if *slot >= current.slot_count || *slot >= next.slot_count {
                return Err("请先保存该槽位的增删或排序".into());
            }
            next.shortcuts.retain(|binding| binding.slot != *slot);
            next.shortcuts.extend(current.shortcuts.iter().filter(|binding| binding.slot == *slot).cloned());
        }
        next.shortcuts.sort_by_key(|binding| binding.slot);
        self.save_slot_edit(base, candidate, source)
    }

    pub fn save_slot_binding(
        &mut self,
        slot: u32,
        source: &dyn ConfigSource,
    ) -> Result<SavedReceipt, String> {
        self.save_slot_bindings(&[slot], source)
    }

    fn save_slot_edit(
        &mut self,
        base: Settings,
        candidate: Settings,
        source: &dyn ConfigSource,
    ) -> Result<SavedReceipt, String> {
        self.saving = true;
        self.saving_seq += 1;
        let result = source.save_edit(&base, &candidate);
        self.saving = false;
        match result {
            Ok(_) => {
                self.baseline = candidate.profile(&self.monitor_id).cloned();
                let receipt = SavedReceipt {
                    at_seq: self.saving_seq,
                    monitor_id: self.monitor_id.clone(),
                    location: source.location(),
                };
                self.last_error = None;
                self.last_saved = Some(receipt.clone());
                Ok(receipt)
            }
            Err(error) => {
                self.last_error = Some(format!("保存槽位失败：{error}"));
                Err(error)
            }
        }
    }

    /// 一次保存的「编辑前基线」。
    ///
    /// 取法：以当前内存配置为底，把当前屏换回**本屏基线**（进入编辑、
    /// 上次保存成功或放弃时的快照）。这样基线同时表达两件事：
    /// 其他屏是已加载的原始内容，本屏是用户开始编辑前的样子。
    fn edit_baseline(&self, candidate: &Settings) -> Settings {
        let mut baseline = candidate.clone();
        match &self.baseline {
            Some(entry) => {
                if let Some(slot) = baseline.profile_mut(&self.monitor_id) {
                    *slot = entry.clone();
                }
            }
            None => {
                baseline.monitors.retain(|m| m.id != self.monitor_id);
            }
        }
        normalize_settings(&mut baseline);
        baseline
    }

    /// 放弃草稿（回到基线）。
    pub fn discard(&mut self) {
        self.settings = if let Some(baseline) = &self.baseline {
            let mut settings = self.settings.clone();
            if let Some(slot) = settings.profile_mut(&self.monitor_id) {
                *slot = baseline.clone();
            }
            settings
        } else {
            let mut settings = self.settings.clone();
            settings.monitors.retain(|m| m.id != self.monitor_id);
            settings
        };
        self.hotkey_draft = shortcuts::display_hotkey(
            self.settings.quick_summon.as_ref().and_then(|entry| entry.shortcut.as_deref()),
        );
        self.selected_slot = None;
        self.last_error = None;
    }

    /// 导出（F13/F18）：走主控的文件对话框，导出整份配置。
    pub fn export_to(
        &mut self,
        host: &mut dyn SettingsHost,
        source: &dyn ConfigSource,
    ) -> Result<ExportReceipt, String> {
        let path = match host.pick_export_file("astradock-settings.json") {
            Ok(Some(path)) => path,
            Ok(None) => return Err("已取消导出".to_string()),
            Err(e) => {
                self.last_error = Some(format!("导出失败：{e}"));
                return Err(e);
            }
        };
        self.export_to_path(&path, source)
    }

    /// 已由异步文件选择器取得路径后的导出；不再次弹框。
    pub fn export_to_path(
        &mut self,
        path: &Path,
        source: &dyn ConfigSource,
    ) -> Result<ExportReceipt, String> {
        let result = source.export_bytes().and_then(|bytes| {
            crate::config::write_bytes_atomic(&path, &bytes)?;
            Ok(ExportReceipt {
                path: path.display().to_string(),
                bytes: bytes.len(),
            })
        });
        match result {
            Ok(receipt) => {
                self.last_error = None;
                Ok(receipt)
            }
            Err(e) => {
                self.last_error = Some(format!("导出失败：{e}"));
                Err(e)
            }
        }
    }

    /// 导入（F18）：先备份、再校验；失败不改内存状态。
    pub fn import_from(
        &mut self,
        host: &mut dyn SettingsHost,
        source: &dyn ConfigSource,
    ) -> Result<ImportReceipt, String> {
        let picked = match host.pick_import_file() {
            Ok(picked) => picked,
            Err(e) => {
                self.last_error = Some(format!("选择导入文件失败：{e}"));
                return Err(e);
            }
        };
        let Some(path) = picked else {
            return Err("已取消导入".to_string());
        };
        self.import_from_path(&path, source)
    }

    /// 已由异步文件选择器取得路径后的导入；不再次弹框。
    pub fn import_from_path(
        &mut self,
        path: &Path,
        source: &dyn ConfigSource,
    ) -> Result<ImportReceipt, String> {
        let text = match crate::config::import::read_import_file(path) {
            Ok(text) => text,
            Err(error) => {
                let message = error.message().to_owned();
                self.last_error = Some(message.clone());
                return Err(message);
            }
        };
        let payload = match crate::config::validate_import_text(&text) {
            Ok(payload) => payload,
            Err(e) => {
                let message = format!("导入校验失败：{}", e.message());
                self.last_error = Some(message.clone());
                return Err(message);
            }
        };
        let current = self.settings.clone();
        let (mut candidate, summary) = payload.apply_to(&current, Some(self.monitor_id.as_str()));
        normalize_settings(&mut candidate);

        // 导入必须走来源自己的事务：生产的「备份 + 原子替换」在一步里完成，
        // 不能先把内存改掉、再等 UI 普通 save（那会让普通 save 的基线里
        // 已经包含导入结果，等于把「导入前配置」这个回退点冲掉）。
        let committed = match source.import_transaction(&text, Some(self.monitor_id.as_str())) {
            Some(Ok(committed)) => committed,
            Some(Err(e)) => {
                let message = format!("导入未写入：{e}");
                self.last_error = Some(message.clone());
                return Err(message);
            }
            // 来源不支持导入事务：只改内存（夹具/测试的兼容路径），
            // 由调用方随后普通保存；基线保持导入前的状态。
            None => {
                self.settings = candidate;
                self.source_read_only = None;
                self.read_only_reason = read_only_reason_for(&self.settings, &self.monitor_id);
                self.last_error = None;
                return Ok(ImportReceipt {
                    path: path.display().to_string(),
                    summary,
                });
            }
        };
        let mut committed = committed;
        normalize_settings(&mut committed);
        self.settings = committed;
        self.baseline = self.settings.profile(&self.monitor_id).cloned();
        self.read_only_reason = read_only_reason_for(&self.settings, &self.monitor_id);
        self.last_error = None;
        Ok(ImportReceipt {
            path: path.display().to_string(),
            summary,
        })
    }

    /// 生成预览快照（交给宿主，不写盘、不启动）。
    pub fn preview(&mut self, host: &mut dyn SettingsHost) -> Result<PreviewSnapshot, String> {
        let snapshot = self.build_preview();
        host.preview_snapshot(&snapshot)
            .map_err(|e| format!("预览宿主拒绝了本次快照：{e}"))?;
        self.preview_seq += 1;
        Ok(snapshot)
    }

    /// 显示顺序：按 layout.iconOrder 规范化，补齐缺失槽位。
    ///
    /// 规则（与 reset::display_slots 同一套语义，这里额外对外暴露为公开
    /// 模型方法，供预览与宿主命中换算共用）：
    /// 1. 只认落在 `0..slotCount` 的合法槽位身份，去重；
    /// 2. 顺序按 iconOrder 给定；
    /// 3. iconOrder 没列到的槽位按槽位号升序补在后面（配置不完整时也不丢槽）。
    pub fn display_order(&self) -> Vec<u32> {
        super::reset::display_slots(&self.profile())
    }

    /// 构造预览快照（不依赖 host，可单测）。
    pub fn build_preview(&self) -> PreviewSnapshot {
        let profile = self.profile();
        let mut params_out = BTreeMap::new();
        for spec in params::PARAMS {
            match spec.kind {
                params::ParamKind::Bool => {
                    let value = params::effective_bool(&profile.params, spec.key);
                    params_out.insert(spec.key.to_string(), if value { 1.0 } else { 0.0 });
                }
                params::ParamKind::Number { .. } => {
                    let value = if spec.key == "cornerRadius" {
                        params::effective_number(&profile.params, spec.key)
                    } else {
                        params::profile_number(&profile, spec.key)
                    };
                    params_out.insert(
                        spec.key.to_string(),
                        value,
                    );
                }
            }
        }
        let style = profile
            .layout
            .dock_style
            .clone()
            .unwrap_or_else(|| "original".to_string());
        let vertical = params::effective_number(&profile.params, "layoutMode") >= 1.5;

        // 显示顺序：按 iconOrder 规范化并补齐（与 Dock 的可见顺序同源）。
        let display_order = super::reset::display_slots(&profile);
        let mut slots = Vec::with_capacity(profile.slot_count as usize);
        for slot in &display_order {
            let slot = *slot;
            let binding = profile.shortcuts.iter().find(|b| b.slot == slot);
            // 文字外观按**稳定槽位身份**取，不跟数组下标走。
            let appearance = profile
                .slot_appearance
                .get(&format!("i{}", slot + 1))
                .cloned();
            let bound = binding
                .map(|b| !b.source.trim().is_empty())
                .unwrap_or(false);
            // 显示名：文字外观优先（F21「文字优先于图片外观」），其次绑定名。
            // 这条对**文字空槽**同样成立：它在 Dock 上是一个真实图标，
            // 预览不能把它画成默认数字圆环。
            let label = match &appearance {
                Some(appearance) => appearance.text.clone(),
                None => binding
                    .map(|b| {
                        if b.name.trim().is_empty() {
                            format!("槽位 {}", slot + 1)
                        } else {
                            b.name.clone()
                        }
                    })
                    .unwrap_or_else(|| format!("槽位 {}", slot + 1)),
            };
            slots.push(PreviewSlot {
                slot,
                label,
                binding_id: binding.map(|b| b.id.clone()).filter(|id| !id.is_empty()),
                appearance,
                program_mode: binding.and_then(|b| b.program_mode),
                member_count: binding
                    .map(|b| legacy_member_of(b).len())
                    .unwrap_or_default(),
                empty: !bound,
                group_icon: binding
                    .map(GroupIconChoice::of)
                    .filter(|choice| *choice != GroupIconChoice::Primary),
            });
        }
        // 标志簇用 clusterAnchor（F28f：默认屏幕中央），标准样式用 layout.anchor。
        let cluster_anchor = profile.layout.cluster_anchor;
        let is_cluster = style == "orbit";
        let anchor = if is_cluster {
            cluster_anchor.unwrap_or(Anchor { x: 0.5, y: 0.5 })
        } else {
            profile.layout.anchor
        };
        PreviewSnapshot {
            monitor_id: self.monitor_id.clone(),
            dock_style: style,
            slot_count: profile.slot_count,
            vertical,
            anchor,
            dock_anchor: profile.layout.anchor,
            cluster_anchor,
            params: params_out,
            slots,
            display_order,
            selected_slot: self.selected_slot,
            read_only: true,
        }
    }

    /// 当前屏的原始配置（预览/测试用）。
    pub fn raw_settings(&self) -> &Settings {
        &self.settings
    }

    /// 保存到指定目录（主控接线前的显式入口，便于测试与隔离夹具）。
    pub fn save_to(&mut self, config_dir: &Path) -> Result<SavedReceipt, String> {
        let source = DirectoryConfigSource::new(config_dir.to_path_buf(), None);
        self.save(&source)
    }

    /// 配置落盘路径（展示用）。
    pub fn settings_path_for(config_dir: &Path) -> std::path::PathBuf {
        settings_path(config_dir)
    }

    /// 原子写工具：主控可在受控恢复路径里复用。
    pub fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
        write_bytes_atomic(target, bytes)
    }

    /// 页面顺序（导航用）。
    pub fn pages() -> &'static [Page] {
        &Page::ALL
    }

    /// 某页要用到的参数描述（外观页/行为页/高级页）。
    pub fn parameter_specs(page: Page) -> Vec<&'static ParamSpec> {
        params::PARAMS
            .iter()
            .filter(|p| match p.page {
                params::ParamPage::Appearance => page == Page::Appearance,
                params::ParamPage::Behavior => page == Page::Behavior,
                params::ParamPage::Advanced => page == Page::Advanced,
            })
            .collect()
    }

    /// 设置窗口主题（F13d）：立即作用于本次会话，可选落盘由主控决定。
    pub fn set_window_theme(&mut self, choice: super::theme::WindowThemeChoice) {
        self.window_theme = choice;
    }

    /// 设置窗口主题的持久化请求；返回是否写成功（失败不阻断界面）。
    pub fn persist_window_theme(&mut self, config_dir: &Path) -> bool {
        crate::config::write_window_theme(config_dir, self.window_theme)
    }

    // ---- 内部 ----

    fn require_writable(&self) -> Result<(), String> {
        if let Some(reason) = &self.read_only_reason {
            return Err(format!("当前屏只读：{reason}"));
        }
        Ok(())
    }

    /// 受检替换：先验证新 profile 归一化后仍然自洽，再落进内存。
    ///
    /// 返回 Err 表示**没有写入**；调用方据此回滚。
    fn replace_profile_checked(
        &mut self,
        profile: MonitorProfile,
        previous: &MonitorProfile,
    ) -> Result<(), String> {
        if profile.slot_count == 0 {
            return Err("重置后的槽位数不能为 0".to_string());
        }
        if profile.slot_count > crate::config::MAX_SLOT_COUNT {
            return Err(format!(
                "重置后的槽位数 {} 超过上限 {}",
                profile.slot_count,
                crate::config::MAX_SLOT_COUNT
            ));
        }
        if profile.shortcuts.len() as u32 > profile.slot_count {
            return Err(format!(
                "重置后绑定数 {} 超过槽位数 {}",
                profile.shortcuts.len(),
                profile.slot_count
            ));
        }
        // 绑定 slot 必须是 0..slot_count 的唯一值。
        let mut seen: Vec<u32> = Vec::new();
        for binding in &profile.shortcuts {
            if binding.slot >= profile.slot_count {
                return Err(format!("绑定槽位 {} 越界", binding.slot));
            }
            if seen.contains(&binding.slot) {
                return Err(format!("绑定槽位 {} 重复", binding.slot));
            }
            seen.push(binding.slot);
        }
        let _ = previous;
        self.replace_profile(profile);
        Ok(())
    }

    /// 回滚到给定 profile（重置失败路径专用，不再做校验）。
    fn restore_profile(&mut self, profile: MonitorProfile) {
        self.replace_profile(profile);
    }

    fn replace_profile(&mut self, profile: MonitorProfile) {
        let id = profile.id.clone();
        let mut next = self.settings.clone();
        if let Some(existing) = next
            .monitors
            .iter_mut()
            .find(|m| m.id.eq_ignore_ascii_case(&id))
        {
            *existing = profile;
        } else {
            next.monitors.push(profile);
        }
        normalize_settings(&mut next);
        self.settings = next;
    }

    fn with_binding<F>(&mut self, slot: u32, f: F) -> Result<(), String>
    where
        F: FnOnce(&mut SlotBinding) -> Result<(), String>,
    {
        let mut profile = self.profile();
        if slot >= profile.slot_count {
            return Err(format!(
                "槽位 {slot} 不存在（当前 {} 个槽位）",
                profile.slot_count
            ));
        }
        if !profile.shortcuts.iter().any(|b| b.slot == slot) {
            profile.shortcuts.push(SlotBinding {
                slot,
                ..SlotBinding::default()
            });
            profile.shortcuts.sort_by_key(|b| b.slot);
        }
        let binding = profile
            .shortcuts
            .iter_mut()
            .find(|b| b.slot == slot)
            .expect("刚补建的槽位必然存在");
        f(binding)?;
        self.replace_profile(profile);
        Ok(())
    }
}

/// 产品缺省音效（F11：关闭、音量 50、bright）。
fn default_sound() -> SoundSettings {
    SoundSettings::default()
}

/// 把绑定展开成成员列表（F25 唯一真源：programs，缺省回落单成员）。
pub fn legacy_member_of(binding: &SlotBinding) -> Vec<ProgramMember> {
    crate::config::programs_of(binding)
}

/// 选一个存在的屏幕作为编辑对象。**不凭空创建**：
/// 依次尝试 primary → 启用屏 → 任一非空 id → 空 id（代表「目标未知」）。
fn pick_monitor(settings: &Settings, monitor_ids: &[String], primary_id: Option<&str>) -> String {
    if let Some(primary) = primary_id {
        if settings.profile(primary).is_some() {
            return primary.to_string();
        }
        if monitor_ids.iter().any(|id| id == primary) {
            return primary.to_string();
        }
    }
    if let Some(first) = monitor_ids.iter().find(|id| settings.profile(id).is_some()) {
        return first.clone();
    }
    if let Some(first) = settings
        .monitors
        .iter()
        .find(|m| m.enabled && !m.id.is_empty())
    {
        return first.id.clone();
    }
    if let Some(first) = settings.monitors.iter().find(|m| !m.id.is_empty()) {
        return first.id.clone();
    }
    String::new()
}

/// 只读判据：只在「这一屏真的不能写」时返回原因。
fn read_only_reason_for(settings: &Settings, monitor_id: &str) -> Option<String> {
    let profile = settings.profile(monitor_id)?;
    if let Some(marker) = &profile.cap_exceeded_marker {
        return Some(format!(
            "本屏有 {} 个槽位超出当前上限 {}，已保留原配置备份，请裁定保留哪些",
            marker.original_slot_count, marker.limit
        ));
    }
    if profile.slot_count > MAX_SLOT_COUNT || profile.shortcuts.len() as u32 > MAX_SLOT_COUNT {
        return Some(format!(
            "本屏有槽位超出当前上限 {MAX_SLOT_COUNT}：在显式裁定前不允许写回"
        ));
    }
    None
}
