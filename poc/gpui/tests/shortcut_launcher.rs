//! 启动决策层：引号往返、740 回退语义、失败归因、五类目标分流与返回结果。
//!
//! **本测试绝不启动任何真实程序、绝不触发 UAC。** 所有「真正拉起来」的一步都换成
//! 记录器（RecordingBackend），断言的是生产决策本身：哪些错误才回退、回退时参数与
//! 工作目录是否原样透传、失败是否被如实上报。

use astradock_gpui_prototype::shortcuts::launcher::{
    build_command_line, build_shell_parameters, classify_create_failure, launch, launch_exe_with,
    launch_resolved, needs_quoting, quote_arg, shell_exec_err_text, shell_failure_text,
    CreateFailure, ProcessBackend, ELEVATION_REQUIRED_HRESULT, UAC_CANCELLED_HRESULT,
};
use astradock_gpui_prototype::shortcuts::model::{AppKind, ShortcutEntry};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// 记录器：替代真实 Win32 后端
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Calls {
    creates: Vec<(PathBuf, Vec<String>, Option<PathBuf>)>,
    elevated: Vec<(PathBuf, Vec<String>, Option<PathBuf>)>,
}

struct RecordingBackend {
    create_result: Result<u32, u32>,
    elevated_result: Result<u32, String>,
    calls: RefCell<Calls>,
}

impl RecordingBackend {
    fn create_ok(pid: u32) -> Self {
        Self {
            create_result: Ok(pid),
            elevated_result: Ok(0),
            calls: RefCell::new(Calls::default()),
        }
    }
    fn create_fails(code: u32) -> Self {
        Self {
            create_result: Err(code),
            elevated_result: Ok(0),
            calls: RefCell::new(Calls::default()),
        }
    }
}

impl ProcessBackend for RecordingBackend {
    fn create_process(
        &self,
        program: &Path,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<u32, u32> {
        self.calls.borrow_mut().creates.push((
            program.to_path_buf(),
            args.to_vec(),
            cwd.map(|p| p.to_path_buf()),
        ));
        self.create_result
    }

    fn elevated_shell(
        &self,
        target: &Path,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<u32, String> {
        self.calls.borrow_mut().elevated.push((
            target.to_path_buf(),
            args.to_vec(),
            cwd.map(|p| p.to_path_buf()),
        ));
        self.elevated_result.clone()
    }
}

fn existing_exe() -> PathBuf {
    PathBuf::from("C:\\Windows\\System32\\notepad.exe")
}

// ---------------------------------------------------------------------------
// 引号规则（纯逻辑）
// ---------------------------------------------------------------------------

#[test]
fn plain_arguments_are_not_quoted() {
    assert!(!needs_quoting("--flag"));
    assert!(!needs_quoting("C:\\Windows\\notepad.exe"));
    // 不经 cmd.exe，shell 元字符只是普通字符
    assert!(!needs_quoting("a&b"));
    assert!(!needs_quoting("a|b"));
    assert_eq!(quote_arg("--flag"), "--flag");
}

#[test]
fn space_quote_and_empty_get_quoted() {
    assert_eq!(
        quote_arg("C:\\Program Files\\App\\app.exe"),
        "\"C:\\Program Files\\App\\app.exe\""
    );
    assert_eq!(quote_arg("say \"hi\""), "\"say \\\"hi\\\"\"");
    assert_eq!(quote_arg(""), "\"\"");
    assert!(needs_quoting("a\tb"));
    assert!(needs_quoting("a\nb"));
}

#[test]
fn trailing_backslash_in_a_quoted_argument_is_doubled() {
    // 含空格 → 走加引号分支，末尾反斜杠必须翻倍，否则收尾引号被吃掉
    assert_eq!(quote_arg("--dir=C:\\a b\\"), "\"--dir=C:\\a b\\\\\"");
    // 无空格 → 不加引号，反斜杠**不**翻倍
    assert_eq!(quote_arg("--dir=C:\\ab\\"), "--dir=C:\\ab\\");
}

#[test]
fn command_line_roundtrips_through_the_real_parser() {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::UI::Shell::CommandLineToArgvW;

    let cases: Vec<String> = vec![
        "--flag".to_string(),
        "C:\\Program Files\\Some App\\app.exe".to_string(),
        "say \"hi\"".to_string(),
        "a\\\"b".to_string(),
        "--dir=C:\\a b\\".to_string(),
        "C:\\a\\\\b\\\\\\".to_string(),
        "普通中文参数".to_string(),
        "a b c".to_string(),
    ];

    for case in &cases {
        let line = build_command_line("prog.exe", std::slice::from_ref(case));
        let wide: Vec<u16> = line.encode_utf16().chain(std::iter::once(0)).collect();
        let mut argc = 0i32;
        let argv = unsafe { CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut argc) };
        assert!(!argv.is_null(), "CommandLineToArgvW 失败：{line}");
        let mut got = Vec::new();
        unsafe {
            let slice = std::slice::from_raw_parts(argv, argc as usize);
            for p in slice {
                got.push(p.to_string().unwrap_or_default());
            }
            let _ = LocalFree(Some(HLOCAL(argv as *mut core::ffi::c_void)));
        }
        assert_eq!(
            got,
            vec!["prog.exe".to_string(), case.clone()],
            "参数往返失败：{case:?}（命令行 {line:?}）"
        );
    }
}

#[test]
fn shell_parameters_use_the_same_quoting_rules() {
    let params = build_shell_parameters(&[
        "--x".to_string(),
        "C:\\Program Files\\a b".to_string(),
    ]);
    assert_eq!(params, "--x \"C:\\Program Files\\a b\"");
    assert_eq!(build_shell_parameters(&[]), "");
}

// ---------------------------------------------------------------------------
// 740 回退
// ---------------------------------------------------------------------------

#[test]
fn classify_accepts_both_hresult_and_bare_code() {
    assert_eq!(
        classify_create_failure(ELEVATION_REQUIRED_HRESULT),
        CreateFailure::ElevationRequired
    );
    assert_eq!(
        classify_create_failure(740),
        CreateFailure::ElevationRequired,
        "裸 Win32 码也必须识别"
    );
    assert_eq!(classify_create_failure(2), CreateFailure::Other);
    assert_eq!(classify_create_failure(5), CreateFailure::Other);
    assert_eq!(classify_create_failure(0x8007_0057), CreateFailure::Other);
}

#[test]
fn successful_create_does_not_fall_back() {
    let backend = RecordingBackend::create_ok(4242);
    let args = vec!["--a".to_string()];
    let cwd = PathBuf::from("C:\\work");
    let pid = launch_exe_with(&backend, &existing_exe(), &args, Some(&cwd)).expect("应成功");
    assert_eq!(pid, 4242);
    let calls = backend.calls.borrow();
    assert_eq!(calls.creates.len(), 1);
    assert!(calls.elevated.is_empty(), "成功路径不得触发提权回退");
}

#[test]
fn non_elevation_failure_is_reported_as_is() {
    let backend = RecordingBackend::create_fails(2);
    let err = launch_exe_with(&backend, &existing_exe(), &[], None).expect_err("应失败");
    assert!(err.contains("CreateProcess 失败"), "{err}");
    assert!(err.contains("Win32 错误码 2"), "{err}");
    assert!(
        backend.calls.borrow().elevated.is_empty(),
        "非 740 错误不得换路径重试"
    );
}

#[test]
fn elevation_required_falls_back_and_passes_everything_through() {
    let backend = RecordingBackend::create_fails(ELEVATION_REQUIRED_HRESULT);
    let args = vec!["--x".to_string(), "a b".to_string()];
    let cwd = PathBuf::from("C:\\some dir");
    let pid = launch_exe_with(&backend, &existing_exe(), &args, Some(&cwd)).expect("回退应成功");
    assert_eq!(pid, 0);
    let calls = backend.calls.borrow();
    assert_eq!(calls.creates.len(), 1);
    assert_eq!(calls.elevated.len(), 1, "740 必须回退到 shell");
    assert_eq!(calls.elevated[0].0, existing_exe());
    assert_eq!(calls.elevated[0].1, args, "参数必须原样透传");
    assert_eq!(calls.elevated[0].2, Some(cwd), "工作目录必须原样透传");
}

#[test]
fn elevation_cancel_is_reported_as_cancel_not_permission() {
    let backend = RecordingBackend {
        create_result: Err(740),
        elevated_result: Err("已取消：用户拒绝了管理员权限请求（UAC）".to_string()),
        calls: RefCell::new(Calls::default()),
    };
    let err = launch_exe_with(&backend, &existing_exe(), &[], None).expect_err("取消应失败");
    assert!(err.contains("已取消"), "{err}");
    assert!(!err.contains("拒绝访问"), "取消不得被误报成权限拦截：{err}");
}

#[test]
fn missing_target_fails_before_any_backend_call() {
    let backend = RecordingBackend::create_ok(1);
    let err = launch_exe_with(
        &backend,
        &PathBuf::from("C:\\definitely\\not\\here.exe"),
        &[],
        None,
    )
    .expect_err("目标不存在必须失败");
    assert!(err.contains("目标不存在"), "{err}");
    assert!(backend.calls.borrow().creates.is_empty(), "目标不存在时不得调后端");
}

// ---------------------------------------------------------------------------
// ShellExecute 失败归因
// ---------------------------------------------------------------------------

#[test]
fn uac_cancel_wins_over_hinst_app() {
    // 真实组合：Err 非取消 + last_error 1223 + hInstApp 5。取消优先。
    let text = shell_failure_text(Some(0x8000_0001), Some(1223), 5);
    assert_eq!(text, shell_exec_err_text(1223));
    assert!(text.contains("已取消"));

    // HRESULT 形态的取消码
    let text = shell_failure_text(Some(UAC_CANCELLED_HRESULT), None, 0);
    assert!(text.contains("已取消"));

    // 只有 hInstApp 是取消码
    let text = shell_failure_text(None, None, 1223);
    assert!(text.contains("已取消"));
}

#[test]
fn se_err_codes_map_to_readable_reasons() {
    assert!(shell_exec_err_text(2).contains("找不到文件"));
    assert!(shell_exec_err_text(3).contains("找不到路径"));
    assert!(shell_exec_err_text(5).contains("拒绝访问"));
    assert!(shell_exec_err_text(31).contains("没有关联程序"));
    assert!(shell_exec_err_text(32).contains("DLL 缺失"));
    assert!(shell_exec_err_text(0).contains("hInstApp=0"));
    assert!(shell_exec_err_text(9999).contains("9999"));
    // 非取消的未知组合退回 hInstApp 映射，而不是伪造取消
    let text = shell_failure_text(Some(0x8000_0001), None, 5);
    assert!(text.contains("拒绝访问"));
}

// ---------------------------------------------------------------------------
// 五类目标分流
// ---------------------------------------------------------------------------

#[test]
fn missing_target_returns_ok_false_with_reason_and_path() {
    let entry = ShortcutEntry::new(
        "gone".into(),
        AppKind::Folder {
            path: PathBuf::from("C:\\definitely\\not\\here"),
        },
        "C:\\definitely\\not\\here".into(),
        false,
    );
    let outcome = launch(&entry);
    assert!(!outcome.ok);
    assert!(outcome.error.as_deref().unwrap_or_default().contains("目标不存在"));
    assert!(outcome.pid.is_none());
}

#[test]
fn launch_resolved_rejects_a_missing_target_before_touching_any_shell() {
    // 已保存目标但目标本身不在：必须在调用任何 Win32 之前就返回明确失败。
    let entry = ShortcutEntry::new(
        "gone".into(),
        AppKind::Lnk {
            path: PathBuf::from("C:\\definitely\\not\\here.lnk"),
            target: PathBuf::from("C:\\definitely\\not\\here.exe"),
            args: vec!["--x".to_string()],
            cwd: None,
            icon_location: None,
        },
        "C:\\definitely\\not\\here.lnk".into(),
        false,
    );
    let outcome = launch_resolved(&entry);
    assert!(!outcome.ok);
    assert!(outcome
        .error
        .as_deref()
        .unwrap_or_default()
        .contains("目标不存在"));
    assert!(outcome.pid.is_none());
}

#[test]
fn saved_target_display_uses_the_resolved_target_not_the_lnk_path() {
    // 已保存目标：.lnk 文件本身可以不存在，展示与启动都以解析出的 target 为准。
    let entry = ShortcutEntry::new(
        "notepad".into(),
        AppKind::Lnk {
            path: PathBuf::from("C:\\definitely\\deleted\\notepad.lnk"),
            target: existing_exe(),
            args: vec!["--saved".to_string()],
            cwd: Some(PathBuf::from("C:\\work")),
            icon_location: None,
        },
        "C:\\definitely\\deleted\\notepad.lnk".into(),
        true,
    );
    assert_eq!(entry.kind.display_target(&entry.source), existing_exe().display().to_string());
    match &entry.kind {
        AppKind::Lnk { path, target, args, .. } => {
            assert!(!path.exists(), "夹具前提：源 .lnk 不存在");
            assert_eq!(target, &existing_exe());
            assert_eq!(args, &vec!["--saved".to_string()]);
        }
        other => panic!("类别错了：{other:?}"),
    }
}

#[test]
fn launch_of_missing_target_never_reaches_the_backend() {
    // 覆盖五类目标里「目标不可用」的统一前置：任何一类都不应尝试启动。
    let cases = vec![
        ShortcutEntry::new(
            "exe".into(),
            AppKind::Exe {
                target: PathBuf::from("C:\\definitely\\not\\here.exe"),
                args: vec![],
                cwd: None,
            },
            "C:\\definitely\\not\\here.exe".into(),
            false,
        ),
        ShortcutEntry::new(
            "lnk".into(),
            AppKind::Lnk {
                path: PathBuf::from("C:\\definitely\\not\\here.lnk"),
                target: PathBuf::from("C:\\definitely\\not\\here.exe"),
                args: vec![],
                cwd: None,
                icon_location: None,
            },
            "C:\\definitely\\not\\here.lnk".into(),
            false,
        ),
        ShortcutEntry::new(
            "dir".into(),
            AppKind::Folder {
                path: PathBuf::from("C:\\definitely\\not\\here"),
            },
            "C:\\definitely\\not\\here".into(),
            false,
        ),
        ShortcutEntry::new(
            "url".into(),
            AppKind::Url {
                url: "https://example.invalid".into(),
            },
            "https://example.invalid".into(),
            false,
        ),
        ShortcutEntry::new(
            "uwp".into(),
            AppKind::AppsFolder {
                app_user_model_id: "X!App".into(),
            },
            "shell:AppsFolder\\X!App".into(),
            false,
        ),
    ];
    for entry in cases {
        let outcome = launch(&entry);
        assert!(!outcome.ok, "{} 不应报告成功", entry.name);
        assert!(
            outcome.error.as_deref().unwrap_or_default().contains("目标不存在"),
            "{} 的失败原因应是目标不存在，实际 {:?}",
            entry.name,
            outcome.error
        );
        assert!(outcome.pid.is_none());
        // us 是真实墙钟测量（含这段判定本身的耗时），只要求它是一个合理的小值，
        // 不能断言恒为 0 —— 那会把「有计时」错判成「没计时」。
        assert!(outcome.us < 1_000_000, "耗时字段应是微秒量级：{}", outcome.us);
    }
}
