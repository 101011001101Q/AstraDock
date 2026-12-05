//! schema 1/2/3 -> 4 迁移链（纯 JSON 变换，不碰磁盘）。
//!
//! 迁移与导入、启动读取**必须**用同一条链：两处各写一份的话，同一份旧配置
//! 在「开机加载」与「导入」两条路径上会得到不同的屏归属，而两边都看起来正常。
//!
//! ## 一跳都不许凭空生成字段
//!
//! v2 的 `scroll` / v3 的 `slotAppearance` / v4 的 `runningIndicatorEnabled`
//! 与 `quickSummon` 都是「缺省即有意义」，所以迁移只确认结构并写版本号。
//! 生成它们要在这里复制一遍「什么算显示顺序首项」的规则，第二份实现迟早
//! 与权威分叉，症状是「升级后视口停在第 3 个」，两边都看起来正常。
//!
//! ## 形状坏了要透传，不能在这里「修好」
//!
//! `shortcuts` 不是数组时原样透传，交给反序列化走降级（保留原文件）。
//! 在这里换成空数组会让坏配置变成一份「合法但 0 条绑定」的新配置并原子落盘 ——
//! 用户升级后 dock 空了，界面上没有任何提示。

use std::path::Path;

use super::types::{
    parse_monitor_target, parse_program_members, synthetic_member_id, MonitorTarget,
    DEFAULT_SLOT_COUNT, SCHEMA_VERSION,
};

/// 旧文本是不是需要迁移（schemaVersion < 当前）。
pub fn migration_happened(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v.get("schemaVersion").and_then(|n| n.as_u64()))
        .is_some_and(|v| v < SCHEMA_VERSION as u64)
}

/// 旧文本声明的版本号（缺失按 0 处理 —— 老版本没写这个字段）。
pub fn declared_version(text: &str) -> Option<u32> {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v.get("schemaVersion").and_then(|n| n.as_u64()))
        .map(|v| v as u32)
}

/// 迁移入口：把 `raw` 从 `from` 一路转到当前 schema。
///
/// `primary_id` 只在 v1->v2 用到（v1 的「目标显示器」意图要翻译成具体屏 id）。
/// 纯函数，不枚举显示器：那样会让迁移测试依赖跑测试那台机器插了几块屏。
pub fn migrate(mut raw: serde_json::Value, from: u32, primary_id: Option<&str>) -> serde_json::Value {
    let mut v = from;

    // v0 -> v1：shortcuts 从「槽位号 -> 路径」的 map 改成数组。
    if v == 0 {
        if let Some(map) = raw.get("shortcuts").and_then(|s| s.as_object()).cloned() {
            let mut arr = Vec::new();
            // 按槽位号数字序排列：字符串序会让 "10" 排在 "2" 前面。
            let mut keys: Vec<_> = map.keys().cloned().collect();
            keys.sort_by_key(|k| k.parse::<u32>().unwrap_or(u32::MAX));
            for k in keys {
                if let Some(path) = map.get(&k).and_then(|p| p.as_str()) {
                    let slot: u32 = k.parse().unwrap_or(0);
                    let name = Path::new(path)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("应用")
                        .to_string();
                    let ext = Path::new(path)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    arr.push(serde_json::json!({
                        "id": super::sha256::binding_id_for(path),
                        "slot": slot,
                        "name": name,
                        "source": path,
                        "kind": kind_from_ext(&ext),
                        "userIconOverride": null,
                    }));
                }
            }
            raw["shortcuts"] = serde_json::Value::Array(arr);
        }
        if let Some(obj) = raw.as_object_mut() {
            obj.insert("schemaVersion".into(), serde_json::json!(1));
        }
        v = 1;
    }

    // v1 -> v2：整份配置搬进 monitors[] 的第一项。
    if v == 1 {
        let obj = raw.as_object().cloned().unwrap_or_default();
        // 「没有 layout」与「有 layout 但没有 monitor」同解（都跟随主屏），
        // 拿不到主屏 id 时留空串 = 目标未知但保留，绝不猜。
        let id = resolve_legacy_monitor_id(obj.get("layout"), primary_id).unwrap_or_default();
        let shortcuts = match obj.get("shortcuts") {
            // 缺失 = 这份配置本来就没有绑定。补空数组是无损的。
            None => serde_json::Value::Array(Vec::new()),
            Some(v) if v.is_array() => v.clone(),
            // 有值但不是数组：原样透传，交给 serde 报错降级。
            Some(v) => v.clone(),
        };
        let declared_slots = obj.get("slotCount").and_then(|value| value.as_u64())
            .map_or(0, |count| u32::try_from(count).unwrap_or(u32::MAX));
        let binding_count = shortcuts.as_array().map_or(0, |entries| entries.len() as u32);
        let slot_count = declared_slots.max(binding_count).max(DEFAULT_SLOT_COUNT);

        // 槽位身份按**数组下标**落到稳定 slot：v1 的运行期按下标决定图标位置，
        // v2 反过来以 binding.slot 为权威。不翻译就是「升级即换位」。
        let rewritten = rewrite_v1_binding_slots(&shortcuts);

        let mut layout = obj
            .get("layout")
            .and_then(|l| l.as_object())
            .cloned()
            .unwrap_or_default();
        // monitor 已经被翻译成 profile.id，不再是 layout 的字段。
        layout.remove("monitor");

        let mut profile = serde_json::Map::new();
        profile.insert("id".into(), serde_json::json!(id));
        profile.insert("enabled".into(), serde_json::json!(true));
        profile.insert("slotCount".into(), serde_json::json!(slot_count));
        profile.insert("shortcuts".into(), rewritten);
        profile.insert("layout".into(), serde_json::Value::Object(layout));
        profile.insert(
            "params".into(),
            obj.get("params")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({})),
        );
        for key in ["sound", "scroll", "slotAppearance"] {
            if let Some(value) = obj.get(key) {
                profile.insert(key.into(), value.clone());
            }
        }

        // Move slot metadata with the legacy profile and preserve unknown root fields.
        let known = ["schemaVersion", "shortcuts", "layout", "params", "sound", "slotCount", "scroll", "slotAppearance"];
        let mut root = serde_json::Map::new();
        root.insert("schemaVersion".into(), serde_json::json!(2));
        root.insert(
            "monitors".into(),
            serde_json::Value::Array(vec![serde_json::Value::Object(profile)]),
        );
        for (key, value) in &obj {
            if known.contains(&key.as_str()) {
                continue;
            }
            root.insert(key.clone(), value.clone());
        }
        raw = serde_json::Value::Object(root);
        v = 2;
    }

    // v2 -> v3：每屏新增滚动视口与文字外观。两者缺省即有意义，只写版本号。
    if v == 2 {
        if let Some(obj) = raw.as_object_mut() {
            obj.insert("schemaVersion".into(), serde_json::json!(3));
            // monitors 缺失/不是数组时不修：那种文档要走降级路径（保留原文件）。
        }
        v = 3;
    }

    // v3 -> v4：成员列表、每屏运行提醒开关、全局快捷唤出。
    //
    // 只有成员必须显式写：成员是 v4 的启动真源，靠回落才正确的文件在
    // 降级往返时身份会重新派生，而且「这份配置到底有没有成员列表」在文件
    // 层面不可判。其余两个字段缺省即关闭。
    if v == 3 {
        if let Some(obj) = raw.as_object_mut() {
            if let Some(monitors) = obj.get_mut("monitors").and_then(|m| m.as_array_mut()) {
                for profile in monitors.iter_mut() {
                    let Some(profile_obj) = profile.as_object_mut() else {
                        continue;
                    };
                    let Some(shortcuts) = profile_obj
                        .get_mut("shortcuts")
                        .and_then(|s| s.as_array_mut())
                    else {
                        continue;
                    };
                    for binding in shortcuts.iter_mut() {
                        let Some(binding_obj) = binding.as_object_mut() else {
                            continue;
                        };
                        backfill_program_member(binding_obj);
                    }
                }
            }
            obj.insert("schemaVersion".into(), serde_json::json!(4));
        }
        v = 4;
    }

    let _ = v;
    if let Some(monitors) = raw.get_mut("monitors").and_then(serde_json::Value::as_array_mut) {
        for profile in monitors {
            restore_legacy_position(profile, from < SCHEMA_VERSION);
        }
    }
    raw
}

fn restore_legacy_position(profile: &mut serde_json::Value, legacy_schema: bool) {
    use super::types::Anchor;

    // Tauri wrote percentages alongside a default layout anchor. GPUI 1.14.1
    // used the explicit anchor, and its bottom-centre preset wrote Y=100.
    let params = profile.get("params");
    let position = |key| params.and_then(|params| params.get(key)).and_then(serde_json::Value::as_f64);
    let (x, y) = (position("defaultPositionX"), position("defaultPositionY"));
    if x.is_none() && y.is_none() {
        return;
    }
    let defaults = serde_json::Map::new();
    let number = |value: Option<f64>, key| {
        value.unwrap_or_else(|| crate::settings::params::effective_number(&defaults, key))
    };
    let Some(profile) = profile.as_object_mut() else { return; };
    let layout = profile.entry("layout").or_insert_with(|| serde_json::json!({}));
    let Some(layout) = layout.as_object_mut() else { return; };
    let needs_position = match layout.get("anchor") {
        None => true,
        Some(raw) => serde_json::from_value::<Anchor>(raw.clone()).is_ok_and(|anchor| {
            legacy_schema || (anchor == Anchor::default() && (x, y) != (Some(50.0), Some(100.0)))
        }),
    };
    if needs_position {
        let anchor = Anchor::from_position_percent(
            number(x, "defaultPositionX"),
            number(y, "defaultPositionY"),
        );
        layout.insert("anchor".into(), serde_json::json!(anchor));
    }
}

/// 给一条 v3 绑定补齐成员列表（**幂等**：已有合法成员就不动）。
pub fn backfill_program_members_value(binding: &mut serde_json::Map<String, serde_json::Value>) {
    backfill_program_member(binding);
}

fn backfill_program_member(binding: &mut serde_json::Map<String, serde_json::Value>) {
    // 已有非空成员列表：尊重它（可能来自更高版本的降级往返）。
    if binding
        .get("programs")
        .and_then(parse_program_members_ref)
        .is_some_and(|items| !items.is_empty())
    {
        return;
    }
    let source = binding
        .get("source")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if source.is_empty() {
        return;
    }
    let kind = binding
        .get("kind")
        .and_then(|k| k.as_str())
        .unwrap_or("exe")
        .to_string();
    let name = binding
        .get("name")
        .and_then(|n| n.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            Path::new(&source)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&source)
                .to_string()
        });
    let mut member = serde_json::Map::new();
    member.insert(
        "memberId".into(),
        serde_json::json!(synthetic_member_id(&source)),
    );
    member.insert("name".into(), serde_json::json!(name));
    member.insert("source".into(), serde_json::json!(source));
    member.insert("kind".into(), serde_json::json!(kind));
    // resolvedTarget 原样搬进成员（它是首成员的启动载荷）。
    if let Some(target) = binding.get("resolvedTarget") {
        member.insert("resolvedTarget".into(), target.clone());
    }
    binding.insert(
        "programs".into(),
        serde_json::Value::Array(vec![serde_json::Value::Object(member)]),
    );
    // programMode 不写：缺省就是单程序，写出去会让升级后没动过的配置
    // 在 diff 里多一行。
}

/// parse_program_members 只吃 &Value；这里需要从 &Value 引用转成可判空的切片。
fn parse_program_members_ref(
    raw: &serde_json::Value,
) -> Option<Vec<super::types::ProgramMember>> {
    match parse_program_members(raw) {
        Ok(Some(list)) => Some(list),
        _ => None,
    }
}

/// v1 绑定数组 -> 槽位身份按数组下标落定的新数组（spec F17）。
///
/// 形状不对时原样透传：交给 serde 在 shortcuts 上报错并保留原文件。
pub fn rewrite_v1_binding_slots(shortcuts: &serde_json::Value) -> serde_json::Value {
    let Some(items) = shortcuts.as_array() else {
        return shortcuts.clone();
    };
    serde_json::Value::Array(
        items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let mut copy = item.clone();
                if let Some(obj) = copy.as_object_mut() {
                    // 数组下标 -> slot。不用原 slot：它表达的是 v1 的内部布局
                    // 序号，与用户看到的图标位置没有稳定关系。
                    obj.insert("slot".into(), serde_json::json!(index as u32));
                }
                copy
            })
            .collect(),
    )
}

/// 旧配置的「目标显示器」意图 -> v2 profile id。
///
/// 「没有 layout 键」与「有 layout 但没有 monitor」必须同解：两者都表示
/// 这份旧配置没有指定目标显示器，等价于跟随主屏。早先 `layout?` 直接返回
/// None，任何从 v0 升上来的用户都会拿到空 id 的 profile，Dock 直接消失。
pub fn resolve_legacy_monitor_id(
    layout: Option<&serde_json::Value>,
    primary_id: Option<&str>,
) -> Option<String> {
    let empty = serde_json::Map::new();
    let obj = layout.and_then(|l| l.as_object()).unwrap_or(&empty);
    match parse_monitor_target(obj.get("monitor")) {
        // 固定到某块屏：原样保留意图，哪怕那块屏现在不在。
        Some(MonitorTarget::Fixed { id }) => Some(id),
        Some(MonitorTarget::Primary) => primary_id.map(|s| s.to_string()),
        // 旧配置没有这个字段（v1 之前）：等价于跟随主屏。
        None => primary_id.map(|s| s.to_string()),
    }
}

/// 扩展名 -> kind 字符串。与 AppKind::kind_str 的取值必须一致。
pub fn kind_from_ext(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "exe" | "com" | "bat" | "cmd" => "exe",
        "lnk" => "lnk",
        "url" => "url",
        "appsfolder" => "appsFolder",
        _ => "folder",
    }
}
