//! 稳定绑定 id 的摘要：直接用已锁定的 `sha2` crate，**不手写摘要算法**。
//!
//! 为什么不再自己实现一份：
//!
//! 1. `poc/gpui/Cargo.lock` 已经锁了 `sha2 0.10.9`（传递依赖），再加一份手写
//!    实现等于把「同一算法两个真源」带回仓库 —— 任何一处笔误都只在某个
//!    平台的某些输入上暴露，而 id 是配置里的稳定主键。
//! 2. 手写版本的唯一优势是「不加依赖」，而这个依赖已经在锁文件里了。
//!
//! 对外形状保持不变：`sha256_hex` 仍是 64 字符小写十六进制，`binding_id_for`
//! 仍是「归一化来源的摘要前 16 位」，与 Tauri 基线 `ShortcutEntry::id_for` 逐字节
//! 一致。测试用官方向量与固定 fixture 双重钉住。

use sha2::{Digest, Sha256};

/// `data` 的 SHA-256 摘要，小写十六进制（64 字符）。
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        // 写入 String 不会失败（format 只处理内存缓冲），忽略返回值即可。
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 绑定稳定 id：`sha256(归一化来源)` 的前 16 位十六进制，与 legacy
/// `ShortcutEntry::id_for` / TS 侧同一张表。
///
/// 归一化只做 `trim` + 反斜杠归一（**不转小写**）：转小写会改变历史 id。
pub fn binding_id_for(source: &str) -> String {
    let normalized = source.trim().replace('/', "\\");
    sha256_hex(normalized.as_bytes())[..16].to_string()
}
