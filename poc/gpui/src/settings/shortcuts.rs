//! 快捷唤出热键（F27）：按键录入、文本解析与显示格式化。
//!
//! **本模块不注册、不注销、不查询真实热键。** spec F27 要求热键登记是
//! 平台副作用，必须由应用层在真实设置窗口的授权下完成；设置窗口只把
//! 用户输入解析成结构化请求，通过显式 callback 交给主控。
//!
//! 语法沿用现版（`poc/src-tauri` 的全局热键注册表接受 `Ctrl+Alt+D` 这类
//! 组合）：修饰键 `Ctrl/Control`、`Alt`、`Shift`、`Win/Super/Meta/Cmd`，
//! 主键为单个字母/数字/功能键/F1–F24 或少量具名键。解析失败返回可读原因，
//! 绝不静默改成别的组合。

/// 修饰键集合（顺序固定，便于比较与显示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

impl Modifiers {
    pub fn is_empty(self) -> bool {
        !self.ctrl && !self.alt && !self.shift && !self.win
    }

    /// 规范化的显示前缀，例如 `Ctrl+Alt+`。
    pub fn prefix(self) -> String {
        let mut out = String::new();
        if self.ctrl {
            out.push_str("Ctrl+");
        }
        if self.alt {
            out.push_str("Alt+");
        }
        if self.shift {
            out.push_str("Shift+");
        }
        if self.win {
            out.push_str("Win+");
        }
        out
    }
}

/// 解析后的热键。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: Modifiers,
    /// 规范化后的主键显示名（`D`、`F5`、`Space`…）。
    pub key: String,
}

impl Hotkey {
    /// 规范化文本，例如 `Ctrl+Alt+D`。
    pub fn canonical(&self) -> String {
        format!("{}{}", self.modifiers.prefix(), self.key)
    }
}

/// 具名主键（大小写不敏感匹配后统一成这里的写法）。
const NAMED_KEYS: &[&str] = &[
    "Space",
    "Enter",
    "Tab",
    "Escape",
    "Backspace",
    "Delete",
    "Insert",
    "Home",
    "End",
    "PageUp",
    "PageDown",
    "Left",
    "Right",
    "Up",
    "Down",
    "PrintScreen",
    "Pause",
];

/// 解析用户输入的热键文本。
///
/// 规则：
/// - 大小写不敏感，允许首尾与分隔符两侧空白；
/// - 至少要有一个修饰键（F27 的热键是全局登记，裸键会抢走全系统按键）；
/// - 主键只能是单个字母/数字、F1–F24 或 `NAMED_KEYS` 里的具名键；
/// - 重复修饰键、空段、未知键都返回可定位的错误。
pub fn parse_hotkey(raw: &str) -> Result<Hotkey, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("热键为空：清空请使用「清除」按钮，而不是提交空文本".to_string());
    }
    let mut modifiers = Modifiers::default();
    let mut key: Option<String> = None;
    for part in trimmed.split('+') {
        let token = part.trim();
        if token.is_empty() {
            return Err(format!("热键 `{raw}` 含空段（例如多余的 `+`）"));
        }
        let lower = token.to_lowercase();
        let modifier = match lower.as_str() {
            "ctrl" | "control" => Some(0),
            "alt" => Some(1),
            "shift" => Some(2),
            "win" | "super" | "meta" | "cmd" => Some(3),
            _ => None,
        };
        if let Some(which) = modifier {
            let slot = match which {
                0 => &mut modifiers.ctrl,
                1 => &mut modifiers.alt,
                2 => &mut modifiers.shift,
                _ => &mut modifiers.win,
            };
            if *slot {
                return Err(format!("热键 `{raw}` 里重复出现了修饰键 `{token}`"));
            }
            *slot = true;
            continue;
        }
        if key.is_some() {
            return Err(format!("热键 `{raw}` 只能有一个主键（`{token}` 是第二个）"));
        }
        key = Some(normalize_key(token)?);
    }
    let Some(key) = key else {
        return Err(format!("热键 `{raw}` 缺少主键（例如 `Ctrl+Alt+D` 的 D）"));
    };
    if modifiers.is_empty() {
        return Err(format!(
            "热键 `{raw}` 至少需要一个修饰键（Ctrl/Alt/Shift/Win）；全局裸键会抢走其他程序的输入"
        ));
    }
    Ok(Hotkey { modifiers, key })
}

/// 主键规范化。
fn normalize_key(token: &str) -> Result<String, String> {
    let upper = token.to_uppercase();
    if upper.len() == 1 {
        let ch = upper.chars().next().unwrap();
        if ch.is_ascii_alphanumeric() {
            return Ok(upper);
        }
    }
    if let Some(rest) = upper.strip_prefix('F') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Ok(format!("F{n}"));
            }
        }
    }
    for named in NAMED_KEYS {
        if named.eq_ignore_ascii_case(token) {
            return Ok((*named).to_string());
        }
    }
    Err(format!(
        "无法识别的主键 `{token}`：只接受单个字母/数字、F1–F24 或 {}",
        NAMED_KEYS.join("/")
    ))
}

/// 解析并规范化；失败时保留原文本，供界面就地提示。
pub fn normalize_hotkey_text(raw: &str) -> Result<String, String> {
    parse_hotkey(raw).map(|h| h.canonical())
}

pub(crate) fn capture_keystroke(
    keystroke: &gpui::Keystroke,
    shift_down: bool,
) -> Result<Option<Hotkey>, String> {
    let key = keystroke.key.as_str();
    if matches!(key, "ctrl" | "control" | "alt" | "shift" | "win" | "super" | "meta" | "cmd" | "fn") {
        return Ok(None);
    }

    let mut modifiers = Modifiers {
        ctrl: keystroke.modifiers.control,
        alt: keystroke.modifiers.alt,
        shift: keystroke.modifiers.shift,
        win: keystroke.modifiers.platform,
    };
    // GPUI on Windows uses the shifted character as the key and drops the Shift flag.
    // Translate that character through the active layout to recover the digit's virtual key.
    let digit = if shift_down && !modifiers.shift {
        shifted_digit(key)
    } else {
        None
    };
    modifiers.shift |= digit.is_some();
    if modifiers.is_empty() {
        return Err("请同时按住 Ctrl、Alt、Shift 或 Win 中至少一个键。".into());
    }
    let key = match digit {
        Some(digit) => digit.to_string(),
        None => normalize_key(key)?,
    };
    Ok(Some(Hotkey { modifiers, key }))
}

#[cfg(windows)]
fn shifted_digit(key: &str) -> Option<char> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VkKeyScanW, VK_0, VK_9};

    let mut chars = key.encode_utf16();
    let character = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let scan = unsafe { VkKeyScanW(character) };
    let virtual_key = scan as u16 & 0xff;
    (scan >> 8 == 1 && (VK_0.0..=VK_9.0).contains(&virtual_key))
        .then(|| char::from(virtual_key as u8))
}

#[cfg(not(windows))]
fn shifted_digit(_key: &str) -> Option<char> {
    None
}

/// 把配置里的旧值转成界面显示（不校验，避免把历史坏值变成「不能打开设置页」）。
pub fn display_hotkey(raw: Option<&str>) -> String {
    raw.unwrap_or("").trim().to_string()
}
