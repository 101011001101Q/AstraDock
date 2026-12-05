//! 配置文本 -> Settings 的解析入口（含迁移、降级与超限检测）。
//!
//! 抽成纯函数是为了能单测 —— 文件 IO 那层只是薄壳。
//!
//! ## 三种结果必须分开说
//!
//! | 结果 | 含义 | 调用方该做什么 |
//! |---|---|---|
//! | degraded = false | 配置可用 | 正常启动 |
//! | degraded + reason | 坏文件/高版本/畸形组 | **保留原文件**，用默认值启动并提示 |
//! | cap_exceeded | 文件是好的但超限 | 只读、备份、等待用户裁定 |

use super::normalize::{first_program_group_error, normalize_settings};
use super::types::{
    Settings, CapExceededInfo, CapExceededMarker, MAX_SLOT_COUNT, SCHEMA_VERSION,
};

/// 加载结果。必须能表达「降级」与「超限」两类不同事实。
#[derive(Debug, Clone)]
pub struct LoadOutcome {
    pub settings: Settings,
    pub degraded: bool,
    /// 人读的原因，degraded == false 时为 None。
    pub reason: Option<String>,
    /// 坏文件被备份到哪里（degraded 且确实有坏文件时才有）。
    pub backup: Option<std::path::PathBuf>,
    /// 超限备份的路径（真的写出了备份文件才置 Some）。
    pub cap_backup: Option<std::path::PathBuf>,
    /// 整份配置级别的超限事实（None = 没有任何屏超限）。
    pub cap_exceeded: Option<CapExceededInfo>,
    /// 非致命问题（逐条可定位）。空 = 一切正常。
    pub warnings: Vec<String>,
}

impl LoadOutcome {
    /// 这份结果是否只读（坏文件或超限未裁定）。
    pub fn is_read_only(&self) -> bool {
        self.degraded || self.cap_exceeded.is_some()
    }
}

/// 从 JSON 文本解析，含迁移与容错。`primary_id` 只在 v1->v2 用到。
pub fn parse_with_primary(text: &str, primary_id: Option<&str>) -> LoadOutcome {
    let raw: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            return LoadOutcome {
                settings: Settings::default(),
                degraded: true,
                reason: Some(format!("JSON 解析失败：{e}")),
                backup: None,
                cap_backup: None,
                cap_exceeded: None,
                warnings: Vec::new(),
            }
        }
    };

    // 版本判定：缺失按 0 处理（老版本没写这个字段）。
    let version = raw
        .get("schemaVersion")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    if version > u64::from(SCHEMA_VERSION) {
        // 高版本配置：**不要覆盖**。用默认值启动并明确告知 ——
        // 按旧 schema 解读可能丢掉新字段的语义。
        return LoadOutcome {
            settings: Settings::default(),
            degraded: true,
            reason: Some(format!(
                "配置版本 {version} 高于本程序支持的 {SCHEMA_VERSION}，已用默认值启动（原文件未改动）"
            )),
            backup: None,
            cap_backup: None,
            cap_exceeded: None,
            warnings: Vec::new(),
        };
    }
    let version = version as u32;

    // 扫描必须在 migrate 之前、且扫原始 JSON：宽松容错字段被反序列化丢掉后
    // 就再也说不出「哪里」了，而迁移会改写结构。
    let load_warnings = group_icon_warnings(&raw);
    let migrated = super::migrate::migrate(raw, version, primary_id);
    match serde_json::from_value::<Settings>(migrated) {
        Ok(mut s) => {
            // 程序组的语义校验必须在归一化之前：归一化会改写成员投影，
            // 一旦改写，报错信息里的「当前几名成员」就不再是文件里写的那个数。
            if let Some(reason) = first_program_group_error(&s) {
                return LoadOutcome {
                    settings: Settings::default(),
                    degraded: true,
                    reason: Some(reason),
                    backup: None,
                    cap_backup: None,
                    cap_exceeded: None,
                    warnings: Vec::new(),
                };
            }
            normalize_settings(&mut s);
            s.schema_version = SCHEMA_VERSION;
            LoadOutcome {
                settings: s,
                degraded: false,
                reason: if version < SCHEMA_VERSION {
                    Some(format!("已从版本 {version} 迁移到 {SCHEMA_VERSION}"))
                } else {
                    None
                },
                backup: None,
                // 宽松容错字段（当前只有 groupIcon）丢弃了什么，在这里
                // 一句话说清并定位到屏/绑定。不降级、不置只读。
                warnings: load_warnings,
                cap_backup: None,
                cap_exceeded: None,
            }
        }
        Err(e) => LoadOutcome {
            settings: Settings::default(),
            degraded: true,
            reason: Some(format!("字段结构不符：{e}")),
            backup: None,
            cap_backup: None,
            cap_exceeded: None,
            warnings: Vec::new(),
        },
    }
}

/// 兼容旧签名的解析入口（不带主屏 id）。
pub fn parse(text: &str) -> LoadOutcome {
    parse_with_primary(text, None)
}

/// 带缩进的序列化（便于用户手改与 diff）。
///
/// 落盘序列化**不能**直接 to_string_pretty(self)：marker 字段的存在条件是
/// 「读进来的文件超限」，写回去就是「文件描述自己超限」，与内容形成两份
/// 互相矛盾的状态。这里显式转成 Value 并删掉两个键。
pub fn to_pretty(settings: &Settings) -> String {
    let mut value = match serde_json::to_value(settings) {
        Ok(v) => v,
        Err(_) => return "{}".to_string(),
    };
    if let Some(map) = value.as_object_mut() {
        if let Some(monitors) = map.get_mut("monitors").and_then(|m| m.as_array_mut()) {
            for monitor in monitors {
                if let Some(profile) = monitor.as_object_mut() {
                    profile.remove("capExceededMarker");
                    profile.remove("capReducedSlots");
                }
            }
        }
    }
    serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string())
}

/// 从原始文本检测任意屏是否超限（在反序列化/归一化改写之前）。
///
/// 解析链会立刻做三件破坏性的事：de_slot_count 不再夹取（这点已经保证），
/// 但 normalize 会丢 i21+ 的外观、改写 slot_count。扫原文时这些还没发生 ——
/// 「40 个槽、35 条绑定」在这里仍然是 40 和 35。
pub fn detect_cap_exceeded_raw(text: &str) -> Option<CapExceededInfo> {
    let raw: serde_json::Value = serde_json::from_str(text).ok()?;
    let limit = MAX_SLOT_COUNT;
    if raw.get("schemaVersion").and_then(|value| value.as_u64()) == Some(1) {
        let declared = raw.get("slotCount").and_then(|value| value.as_u64())
            .map_or(0, |count| u32::try_from(count).unwrap_or(u32::MAX));
        let bindings = raw.get("shortcuts").and_then(|value| value.as_array())
            .map_or(0, |entries| entries.len() as u32);
        // A legacy flat array used each entry's array index as its slot.
        return (declared > limit || bindings > limit).then_some(CapExceededInfo {
            original_slot_count: declared.max(bindings),
            original_binding_count: bindings,
            limit,
        });
    }
    let monitors = raw.get("monitors")?.as_array()?;
    let mut worst: Option<CapExceededInfo> = None;
    for monitor in monitors {
        let obj = monitor.as_object()?;
        let declared = obj
            .get("slotCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        let bindings = obj
            .get("shortcuts")
            .and_then(|v| v.as_array())
            .map(|a| a.len() as u32)
            .unwrap_or(0);
        let out_of_range = obj
            .get("shortcuts")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter().any(|b| {
                    b.get("slot")
                        .and_then(|s| s.as_u64())
                        .map(|s| s >= limit as u64)
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        // 判据与 TS/归一化同形：绑定数超限，或存在越界 slot，或声明的槽位数
        // 超限（声明超限即使绑定装得下，也说明原文件想表达更多槽位）。
        let exceeded = declared > limit || bindings > limit || out_of_range;
        if exceeded {
            let candidate = CapExceededInfo {
                original_slot_count: declared,
                original_binding_count: bindings,
                limit,
            };
            worst = Some(match worst {
                Some(prev) if prev.original_binding_count >= candidate.original_binding_count => prev,
                _ => candidate,
            });
        }
    }
    worst
}

/// 走一遍宽松扫描，收集 groupIcon 被丢掉的警告（不降级、可定位）。
///
/// 坏值当没配过是对的（一个笔误不该让整份配置只读），但宽松 + 无声等于
/// 用户在不知道的情况下丢掉一次选择。折中：不降级、不置只读，但说出来。
pub fn group_icon_warnings(raw: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(monitors) = raw.get("monitors").and_then(|m| m.as_array()) else {
        return out;
    };
    for (mi, monitor) in monitors.iter().enumerate() {
        let Some(profile) = monitor.as_object() else {
            continue;
        };
        let Some(shortcuts) = profile.get("shortcuts").and_then(|s| s.as_array()) else {
            continue;
        };
        for (bi, binding) in shortcuts.iter().enumerate() {
            let Some(obj) = binding.as_object() else {
                continue;
            };
            let Some(icon) = obj.get("groupIcon") else {
                continue;
            };
            if icon.is_null() {
                continue;
            }
            if super::types::parse_group_icon(icon).is_none() {
                out.push(format!(
                    "monitors[{mi}].shortcuts[{bi}].groupIcon 不是本版本认识的形状，已按首成员图标显示并原样保留"
                ));
                if out.len() >= super::types::MAX_GROUP_ICON_WARNINGS {
                    out.push("（其余 groupIcon 问题已省略）".to_string());
                    return out;
                }
            }
        }
    }
    out
}

/// 一份 Settings 里是否仍存在未裁定的超限屏（供保存守卫）。
pub fn cap_marker_of(settings: &Settings) -> Option<CapExceededMarker> {
    settings
        .monitors
        .iter()
        .find_map(|m| m.cap_exceeded_marker.clone())
}
