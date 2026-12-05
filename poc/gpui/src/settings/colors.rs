//! 颜色输入解析（spec F21 原文语法）。
//!
//! ## 为什么设置页要自己解析
//!
//! 配置层的 `canonical_rgba` **只收 6/8 位 HEX**，这是刻意的：落盘只保留
//! 一种形状。但 F21 明确要求设置页的**输入**还接受 `#RGB`、`#RGBA`、
//! `rgb()`/`rgba()`、`hsl()`/`hsla()`、`hsv()`/`hsb()`。所以输入语法
//! 属于设置页，落盘语法属于配置层：
//!
//! ```text
//! 用户输入（本模块）  →  #RRGGBBAA（config::canonical_rgba）
//! ```
//!
//! ## 规则（与 spec F21 逐条对应）
//!
//! - HEX：`#RGB`、`#RGBA`、`#RRGGBB`、`#RRGGBBAA`（也接受无 `#`）；
//! - `rgb(r,g,b)` / `rgba(r,g,b,a)`：RGB 通道 0–255 或百分比，alpha 0–1 或百分比；
//! - `hsl(h,s%,l%)` / `hsla(...)`、`hsv(h,s%,v%)` / `hsb(...)`：色相 0–360，
//!   其余分量为百分比；
//! - 任何非法输入返回可读原因，**不猜、不修正**。

use crate::config::canonical_rgba;

/// 解析结果：规范的 `#RRGGBBAA`（大写）。
pub fn parse_color_input(raw: &str) -> Result<String, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("颜色为空".to_string());
    }
    let lower = text.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('#') {
        return parse_hex(rest, raw);
    }
    if lower.starts_with("rgb") {
        return parse_functional(text, "rgb");
    }
    if lower.starts_with("hsl") {
        return parse_functional(text, "hsl");
    }
    if lower.starts_with("hsv") || lower.starts_with("hsb") {
        return parse_functional(text, "hsv");
    }
    // 无 # 的裸 HEX。
    if lower.chars().all(|c| c.is_ascii_hexdigit()) && matches!(lower.len(), 3 | 4 | 6 | 8) {
        return parse_hex(&lower, raw);
    }
    Err(format!(
        "无法识别的颜色 {raw}：支持 #RGB/#RGBA/#RRGGBB/#RRGGBBAA、rgb()/rgba()、hsl()/hsla()、hsv()/hsb()"
    ))
}

fn parse_hex(hex: &str, original: &str) -> Result<String, String> {
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("颜色 {original} 含非十六进制字符"));
    }
    let expanded = match hex.len() {
        3 => {
            let mut out = String::new();
            for ch in hex.chars() {
                out.push(ch);
                out.push(ch);
            }
            out.push_str("FF");
            out
        }
        4 => {
            let mut out = String::new();
            for ch in hex.chars() {
                out.push(ch);
                out.push(ch);
            }
            out
        }
        6 => format!("{hex}FF"),
        8 => hex.to_string(),
        _ => {
            return Err(format!(
                "颜色 {original} 的十六进制位数必须是 3/4/6/8，收到 {}",
                hex.len()
            ))
        }
    };
    canonical_rgba(&format!("#{expanded}"))
        .ok_or_else(|| format!("颜色 {original} 无法归一为 RGBA"))
}

fn parse_functional(raw: &str, fname: &str) -> Result<String, String> {
    let open = raw
        .find('(')
        .ok_or_else(|| format!("颜色 {raw} 缺少左括号"))?;
    let close = raw
        .rfind(')')
        .ok_or_else(|| format!("颜色 {raw} 缺少右括号"))?;
    if close < open {
        return Err(format!("颜色 {raw} 的括号顺序不对"));
    }
    let args = split_args(&raw[open + 1..close])?;
    match fname {
        "rgb" => {
            if args.len() != 3 && args.len() != 4 {
                return Err(format!("rgb() 需要 3 或 4 个分量，收到 {}", args.len()));
            }
            let r = channel(&args[0], 255.0)?;
            let g = channel(&args[1], 255.0)?;
            let b = channel(&args[2], 255.0)?;
            let a = if args.len() == 4 {
                alpha(&args[3])?
            } else {
                255
            };
            Ok(format!("#{r:02X}{g:02X}{b:02X}{a:02X}"))
        }
        "hsl" | "hsv" => {
            if args.len() != 3 && args.len() != 4 {
                return Err(format!("{fname}() 需要 3 或 4 个分量，收到 {}", args.len()));
            }
            let h = hue(&args[0])?;
            let s = percent(&args[1])?;
            let third = percent(&args[2])?;
            let a = if args.len() == 4 {
                alpha(&args[3])?
            } else {
                255
            };
            let (r, g, b) = if fname == "hsl" {
                hsl_to_rgb(h, s, third)
            } else {
                hsv_to_rgb(h, s, third)
            };
            Ok(format!("#{r:02X}{g:02X}{b:02X}{a:02X}"))
        }
        _ => Err(format!("不支持的颜色函数 {fname}")),
    }
}

fn split_args(raw: &str) -> Result<Vec<String>, String> {
    if raw.contains('/') {
        // CSS 4 的 rgb(r g b / a) 形式不在 spec 的语法里，明确拒绝而不是猜。
        return Err("颜色不支持斜杠分隔的 CSS4 写法".to_string());
    }
    let parts: Vec<String> = raw
        .split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return Err("颜色函数没有分量".to_string());
    }
    Ok(parts)
}

fn channel(raw: &str, max: f64) -> Result<u8, String> {
    if let Some(pct) = raw.strip_suffix('%') {
        let value: f64 = pct
            .trim()
            .parse()
            .map_err(|_| format!("通道 {raw} 不是数字"))?;
        let scaled = (value / 100.0 * max).round();
        return Ok(scaled.clamp(0.0, 255.0) as u8);
    }
    let value: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("通道 {raw} 不是数字"))?;
    if !value.is_finite() {
        return Err(format!("通道 {raw} 不是有限数值"));
    }
    Ok(value.round().clamp(0.0, 255.0) as u8)
}

fn alpha(raw: &str) -> Result<u8, String> {
    if let Some(pct) = raw.strip_suffix('%') {
        let value: f64 = pct
            .trim()
            .parse()
            .map_err(|_| format!("alpha {raw} 不是数字"))?;
        return Ok((value / 100.0 * 255.0).round().clamp(0.0, 255.0) as u8);
    }
    let value: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("alpha {raw} 不是数字"))?;
    if !(0.0..=1.0).contains(&value) {
        return Err(format!("alpha {raw} 必须在 0–1"));
    }
    Ok((value * 255.0).round() as u8)
}

fn hue(raw: &str) -> Result<f64, String> {
    let value: f64 = raw
        .trim()
        .trim_end_matches("deg")
        .trim()
        .parse()
        .map_err(|_| format!("色相 {raw} 不是数字"))?;
    if !value.is_finite() {
        return Err(format!("色相 {raw} 不是有限数值"));
    }
    let normalized = value.rem_euclid(360.0);
    Ok(normalized)
}

fn percent(raw: &str) -> Result<f64, String> {
    let text = raw.trim().trim_end_matches('%').trim();
    let value: f64 = text.parse().map_err(|_| format!("分量 {raw} 不是数字"))?;
    if !(0.0..=100.0).contains(&value) {
        return Err(format!("分量 {raw} 必须在 0–100%"));
    }
    Ok(value / 100.0)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h6 = h / 60.0;
    let x = c * (1.0 - (h6 % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match h6 as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    (
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (u8, u8, u8) {
    let c = v * s;
    let h6 = h / 60.0;
    let x = c * (1.0 - (h6 % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match h6 as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    (
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

/// 便捷：解析成功返回规范值，失败返回 `None`（给只读展示用）。
pub fn try_parse_color_input(raw: &str) -> Option<String> {
    parse_color_input(raw).ok()
}
