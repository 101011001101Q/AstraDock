//! 用**纳管夹具**（`poc/tests/fixtures/f25-group-icon-cases.json`，只读）验证
//! GPUI 配置层的 `groupIcon` 语义与 Tauri 基线逐条一致。
//!
//! 这张表是 TS 与 Rust 的**跨语言执行用例表**：改表等于改契约。本测试只读它，
//! 不复制、不改写；夹具路径用 `CARGO_MANIFEST_DIR` 相对定位（`poc/gpui` -> `poc/tests`）。

use astradock_gpui_prototype::config::{parse_group_icon, GroupIcon};

/// 夹具位置：仓库里是 `poc/gpui` -> `poc/tests/fixtures`；隔离 harness 里是
/// 同目录下的 `tests/fixtures` 副本（复制自同一份纳管文件，仍为只读使用）。
fn fixture_path() -> std::path::PathBuf {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let candidates = [
        manifest
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("f25-group-icon-cases.json"),
        manifest
            .join("tests")
            .join("fixtures")
            .join("f25-group-icon-cases.json"),
    ];
    for candidate in candidates {
        if candidate.exists() {
            return candidate;
        }
    }
    manifest.join("tests/fixtures/f25-group-icon-cases.json")
}

#[test]
fn group_icon_cases_match_the_shared_fixture() {
    let path = fixture_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => panic!("读不到纳管夹具 {}（{e}）", path.display()),
    };
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    let cases = doc["cases"].as_array().expect("cases 数组");
    assert!(cases.len() >= 15, "夹具用例数量异常：{}", cases.len());

    let mut checked = 0usize;
    for case in cases {
        let name = case["name"].as_str().unwrap_or("(未命名)");
        let present = case["present"].as_bool().unwrap_or(true);
        let value = case.get("value").cloned().unwrap_or(serde_json::Value::Null);
        let expected = case.get("expect").cloned().unwrap_or(serde_json::Value::Null);

        let actual = if present {
            match parse_group_icon(&value) {
                Some(icon) => serde_json::to_value(icon).unwrap(),
                None => serde_json::Value::Null,
            }
        } else {
            // 键不存在 = 旧绑定 = 没配过
            serde_json::Value::Null
        };

        assert_eq!(actual, expected, "用例「{name}」不一致");

        // 认得的选择里带的未知键必须**原样写回**（保存时不能吃掉）。
        if let Some(expected_obj) = expected.as_object() {
            if let Some(known) = parse_group_icon(&value) {
                let round = serde_json::to_value(&known).unwrap();
                for (key, v) in expected_obj {
                    assert_eq!(
                        round.get(key),
                        Some(v),
                        "用例「{name}」的键 {key} 没有原样写回"
                    );
                }
            }
        }
        checked += 1;
    }
    assert_eq!(checked, cases.len());
}

#[test]
fn member_selection_with_whitespace_is_trimmed_like_the_baseline() {
    let icon = parse_group_icon(&serde_json::json!({ "mode": "member", "memberId": "  mA  " }))
        .expect("member selection");
    match icon {
        GroupIcon::Member { member_id, .. } => assert_eq!(member_id, "mA"),
        other => panic!("expected member, got {other:?}"),
    }
}
