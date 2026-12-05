//! 稳定 id 的算法契约：SHA-256 官方测试向量 + 绑定 id 的派生规则。
//!
//! 绑定 id 是配置里的稳定主键：算法或截断位置换一种写法，用户下一次迁移写回
//! 就会把所有绑定换成一批新身份，表现为「删除/重排全部错位」。

use astradock_gpui_prototype::config::{binding_id_for, sha256_hex, synthetic_member_id};

#[test]
fn sha256_matches_the_official_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn binding_id_is_the_first_sixteen_hex_chars_of_the_normalized_source_digest() {
    // 归一化只做 trim + 反斜杠归一，**不转小写**。
    let a = binding_id_for("C:\\Apps\\Editor.exe");
    assert_eq!(a.len(), 16);
    assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(a, binding_id_for("  C:\\Apps\\Editor.exe  "));
    assert_eq!(a, binding_id_for("C:/Apps/Editor.exe"));
    assert_ne!(a, binding_id_for("c:\\apps\\editor.exe"), "大小写不同即不同身份");
    assert_eq!(a, sha256_hex(b"C:\\Apps\\Editor.exe")[..16]);
}

#[test]
fn binding_ids_match_externally_computed_values() {
    // 参考值由**外部**实现算出（Python `hashlib.sha256`），不是拿本函数的输出
    // 反向写成期望 —— 两个错会互相抵消。这组值与 Tauri 基线 `id_for` 相同。
    let cases = [
        ("C:\\Apps\\Editor.exe", "17c511120bf11c51"),
        ("C:\\Apps\\Game\\launcher.exe", "77fd6a1d558fd765"),
        ("C:\\Desktop\\App.LNK", "55cd694e772d27d9"),
    ];
    for (source, expected) in cases {
        assert_eq!(binding_id_for(source), expected, "来源 {source}");
    }
}

#[test]
fn sha2_backed_digest_matches_known_long_input_digest() {
    // 一兆个 a 的摘要（FIPS 180-4 附录测试向量）：钉住「同一算法」而不是
    // 「同一段实现」。
    use std::fmt::Write as _;
    let mut big = String::new();
    for _ in 0..1000 {
        let _ = write!(big, "{}", "a".repeat(1000));
    }
    assert_eq!(big.len(), 1_000_000);
    assert_eq!(
        sha256_hex(big.as_bytes()),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}

#[test]
fn member_ids_are_deterministic_per_source() {
    let a = synthetic_member_id("C:\\Apps\\Editor.exe");
    assert!(a.starts_with('m'));
    assert_eq!(a.len(), 9);
    assert_eq!(a, synthetic_member_id("  C:\\Apps\\Editor.exe"));
    assert_ne!(a, synthetic_member_id("C:\\Apps\\Other.exe"));
}
