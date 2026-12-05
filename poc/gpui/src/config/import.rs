//! 导入 / 导出：三个「点到磁盘」的动作（校验、写入、回滚）。
//!
//! ## 导入是最容易破坏用户数据的动作
//!
//! 保存走的是「用户刚改的那个值」，最坏丢一次改动。导入走的是「一个外部文件
//! 覆盖全部设置」，最坏丢全部绑定与视觉参数。所以顺序被刻意钉死为：
//!
//! ```text
//! 读文件 -> 校验(内存) -> 备份 -> 原子写 -> 返回新配置
//!    ^ 任何一步失败，磁盘上的 settings.json 一个字节都不动
//! ```
//!
//! **校验用独立的 validate_import_text，不复用加载解析。** 两者语义相反：
//!
//! | | 加载解析 | 导入校验 |
//! |---|---|---|
//! | 坏文件 | 降级到默认值 + 备份 + 继续启动 | 拒绝，原配置不动 |
//! | 缺 schemaVersion | 按 v0 处理并迁移 | 拒绝 |
//! | 未来版本 | 降级启动（程序得先能开） | 拒绝 |

use std::{fs::File, io::Read, path::Path};

use super::io::{
    classify_disk_state, import_backup_path, read_only_guard_note, recover_settings_from_import,
    save_to_dir, settings_path, write_bytes_atomic, DiskState,
};
use super::normalize::{first_program_group_error, normalize_settings};
use super::parse::{detect_cap_exceeded_raw, parse_with_primary, to_pretty};
use super::types::{Settings, SCHEMA_VERSION};

/// 导入文件大小上限。误选一个几 GB 的文件时，`read_to_string` 会先吃满内存
/// 再失败 —— 表现是设置窗口卡死几十秒、期间没有任何提示。
pub const MAX_IMPORT_BYTES: u64 = 16 * 1024 * 1024;

/// 失败发生在哪一步。前端据此决定提示措辞。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportStage {
    Parse,
    Version,
    Shape,
    Write,
}

impl ImportStage {
    /// 稳定字符串，进 IPC 载荷。不要改成中文 —— 前端要按它分支。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::Version => "version",
            Self::Shape => "shape",
            Self::Write => "write",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Parse => "文件读取或解析失败",
            Self::Version => "版本检查未通过",
            Self::Shape => "字段校验未通过",
            Self::Write => "写入失败",
        }
    }
}

/// 导入失败原因。`detail` 必须包含具体位置（如 shortcuts[3].id）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportError {
    pub stage: ImportStage,
    pub detail: String,
}

impl ImportError {
    pub fn new(stage: ImportStage, detail: impl Into<String>) -> Self {
        Self {
            stage,
            detail: detail.into(),
        }
    }

    /// 可直接显示给用户的一句话。
    pub fn message(&self) -> String {
        format!("{}：{}", self.stage.label(), self.detail)
    }
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

/// 校验结果里的一句话摘要，用于成功提示（「已导入 12 个快捷方式」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSummary {
    pub shortcuts: usize,
    pub params: usize,
    pub monitors: usize,
}

impl ImportSummary {
    pub fn of(s: &Settings) -> Self {
        Self {
            shortcuts: s.monitors.iter().map(|m| m.shortcuts.len()).sum(),
            params: s.monitors.iter().map(|m| m.params.len()).sum(),
            monitors: s.monitors.len(),
        }
    }
}

/// 导入成功的结果。
#[derive(Debug, Clone)]
pub struct ImportOutcome {
    pub settings: Settings,
    pub summary: ImportSummary,
    /// 备份路径。当前没有配置文件可备份时为 None（首次启动 + 立刻导入）。
    pub backup: Option<std::path::PathBuf>,
    /// 被导入的文件路径，供 UI 显示「从哪来的」。
    pub source: std::path::PathBuf,
}

/// 导入文件的**作用范围**（spec F18）。不能合并成「都是替换全部」。
///
/// | 版本 | 动作 | 理由 |
/// |---|---|---|
/// | schema 2 / 3 / 4 | 整份替换 monitors | 文件里有每块屏的完整意图 |
/// | schema 1 | 只替换当前编辑屏那一份 | 旧文件里没有「哪块屏」的概念，
/// |        | 整体替换会清空用户导入后在别的屏上配的一切 |
#[derive(Debug, Clone)]
pub enum ImportPayload {
    Full(Box<Settings>),
    LegacySingleProfile(Box<super::types::MonitorProfile>),
}

impl ImportPayload {
    /// 把这份导入结果合并到现有配置。`target` 是当前编辑屏 id（只有 legacy 分支用）。
    pub fn apply_to(self, current: &Settings, target: Option<&str>) -> (Settings, ImportSummary) {
        match self {
            ImportPayload::Full(incoming) => {
                let summary = ImportSummary::of(&incoming);
                (*incoming, summary)
            }
            ImportPayload::LegacySingleProfile(mut profile) => {
                // 目标缺失时不猜：空 id 的保留项比「随便找一块屏写进去」安全得多。
                profile.id = target.unwrap_or("").to_string();
                super::normalize::normalize_profile_slots(&mut profile);
                let mut merged = current.clone();
                match merged.monitors.iter_mut().find(|m| {
                    !profile.id.is_empty() && m.id.eq_ignore_ascii_case(&profile.id)
                }) {
                    Some(existing) => *existing = (*profile).clone(),
                    None => merged.monitors.push((*profile).clone()),
                }
                let summary = ImportSummary {
                    shortcuts: profile.shortcuts.len(),
                    params: profile.params.len(),
                    monitors: 1,
                };
                (merged, summary)
            }
        }
    }
}

/// 校验一份导入来源的 JSON 文本。纯函数（不碰磁盘）。
pub fn validate_import_text(text: &str) -> Result<ImportPayload, ImportError> {
    let raw: serde_json::Value = serde_json::from_str(text).map_err(|e| {
        ImportError::new(ImportStage::Parse, format!("JSON 解析失败（{e}）"))
    })?;
    let obj = raw.as_object().ok_or_else(|| {
        ImportError::new(
            ImportStage::Shape,
            format!(
                "配置的最外层必须是对象 {{...}}，当前是 {}",
                json_type_name(&raw)
            ),
        )
    })?;

    // 版本：as_u64 同时拒掉负数、小数与字符串 —— 三种写法在这里都是错的。
    let version_value = obj.get("schemaVersion").ok_or_else(|| {
        ImportError::new(
            ImportStage::Version,
            "缺少 schemaVersion 字段。本产品导出的配置文件一定带它；没有这个字段的文件无法确定格式版本".to_string(),
        )
    })?;
    let version = version_value.as_u64().ok_or_else(|| {
        ImportError::new(
            ImportStage::Version,
            format!(
                "schemaVersion 必须是非负整数，当前是 {}",
                json_type_name(version_value)
            ),
        )
    })?;
    if version > u64::from(SCHEMA_VERSION) {
        return Err(ImportError::new(
            ImportStage::Version,
            format!(
                "配置版本 {version} 高于本程序支持的 {SCHEMA_VERSION}。拒绝导入（按旧格式解读会丢掉新版本的字段语义）；你现在的配置未受影响",
            ),
        ));
    }
    if version == 0 {
        return Err(ImportError::new(
            ImportStage::Version,
            "schemaVersion = 0 是早已淘汰的格式，本程序已不再支持导入".to_string(),
        ));
    }

    // 导入源超限一律拒绝：没有裁定 UI 之前，超限数据没有任何安全落盘方式。
    if let Some(info) = detect_cap_exceeded_raw(text) {
        return Err(ImportError::new(
            ImportStage::Shape,
            format!(
                "导入文件有屏位超出上限 {}（{} 槽 / {} 绑定），在裁定流程就绪前禁止导入（当前配置未被改动）",
                info.limit, info.original_slot_count, info.original_binding_count
            ),
        ));
    }

    // 版本分流：schema 1 只替换当前编辑屏；schema 2 起整份替换。
    if version < 2 {
        return validate_legacy_import(obj).map(ImportPayload::LegacySingleProfile);
    }

    validate_monitors_field(obj)?;

    // 交给 serde 做最终结构转换。上面已经把用户可能写错的地方都查过了，
    // 剩下的失败只可能是类型宽窄问题（如 slot 超出 u32）。
    let document = super::migrate::migrate(raw.clone(), version as u32, None);
    let mut settings: Settings = serde_json::from_value(document).map_err(|e| {
        ImportError::new(ImportStage::Shape, format!("结构转换失败（{e}）"))
    })?;

    // 程序组的语义校验（F25）：导入路径漏了这条，畸形组会一路放行并写盘，
    // 之后每次启动读回都降级成默认值，用户看到「导入成功」然后配置变回默认。
    if let Some(reason) = first_program_group_error(&settings) {
        return Err(ImportError::new(ImportStage::Shape, reason));
    }

    normalize_settings(&mut settings);
    settings.schema_version = SCHEMA_VERSION;
    Ok(ImportPayload::Full(Box::new(settings)))
}

/// 逐屏校验 monitors[]（schema 2 起）。path 前缀一律写进错误详情。
fn validate_monitors_field(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ImportError> {
    let monitors = obj.get("monitors").ok_or_else(|| {
        ImportError::new(
            ImportStage::Shape,
            "配置必须带 monitors 数组（每块屏一份配置）".to_string(),
        )
    })?;
    let arr = monitors.as_array().ok_or_else(|| {
        ImportError::new(
            ImportStage::Shape,
            format!("monitors 必须是数组 []，当前是 {}", json_type_name(monitors)),
        )
    })?;
    let mut seen_profiles: Vec<&str> = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let m = item.as_object().ok_or_else(|| {
            ImportError::new(
                ImportStage::Shape,
                format!(
                    "monitors[{i}] 必须是对象 {{...}}，当前是 {}",
                    json_type_name(item)
                ),
            )
        })?;
        let id = m.get("id").and_then(|v| v.as_str()).ok_or_else(|| {
            ImportError::new(
                ImportStage::Shape,
                format!("monitors[{i}] 缺少字符串字段 id（显示器稳定标识）"),
            )
        })?;
        // 空 id 是合法的（目标未知但保留），但只允许一份。
        if !id.is_empty() {
            if seen_profiles.iter().any(|x| x.eq_ignore_ascii_case(id)) {
                return Err(ImportError::new(
                    ImportStage::Shape,
                    format!("monitors[{i}].id 与前面某项重复（{id}）"),
                ));
            }
            seen_profiles.push(id);
        }
        if let Some(on) = m.get("enabled") {
            if on.as_bool().is_none() {
                return Err(ImportError::new(
                    ImportStage::Shape,
                    format!(
                        "monitors[{i}].enabled 必须是 true/false，当前是 {}",
                        json_type_name(on)
                    ),
                ));
            }
        }
        if let Some(count) = m.get("slotCount") {
            if count.as_u64().is_none() {
                return Err(ImportError::new(
                    ImportStage::Shape,
                    format!(
                        "monitors[{i}].slotCount 必须是非负整数，当前是 {}",
                        json_type_name(count)
                    ),
                ));
            }
            // 槽位上限：导入一份 40 槽配置不在这里拒 —— F18a 的整条链路
            // （备份 + 只读 + 裁定）会处理它；上面的超限守卫已经拦下了这一类。
        }
        if let Some(sc) = m.get("shortcuts") {
            validate_shortcut_array(sc, &format!("monitors[{i}].shortcuts"))?;
        }
        if let Some(layout) = m.get("layout") {
            validate_layout(layout, &format!("monitors[{i}].layout"))?;
        }
        if let Some(params) = m.get("params") {
            if !params.is_object() {
                return Err(ImportError::new(
                    ImportStage::Shape,
                    format!(
                        "monitors[{i}].params 必须是对象 {{...}}，当前是 {}",
                        json_type_name(params)
                    ),
                ));
            }
        }
        if let Some(appearance) = m.get("slotAppearance") {
            validate_slot_appearance(appearance, &format!("monitors[{i}].slotAppearance"))?;
        }
    }
    Ok(())
}

/// 校验 shortcuts 数组：四个必填字符串字段 + id 唯一 + slot 非负整数。
fn validate_shortcut_array(sc: &serde_json::Value, path: &str) -> Result<(), ImportError> {
    let arr = sc.as_array().ok_or_else(|| {
        ImportError::new(
            ImportStage::Shape,
            format!("{path} 必须是数组 []，当前是 {}", json_type_name(sc)),
        )
    })?;
    let mut seen_ids: Vec<&str> = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let b = item.as_object().ok_or_else(|| {
            ImportError::new(
                ImportStage::Shape,
                format!("{path}[{i}] 必须是对象 {{...}}，当前是 {}", json_type_name(item)),
            )
        })?;
        for key in ["id", "name", "source", "kind"] {
            let v = b.get(key).ok_or_else(|| {
                ImportError::new(
                    ImportStage::Shape,
                    format!("{path}[{i}] 缺少 {key} 字段（四个必填字段：id / name / source / kind）"),
                )
            })?;
            if v.as_str().is_none() {
                return Err(ImportError::new(
                    ImportStage::Shape,
                    format!("{path}[{i}].{key} 必须是字符串，当前是 {}", json_type_name(v)),
                ));
            }
        }
        let id = b["id"].as_str().unwrap_or_default();
        if id.is_empty() {
            return Err(ImportError::new(
                ImportStage::Shape,
                format!("{path}[{i}].id 不能是空字符串"),
            ));
        }
        if seen_ids.contains(&id) {
            return Err(ImportError::new(
                ImportStage::Shape,
                format!("{path}[{i}].id 与前面某条重复（{id}）"),
            ));
        }
        seen_ids.push(id);

        let slot = b.get("slot").ok_or_else(|| {
            ImportError::new(ImportStage::Shape, format!("{path}[{i}] 缺少 slot 字段"))
        })?;
        if slot.as_u64().is_none() {
            return Err(ImportError::new(
                ImportStage::Shape,
                format!(
                    "{path}[{i}].slot 必须是非负整数，当前是 {}",
                    json_type_name(slot)
                ),
            ));
        }
        if let Some(icon) = b.get("userIconOverride") {
            if !icon.is_null() && icon.as_str().is_none() {
                return Err(ImportError::new(
                    ImportStage::Shape,
                    format!(
                        "{path}[{i}].userIconOverride 必须是字符串或 null，当前是 {}",
                        json_type_name(icon)
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// 校验 layout：anchor 若存在必须是 {x,y} 数字。
fn validate_layout(layout: &serde_json::Value, path: &str) -> Result<(), ImportError> {
    let l = layout.as_object().ok_or_else(|| {
        ImportError::new(
            ImportStage::Shape,
            format!("{path} 必须是对象 {{...}}，当前是 {}", json_type_name(layout)),
        )
    })?;
    let Some(anchor) = l.get("anchor") else {
        return Ok(());
    };
    let a = anchor.as_object().ok_or_else(|| {
        ImportError::new(
            ImportStage::Shape,
            format!("{path}.anchor 必须是对象 {{x, y}}，当前是 {}", json_type_name(anchor)),
        )
    })?;
    for axis in ["x", "y"] {
        if let Some(v) = a.get(axis) {
            if !v.is_number() {
                return Err(ImportError::new(
                    ImportStage::Shape,
                    format!("{path}.anchor.{axis} 必须是数字，当前是 {}", json_type_name(v)),
                ));
            }
        }
    }
    Ok(())
}

/// 校验 slotAppearance：键必须是稳定槽位身份；条目必须是合法文字外观。
///
/// 这里拒绝而不是丢弃坏条目：用户手上有一份原始文件，拒绝并指出具体条目，
/// 他还能改回来；悄悄丢掉再整体落盘，等于用一次导入覆盖掉他文件里的原值。
fn validate_slot_appearance(
    appearance: &serde_json::Value,
    path: &str,
) -> Result<(), ImportError> {
    let map = appearance.as_object().ok_or_else(|| {
        ImportError::new(
            ImportStage::Shape,
            format!("{path} 必须是对象 {{iN: {{...}}}}，当前是 {}", json_type_name(appearance)),
        )
    })?;
    for (key, entry) in map {
        if !super::types::is_slot_id(key) {
            return Err(ImportError::new(
                ImportStage::Shape,
                format!("{path} 的键 {key:?} 不是合法槽位身份（要 i1..i99）"),
            ));
        }
        let item = entry.as_object().ok_or_else(|| {
            ImportError::new(
                ImportStage::Shape,
                format!("{path}.{key} 必须是对象，当前是 {}", json_type_name(entry)),
            )
        })?;
        if item.get("kind").and_then(|v| v.as_str()) != Some("text") {
            return Err(ImportError::new(
                ImportStage::Shape,
                format!("{path}.{key}.kind 必须是 \"text\"（本版本只支持文字外观）"),
            ));
        }
        let text = item
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if text.is_empty() {
            return Err(ImportError::new(
                ImportStage::Shape,
                format!("{path}.{key}.text 不能为空（空文字表示没有外观，删掉该条目即可）"),
            ));
        }
        for field in ["foreground", "background"] {
            let raw = item
                .get(field)
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    ImportError::new(
                        ImportStage::Shape,
                        format!("{path}.{key}.{field} 必须是颜色字符串（#RRGGBB 或 #RRGGBBAA）"),
                    )
                })?;
            super::types::canonical_rgba(raw).ok_or_else(|| {
                ImportError::new(
                    ImportStage::Shape,
                    format!("{path}.{key}.{field} = {raw:?} 无法规范化为 #RRGGBBAA"),
                )
            })?;
        }
    }
    Ok(())
}

/// schema 1 旧文件：迁移成一份扁平 profile（目标屏由调用方指定）。
fn validate_legacy_import(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<Box<super::types::MonitorProfile>, ImportError> {
    if let Some(sc) = obj.get("shortcuts") {
        validate_shortcut_array(sc, "shortcuts")?;
    }
    if let Some(layout) = obj.get("layout") {
        validate_layout(layout, "layout")?;
    }
    if let Some(params) = obj.get("params") {
        if !params.is_object() {
            return Err(ImportError::new(
                ImportStage::Shape,
                format!("params 必须是对象 {{...}}，当前是 {}", json_type_name(params)),
            ));
        }
    }
    let value = serde_json::Value::Object(obj.clone());
    // 迁移成 schema 2（主屏 id 传 None：legacy 导入的目标屏由命令层指定）。
    let migrated = super::migrate::migrate(value, 1, None);
    let mut settings: Settings = serde_json::from_value(migrated).map_err(|e| {
        ImportError::new(ImportStage::Shape, format!("结构转换失败（{e}）"))
    })?;
    normalize_settings(&mut settings);
    settings.schema_version = SCHEMA_VERSION;
    let mut profile = settings.monitors.into_iter().next().unwrap_or_default();
    // 迁移产出的 id 是空的（没传 primary），调用方会用当前编辑屏覆盖它。
    profile.id.clear();
    Ok(Box::new(profile))
}

/// 读导入来源文件，带大小上限。
pub fn read_import_file(path: &Path) -> Result<String, ImportError> {
    let file = File::open(path).map_err(|error| {
        ImportError::new(ImportStage::Parse, format!("读不到 {}（{error}）", path.display()))
    })?;
    let size = file.metadata().map_err(|error| {
        ImportError::new(ImportStage::Parse, format!("无法检查 {}（{error}）", path.display()))
    })?.len();
    let too_large = |bytes: u64| {
        ImportError::new(
            ImportStage::Parse,
            format!(
                "文件 {:.1} MiB 超过上限 {:.0} MiB",
                bytes as f64 / 1_048_576.0,
                MAX_IMPORT_BYTES as f64 / 1_048_576.0
            ),
        )
    };
    if size > MAX_IMPORT_BYTES {
        return Err(too_large(size));
    }

    // Bound bytes from the open file itself, including when another program
    // appends to it after metadata was read.
    let mut bytes = Vec::with_capacity(size as usize + 1);
    file.take(MAX_IMPORT_BYTES + 1).read_to_end(&mut bytes).map_err(|error| {
        ImportError::new(ImportStage::Parse, format!("读取 {} 失败（{error}）", path.display()))
    })?;
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err(too_large(bytes.len() as u64));
    }
    String::from_utf8(bytes).map_err(|_| {
        ImportError::new(
            ImportStage::Parse,
            format!("{} 不是 UTF-8 文本，请另存为 UTF-8 JSON", path.display()),
        )
    })
}

/// 导出到指定路径（与配置落盘同一条原子写纪律）。
pub fn export_to_path(path: &Path, settings: &Settings) -> Result<(), String> {
    write_bytes_atomic(path, to_pretty(settings).as_bytes())
}

/// 导入：先备份 -> 校验 -> 原子写。
///
/// `target_monitor` 是当前编辑屏的稳定 id（spec F18）。只有命令层知道「当前
/// 编辑对象」，所以参数必须从那里一路传下来；`None` = 没有确定编辑对象，
/// legacy 分支会写一个空 id 的保留项，不猜任何屏。
///
/// 备份在校验之前：用户点「导入」这个动作本身表达的是「我要换一套配置」，
/// 此刻的现配置值得留一份 —— 不管这次导入的文件是好是坏。
pub fn import_from_path(
    config_dir: &Path,
    source: &Path,
    stamp: &str,
    target_monitor: Option<&str>,
) -> Result<ImportOutcome, ImportError> {
    let target = settings_path(config_dir);

    // 1. 先备份当前配置。备份失败就中止 —— 「导入前必须有回退点」是硬要求。
    let backup = if target.exists() {
        let b = import_backup_path(config_dir, stamp);
        std::fs::copy(&target, &b).map_err(|e| {
            ImportError::new(
                ImportStage::Write,
                format!(
                    "备份当前配置到 {} 失败（{e}）；为不损伤现有设置，导入已中止",
                    b.display()
                ),
            )
        })?;
        Some(b)
    } else {
        None
    };

    // 2. 读 + 校验（全在内存里）。失败到这里为止，settings.json 一个字节没动。
    let text = read_import_file(source)?;
    let payload = validate_import_text(&text)?;

    // 目标基线字节：从这里到最终写入之间，settings.json 必须保持不变。
    let target_baseline = std::fs::read(&target).ok();
    let current = parse_with_primary(&String::from_utf8_lossy(&target_baseline.clone().unwrap_or_default()), None).settings;
    let (settings, summary) = payload.apply_to(&current, target_monitor);

    // 3. 原子写。按磁盘状态分流：
    //    - Unreadable（坏 JSON 等）：save_to_dir 的普通通道 fail-closed 会拒，
    //      这正是「用合法导入恢复坏配置」的场景，走受控替换；
    //    - Oversized / Healthy：照旧走 save_to_dir（超限目标它自己会拒）。
    let disk_state = super::io::classify_disk_state(config_dir);
    let write_result = match disk_state {
        DiskState::Unreadable(_) => {
            let baseline = target_baseline.clone().ok_or_else(|| {
                ImportError::new(
                    ImportStage::Write,
                    "目标文件在导入开始后消失，恢复已中止".to_string(),
                )
            })?;
            let stamp_backup = backup.clone().ok_or_else(|| {
                ImportError::new(
                    ImportStage::Write,
                    "目标文件在导入开始后消失，且无本次导入备份可验证，恢复已中止".to_string(),
                )
            })?;
            recover_settings_from_import(config_dir, &settings, &baseline, &stamp_backup)
        }
        _ => save_to_dir(config_dir, &settings),
    };
    if let Err(e) = write_result {
        // 写入失败时目标仍是旧的完整内容（save/recover 都是 tmp + rename）。
        // 若旧文件不存在而备份存在，把备份放回去。
        if let Some(b) = &backup {
            if !target.exists() {
                let _ = std::fs::copy(b, &target);
            }
        }
        return Err(ImportError::new(ImportStage::Write, e));
    }

    Ok(ImportOutcome {
        settings,
        summary,
        backup,
        source: source.to_path_buf(),
    })
}

/// 一份「只读原因」提示文本（供 UI 直接显示）。
pub fn read_only_reason(outcome: &super::parse::LoadOutcome) -> Option<String> {
    if outcome.degraded {
        return outcome.reason.clone();
    }
    outcome.cap_exceeded.as_ref().map(|info| {
        format!(
            "本屏有 {} 个槽位超出当前上限 {}，已保留原配置备份，请裁定保留哪些",
            info.original_slot_count, info.limit
        )
    })
}

/// 供调用方做「导入前提示」的只读说明（磁盘状态 + 是否可安全导入）。
pub fn import_guard_note(config_dir: &Path) -> Option<String> {
    read_only_guard_note(&classify_disk_state(config_dir))
}

fn json_type_name(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "布尔值",
        serde_json::Value::Number(_) => "数字",
        serde_json::Value::String(_) => "字符串",
        serde_json::Value::Array(_) => "数组",
        serde_json::Value::Object(_) => "对象",
    }
}
