//! 配置层：schema 4 的**单一 Rust 配置所有者**（spec §4「配置权威」）。
//!
//! 负责 schema 4 校验、旧版迁移、未知字段保留和原子写入；保存每屏及全局配置、
//! 绑定、稳定槽位与成员身份、顺序、文字和自定义资源。
//!
//! # 给主控的接线面
//!
//! 这是一个**独立纯逻辑模块**：不依赖 GPUI、不碰 Win32、不知道窗口与显示器。
//! 主控只需要：
//!
//! 1. 在 `poc/gpui/src/lib.rs` 加 `pub mod config;`（共享文件由主控管理）；
//! 2. 在 `Cargo.toml` 的 `[dependencies]` 加 `serde`（features = ["derive"]）与
//!    `serde_json`（版本取现有锁定的 1.0.229 / 1.0.154）；
//! 3. 用 [`io::load_from_dir_with_primary`] 读、[`io::save_to_dir`] 写，
//!    `config_dir` 由应用层用 `app_config_dir()` 解析后显式传入。
//!
//! 本模块**不解析** `%APPDATA%`、不读环境变量、不缓存全局状态：所有路径都是
//! 参数。测试与验收因此可以只使用隔离目录或纳管夹具副本。
//!
//! # 分层
//!
//! ```text
//! types.rs    数据模型与逐字段宽松/严格解析（单向依赖的根）
//! sha256.rs   绑定 id 的摘要（复用已锁定 sha2，与 legacy id_for 逐字节一致）
//! migrate.rs  schema 0/1/2/3 -> 4 迁移链（纯 JSON 变换）
//! normalize.rs 载入归一化、超限标记、程序组语义与判重
//! parse.rs    文本 -> Settings（降级、超限检测、落盘序列化）
//! io.rs       显式配置目录的原子读/写、备份、只读守卫
//! import.rs   导入校验 / 导出 / 受控恢复
//! ```
//!
//! # 三条贯穿全模块的纪律
//!
//! 1. **不猜**：坏形状当没配过（字段级）、或不降级整份配置（外观级），
//!    只有启动真源（`programs`）走 fail-closed 整份降级。
//! 2. **不丢**：未知字段在根/屏/绑定/成员/外观五层各有载体，写出时原样带回。
//! 3. **不覆盖**：高版本只读、超限只读、坏文件先备份、迁移先备份、导入先备份。

pub mod cap_resolve;
pub mod import;
pub mod io;
pub mod migrate;
pub mod normalize;
pub mod parse;
pub mod sha256;
pub mod theme;
pub mod types;

// ---- 数据模型 ----
pub use types::{
    canonical_rgba, is_slot_id, is_slot_id_in_cap, normalize_offset_fraction,
    normalize_slot_count, parse_desktop_layer, parse_dock_style, parse_group_icon,
    parse_monitor_target, parse_program_members, parse_quick_summon,
    parse_resolved_target_value, parse_scroll, parse_slot_appearance, parse_slot_appearance_map,
    parse_sound, slot_index_of_id, synthetic_member_id, Anchor, AppKind, CapExceededInfo,
    CapExceededMarker, CapReducedSlots, DesktopLayer, EffectiveGroupIcon, GroupIcon,
    GroupIconField, Layout, MonitorProfile, MonitorTarget, ProgramMember, ProgramMode,
    QuickSummonSettings, ScrollState, Settings, SlotAppearance, SlotBinding, SoundSettings,
    DEFAULT_SLOT_COUNT, MAX_GROUP_ICON_WARNINGS, MAX_PROGRAMS_PER_GROUP, MAX_SLOT_COUNT,
    SCHEMA_VERSION,
};

// ---- 解析与归一化 ----
pub use normalize::{
    append_empty_slot, effective_group_icon, first_program_group_error, member_key_of, next_empty_slot,
    normalize_profile_appearance, normalize_profile_programs, normalize_profile_scroll,
    normalize_profile_slots, normalize_program_binding, normalize_settings, program_group_error,
    program_mode_of, programs_of, settings_have_excess,
};
pub use parse::{
    detect_cap_exceeded_raw, group_icon_warnings, parse, parse_with_primary, to_pretty,
    LoadOutcome,
};

// ---- 迁移 ----
pub use migrate::{
    declared_version, kind_from_ext, migrate, migration_happened, resolve_legacy_monitor_id,
};

// ---- 文件 IO ----
pub use io::{
    bad_backup_path, cap_backup_path, classify_disk_state, import_backup_path, load_from_dir,
    load_from_dir_with_primary, migration_backup_path, recover_settings_from_import,
    save_to_dir, settings_path, write_bytes_atomic, DiskState,
};

// ---- 导入 / 导出 ----
pub use import::{
    export_to_path, import_from_path, import_guard_note, read_import_file, read_only_reason,
    validate_import_text, ImportError, ImportOutcome, ImportPayload, ImportStage, ImportSummary,
    MAX_IMPORT_BYTES,
};

// ---- 稳定 id ----
pub use sha256::{binding_id_for, sha256_hex};

// ---- 设置窗口主题（F13d，本地偏好，不进 settings.json） ----
pub use theme::{
    read_window_theme, theme_path, write_window_theme, ResolvedWindowTheme, WindowThemeChoice,
    THEME_FILE_NAME,
};
