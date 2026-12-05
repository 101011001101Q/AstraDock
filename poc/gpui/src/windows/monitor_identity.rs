//! 显示器稳定身份：逐条移植 1.12.2 poc/src-tauri/src/monitor.rs 的生产规则。
//!
//! ## 为什么不能拿现有诊断值冒充身份
//!
//! windows::monitors::MonitorTarget::instance_id() 是**诊断用**的实例标识
//! （DISPLAY1@1920x1080@0,0）：它把设备名、分辨率和坐标拼在一起，换分辨率或
//! 挪一下屏就变。拿它当 MonitorProfile::id 的后果是「重启后配置找不到自己的
//! 那块屏」，而配置文件里看起来完好无损。
//!
//! ## 生产规则（与 legacy 同表）
//!
//! | 候选 | 跨重启 | 跨热插拔 | 跨换接口 | 同型号双屏 |
//! |---|---|---|---|---|
//! | HMONITOR 句柄 | 否 | 否 | 否 | — |
//! | DISPLAYn 编号 | 多数时候不变 | 会重排 | 会重排 | 是 |
//! | EDID MONITOR\DEM0001\{GUID}\0004 | 是 | 是 | 是 | 是（含实例号） |
//!
//! 优先级：**EDID → 设备名**。拿不到 EDID 时退到 dev:<设备名>（不稳定，仅保证
//! 可用），并在 idSource 里标明；连设备名都没有时返回空串 + None，由调用方按
//! 「身份未知」处理 —— 空 id 在配置里无法与「跟随主屏」区分。
//!
//! ## 三级匹配强度必须分开报告
//!
//! | 情况 | 结果 | 上层该做什么 |
//! |---|---|---|
//! | 完整 id 相同 | Exact | 直接用 |
//! | 完整 id 不同、型号段相同 | Model（可能**歧义**） | 只提示，**不得**据此改写配置 |
//! | 都不同 / 空 id / dev: 前缀 | None | 回退主屏并如实说明 |
//!
//! 同型号双屏时型号匹配会命中两块：legacy 取第一块并标 model，本模块额外提供
//! model_match_count 与 ResolvedTarget::ambiguous，让调用方能区分「唯一同型号」
//! 与「两块都像」—— 后者绝不能替用户猜是哪一块。

use serde::{Deserialize, Serialize};

/// 显示器标识的来源，供 UI 判断「这个 id 值不值得长期保存」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MonitorIdSource {
    /// 来自监视器上报的 EDID（含实例号），最可信。
    Edid,
    /// 来自 .DISPLAYn 设备名。编号会随插拔重排，不推荐长期保存。
    Device,
    /// 空串：连设备名都没有（理论不可达，兜底用）。
    None,
}

impl MonitorIdSource {
    pub fn as_str(self) -> &'static str {
        match self {
            MonitorIdSource::Edid => "edid",
            MonitorIdSource::Device => "device",
            MonitorIdSource::None => "none",
        }
    }
}

/// 两个 id 的匹配强度。Exact 优于 Model，None = 不是同一块屏。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdMatch {
    Exact,
    Model,
}

impl IdMatch {
    pub fn as_str(self) -> &'static str {
        match self {
            IdMatch::Exact => "exact",
            IdMatch::Model => "model",
        }
    }
}

/// 一块**已连接**显示器（产品用的形状，不是诊断快照）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedMonitor {
    /// 稳定 id（EDID 全串，或 dev:设备名，或空串）。
    pub id: String,
    pub id_source: MonitorIdSource,
    /// 型号短名（EDID 的末段，如 DEM0001）；设备名来源时为空串。
    pub model: String,
    /// .DISPLAYn 设备名。
    pub device: String,
    pub primary: bool,
}

/// DEVICEID 形如 MONITOR\DEM0001\{4d36e96e-...}\0004，取型号段 MONITOR\DEM0001。
///
/// 只用于「精确 id 找不到时的二级匹配」。**不能拿它当主键** —— 同型号双屏会撞。
///
/// 拆法靠段数与形状，不靠固定下标：不同驱动的 DEVICEID 段数不同（有的没有
/// {GUID} 那一段），写死下标会在那些机器上把型号削掉。
pub fn edid_model_of(device_id: &str) -> String {
    let parts: Vec<&str> = device_id.split('\\').filter(|s| !s.is_empty()).collect();
    if parts.len() < 3 {
        // MONITOR\DEM0001 这种本来就没有实例号，原样返回。
        return parts.join("\\");
    }
    let mut end = parts.len();
    // 末段是实例号：全数字（0004）。不是全数字说明形状不同，保守地不动。
    let last = parts[end - 1];
    if !last.is_empty() && last.chars().all(|c| c.is_ascii_digit()) {
        end -= 1;
        // 再到掉 {GUID} 那一段（存在才倒）。
        if end > 1 && parts[end - 1].starts_with('{') {
            end -= 1;
        }
    }
    parts[..end].join("\\")
}

/// 判断「配置里存的 id」与「本次枚举到的 id」是不是同一块屏。
///
/// 大小写不敏感：注册表里是大写，用户手改 settings.json 时可能写小写。
///
/// 设备名 id（dev: 前缀）**只做精确匹配**：它的语义是「这块屏没上报 EDID」，
/// 编号本身就随插拔重排；对它做型号级模糊匹配等于凭空发明一个「同型号」概念，
/// 而两块虚拟屏之间毫无关联。
pub fn match_monitor_id(stored: &str, actual: &str) -> Option<IdMatch> {
    if stored.is_empty() || actual.is_empty() {
        return None;
    }
    if stored.eq_ignore_ascii_case(actual) {
        return Some(IdMatch::Exact);
    }
    if stored.starts_with("dev:") || actual.starts_with("dev:") {
        return None;
    }
    let sm = edid_model_of(stored);
    let am = edid_model_of(actual);
    // 型号段必须非空且真的像型号：否则两个「都拿不到 EDID」的屏会因为都退化
    // 成空型号而互相匹配 —— 那会把「找不到」伪装成「找到了另一块」。
    if sm.is_empty() || am.is_empty() || sm == "MONITOR" {
        return None;
    }
    if sm.eq_ignore_ascii_case(&am) {
        return Some(IdMatch::Model);
    }
    None
}

/// 显示器稳态标识：(id, id_source, model)。
///
/// edid 传 None 表示「这台设备没报 EDID」；调用方（Win32 探测）负责去查。
pub fn stable_id_of(device: &str, edid: Option<&str>) -> (String, MonitorIdSource, String) {
    if let Some(id) = edid.map(str::trim).filter(|s| !s.is_empty()) {
        let model = edid_model_of(id);
        let model_short = model.rsplit('\\').next().unwrap_or(&model).to_string();
        return (id.to_string(), MonitorIdSource::Edid, model_short);
    }
    if device.trim().is_empty() {
        return (String::new(), MonitorIdSource::None, String::new());
    }
    // 设备名做 id 时要加前缀，避免与 EDID 的 MONITOR\... 形状混淆 ——
    // 两者混进同一个字段后，型号段比较会误判。
    (
        format!("dev:{}", device.trim()),
        MonitorIdSource::Device,
        String::new(),
    )
}

/// 在已枚举的列表里按 id 找。**精确匹配优先**，其次型号匹配。
pub fn find_by_id(list: &[ConnectedMonitor], stored: &str) -> Option<(usize, IdMatch)> {
    if stored.is_empty() {
        return None;
    }
    for (i, m) in list.iter().enumerate() {
        if !m.id.is_empty() && m.id.eq_ignore_ascii_case(stored) {
            return Some((i, IdMatch::Exact));
        }
    }
    for (i, m) in list.iter().enumerate() {
        if match_monitor_id(stored, &m.id) == Some(IdMatch::Model) {
            return Some((i, IdMatch::Model));
        }
    }
    None
}

/// 型号匹配能命中几块。**大于 1 就是歧义**：上层不得据此猜「就是第一块」。
pub fn model_match_count(list: &[ConnectedMonitor], stored: &str) -> usize {
    if stored.is_empty() {
        return 0;
    }
    list.iter()
        .filter(|m| match_monitor_id(stored, &m.id) == Some(IdMatch::Model))
        .count()
}

/// 主屏在列表里的下标。列表保证主屏在前，但**不依赖那一保证**。
pub fn primary_index(list: &[ConnectedMonitor]) -> Option<usize> {
    list.iter()
        .position(|m| m.primary)
        // 没有主屏标记（理论上不可能）：退到第 0 项，绝不返回 None 让上层炸。
        .or(if list.is_empty() { None } else { Some(0) })
}

/// 主显示器的稳定 id。None = 枚举不到任何屏（RDP 断开等）。
///
/// 调用方**不得**因此回退到别的东西 —— spec F07「身份不能唯一匹配时不猜测」。
pub fn primary_monitor_id(list: &[ConnectedMonitor]) -> Option<String> {
    let index = primary_index(list)?;
    let id = list.get(index)?.id.trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

/// 目标显示器解析结果的原因分类（与 legacy TargetOutcome 同名同义）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetOutcome {
    /// 跟随 Windows 主屏（配置里 primary 或旧配置没这个字段）。
    Primary,
    /// 精确命中配置里的 id。
    Exact { id: String },
    /// 配置里的 id 不在，但同型号有一块 —— **猜的**，必须标出来。
    Model { id: String, requested: String },
    /// 配置里的 id 不在，也没有同型号 → 回退主屏。
    FellBack { requested: String, reason: String },
}

/// 目标字符串的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub index: usize,
    pub outcome: TargetOutcome,
    /// 实际选中那块屏的稳定 id（回退时也填，供上层日志用）。
    pub resolved_id: String,
    pub resolved_device: String,
    /// outcome 是 Model 且同型号命中**多块** → true。
    ///
    /// 上层看到它必须当成「需要用户重新指认」，**不得**写回配置。
    pub ambiguous: bool,
}

/// 目标字符串解析：None / primary / 空串 → 主屏；fixed:<id> 或裸 id → 指定 id。
///
/// **只吃字符串**，不吃配置结构体：这样选屏是纯函数、可单测。
pub fn resolve_target(list: &[ConnectedMonitor], target: Option<&str>) -> Option<ResolvedTarget> {
    if list.is_empty() {
        return None;
    }
    let requested = target.unwrap_or("primary").trim();
    if requested.is_empty() || requested.eq_ignore_ascii_case("primary") {
        let index = primary_index(list)?;
        return Some(ResolvedTarget {
            index,
            outcome: TargetOutcome::Primary,
            resolved_id: list[index].id.clone(),
            resolved_device: list[index].device.clone(),
            ambiguous: false,
        });
    }

    let stored = requested.strip_prefix("fixed:").unwrap_or(requested);
    match find_by_id(list, stored) {
        Some((index, IdMatch::Exact)) => Some(ResolvedTarget {
            index,
            outcome: TargetOutcome::Exact {
                id: stored.to_string(),
            },
            resolved_id: list[index].id.clone(),
            resolved_device: list[index].device.clone(),
            ambiguous: false,
        }),
        Some((index, IdMatch::Model)) => Some(ResolvedTarget {
            index,
            outcome: TargetOutcome::Model {
                id: list[index].id.clone(),
                requested: stored.to_string(),
            },
            resolved_id: list[index].id.clone(),
            resolved_device: list[index].device.clone(),
            ambiguous: model_match_count(list, stored) > 1,
        }),
        None => {
            // 回退主屏。**不改配置** —— 改配置的话，用户把屏插回来、或驱动装好
            // 之后，dock 再也回不去了。
            let index = primary_index(list)?;
            Some(ResolvedTarget {
                index,
                outcome: TargetOutcome::FellBack {
                    requested: stored.to_string(),
                    reason: if stored.starts_with("dev:") {
                        "设备名 id 只做精确匹配（该屏未上报 EDID）".to_string()
                    } else {
                        "当前已连接显示器里没有这个 id，也没有唯一同型号".to_string()
                    },
                },
                resolved_id: list[index].id.clone(),
                resolved_device: list[index].device.clone(),
                ambiguous: false,
            })
        }
    }
}

/// 一次已连接屏枚举的自描述（给设置页/日志用的一行一条）。
///
/// 明确标出三件容易混淆的事：这块屏是不是主屏、身份来自哪里、同型号是否歧义。
pub fn describe_connected(list: &[ConnectedMonitor]) -> Vec<String> {
    list.iter()
        .map(|m| {
            let role = if m.primary { "主屏" } else { "扩展" };
            let id = if m.id.is_empty() {
                "（身份未知）".to_string()
            } else {
                m.id.clone()
            };
            let model = if m.model.is_empty() {
                String::new()
            } else {
                format!("，型号 {}", m.model)
            };
            let mut line = format!(
                "{} {}（{}{}，设备 {}）",
                role,
                id,
                m.id_source.as_str(),
                model,
                m.device
            );
            if !m.id.is_empty() {
                // 自己按完整 id 命中 Exact，不会计入 Model 匹配；因此 peers >= 1
                // 就说明「还有同型号的另一块」，按型号匹配会歧义。
                let peers = model_match_count(list, &m.id);
                if peers >= 1 {
                    line.push_str(&format!("；同型号另有 {} 块，按型号匹配会歧义", peers));
                }
            }
            if m.id_source == MonitorIdSource::Device {
                line.push_str("；设备名身份不稳定，建议不要长期依赖");
            }
            line
        })
        .collect()
}

#[cfg(windows)]
pub mod win32 {
    //! 只读枚举。任何失败都返回空表而不是 panic。

    use super::{stable_id_of, ConnectedMonitor, MonitorIdSource};
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP,
    };

    /// 从 DISPLAY_DEVICEW 的宽字符数组里取 C 字符串。
    ///
    /// 不用 String::from_utf16_lossy(整个数组)：数组是**定长**的，后面全是 0，
    /// 直接转会在结果里拖一串空字符，写进日志与 JSON 都是垃圾。
    fn utf16_cstr(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    fn wide(raw: &str) -> Vec<u16> {
        raw.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 查一个 .DISPLAYn 设备背后那块**物理显示器**的 EDID 标识。
    ///
    /// 为什么是对**适配器名**做一次 EnumDisplayDevicesW：一级枚举的 DeviceName
    /// 是适配器输出（.DISPLAY1），DeviceID 是显卡的 PCI id —— 那个对区分显示器
    /// 毫无用处。把适配器名当 lpDevice 再枚举一次，拿到的才是监视器自己的
    /// DeviceID。这是本函数全部复杂度的来源，也是「编号会重排、EDID 不会」的落点。
    pub fn edid_of_device(device: &str) -> Option<String> {
        if device.trim().is_empty() {
            return None;
        }
        let name = wide(device);
        unsafe {
            let mut dd = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            // idevnum 从 0 起：一台显示器通常只有一个 Monitor0 子项。
            let ok = EnumDisplayDevicesW(PCWSTR(name.as_ptr()), 0, &mut dd, 0).as_bool();
            if !ok {
                return None;
            }
            let id = utf16_cstr(&dd.DeviceID);
            if id.trim().is_empty() {
                None
            } else {
                Some(id)
            }
        }
    }

    /// 枚举接到桌面上的 .DISPLAYn 设备名。
    pub fn device_names() -> Vec<String> {
        let mut out = Vec::new();
        unsafe {
            let mut index = 0u32;
            loop {
                let mut dd = DISPLAY_DEVICEW {
                    cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                let ok = EnumDisplayDevicesW(PCWSTR::null(), index, &mut dd, 0).as_bool();
                if !ok {
                    break;
                }
                index += 1;
                // 只保留真正接到桌面上的输出（镜像/停用输出不建 Dock）。
                if !dd.StateFlags.contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP) {
                    continue;
                }
                let name = utf16_cstr(&dd.DeviceName);
                if name.is_empty() {
                    continue;
                }
                out.push(name);
            }
        }
        out
    }

    /// 组合设备名与 EDID 得到一块已连接屏（纯组合，可被测试喂假数据）。
    pub fn compose(device: &str, edid: Option<&str>, primary: bool) -> ConnectedMonitor {
        let (id, id_source, model) = stable_id_of(device, edid);
        ConnectedMonitor {
            id,
            id_source,
            model,
            device: device.to_string(),
            primary,
        }
    }

    /// 枚举当前连接的显示器。失败返回空表。
    ///
    /// 主屏身份由主控从 windows::monitors::win32::enumerate() 的 primary 字段给出，
    /// 本函数只按传入的设备名标记 —— 那里是唯一真源，这里不猜。
    pub fn enumerate_with_primary(primary_device: Option<&str>) -> Vec<ConnectedMonitor> {
        let mut out = Vec::new();
        for device in device_names() {
            let edid = edid_of_device(&device);
            let primary = primary_device
                .map(|p| p.eq_ignore_ascii_case(&device))
                .unwrap_or(false);
            out.push(compose(&device, edid.as_deref(), primary));
        }
        // 主屏在前；其余按 id 排（稳定，避免枚举顺序抖动）。
        out.sort_by_key(|m| (!m.primary, m.id.clone(), m.device.clone()));
        out
    }

    /// 只取稳定 id 集合（Dock/AppState 只关心身份）。
    pub fn connected_ids(primary_device: Option<&str>) -> Vec<String> {
        enumerate_with_primary(primary_device)
            .into_iter()
            .filter(|m| m.id_source != MonitorIdSource::None && !m.id.is_empty())
            .map(|m| m.id)
            .collect()
    }

    /// 主屏稳定 id（一次枚举）。
    pub fn primary_id() -> Option<String> {
        let list = enumerate_with_primary(None);
        super::primary_monitor_id(&list)
    }
}
