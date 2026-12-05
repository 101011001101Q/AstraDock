//! 程序组编辑：成员添加 / 删除 / 上下移动 / 模式切换。
//!
//! 语义逐条对照 1.12.2 `poc/src/settings/program-groups.ts` 与 `program-edit.ts`：
//!
//! | 规则 | 后果（如果不照做） |
//! |---|---|
//! | 身份不取数组下标 | 删掉第 2 个成员后第 3 个「变成」第 2 个，配置里没痕迹 |
//! | 判重键 = 目标 + 参数 + 工作目录 | 同程序的两个 profile 被当成重复，用户加不了第二个 |
//! | 首成员投影只单向同步 | 成员列表与 `source` 打架，谁最后写谁赢 |
//! | 每组 1–20 项、无嵌套 | 超限或嵌套的组会让启动路径拿到它解释不了的输入 |
//!
//! 本模块**只改内存里的 `MonitorProfile`**：不读盘、不保存、不启进程。

use crate::config::{
    normalize_program_binding, program_group_error, ProgramMember, ProgramMode, SlotBinding,
    MAX_PROGRAMS_PER_GROUP,
};

/// 判重用的路径归一：身份规则（trim + 反斜杠）之上再转小写、去末尾反斜杠。
///
/// 与 `config::normalize` 的 `normalize_compare_path` 同一规则 —— 那份是私有的，
/// 这里不能直接调，所以按同一张表实现，并由跨模块测试钉住结论一致。
fn normalize_compare_path(raw: &str) -> String {
    let lowered = raw.trim().replace('/', "\\").to_lowercase();
    if lowered.len() > 1 && lowered.ends_with('\\') && !lowered.ends_with(":\\") {
        return lowered[..lowered.len() - 1].to_string();
    }
    lowered
}

/// 成员判重键：目标 + 启动参数 + 工作目录（F25 明文）。
///
/// 已知是 exe 来源但还没 resolved_target 时，用「无参数、继承 cwd」补出等价键：
/// 这是语义等价的推断（exe 类别没有别的启动载荷），不扩大 `lnk` 等其他类别。
pub fn member_key_of(member: &ProgramMember) -> String {
    use crate::config::AppKind;
    let Some(target) = member.resolved_target.as_ref() else {
        if member.kind == "exe" && !member.source.trim().is_empty() {
            return format!("exe:{}||", normalize_compare_path(&member.source));
        }
        return format!("src:{}", normalize_compare_path(&member.source));
    };
    match target {
        AppKind::Exe { target, args, cwd } | AppKind::Lnk { target, args, cwd, .. } => {
            format!(
                "exe:{}|{}|{}",
                normalize_compare_path(&target.to_string_lossy()),
                args.join("\u{0}"),
                normalize_compare_path(
                    &cwd.as_ref()
                        .map(|c| c.to_string_lossy().to_string())
                        .unwrap_or_default()
                )
            )
        }
        AppKind::Url { url } => format!("url:{}", url.trim()),
        AppKind::Folder { path } => {
            format!("folder:{}", normalize_compare_path(&path.to_string_lossy()))
        }
        AppKind::AppsFolder { app_user_model_id } => {
            format!("apps:{}", app_user_model_id.trim())
        }
    }
}

/// 读取绑定的成员列表（缺失时由 `programs_of` 回落成一名合成成员）。
pub fn programs_of(binding: &SlotBinding) -> Vec<ProgramMember> {
    crate::config::programs_of(binding)
}

/// 切换单/多程序模式。**不清成员、不清图片与文字**（F25 明文）。
pub fn set_program_mode(binding: &mut SlotBinding, mode: ProgramMode) -> Result<(), String> {
    if mode == ProgramMode::Multiple && programs_of(binding).len() > MAX_PROGRAMS_PER_GROUP {
        return Err(format!("程序组最多 {MAX_PROGRAMS_PER_GROUP} 个成员"));
    }
    binding.program_mode = Some(mode);
    normalize_program_binding(binding);
    Ok(())
}

/// 追加一名成员（到末尾）。重复目标、超过上限、嵌套一律拒绝。
pub fn add_member(
    binding: &mut SlotBinding,
    name: String,
    source: String,
    kind: String,
    resolved_target: Option<crate::config::AppKind>,
) -> Result<String, String> {
    let source = source.trim().to_string();
    if source.is_empty() {
        return Err("成员来源不能为空".to_string());
    }
    let mut members = programs_of(binding);
    if members.len() >= MAX_PROGRAMS_PER_GROUP {
        return Err(format!(
            "程序组最多 {MAX_PROGRAMS_PER_GROUP} 个成员（当前 {} 个）",
            members.len()
        ));
    }
    let member_id = unique_member_id(&members, &source);
    let name = if name.trim().is_empty() {
        std::path::Path::new(&source)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&source)
            .to_string()
    } else {
        name
    };
    let candidate = ProgramMember {
        member_id: member_id.clone(),
        name,
        source: source.clone(),
        kind,
        resolved_target,
        unknown: serde_json::Map::new(),
    };
    let key = member_key_of(&candidate);
    if members.iter().any(|m| member_key_of(m) == key) {
        return Err(format!("组内已有相同目标（目标、参数与工作目录都相同）：{source}"));
    }
    members.push(candidate);
    binding.programs = Some(members);
    normalize_program_binding(binding);
    Ok(member_id)
}

/// 删除一名成员。删除末成员时**清空绑定并保留文字**（F25 明文）。
///
/// 返回 `true` 表示这次删除把绑定清空了。
pub fn remove_member(binding: &mut SlotBinding, member_id: &str) -> Result<bool, String> {
    let mut members = programs_of(binding);
    let before = members.len();
    members.retain(|m| m.member_id != member_id);
    if members.len() == before {
        return Err(format!("组成员 {member_id} 不存在"));
    }
    if members.is_empty() {
        // 末成员被删：清空绑定（启动真源没了），文字外观是独立字段，不受影响。
        binding.id.clear();
        binding.source.clear();
        binding.resolved_target = None;
        binding.programs = None;
        return Ok(true);
    }
    binding.programs = Some(members);
    normalize_program_binding(binding);
    Ok(false)
}

/// 上下移动一名成员（`-1` 上移，`1` 下移）。
pub fn move_member(binding: &mut SlotBinding, member_id: &str, direction: i32) -> Result<(), String> {
    if !matches!(direction, -1 | 1) {
        return Err("方向只能是 -1 或 1".to_string());
    }
    let mut members = programs_of(binding);
    let Some(from) = members.iter().position(|m| m.member_id == member_id) else {
        return Err(format!("组成员 {member_id} 不存在"));
    };
    let to = from as i32 + direction;
    if to < 0 || to as usize >= members.len() {
        return Err("成员已在边界".to_string());
    }
    members.swap(from, to as usize);
    binding.programs = Some(members);
    // 顺序变化会改变首成员（启动真源），投影必须跟着同步。
    normalize_program_binding(binding);
    Ok(())
}

/// 组是否合法（`None` = 合法）。只判，不改。
pub fn group_error(binding: &SlotBinding) -> Option<String> {
    program_group_error(binding)
}

/// 源路径 → 组内唯一成员 id（重复时加确定性后缀，与 TS `syntheticMemberId` 一致）。
fn unique_member_id(existing: &[ProgramMember], source: &str) -> String {
    let base = crate::config::synthetic_member_id(source);
    if !existing.iter().any(|m| m.member_id == base) {
        return base;
    }
    for suffix in 2..=MAX_PROGRAMS_PER_GROUP + 1 {
        let candidate = format!("{base}-{suffix}");
        if !existing.iter().any(|m| m.member_id == candidate) {
            return candidate;
        }
    }
    format!("{base}-dup")
}
