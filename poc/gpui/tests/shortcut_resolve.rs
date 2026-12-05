//! 解析层：类别判定、归一化、.url 解析、环境变量展开、参数拆分、受控 .lnk 夹具。
//!
//! 真实用户目录里的快捷方式**从不**参与本测试：所有 .lnk 都是本测试现场用
//! IShellLinkW 写进临时目录的夹具，目标指向一个不存在的路径（因此不会、也不该
//! 启动任何程序）。测试结束即删除夹具目录。

use astradock_gpui_prototype::shortcuts::model::AppKind;
use astradock_gpui_prototype::shortcuts::resolve::{
    classify_by_string, default_name, expand_env_vars, normalize_source, parse_url_file, resolve,
    split_command_line_args, to_windows_path, url_from_bytes, SourceKind,
};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// 类别判定（纯逻辑）
// ---------------------------------------------------------------------------

#[test]
fn classify_recognizes_every_supported_source() {
    assert_eq!(
        classify_by_string("C:\\Windows\\notepad.exe"),
        Some(SourceKind::Exe)
    );
    assert_eq!(classify_by_string("C:\\a.COM"), Some(SourceKind::Exe));
    assert_eq!(classify_by_string("C:\\a.lnk"), Some(SourceKind::Lnk));
    assert_eq!(classify_by_string("C:\\a.url"), Some(SourceKind::UrlFile));
    assert_eq!(
        classify_by_string("https://example.com/a?b=c"),
        Some(SourceKind::UrlLiteral)
    );
    assert_eq!(
        classify_by_string("http://example.com"),
        Some(SourceKind::UrlLiteral)
    );
    assert_eq!(
        classify_by_string("shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
        Some(SourceKind::AppsFolder)
    );
    assert_eq!(
        classify_by_string("Shell:AppsFolder\\X!App"),
        Some(SourceKind::AppsFolder),
        "shell 前缀大小写不敏感"
    );
    assert_eq!(classify_by_string("C:\\a.bat"), Some(SourceKind::Batch));
    assert_eq!(classify_by_string("C:\\a.cmd"), Some(SourceKind::Batch));
    assert_eq!(classify_by_string("C:\\a.txt"), None);
    assert_eq!(classify_by_string("   "), None);
}

#[test]
fn classify_strips_quoted_paths_from_explorer_copy_as_path() {
    assert_eq!(
        classify_by_string("\"C:\\Program Files\\App\\app.exe\""),
        Some(SourceKind::Exe)
    );
}

// ---------------------------------------------------------------------------
// 归一化
// ---------------------------------------------------------------------------

#[test]
fn normalize_source_strips_quotes_and_whitespace_only() {
    assert_eq!(
        normalize_source("  \"C:/Program Files/a.exe\"  "),
        "C:/Program Files/a.exe"
    );
    // 关键：URL 不得被斜杠归一化破坏
    assert_eq!(
        normalize_source("https://example.com/a/b"),
        "https://example.com/a/b"
    );
}

#[test]
fn to_windows_path_is_applied_to_paths_only() {
    assert_eq!(to_windows_path("C:/a/b.exe"), "C:\\a\\b.exe");
    assert_eq!(to_windows_path("C:\\a"), "C:\\a");
}

#[test]
fn normalized_id_matches_entry_id_rule() {
    // 解析出来的 source 与 id_for 的归一化必须一致，否则同一个程序会加两次。
    let entry = resolve("C:/Windows/notepad.exe").expect("notepad 应存在");
    assert!(!entry.source.contains('/'), "路径类 source 不得残留正斜杠");
    assert_eq!(entry.id, astradock_gpui_prototype::shortcuts::model::ShortcutEntry::id_for(&entry.source));
}

// ---------------------------------------------------------------------------
// .url INI 解析
// ---------------------------------------------------------------------------

#[test]
fn parse_url_file_takes_first_url_line() {
    let text = "[InternetShortcut]\r\nURL=https://example.com/a?x=1\r\nIconIndex=0\r\n";
    assert_eq!(
        parse_url_file(text),
        Some("https://example.com/a?x=1".to_string())
    );
}

#[test]
fn parse_url_file_accepts_lowercase_and_bom() {
    let text = "\u{feff}[InternetShortcut]\r\nurl= https://e.example/x \r\n";
    assert_eq!(
        parse_url_file(text),
        Some("https://e.example/x".to_string())
    );
}

#[test]
fn parse_url_file_rejects_missing_or_empty_url() {
    assert_eq!(parse_url_file("[InternetShortcut]\r\nIconIndex=0\r\n"), None);
    assert_eq!(parse_url_file("URL=\r\n"), None);
    assert_eq!(parse_url_file(""), None);
}

#[test]
fn url_from_bytes_is_lossy_not_failing() {
    // 非法字节出现在说明性文本里不该让整条绑定失效
    let bytes = b"[InternetShortcut]\r\nURL=https://ok.example/p\r\nName=\xFF\xFE\r\n";
    assert_eq!(url_from_bytes(bytes).unwrap(), "https://ok.example/p");
    assert!(url_from_bytes(b"no url here").is_err());
}

// ---------------------------------------------------------------------------
// 默认名
// ---------------------------------------------------------------------------

#[test]
fn default_name_strips_extension_and_unpacks_aumid() {
    assert_eq!(
        default_name("C:\\Program Files\\Chrome\\chrome.exe", SourceKind::Exe),
        "chrome"
    );
    assert_eq!(default_name("C:\\a\\我的工具.lnk", SourceKind::Lnk), "我的工具");
    assert_eq!(default_name("C:\\Windows", SourceKind::Folder), "Windows");
    assert_eq!(
        default_name(
            "shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            SourceKind::AppsFolder
        ),
        "Microsoft.WindowsCalculator"
    );
    assert_eq!(
        default_name("https://example.com/a", SourceKind::UrlLiteral),
        "https://example.com/a"
    );
}

// ---------------------------------------------------------------------------
// 环境变量展开
// ---------------------------------------------------------------------------

#[test]
fn expand_env_vars_handles_known_and_unknown_variables() {
    let (no_var, warnings) = expand_env_vars("C:\\plain\\path.exe");
    assert_eq!(no_var, "C:\\plain\\path.exe");
    assert!(warnings.is_empty());

    let (expanded, warnings) = expand_env_vars("%SystemRoot%\\System32\\notepad.exe");
    assert!(
        !expanded.contains('%'),
        "已知变量必须被展开：{expanded}"
    );
    assert!(warnings.is_empty());

    // 不存在的变量名会原样留下：必须记告警而不是静默
    let (kept, warnings) = expand_env_vars("%NOT_A_REAL_VAR_12345%\\a.exe");
    assert!(kept.contains('%'));
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("未完全展开"));
}

// ---------------------------------------------------------------------------
// 参数拆分（真实 CommandLineToArgvW）
// ---------------------------------------------------------------------------

#[test]
fn split_command_line_args_keeps_quoted_paths_whole() {
    let args = split_command_line_args("\"C:\\Program Files\\App\\app.exe\" --flag 中文");
    assert_eq!(
        args,
        vec![
            "C:\\Program Files\\App\\app.exe".to_string(),
            "--flag".to_string(),
            "中文".to_string()
        ]
    );
    assert!(split_command_line_args("   ").is_empty());
}

#[test]
fn split_command_line_args_handles_trailing_backslash_quote() {
    // 这条形状（以反斜杠结尾的引号参数）正是引号规则最容易写错的地方
    let args = split_command_line_args("\"--dir=C:\\a b\\\\\"");
    assert_eq!(args, vec!["--dir=C:\\a b\\".to_string()]);
}

// ---------------------------------------------------------------------------
// 解析入口：路径类
// ---------------------------------------------------------------------------

#[test]
fn resolve_exe_uses_its_parent_as_cwd_and_no_args() {
    let entry = resolve("C:\\Windows\\System32\\notepad.exe").expect("notepad 存在");
    match &entry.kind {
        AppKind::Exe { target, args, cwd } => {
            assert!(target.exists());
            assert!(args.is_empty());
            assert_eq!(cwd.as_deref(), target.parent());
        }
        other => panic!("类别错了：{other:?}"),
    }
    assert!(entry.target_exists);
    assert_eq!(entry.name, "notepad");
}

#[test]
fn resolve_folder_marks_target_exists_by_directory() {
    let entry = resolve("C:\\Windows").expect("Windows 目录存在");
    assert_eq!(entry.kind.kind_str(), "folder");
    assert!(entry.target_exists);
}

#[test]
fn resolve_url_literal_keeps_url_exactly() {
    let entry = resolve("https://example.com/a/b?x=1").expect("URL 应能解析");
    match &entry.kind {
        AppKind::Url { url } => assert_eq!(url, "https://example.com/a/b?x=1"),
        other => panic!("类别错了：{other:?}"),
    }
    assert_eq!(entry.source, "https://example.com/a/b?x=1");
    assert!(entry.target_exists, "URL 离线不可验证，必须按可用处理");
}

#[test]
fn resolve_apps_folder_extracts_trailing_aumid() {
    let entry = resolve("shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App")
        .expect("UWP 来源应能解析");
    match &entry.kind {
        AppKind::AppsFolder { app_user_model_id } => {
            assert_eq!(app_user_model_id, "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App")
        }
        other => panic!("类别错了：{other:?}"),
    }
    assert!(entry.target_exists);
    assert_eq!(entry.warnings.len(), 1, "UWP 应带一条「无法离线验证」的说明");
}

#[test]
fn resolve_rejects_batch_relative_missing_and_unknown() {
    let batch = resolve("C:\\a.bat").expect_err("批处理必须明确拒绝");
    assert!(batch.contains("暂不支持"), "错误文案要说清不支持：{batch}");

    let relative = resolve("notepad.exe").expect_err("相对路径必须拒绝");
    assert!(relative.contains("不是绝对路径"));

    let missing = resolve("C:\\definitely\\not\\here\\app.exe").expect_err("不存在的 exe 必须拒绝");
    assert!(missing.contains("目标不存在"));

    let unknown = resolve("C:\\some.file.with.unknown.ext").expect_err("未知类型必须拒绝");
    assert!(unknown.contains("不认识的绑定类型"));
}

#[test]
fn resolve_many_skips_failures_and_keeps_order() {
    let sources = vec![
        "C:\\Windows\\System32\\notepad.exe".to_string(),
        "C:\\no\\such\\app.exe".to_string(),
        "C:\\Windows".to_string(),
    ];
    let (ok, failed) = astradock_gpui_prototype::shortcuts::resolve::resolve_many(&sources);
    assert_eq!(ok.len(), 2);
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].0, "C:\\no\\such\\app.exe");
    assert_eq!(ok[0].name, "notepad");
    assert_eq!(ok[1].name, "Windows");
}

// ---------------------------------------------------------------------------
// 受控 .lnk 夹具（现场写入临时目录，绝不读取用户快捷方式）
// ---------------------------------------------------------------------------

#[test]
fn resolves_a_fixture_lnk_with_args_cwd_and_negative_icon_index() {
    let dir = fixture_dir("resolve-lnk");
    let lnk = dir.join("fixture.lnk");
    write_fixture_lnk(
        &lnk,
        "C:\\does-not-exist\\target.exe",
        "--flag \"a b\" 中文",
        "C:\\does-not-exist",
    );

    let entry = resolve(&lnk.display().to_string()).expect("夹具 .lnk 应能解析");
    match &entry.kind {
        AppKind::Lnk {
            path,
            target,
            args,
            cwd,
            icon_location,
        } => {
            assert_eq!(path, &lnk);
            assert_eq!(target, &PathBuf::from("C:\\does-not-exist\\target.exe"));
            assert_eq!(
                args,
                &vec!["--flag".to_string(), "a b".to_string(), "中文".to_string()],
                "参数必须按命令行规则拆成 argv"
            );
            assert_eq!(cwd, &Some(PathBuf::from("C:\\does-not-exist")));
            assert!(icon_location.is_none(), "未设置图标时不得伪造图标位置");
        }
        other => panic!("类别错了：{other:?}"),
    }
    assert!(
        !entry.target_exists,
        "目标不存在时 target_exists 必须为 false（但记录保留）"
    );
    assert_eq!(entry.name, "fixture");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resolves_a_fixture_lnk_pointing_at_existing_exe() {
    let dir = fixture_dir("resolve-lnk-live");
    let lnk = dir.join("live.lnk");
    write_fixture_lnk(&lnk, "C:\\Windows\\System32\\notepad.exe", "", "");
    let entry = resolve(&lnk.display().to_string()).expect("夹具 .lnk 应能解析");
    assert_eq!(entry.kind.kind_str(), "lnk");
    assert!(entry.target_exists, "目标存在时 target_exists 必须为 true");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resolves_a_fixture_url_file() {
    let dir = fixture_dir("resolve-url");
    let url_path = dir.join("site.url");
    std::fs::write(
        &url_path,
        b"[InternetShortcut]\r\nURL=https://example.com/deep/path?q=1\r\n",
    )
    .expect("写夹具");
    let entry = resolve(&url_path.display().to_string()).expect(".url 应能解析");
    match &entry.kind {
        AppKind::Url { url } => assert_eq!(url, "https://example.com/deep/path?q=1"),
        other => panic!("类别错了：{other:?}"),
    }
    assert_eq!(entry.name, "site");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 夹具工具
// ---------------------------------------------------------------------------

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

/// 用 IShellLinkW 写一个**只指向不存在路径**的快捷方式夹具。
fn write_fixture_lnk(lnk: &Path, target: &str, args: &str, cwd: &str) {
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let owned = hr.is_ok();
    assert!(
        owned || hr.0 as u32 == 0x8001_0106,
        "COM 初始化失败：{:08x}",
        hr.0 as u32
    );

    {
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.expect("创建 IShellLink");
        let w = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
        let target_w = w(target);
        unsafe { link.SetPath(PCWSTR(target_w.as_ptr())) }.expect("SetPath");
        if !args.is_empty() {
            let args_w = w(args);
            unsafe { link.SetArguments(PCWSTR(args_w.as_ptr())) }.expect("SetArguments");
        }
        if !cwd.is_empty() {
            let cwd_w = w(cwd);
            unsafe { link.SetWorkingDirectory(PCWSTR(cwd_w.as_ptr())) }.expect("SetWorkingDirectory");
        }
        let file: IPersistFile = link.cast().expect("QueryInterface IPersistFile");
        let lnk_w = w(&lnk.display().to_string());
        unsafe { file.Save(PCWSTR(lnk_w.as_ptr()), true) }.expect("Save .lnk");
    }

    if owned {
        unsafe { CoUninitialize() };
    }
}
