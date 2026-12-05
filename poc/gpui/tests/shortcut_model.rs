//! 快捷方式纯数据模型：id 稳定性、序列化判别值、可保存目标与存在性判据。
//!
//! 这些断言钉住的是**配置兼容性**：id 规则一变，所有历史绑定的主键都会漂移；
//! kind 字面量一变，读同一份 JSON 的旧代码就会把类型判错。两者都不会报错，
//! 只会表现为「用户配置里多出一条重复绑定」或「图标变灰」。

use astradock_gpui_prototype::shortcuts::model::{
    compute_target_exists, is_shell_namespace_path, sha256_hex, AppKind, IconRequest,
    LaunchOutcome, ShortcutEntry, UNRELIABLE_TARGET_WARNINGS,
};
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// sha256 与 id
// ---------------------------------------------------------------------------

#[test]
fn sha256_matches_fips_test_vectors() {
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
    assert_eq!(sha256_hex(b"abc").len(), 64);
}

#[test]
fn id_is_sixteen_hex_and_stable_across_slash_styles() {
    let a = ShortcutEntry::id_for("C:/Windows/notepad.exe");
    let b = ShortcutEntry::id_for("C:\\Windows\\notepad.exe");
    let c = ShortcutEntry::id_for("  C:\\Windows\\notepad.exe  ");
    assert_eq!(a, b, "正斜杠与反斜杠必须归一成同一个 id");
    assert_eq!(b, c, "两端空白必须被去掉");
    assert_eq!(a.len(), 16);
    assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn different_sources_get_different_ids() {
    let a = ShortcutEntry::id_for("C:\\a.exe");
    let b = ShortcutEntry::id_for("C:\\b.exe");
    assert_ne!(a, b);
}

#[test]
fn new_entry_fills_id_from_source() {
    let kind = AppKind::Url {
        url: "https://example.com".into(),
    };
    let entry = ShortcutEntry::new("示例".into(), kind, "https://example.com".into(), true);
    assert_eq!(entry.id, ShortcutEntry::id_for("https://example.com"));
    assert_eq!(entry.name, "示例");
    assert!(entry.warnings.is_empty());
    assert!(entry.is_launchable());
}

// ---------------------------------------------------------------------------
// kind 判别值（落盘契约）
// ---------------------------------------------------------------------------

#[test]
fn kind_str_matches_the_persisted_contract() {
    let exe = AppKind::Exe {
        target: PathBuf::from("C:\\a.exe"),
        args: vec![],
        cwd: None,
    };
    let lnk = AppKind::Lnk {
        path: PathBuf::from("C:\\a.lnk"),
        target: PathBuf::from("C:\\a.exe"),
        args: vec![],
        cwd: None,
        icon_location: None,
    };
    let uwp = AppKind::AppsFolder {
        app_user_model_id: "X!App".into(),
    };
    let url = AppKind::Url {
        url: "https://e".into(),
    };
    let folder = AppKind::Folder {
        path: PathBuf::from("C:\\dir"),
    };
    assert_eq!(exe.kind_str(), "exe");
    assert_eq!(lnk.kind_str(), "lnk");
    assert_eq!(uwp.kind_str(), "appsFolder");
    assert_eq!(url.kind_str(), "url");
    assert_eq!(folder.kind_str(), "folder");
}

#[test]
fn primary_path_is_none_only_for_uwp_and_url() {
    assert!(AppKind::AppsFolder {
        app_user_model_id: "X".into()
    }
    .primary_path()
    .is_none());
    assert!(AppKind::Url { url: "https://e".into() }.primary_path().is_none());
    assert!(AppKind::Folder {
        path: PathBuf::from("C:\\d")
    }
    .primary_path()
    .is_some());
}

#[test]
fn display_target_prefers_aumid_or_url_over_source() {
    let uwp = AppKind::AppsFolder {
        app_user_model_id: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
    };
    assert_eq!(uwp.display_target("shell:AppsFolder\\ignored"), "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
    let url = AppKind::Url {
        url: "https://example.com/x".into(),
    };
    assert_eq!(url.display_target("C:\\x.url"), "https://example.com/x");
}

// ---------------------------------------------------------------------------
// 可保存目标
// ---------------------------------------------------------------------------

fn exe_entry() -> ShortcutEntry {
    ShortcutEntry::new(
        "notepad".into(),
        AppKind::Exe {
            target: PathBuf::from("C:\\Windows\\notepad.exe"),
            args: vec![],
            cwd: None,
        },
        "C:\\Windows\\notepad.exe".into(),
        true,
    )
}

#[test]
fn persistent_target_requires_target_exists() {
    let mut entry = exe_entry();
    assert!(entry.persistent_target().is_some());
    entry.target_exists = false;
    assert!(entry.persistent_target().is_none(), "目标不存在时不得落盘启动目标");
}

#[test]
fn each_unreliable_warning_prefix_blocks_persistence() {
    for prefix in UNRELIABLE_TARGET_WARNINGS {
        let mut entry = exe_entry();
        entry.warnings.push(format!("{prefix}：详细原因"));
        assert!(
            entry.persistent_target().is_none(),
            "告警 {prefix} 必须阻止保存启动目标"
        );
    }
    let mut entry = exe_entry();
    entry.warnings.push("图标取不到，稍后重试".into());
    assert!(
        entry.persistent_target().is_some(),
        "非阻断性告警不得影响保存目标"
    );
}

#[test]
fn empty_payloads_are_not_persistable() {
    let lnk = ShortcutEntry::new(
        "空".into(),
        AppKind::Lnk {
            path: PathBuf::from("C:\\a.lnk"),
            target: PathBuf::new(),
            args: vec![],
            cwd: None,
            icon_location: None,
        },
        "C:\\a.lnk".into(),
        true,
    );
    assert!(lnk.persistent_target().is_none(), "空 target 不可保存");

    let url = ShortcutEntry::new(
        "空".into(),
        AppKind::Url { url: "   ".into() },
        "https://x".into(),
        true,
    );
    assert!(url.persistent_target().is_none(), "空白 URL 不可保存");
}

// ---------------------------------------------------------------------------
// 存在性判据
// ---------------------------------------------------------------------------

#[test]
fn uwp_and_url_are_always_available() {
    assert!(compute_target_exists(&AppKind::AppsFolder {
        app_user_model_id: "x".into()
    }));
    assert!(compute_target_exists(&AppKind::Url {
        url: "https://example.com".into()
    }));
}

#[test]
fn executable_and_folder_check_the_real_filesystem() {
    let dir = std::env::temp_dir();
    assert!(compute_target_exists(&AppKind::Folder { path: dir.clone() }));
    assert!(!compute_target_exists(&AppKind::Folder {
        path: PathBuf::from("C:\\definitely\\not\\here\\at-all")
    }));
    assert!(!compute_target_exists(&AppKind::Exe {
        target: PathBuf::from("C:\\definitely\\not\\here.exe"),
        args: vec![],
        cwd: None,
    }));
}

#[test]
fn shell_namespace_lnk_falls_back_to_lnk_existence() {
    let dir = fixture_dir("model-shellns");
    let lnk_path = dir.join("Explorer.lnk");
    std::fs::write(&lnk_path, b"fixture").expect("写夹具");

    let namespace = AppKind::Lnk {
        path: lnk_path.clone(),
        target: PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
        args: vec![],
        cwd: None,
        icon_location: None,
    };
    let clsid = PathBuf::from("::{CLSID}");
    assert!(is_shell_namespace_path(&clsid));
    assert!(
        compute_target_exists(&namespace),
        "shell 命名空间目标不能按文件存在性判否，否则文件资源管理器会灰化"
    );

    let missing = AppKind::Lnk {
        path: dir.join("gone.lnk"),
        target: PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
        args: vec![],
        cwd: None,
        icon_location: None,
    };
    assert!(!compute_target_exists(&missing), "快捷方式本身不在时应判不可用");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lnk_with_known_target_uses_the_target() {
    let dir = fixture_dir("model-lnktarget");
    let lnk_path = dir.join("a.lnk");
    std::fs::write(&lnk_path, b"fixture").expect("写夹具");
    let missing_target = AppKind::Lnk {
        path: lnk_path,
        target: dir.join("missing.exe"),
        args: vec![],
        cwd: None,
        icon_location: None,
    };
    assert!(!compute_target_exists(&missing_target));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 固定 id 黄金值：由 CPython hashlib.sha256 独立算出，不是从本实现回抄。
///
/// 换实现（手写压缩函数 → sha2 crate）时，这组值必须逐字节不变 —— 否则用户配置里
/// 所有历史绑定的主键都会漂移，而界面上只会表现为「图标顺序乱了」或「重复绑定」。
#[test]
fn id_golden_values_match_an_independent_sha256_implementation() {
    let cases = [
        ("C:\\Windows\\notepad.exe", "8ad8c158dcfe1c42"),
        ("C:/Windows/notepad.exe", "8ad8c158dcfe1c42"),
        ("https://example.com/a?x=1", "18bd85afdfe96f70"),
        (
            "shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            "2f6be764bfccbc22",
        ),
        ("C:\\Program Files\\App\\app.exe", "26f16f63821a1a80"),
    ];
    for (source, expected) in cases {
        assert_eq!(
            ShortcutEntry::id_for(source),
            expected,
            "id 与独立实现不一致：{source}"
        );
    }
}
// ---------------------------------------------------------------------------
// 其它
// ---------------------------------------------------------------------------

#[test]
fn icon_request_standard_is_256_with_dpi_bucket() {
    let req = IconRequest::standard(150);
    assert_eq!(req.size, 256);
    assert_eq!(req.dpi_bucket, 150);
}

#[test]
fn launch_outcome_fail_is_explicit() {
    let outcome = LaunchOutcome::fail("目标不存在");
    assert!(!outcome.ok);
    assert_eq!(outcome.error.as_deref(), Some("目标不存在"));
    assert!(outcome.path.is_none());
    assert!(outcome.pid.is_none());
    assert_eq!(outcome.us, 0);
}

fn fixture_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "astradock-shortcuts-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("创建夹具目录");
    dir
}
