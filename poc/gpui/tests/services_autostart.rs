//! F19 开机自启：状态推导、读回校验、只动自己的值。
//!
//! 全部使用内存后端：不写真实注册表、不改真实 Run 值。

use astradock_gpui_prototype::services::autostart::{
    command_line_for, decode_sz, mismatch_note, set_enabled_with, status_from, status_note,
    status_with, unquote, AutostartStatus, DisabledRunStore, RawValue, RunValueStore, RUN_KEY,
    REG_SZ_VALUE, VALUE_NAME,
};
use astradock_gpui_prototype::services::harness::{raw_sz, utf16z, InMemoryRunStore};
use std::path::PathBuf;

const DWORD: u32 = 4;
const EXPAND_SZ: u32 = 2;

fn exe(path: &str) -> PathBuf {
    PathBuf::from(path)
}

#[test]
fn run_key_and_value_name_are_the_current_user_run_key_and_app_specific() {
    assert_eq!(RUN_KEY, r"Software\Microsoft\Windows\CurrentVersion\Run");
    assert_eq!(VALUE_NAME, "we-dock-poc");
    assert!(!VALUE_NAME.contains('\\') && !VALUE_NAME.contains('/'));
    assert!(!RUN_KEY.contains("RunOnce"));
    assert!(!RUN_KEY.contains("StartupApproved"));
    assert!(!RUN_KEY.starts_with("HKLM"));
}

#[test]
fn command_line_always_quotes_full_path_including_chinese_and_spaces() {
    assert_eq!(
        command_line_for(&exe(r"C:\程序 目录\中文 应用\we-dock-poc.exe")),
        "\"C:\\程序 目录\\中文 应用\\we-dock-poc.exe\""
    );
    assert_eq!(
        command_line_for(&exe(r"C:\Windows\notepad.exe")),
        "\"C:\\Windows\\notepad.exe\""
    );
}

#[test]
fn unquote_strips_only_balanced_outer_quotes() {
    assert_eq!(unquote("\"C:\\a.exe\""), "C:\\a.exe");
    assert_eq!(unquote("\"C:\\a.exe"), "\"C:\\a.exe");
    assert_eq!(unquote(""), "");
    assert_eq!(unquote("\""), "\"");
}

#[test]
fn decode_sz_accepts_plain_sz_and_stops_at_first_nul() {
    assert_eq!(decode_sz(&raw_sz("C:\\a.exe")).unwrap(), "C:\\a.exe");
    let mut bytes = utf16z("abc");
    bytes.extend_from_slice(&utf16z("ignored"));
    assert_eq!(
        decode_sz(&RawValue {
            kind: REG_SZ_VALUE,
            bytes
        })
        .unwrap(),
        "abc"
    );
}

#[test]
fn decode_sz_rejects_every_non_sz_type() {
    for kind in [DWORD, EXPAND_SZ, 3, 7, 11, 0] {
        let error = decode_sz(&RawValue {
            kind,
            bytes: utf16z("C:\\a.exe"),
        })
        .expect_err("非 REG_SZ 必须报错");
        assert!(error.contains("REG_SZ"), "{error}");
        assert!(error.contains(&kind.to_string()), "{error}");
    }
}

#[test]
fn decode_sz_rejects_odd_length_and_lone_surrogates() {
    assert!(decode_sz(&RawValue {
        kind: REG_SZ_VALUE,
        bytes: vec![0x41, 0x00, 0x42],
    })
    .is_err());
    assert!(decode_sz(&RawValue {
        kind: REG_SZ_VALUE,
        bytes: vec![0x00, 0xD8, 0x00, 0x00],
    })
    .is_err());
    assert!(decode_sz(&RawValue {
        kind: REG_SZ_VALUE,
        bytes: vec![0, 0],
    })
    .is_err());
}

#[test]
fn missing_value_is_off_not_an_error() {
    let store = InMemoryRunStore::new();
    let status = status_with(&store, &exe("C:\\A\\we-dock-poc.exe")).expect("缺失值不是错误");
    assert!(!status.registered);
    assert!(!status.matches_current);
    assert_eq!(status.target, None);
    assert_eq!(status.current_exe, "C:\\A\\we-dock-poc.exe");
    assert!(!status.is_effective());
}

#[test]
fn other_path_is_registered_but_not_effective() {
    let store = InMemoryRunStore::with_value("\"D:\\旧目录\\we-dock-poc.exe\"");
    let status = status_with(&store, &exe("C:\\A\\we-dock-poc.exe")).unwrap();
    assert!(status.registered);
    assert!(!status.matches_current);
    assert!(!status.is_effective());
    assert!(mismatch_note(&status).is_some(), "指向别的程序要能说清楚");
}

#[test]
fn unquoted_equivalent_path_matches_case_insensitively() {
    let store = InMemoryRunStore::with_value("C:\\A\\WE-DOCK-POC.EXE");
    let status = status_with(&store, &exe("C:\\A\\we-dock-poc.exe")).unwrap();
    assert!(status.registered);
    assert!(status.matches_current);
    assert!(status.is_effective());
    assert!(mismatch_note(&status).is_none());
}

#[test]
fn value_with_extra_arguments_is_not_treated_as_current_program() {
    let store = InMemoryRunStore::with_value("\"C:\\A\\we-dock-poc.exe\" --evil");
    let status = status_with(&store, &exe("C:\\A\\we-dock-poc.exe")).unwrap();
    assert!(status.registered);
    assert!(!status.matches_current, "带参数的登记不是本模块写的，不能冒充");
}

#[test]
fn read_failure_is_error_not_off() {
    let store = InMemoryRunStore::new();
    store.set_read_error("拒绝访问");
    let error = status_with(&store, &exe("C:\\A\\we-dock-poc.exe")).expect_err("读失败必须报错");
    assert!(error.contains("拒绝访问"));

    let error = status_from(
        Ok(Some(RawValue {
            kind: DWORD,
            bytes: 1u32.to_le_bytes().to_vec(),
        })),
        &exe("C:\\A\\we-dock-poc.exe"),
    )
    .unwrap_err();
    assert!(error.contains("REG_SZ"), "{error}");
}

#[test]
fn enabling_writes_quoted_path_and_verifies_by_readback() {
    let store = InMemoryRunStore::new();
    let path = exe("C:\\程序 目录\\we-dock-poc.exe");
    let status = set_enabled_with(&store, &path, true).expect("开启应成功");
    assert!(status.registered && status.matches_current);
    assert_eq!(
        store.written(),
        vec!["\"C:\\程序 目录\\we-dock-poc.exe\"".to_string()]
    );
    assert_eq!(store.delete_count(), 0);
    assert!(store.read_count() >= 1, "写入后必须读回");
}

#[test]
fn enabling_repeatedly_is_idempotent() {
    let store = InMemoryRunStore::new();
    let path = exe("C:\\A\\we-dock-poc.exe");
    set_enabled_with(&store, &path, true).unwrap();
    let second = set_enabled_with(&store, &path, true).unwrap();
    assert!(second.is_effective());
    assert_eq!(store.written().len(), 2);
}

#[test]
fn enable_fails_when_readback_mismatches() {
    let store = InMemoryRunStore::new();
    store.set_dishonest_write(raw_sz("\"D:\\其他\\we-dock-poc.exe\""));
    let error = set_enabled_with(&store, &exe("C:\\A\\we-dock-poc.exe"), true)
        .expect_err("读回不一致必须报错");
    assert!(error.contains("读回不一致"), "{error}");
    assert!(error.contains("D:\\其他\\we-dock-poc.exe"), "{error}");
}

#[test]
fn enable_fails_when_write_errors() {
    let store = InMemoryRunStore::new();
    store.set_write_error("拒绝访问（写）");
    let error = set_enabled_with(&store, &exe("C:\\A\\we-dock-poc.exe"), true)
        .expect_err("写失败必须报错");
    assert!(error.contains("拒绝访问"));
}

#[test]
fn disable_removes_value_and_verifies_by_readback() {
    let store = InMemoryRunStore::with_value("\"C:\\A\\we-dock-poc.exe\"");
    let status = set_enabled_with(&store, &exe("C:\\A\\we-dock-poc.exe"), false).unwrap();
    assert!(!status.registered);
    assert_eq!(store.delete_count(), 1);
    assert_eq!(store.written().len(), 0, "关闭不该触发写入");
}

#[test]
fn disable_is_idempotent_when_already_off() {
    let store = InMemoryRunStore::new();
    let status = set_enabled_with(&store, &exe("C:\\A\\we-dock-poc.exe"), false)
        .expect("本来就没登记时关闭应成功");
    assert!(!status.registered);
    assert_eq!(store.delete_count(), 1);
}

#[test]
fn disable_succeeds_even_when_registration_points_at_another_exe() {
    let store = InMemoryRunStore::with_value("\"D:\\旧\\we-dock-poc.exe\"");
    let status = set_enabled_with(&store, &exe("C:\\A\\we-dock-poc.exe"), false).unwrap();
    assert!(!status.registered);
    assert_eq!(store.delete_count(), 1);
}

#[test]
fn disable_fails_when_value_still_present_after_readback() {
    struct GhostDelete(InMemoryRunStore);
    impl RunValueStore for GhostDelete {
        fn read(&self) -> Result<Option<RawValue>, String> {
            self.0.read()
        }
        fn write(&self, command_line: &str) -> Result<(), String> {
            self.0.write(command_line)
        }
        fn delete(&self) -> Result<(), String> {
            Ok(())
        }
    }
    let store = GhostDelete(InMemoryRunStore::with_value("\"C:\\A\\we-dock-poc.exe\""));
    let error = set_enabled_with(&store, &exe("C:\\A\\we-dock-poc.exe"), false)
        .expect_err("删除后仍存在必须报错");
    assert!(error.contains("仍存在"), "{error}");
}

#[test]
fn status_never_writes_or_deletes() {
    let store = InMemoryRunStore::with_value("\"C:\\A\\we-dock-poc.exe\"");
    let _ = status_with(&store, &exe("C:\\A\\we-dock-poc.exe")).unwrap();
    assert_eq!(store.written().len(), 0);
    assert_eq!(store.delete_count(), 0);
}

#[test]
fn disabled_store_refuses_writes_but_reads_off() {
    let store = DisabledRunStore;
    assert!(!status_with(&store, &exe("C:\\A\\a.exe")).unwrap().registered);
    assert!(store.write("\"C:\\\\a.exe\"").is_err());
    assert!(store.delete().is_err());
}

#[test]
fn status_note_is_a_single_safe_line() {
    let status = AutostartStatus {
        registered: true,
        matches_current: false,
        target: Some("\"D:\\old\\app.exe\"".to_string()),
        current_exe: "C:\\new\\app.exe".to_string(),
    };
    let note = status_note(&status);
    assert!(!note.contains('\n'));
    assert!(note.contains("registered=true"));
    assert!(note.contains("D:\\old\\app.exe"));
}
#[test]
fn autostart_job_reports_status_and_can_be_cancelled() {
    use astradock_gpui_prototype::services::autostart::{AutostartEvent, AutostartJob};
    use astradock_gpui_prototype::services::job::Job;
    use std::time::Duration;

    // 真实状态查询是只读的：不写注册表，只读一个固定值名。
    let job = AutostartJob::spawn_status();
    let event = job.wait(Duration::from_secs(5)).expect("状态查询应有结果");
    match event {
        AutostartEvent::Status(Ok(status)) => {
            assert!(
                status.current_exe.to_lowercase().ends_with(".exe"),
                "current_exe 必须是可执行文件路径：{}",
                status.current_exe
            );
            if !status.registered {
                assert!(!status.matches_current, "未登记不可能匹配当前程序");
                assert!(status.target.is_none());
            }
        }
        AutostartEvent::Status(Err(error)) => panic!("只读查询不应失败：{error}"),
        other => panic!("意外的结果：{other:?}"),
    }

    // 取消必须能收尾：Drop 会 join 线程。
    let cancel_job = Job::<()>::spawn(|cancel, _sender| {
        let _ = cancel.sleep(Duration::from_secs(30));
    });
    drop(cancel_job);
}
