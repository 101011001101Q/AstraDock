//! 加载后的归一化：夹越界值、修槽位身份、去重复屏。
//!
//! **纯函数、无 IO**：这里的每一条都可能在手改过的配置文件里出现，而它们全都
//! 表现为「界面看着正常、行为不对」：
//!
//! | 坏数据 | 没有归一化的后果 |
//! |---|---|
//! | anchor.x = 9.9 | 窗口摆到桌面外，dock「不见了」，零报错 |
//! | 两个绑定抢同一个 slot | 一个图标永久看不见，且删不掉（删的是另一个） |
//! | slot >= slotCount | 绑定在数组里存在，但永远不显示 |
//! | 同一 id 出现两次 | 改一个屏的配置时另一份被静默覆盖 |
//!
//! 超限（spec F18a）**不在这一层裁定**：只标记、不裁绑定。裁谁都不对 ——
//! 第 21 条可能是用户天天用的程序，只有用户知道该保留哪些。

use std::collections::BTreeMap;

use super::types::{
    is_slot_id, is_slot_id_in_cap, normalize_offset_fraction, normalize_slot_count,
    parse_resolved_target_value, parse_slot_appearance, parse_sound, Settings, SlotAppearance,
    SlotBinding, CapExceededMarker, CapReducedSlots, MonitorProfile, ScrollState, MAX_SLOT_COUNT,
};

/// 加载后的归一化入口。
pub fn normalize_settings(s: &mut Settings) {
    // 同一 id 只留第一份。重复 id 在 profile() 里永远命中第一条，
    // 第二条成了「写进去但不生效」的僵尸配置。
    let mut seen: Vec<String> = Vec::new();
    s.monitors.retain(|m| {
        if m.id.is_empty() {
            // 空 id 的保留项只允许一份：多份空 id 无法区分，写回时必然丢。
            let keep = !seen.iter().any(|x| x.is_empty());
            if keep {
                seen.push(String::new());
            }
            return keep;
        }
        if seen.iter().any(|x| x.eq_ignore_ascii_case(&m.id)) {
            return false;
        }
        seen.push(m.id.clone());
        true
    });

    for m in &mut s.monitors {
        m.layout.anchor = m.layout.anchor.clamped();
        if let Some(cluster) = m.layout.cluster_anchor {
            m.layout.cluster_anchor = Some(cluster.clamped());
        }
        // 不要在这里预先夹 slot_count：normalize_profile_slots 先记下声明的
        // 槽位数再夹，否则「原来的 N 个位置已收为 20」的告知永远不会触发。
        normalize_profile_slots(m);
        normalize_profile_scroll(m);
        normalize_profile_appearance(m);
        normalize_profile_programs(m);
    }
}

/// 归一每屏的程序组（v4 / F25）。
///
/// | 坏数据 | 处理 |
/// |---|---|
/// | 成员缺 memberId / source | 丢掉那条成员 |
/// | 组内重复 memberId | 只留第一条 |
/// | 成员超过 20 项 | 保留，不截断（非法由 program_group_error 报出） |
/// | programs: [] | 清成 None（= 没配过） |
/// | 成员缺 resolvedTarget 而绑定有 | 补到首成员上 |
pub fn normalize_profile_programs(m: &mut MonitorProfile) {
    for binding in &mut m.shortcuts {
        if binding.programs.is_none() {
            continue;
        }
        // 先补首要目标，再同步投影：反序会让刚回填的目标被立刻清掉。
        if binding.resolved_target.is_some() {
            if let Some(primary) = binding.programs.as_mut().and_then(|p| p.first_mut()) {
                if primary.resolved_target.is_none() {
                    primary.resolved_target = binding.resolved_target.clone();
                }
            }
        }
        if let Some(list) = binding.programs.as_mut() {
            if list.is_empty() {
                binding.programs = None;
                continue;
            }
            // 只做「去重身份 + 去空成员」，不按数量截断：截断是静默丢数据。
            let mut seen: Vec<String> = Vec::new();
            list.retain(|member| {
                if member.member_id.trim().is_empty() || member.source.trim().is_empty() {
                    return false;
                }
                if seen.iter().any(|id| id == &member.member_id) {
                    return false;
                }
                seen.push(member.member_id.clone());
                true
            });
            if list.is_empty() {
                binding.programs = None;
                continue;
            }
        }
        normalize_program_binding(binding);
    }
}

/// 归一滚动状态的值（不改锚点身份）。
///
/// 锚点必须落在**当前上限内**：超出上限的锚点按既有语义丢弃该字段（滚动
/// 回退到显示顺序首项），绑定与外观不受影响。
pub fn normalize_profile_scroll(m: &mut MonitorProfile) {
    match &m.scroll {
        None => {}
        Some(scroll) if is_slot_id_in_cap(&scroll.anchor_slot_id) => {
            let fixed = normalize_offset_fraction(scroll.offset_fraction);
            if fixed != scroll.offset_fraction {
                m.scroll = Some(ScrollState {
                    anchor_slot_id: scroll.anchor_slot_id.clone(),
                    offset_fraction: fixed,
                });
            }
        }
        Some(_) => m.scroll = None,
    }
}

/// 归一外观映射：丢掉形状不合法或颜色无法规范化的条目，并把颜色重写成
/// canonical #RRGGBBAA。丢条目而不是降级整份配置：一条 #zzz 不该让这块屏
/// 的全部图标消失。
pub fn normalize_profile_appearance(m: &mut MonitorProfile) {
    let before = std::mem::take(&mut m.slot_appearance);
    let mut after: BTreeMap<String, SlotAppearance> = BTreeMap::new();
    for (key, entry) in before {
        if !is_slot_id(&key) {
            continue;
        }
        // 用「重新解析一遍序列化结果」的方式归一，而不是逐字段比对：
        // 这样规范化规则只有 parse_slot_appearance 一处，加字段不会漏。
        if let Ok(value) = serde_json::to_value(&entry) {
            if let Some(fixed) = parse_slot_appearance(&value) {
                after.insert(key, fixed);
            }
        }
    }
    m.slot_appearance = after;
}

/// 修一份 profile 的槽位身份不变量。**收紧到 20 时不得丢绑定。**
///
/// | 情形 | 会不会丢绑定 | 处理 |
/// |---|---|---|
/// | slotCount: 40 但只有 15 条绑定 | 不会 | 夹到 20，正常修复 |
/// | 有 40 条绑定，或某条绑定 slot: 25 | 会 | 标记超限，拒绝写回 |
pub fn normalize_profile_slots(m: &mut MonitorProfile) {
    // 原始声明在此处仍然完整（de_slot_count 已不再夹取），
    // 记下来供 reduced 告知用 —— 这是「你原来有 40 个位置」的唯一来源。
    let declared = m.slot_count;
    m.slot_count = normalize_slot_count(Some(m.slot_count));

    // 越限检查放在任何裁剪之前。判据与 TS parseProfile 同形：
    // 只看「绑定数」与「越界 slot」，不看已被夹过的 slot_count。
    let binding_count = m.shortcuts.len() as u32;
    let out_of_range = m.shortcuts.iter().any(|b| b.slot >= MAX_SLOT_COUNT);
    if binding_count > MAX_SLOT_COUNT || out_of_range {
        // 超限：一个字节都不裁。只做两件无害的事：
        // slot_count 撑到能装下所有绑定（不超过上限，供 UI 显示）、按 slot 排序。
        m.slot_count = binding_count.max(declared).clamp(1, MAX_SLOT_COUNT);
        m.cap_reduced_slots = None;
        m.cap_exceeded_marker = Some(CapExceededMarker {
            original_slot_count: declared,
            original_binding_count: m.shortcuts.iter().filter(|binding| !is_empty_binding(binding)).count() as u32,
            limit: MAX_SLOT_COUNT,
        });
        m.shortcuts.sort_by_key(|b| b.slot);
        return;
    }

    // 「声明 > 上限但绑定装得下」-> 告知通道（不阻断）
    if declared > MAX_SLOT_COUNT {
        m.cap_reduced_slots = Some(CapReducedSlots {
            original_slot_count: declared,
            limit: MAX_SLOT_COUNT,
        });
    } else {
        m.cap_reduced_slots = None;
    }
    let cap = m.slot_count;
    let mut seen: Vec<u32> = Vec::new();
    m.shortcuts.retain_mut(|b| {
        if b.slot >= cap {
            b.slot = cap.saturating_sub(1);
        }
        if seen.contains(&b.slot) {
            return false;
        }
        seen.push(b.slot);
        true
    });
    // 绑定数超过槽位数：扩槽而不是丢绑定（数据优先）。
    if m.shortcuts.len() as u32 > m.slot_count {
        m.slot_count = (m.shortcuts.len() as u32).min(MAX_SLOT_COUNT);
    }
    // 视觉顺序 = slot 升序（shortcuts 是集合，不是有序列表）。
    m.shortcuts.sort_by_key(|b| b.slot);
}

/// 下一个可用的空槽位下标；None = 已满（spec F17「达到上限禁用」）。
pub fn next_empty_slot(m: &MonitorProfile) -> Option<u32> {
    (0..m.slot_count).find(|slot| !m.shortcuts.iter().any(|b| b.slot == *slot))
}

/// 首个空槽；满了就追加一个空槽（< 上限时），否则返回 None。
pub fn append_empty_slot(m: &mut MonitorProfile) -> bool {
    if let Some(slot) = next_empty_slot(m) {
        m.shortcuts.push(SlotBinding {
            slot,
            ..SlotBinding::default()
        });
        m.shortcuts.sort_by_key(|b| b.slot);
        return true;
    }
    if m.slot_count >= MAX_SLOT_COUNT {
        return false;
    }
    m.slot_count += 1;
    m.shortcuts.push(SlotBinding {
        slot: m.slot_count - 1,
        ..SlotBinding::default()
    });
    m.shortcuts.sort_by_key(|b| b.slot);
    true
}

/// 单/多程序模式；缺省与任何不认识的值都按 Single（F25「旧绑定默认单程序」）。
pub fn program_mode_of(binding: &SlotBinding) -> super::types::ProgramMode {
    binding
        .program_mode
        .unwrap_or(super::types::ProgramMode::Single)
}

/// 本槽位要启动的成员列表（F25 的唯一真源）。
///
/// programs 缺失或为空时，用 source / kind / resolved_target 回落成一名
/// 稳定成员：旧配置升级首帧、内存里手工构造的绑定都会走到这里，
/// 落差不能表现为「升级后图标全没了」。
pub fn programs_of(binding: &SlotBinding) -> Vec<super::types::ProgramMember> {
    if let Some(list) = binding.programs.as_ref().filter(|l| !l.is_empty()) {
        return list.clone();
    }
    let source = binding.source.trim();
    if source.is_empty() {
        return Vec::new();
    }
    vec![super::types::ProgramMember {
        member_id: super::types::synthetic_member_id(source),
        name: if binding.name.trim().is_empty() {
            std::path::Path::new(source)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(source)
                .to_string()
        } else {
            binding.name.clone()
        },
        source: source.to_string(),
        kind: binding.kind.clone(),
        resolved_target: binding.resolved_target.clone(),
        unknown: serde_json::Map::new(),
    }]
}

/// 首成员投影的唯一同步方向：成员列表 -> source / kind / resolved_target。
///
/// **不动** id / slot / name / user_icon_override / group_icon / unknown：
/// 前三个是用户可见身份，group_icon 是外观选择 —— 一次成员改写顺手把它归零
/// 就会让「加一个成员」把用户选的「全部」重置回首成员。
pub fn normalize_program_binding(binding: &mut SlotBinding) {
    let programs = programs_of(binding);
    if programs.is_empty() {
        binding.programs = None;
        return;
    }
    let primary = programs[0].clone();
    binding.source = primary.source.clone();
    binding.kind = primary.kind.clone();
    binding.resolved_target = primary.resolved_target.clone();
    binding.programs = Some(programs);
}

/// 路径归一，供判重使用：身份规则之上再转小写、去末尾反斜杠。
fn normalize_compare_path(raw: &str) -> String {
    let lowered = raw.trim().replace('/', "\\").to_lowercase();
    if lowered.len() > 1 && lowered.ends_with('\\') && !lowered.ends_with(":\\") {
        return lowered[..lowered.len() - 1].to_string();
    }
    lowered
}

/// 已知是 exe 来源、但还没 resolved_target 时的判重键。
fn known_exe_fallback_key(member: &super::types::ProgramMember) -> Option<String> {
    if member.kind != "exe" {
        return None;
    }
    if member.source.trim().is_empty() {
        return None;
    }
    Some(format!("exe:{}||", normalize_compare_path(&member.source)))
}

/// 成员的判重键：目标 + 启动参数 + 工作目录（F25 明文）。
pub fn member_key_of(member: &super::types::ProgramMember) -> String {
    use super::types::AppKind;
    let Some(target) = member.resolved_target.as_ref() else {
        if let Some(fallback) = known_exe_fallback_key(member) {
            return fallback;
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
        AppKind::Folder { path } => format!("folder:{}", normalize_compare_path(&path.to_string_lossy())),
        AppKind::AppsFolder { app_user_model_id } => format!("apps:{}", app_user_model_id.trim()),
    }
}

/// 组内重复项（memberId 对）。
pub fn duplicate_program_keys(programs: &[super::types::ProgramMember]) -> Vec<(String, String)> {
    let mut seen: Vec<(String, String)> = Vec::new();
    let mut out: Vec<(String, String)> = Vec::new();
    for member in programs {
        let key = member_key_of(member);
        if let Some((_, first)) = seen.iter().find(|(k, _)| *k == key) {
            out.push((first.clone(), member.member_id.clone()));
            continue;
        }
        seen.push((key, member.member_id.clone()));
    }
    out
}

/// 组是否合法（None = 合法）。只判，不改。
pub fn program_group_error(binding: &SlotBinding) -> Option<String> {
    let programs = programs_of(binding);
    if programs.is_empty() {
        return Some("程序组至少要有 1 个成员（当前 0 个）".to_string());
    }
    if programs.len() > super::types::MAX_PROGRAMS_PER_GROUP {
        return Some(format!(
            "程序组最多 {} 个成员（当前 {} 个）",
            super::types::MAX_PROGRAMS_PER_GROUP,
            programs.len()
        ));
    }
    if let Some((a, b)) = duplicate_program_keys(&programs).into_iter().next() {
        return Some(format!(
            "程序组内有重复目标（目标、参数与工作目录都相同）：{a} 与 {b}"
        ));
    }
    None
}

/// 全配置文件里第一个畸形程序组的人读原因（None = 全部合法）。
///
/// 与归一化分开写：归一化的职责是「把越界值收进合法域」，这里要做的是
/// **拒绝整份配置**。混在一处，将来给归一化加一条「顺手修一下」就会悄悄
/// 绕过 fail-closed。
fn is_empty_binding(binding: &SlotBinding) -> bool {
    binding.source.trim().is_empty()
        && binding.programs.as_ref().is_none_or(|programs| programs.is_empty())
}

pub fn first_program_group_error(s: &Settings) -> Option<String> {
    for profile in &s.monitors {
        for binding in &profile.shortcuts {
            // An empty slot is an implicit placeholder, not a malformed group.
            if is_empty_binding(binding) {
                continue;
            }
            if let Some(programs) = binding.programs.as_ref() {
                if programs.is_empty() {
                    return Some(format!(
                        "绑定 {}：程序组是空列表（至少要 1 个成员）",
                        binding.id
                    ));
                }
            }
            if let Some(error) = program_group_error(binding) {
                return Some(format!("绑定 {}：{error}", binding.id));
            }
        }
    }
    None
}

/// 组图标选择在保存时是否仍然成立（单程序模式只展示首成员，但不清选择）。
pub fn effective_group_icon(
    binding: &SlotBinding,
) -> super::types::EffectiveGroupIcon<'_> {
    use super::types::{EffectiveGroupIcon, GroupIcon, ProgramMode};
    let programs = binding.programs.as_deref().filter(|l| !l.is_empty());
    let Some(programs) = programs else {
        return EffectiveGroupIcon::Primary;
    };
    if program_mode_of(binding) == ProgramMode::Single {
        return EffectiveGroupIcon::Primary;
    }
    match binding.group_icon.known.as_ref() {
        None => EffectiveGroupIcon::Primary,
        Some(GroupIcon::All { .. }) => EffectiveGroupIcon::All,
        Some(GroupIcon::Member { member_id, .. }) => programs
            .iter()
            .find(|m| m.member_id == *member_id)
            .map_or(EffectiveGroupIcon::Primary, |m| {
                EffectiveGroupIcon::Member(m.member_id.as_str())
            }),
    }
}

/// 请求里的配置是否仍有超限（供「裁定写入放行」判定）。
pub fn settings_have_excess(s: &Settings) -> bool {
    s.monitors.iter().any(|m| {
        // 声明的槽位数也在判据内：40 槽 15 绑定本身就是超限表达 ——
        // 只查绑定会漏掉「新目录 + 40 槽 15 绑定」被夹成 20 写入的路径。
        m.slot_count > MAX_SLOT_COUNT
            || m.shortcuts.len() > MAX_SLOT_COUNT as usize
            || m.shortcuts.iter().any(|b| b.slot >= MAX_SLOT_COUNT)
    })
}

/// 解析成员列表后补齐可用的启动目标（供设置页/启动路径复用）。
pub fn backfill_member_target(
    binding: &mut SlotBinding,
    resolved: Option<super::types::AppKind>,
) {
    if let Some(target) = resolved {
        binding.resolved_target = Some(target.clone());
        if let Some(primary) = binding.programs.as_mut().and_then(|p| p.first_mut()) {
            if primary.resolved_target.is_none() {
                primary.resolved_target = Some(target);
            }
        }
    }
}

/// 解析一份已解析目标，供导入校验与测试复用（不吞错）。
pub fn resolved_target_is_usable(raw: &serde_json::Value) -> bool {
    parse_resolved_target_value(raw).is_some()
}

/// 声音块的值解析入口（保持与 types 的单向依赖，导出给调用方）。
pub fn sound_from_value(raw: &serde_json::Value) -> Option<super::types::SoundSettings> {
    parse_sound(raw)
}
