//! 配置目录的读写：原子写、备份、失败安全与只读守卫。
//!
//! ## 显式配置目录，不碰真实用户文件
//!
//! 本模块的每一个入口都要求调用方传入 `config_dir`。生产路径由应用层用
//! `app_config_dir()` 解析后传入；测试与验收一律用隔离目录或纳管夹具副本，
//! 绝不读写 `%APPDATA%` 下的真实配置。
//!
//! ## 原子写：同目录唯一临时文件 -> fsync -> 原子替换
//!
//! 直接 `fs::write` 时若在写入中途崩溃，会留下半截 JSON。下次启动读取失败 ->
//! 降级到默认值 -> 用户的全部绑定消失。这是「静默失效」最坏的形态：用户没有
//! 任何操作，配置自己没了。
//!
//! 实现**不删目标文件**：替换走 `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` 语义，
//! 目标名始终指向某个完整文件。先删再 rename 会制造一个真实的丢失窗口
//! （两次系统调用之间目标不存在）。
//!
//! 临时文件用 `tempfile::NamedTempFile`：**每次写入名字唯一**（`CreateNew`），
//! 两个并发写入者不会互相截断；RAII 保证任何失败路径都不留半截文件。
//! 细节见 `write_bytes_atomic` 的注释。
//!
//! ## 保存守卫：三类磁盘状态分开
//!
//! | 磁盘状态 | 普通保存 | 理由 |
//! |---|---|---|
//! | Healthy | 允许 | 正常路径 |
//! | Oversized | **拒绝** | 未裁定的超限数据在原文里，覆盖即丢 |
//! | Unreadable | **拒绝** | 无法证明原文不超限（坏 JSON 不是「超限」） |

use std::path::{Path, PathBuf};

use super::normalize::settings_have_excess;
use super::parse::{detect_cap_exceeded_raw, parse_with_primary, to_pretty, LoadOutcome};
use super::types::{Settings, CapExceededInfo, SCHEMA_VERSION};

/// 配置文件路径：`<config_dir>/settings.json`。
pub fn settings_path(config_dir: &Path) -> PathBuf {
    config_dir.join("settings.json")
}

/// 坏文件备份：`settings.bad.json`。
pub fn bad_backup_path(config_dir: &Path) -> PathBuf {
    config_dir.join("settings.bad.json")
}

/// 超限原文备份：`settings.pre-cap.json`（唯一、不覆盖）。
pub fn cap_backup_path(config_dir: &Path) -> PathBuf {
    config_dir.join("settings.pre-cap.json")
}

/// 迁移前备份：`settings.pre-v4.json`（语义是「配置是好的，只是格式旧」）。
pub fn migration_backup_path(config_dir: &Path) -> PathBuf {
    config_dir.join(format!("settings.pre-v{}.json", super::types::SCHEMA_VERSION))
}

/// 导入前备份：`settings.backup-<stamp>.json`。
pub fn import_backup_path(config_dir: &Path, stamp: &str) -> PathBuf {
    config_dir.join(format!("settings.backup-{stamp}.json"))
}

/// 原子的字节写：同目录**唯一**临时文件 -> fsync -> 原子替换。
///
/// ## 为什么临时文件名必须唯一（本轮复审修正）
///
/// 早先的写法用固定的 `settings.json.tmp`。两个问题都是真实的数据损坏路径：
///
/// 1. **并发截断**：第二个写入者 `File::create` 同一个名字时，会把第一个正在写
///    的临时文件清零。先完成写入的一方随后 rename 出去的就是一份「前半段 + 零」
///    或两份内容拼接的文件 —— 文件看起来是合法 JSON，内容却不是任何一次写入。
/// 2. **失败遗留**：写入或 fsync 失败时提前返回，那条 `?` 会跳过清理，留下一个
///    半截临时文件；下次进程崩溃前它一直在。
///
/// 现在用 `tempfile::NamedTempFile`：
///
/// - 名字由 crate 随机生成（`CreateNew` 语义），两个写入者不可能指向同一个文件；
/// - 句柄带 RAII，任何提前返回（写入失败、fsync 失败、替换失败）都会在 drop 时
///   删除临时文件；
/// - `persist` 在同一目录上做 `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`，
///   目标始终指向某个完整文件，且**失败时原文件一个字节不动**。
///
/// ## 并发写入者的结果语义
///
/// 唯一临时文件名保证两个写入者**不会**读写同一个中间文件，因此不会拼出
/// 「前半段来自 A、后半段来自 B」的内容。但 Windows 的 `MoveFileExW` 在
/// 两个线程同时替换同一目标时，可能让其中一个返回 `拒绝访问` —— 这是
/// **失败**，不是数据损坏：失败方的目标保持原样（仍是另一方的完整写入），
/// 返回的错误也如实说明「原文件保持不变」。
///
/// 本函数**不做重试**：重试策略属于调用方（例如单实例主控可以选择放弃本次
/// 保存并提示），在这里加循环只会把「谁赢了」的语义藏起来。跨进程互斥同样
/// 不在此层（spec：由应用层单实例保证）。
///
/// 导出走的也是同一条纪律（目标文件可能已存在），两处各写一遍迟早漂移。
pub fn write_bytes_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;

    // 打包环境可能把 AppData 重定向到别的卷。先解析一次目录，
    // 让临时文件与目标落在同一个物理目录（跨卷 rename 会失败）。
    let parent = std::fs::canonicalize(parent)
        .map_err(|e| format!("解析配置目录 {} 失败：{e}", parent.display()))?;
    let target = parent.join(target.file_name().ok_or("配置目标缺少文件名")?);

    // 前缀带目标名便于人工辨认；随机后缀保证并发写入者互不干扰。
    let prefix = format!(
        ".{}",
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("settings.json")
    );
    let mut tmp = tempfile::Builder::new()
        .prefix(&prefix)
        .suffix(".tmp")
        .tempfile_in(&parent)
        .map_err(|e| format!("创建临时文件（{} 目录）失败：{e}", parent.display()))?;

    {
        use std::io::Write;
        let file = tmp.as_file_mut();
        file.write_all(bytes)
            .map_err(|e| format!("写入临时文件失败：{e}"))?;
        // 不 fsync 时 rename 完成了但内容还在页缓存里，断电会得到
        // 「文件存在但内容为空」—— 空文件在加载侧按默认处理，又是一次静默丢失。
        file.sync_all()
            .map_err(|e| format!("fsync 临时文件失败：{e}"))?;
    }

    // persist 失败时 `PathPersistError` 带着 NamedTempFile 一起返回，
    // drop 它即删除临时文件 —— 不会有遗留，也不会动到原文件。
    tmp.persist(&target).map_err(|e| {
        format!(
            "替换 {} 失败：{}（原文件保持不变）",
            target.display(),
            e.error
        )
    })?;
    Ok(())
}

/// 读磁盘并分类（保存守卫与恢复通道共用，判据只有这一份）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskState {
    /// 可解析且无任何屏超限。
    Healthy,
    /// 可解析且有屏超限（含原文事实）。
    Oversized(CapExceededInfo),
    FutureVersion(u64),
    /// 读失败 / 非 UTF-8 / JSON 解析失败。`String` 是真实原因。
    Unreadable(String),
}

/// 把磁盘原文分类。空文件/不存在按 Healthy（那是「全新写入」的方向）。
pub fn classify_disk_state(config_dir: &Path) -> DiskState {
    let path = settings_path(config_dir);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return DiskState::Healthy,
        Err(e) => return DiskState::Unreadable(format!("读取失败：{e}")),
    };
    if bytes.is_empty() {
        return DiskState::Healthy;
    }
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => return DiskState::Unreadable(format!("不是 UTF-8 文本：{e}")),
    };
    if text.trim().is_empty() {
        return DiskState::Healthy;
    }
    let raw = match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(value) => value,
        Err(_) => return DiskState::Unreadable("JSON 解析失败".to_string()),
    };
    if let Some(version) = raw.get("schemaVersion").and_then(serde_json::Value::as_u64) {
        if version > u64::from(SCHEMA_VERSION) {
            return DiskState::FutureVersion(version);
        }
    }
    detect_cap_exceeded_raw(&text).map_or(DiskState::Healthy, DiskState::Oversized)
}

/// 按磁盘状态给出「为什么现在不能普通保存」的人读说明（None = 可以保存）。
pub fn read_only_guard_note(state: &DiskState) -> Option<String> {
    match state {
        DiskState::Healthy => None,
        DiskState::FutureVersion(version) => Some(format!(
            "磁盘配置版本 {version} 高于当前支持的 {SCHEMA_VERSION}，只能读取原文件"
        )),
        DiskState::Oversized(info) => Some(format!(
            "磁盘配置有屏位超出上限 {}（{} 槽 / {} 绑定），在裁定保留哪些槽位之前禁止一切保存",
            info.limit, info.original_slot_count, info.original_binding_count
        )),
        DiskState::Unreadable(why) => Some(format!(
            "磁盘配置无法解析（{why}），普通保存已拒绝；请使用「导入」用一份合法配置恢复"
        )),
    }
}


/// 保存到磁盘（带统一守卫）。
pub fn save_to_dir(config_dir: &Path, settings: &Settings) -> Result<(), String> {
    // 第一道：请求自身超限 -> 一律拒（无论磁盘状态）。
    // 没有裁定 UI 之前，没有任何调用方能合法产出一份超限载荷。
    if settings_have_excess(settings) {
        let worst = settings.monitors.iter().fold((0u32, 0u32, 0u32), |acc, m| {
            let bindings = m.shortcuts.len() as u32;
            let max_slot = m.shortcuts.iter().map(|b| b.slot).max().unwrap_or(0);
            let declared = m.slot_count;
            if declared > acc.0 || bindings > acc.1 {
                (declared.max(acc.0), bindings.max(acc.1), max_slot.max(acc.2))
            } else {
                acc
            }
        });
        return Err(format!(
            "请求的配置包含超出上限 {} 的槽位（声明 {} 槽 / {} 条绑定，最大槽位号 {}），禁止创建/保存非安全配置",
            super::types::MAX_SLOT_COUNT,
            worst.0,
            worst.1,
            worst.2
        ));
    }
    // 第二道：磁盘原文分类。
    match classify_disk_state(config_dir) {
        DiskState::Healthy => {}
        state @ DiskState::FutureVersion(_) => {
            return Err(read_only_guard_note(&state).expect("未来版本配置只读"));
        }
        DiskState::Oversized(info) => {
            return Err(format!(
                "磁盘配置有屏位超出上限 {}（{} 槽 / {} 绑定），在裁定保留哪些槽位之前禁止一切保存（第 21 条之后的绑定仍在磁盘原文里，未被改动）",
                info.limit, info.original_slot_count, info.original_binding_count
            ));
        }
        DiskState::Unreadable(why) => {
            // 坏 JSON 只是无法证明安全，普通保存 fail-closed 拒写；
            // 恢复走受控导入（recover_settings_from_import）。
            return Err(format!(
                "磁盘配置无法解析（{why}），无法证明其不含未裁定的超限数据，普通保存已拒绝。请使用「导入」用一份合法配置恢复"
            ));
        }
    }
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("创建配置目录 {} 失败：{e}", config_dir.display()))?;
    write_bytes_atomic(&settings_path(config_dir), to_pretty(settings).as_bytes())
}

/// 普通加载：读文件、解析、超限备份、迁移落盘。
///
/// 顺序被刻意钉死：解析（内存）-> 备份（坏文件 / 超限原文）-> 迁移落盘。
/// 任何一步失败都保留原文件。
pub fn load_from_dir(config_dir: &Path) -> LoadOutcome {
    load_from_dir_with_primary(config_dir, None)
}

/// 与 [`load_from_dir`] 相同，但带上主屏稳定 id 供 v1->v2 迁移使用。
pub fn load_from_dir_with_primary(config_dir: &Path, primary_id: Option<&str>) -> LoadOutcome {
    let path = settings_path(config_dir);
    let before_bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return LoadOutcome {
                settings: Settings::default(),
                degraded: false,
                reason: None,
                backup: None,
                cap_backup: None,
                cap_exceeded: None,
                warnings: Vec::new(),
            }
        }
        Err(e) => {
            return LoadOutcome {
                settings: Settings::default(),
                degraded: true,
                reason: Some(format!("读取 {} 失败：{e}", path.display())),
                backup: None,
                cap_backup: None,
                cap_exceeded: None,
                warnings: Vec::new(),
            }
        }
    };

    // 空文件按默认处理，不当成坏文件 —— 用户误清空很常见。
    let text = match String::from_utf8(before_bytes.clone()) {
        Ok(t) => t,
        Err(e) => {
            return LoadOutcome {
                settings: Settings::default(),
                degraded: true,
                reason: Some(format!("{} 不是 UTF-8 文本：{e}", path.display())),
                backup: None,
                cap_backup: None,
                cap_exceeded: None,
                warnings: Vec::new(),
            }
        }
    };
    if text.trim().is_empty() {
        return LoadOutcome {
            settings: Settings::default(),
            degraded: false,
            reason: None,
            backup: None,
            cap_backup: None,
            cap_exceeded: None,
            warnings: Vec::new(),
        };
    }

    let mut out = parse_with_primary(&text, primary_id);
    if out.degraded {
        // 坏文件必须备份，否则用户下一次保存会把它覆盖掉，想手工救都救不回来。
        let backup = bad_backup_path(config_dir);
        if std::fs::copy(&path, &backup).is_ok() {
            out.backup = Some(backup);
        }
        return out;
    }

    // 超限检测 + 真实备份：必须在一切写盘路径之前。
    // 备份失败必须降级：cap_backup = None 而 marker 存在等于向用户撒谎「已备份」。
    if let Some(info) = detect_cap_exceeded_raw(&text) {
        let backup_path = cap_backup_path(config_dir);
        if backup_path.exists() {
            match std::fs::read(&backup_path) {
                Ok(existing) => {
                    if existing == before_bytes {
                        out.cap_backup = Some(backup_path);
                    } else {
                        // 备份与当前原文不一致：不宣称已备份，但超限事实与
                        // 只读保护照旧（原文本身完整在 settings.json 里）。
                        out.cap_backup = None;
                    }
                    out.cap_exceeded = Some(info);
                }
                Err(e) => {
                    out.degraded = true;
                    out.reason = Some(format!(
                        "检测到槽位配置超出上限 {}，且读取已有备份失败（{e}）——为避免数据丢失已进入只读状态",
                        info.limit
                    ));
                    out.cap_exceeded = Some(info);
                }
            }
        } else {
            match write_bytes_atomic(&backup_path, &before_bytes) {
                Ok(()) => {
                    out.cap_backup = Some(backup_path);
                    out.cap_exceeded = Some(info);
                }
                Err(error) => {
                    out.degraded = true;
                    out.reason = Some(format!(
                        "检测到槽位配置超出上限 {}，且备份原文失败（{}）——为避免数据丢失已进入只读状态",
                        info.limit, error
                    ));
                    out.cap_exceeded = Some(info);
                }
            }
        }
    }

    // 超限未裁定的配置禁止一切自动写盘（迁移落盘也不行）——
    // 那次写盘会把被夹成 20 的结果落盘，第 21+ 条绑定永久消失。
    if out.cap_exceeded.is_some() {
        return out;
    }

    if super::migrate::migration_happened(&text) {
        persist_migration(config_dir, &path, &before_bytes, &mut out);
    }
    out
}

/// 迁移落盘：先备份旧文件，再原子写新文件（spec F18）。
///
/// 备份名带 `.pre-v{n}.json` 后缀而不是 `settings.bad.json`：后者语义是
/// 「文件坏了」，而迁移前的配置是好的，只是格式旧。
fn persist_migration(config_dir: &Path, path: &Path, before_bytes: &[u8], out: &mut LoadOutcome) {
    let unchanged = || std::fs::read(path).ok().as_deref() == Some(before_bytes);
    if !unchanged() {
        out.degraded = true;
        out.reason = Some("迁移期间配置已变化，原文件未改动，请重新加载".into());
        return;
    }
    let backup = migration_backup_path(config_dir);
    if let Err(error) = write_bytes_atomic(&backup, before_bytes) {
        out.degraded = true;
        out.reason = Some(format!("迁移前备份旧配置失败（原文件未改动）：{error}"));
        return;
    }
    out.backup = Some(backup);
    if !unchanged() {
        out.degraded = true;
        out.reason = Some("迁移备份期间配置已变化，原文件未改动，请重新加载".into());
        return;
    }
    match save_to_dir(config_dir, &out.settings) {
        Ok(()) => {}
        Err(error) => {
            out.degraded = true;
            out.reason = Some(format!("迁移写入失败（下次启动会重试；旧文件仍在）：{error}"));
        }
    }
}

/// 受控恢复写入：显式导入合法配置时替换损坏的原文。
///
/// 三个前置全部满足才允许写，缺一即拒：
/// 1. 源合法（调用方已过校验与超限守卫）；
/// 2. 原文字节已真实备份成功（本函数先写备份并读回比对）；
/// 3. 目标基线未变（写入前重读目标，与导入开始时记录的字节一致）。
pub fn recover_settings_from_import(
    config_dir: &Path,
    settings: &Settings,
    baseline_bytes: &[u8],
    import_backup: &Path,
) -> Result<(), String> {
    let target = settings_path(config_dir);
    if target.exists() {
        let current =
            std::fs::read(&target).map_err(|e| format!("恢复前读取目标失败：{e}"))?;
        if current != baseline_bytes {
            return Err(
                "目标配置在导入期间已被修改（并发写入），恢复已中止；目标保持原样".to_string(),
            );
        }
        // 前置 2：验证本次已建立的 stamp 备份内容 == 当前原文。
        let written = std::fs::read(import_backup).map_err(|e| {
            format!(
                "读回本次导入备份（{}）失败：{e}",
                import_backup.display()
            )
        })?;
        if written != current {
            return Err(format!(
                "本次导入备份（{}）与当前原文不一致（备份未生效或已被并发修改），恢复已中止；目标保持原样",
                import_backup.display()
            ));
        }
    }
    // 前置 1 兜底：载荷超限绝不经此通道写入。
    if settings_have_excess(settings) {
        return Err(format!(
            "恢复载荷包含超出上限 {} 的槽位——超限配置必须先裁定",
            super::types::MAX_SLOT_COUNT
        ));
    }
    write_bytes_atomic(&target, to_pretty(settings).as_bytes())
}
