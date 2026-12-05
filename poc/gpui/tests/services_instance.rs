//! F01 单实例：锁名、产品隔离、降级与正常退出码。
//!
//! 真实 Win32 只出现在最后几条：它们创建**当前会话内**的命名互斥体并在 drop 时
//! 释放，不产生持久状态，也不碰任何用户进程或文件。

use astradock_gpui_prototype::services::instance::{
    self, acquire, mutex_name, start_with, Acquire, StartupOutcome, EXIT_FAILURE, EXIT_OK,
    LEGACY_PRODUCT_KEY, PRODUCT_KEY,
};

fn unique(tag: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("we-dock-gpui-test-{tag}-{}-{nanos}", std::process::id())
}

#[test]
fn mutex_name_is_session_local_and_app_scoped() {
    let name = mutex_name("demo");
    assert_eq!(name, "Local\\demo-single-instance");
    // Global 前缀是跨会话命名空间：另一个用户登录后会被拒，而 spec 写的是同一登录会话。
    assert!(name.starts_with("Local\\"));
    assert!(!name.starts_with("Global\\"));
    // 名字里除了开头那一个 Local 前缀不该再有反斜杠：多一个就落进另一个命名空间。
    assert_eq!(name.matches('\\').count(), 1, "{name}");
}

#[test]
fn product_key_does_not_collide_with_the_released_tauri_build() {
    // 迁移期必须能与正式旧版并存：旧版仍是当前发布版，互撞会让用户以为新版本打不开。
    assert_ne!(PRODUCT_KEY, LEGACY_PRODUCT_KEY);
    assert_ne!(mutex_name(PRODUCT_KEY), mutex_name(LEGACY_PRODUCT_KEY));
    assert!(mutex_name(PRODUCT_KEY).contains(PRODUCT_KEY));
}

#[test]
fn mutex_name_is_stable_for_the_same_product() {
    assert_eq!(mutex_name("a"), mutex_name("a"));
    assert_ne!(mutex_name("a"), mutex_name("b"));
}

#[test]
fn first_acquire_wins_and_second_is_rejected() {
    let product = unique("second");
    let first = acquire(&product);
    assert!(first.is_acquired(), "首次必须抢到锁");
    let second = acquire(&product);
    assert!(matches!(second, Acquire::AlreadyRunning), "第二次必须被拒");
    drop(first);
    let third = acquire(&product);
    assert!(third.is_acquired(), "guard drop 之后应能重新抢到");
}

#[test]
fn different_products_do_not_block_each_other() {
    let a = unique("a");
    let b = unique("b");
    let first = acquire(&a);
    let second = acquire(&b);
    assert!(first.is_acquired());
    assert!(second.is_acquired());
}

#[test]
fn startup_outcome_reports_success_exit_for_already_running() {
    let product = unique("startup");
    let first = start_with(&product);
    assert!(first.should_run(), "首次应继续启动");
    assert!(!first.is_degraded());
    assert_eq!(first.exit_code(), EXIT_OK);

    let second = start_with(&product);
    assert!(!second.should_run(), "已有实例时不应继续启动");
    assert_eq!(second.exit_code(), EXIT_OK, "因已运行而退出是正常结果");
    assert_ne!(EXIT_OK, EXIT_FAILURE);
    assert!(second.warning().is_none());
}

#[test]
fn degraded_warning_names_the_error_code_and_the_risk() {
    let warning = instance::degraded_warning(1234);
    assert!(warning.contains("1234"), "{warning}");
    assert!(warning.contains("互斥体"), "{warning}");
    assert!(warning.contains("配置"), "{warning}");
}

#[test]
fn startup_outcome_constructors_behave() {
    let degraded = StartupOutcome::Run {
        guard: None,
        warning: Some(instance::degraded_warning(5)),
    };
    assert!(degraded.should_run());
    assert!(degraded.is_degraded());
    assert_eq!(degraded.exit_code(), EXIT_OK);
    assert!(degraded.warning().is_some());

    let running = StartupOutcome::AlreadyRunning;
    assert!(!running.should_run());
    assert!(!running.is_degraded());
}

#[test]
fn title_matching_is_exact_after_trim_and_never_matches_empty() {
    use astradock_gpui_prototype::services::instance::title_matches;
    assert!(title_matches("we-dock", "we-dock"));
    assert!(title_matches("  we-dock  ", "we-dock"));
    // 产品名是诊断程序标题的前缀：前缀匹配会把探针窗口误认成主窗口。
    assert!(!title_matches("we-dock-poc", "we-dock"));
    assert!(!title_matches("my-we-dock", "we-dock"));
    assert!(!title_matches("We-Dock", "we-dock"));
    // 空标题不得匹配空标题，否则枚举会命中大量无名系统窗口。
    assert!(!title_matches("", ""));
    assert!(!title_matches("   ", "   "));
}

#[test]
fn find_existing_window_returns_none_for_an_impossible_title() {
    use astradock_gpui_prototype::services::instance::find_existing_window;
    // 不要求本机真的开着 Dock：这个标题不可能存在，枚举必须干净返回 None。
    let found = find_existing_window("", "这个标题不可能存在-9f3a2b-gpui-services");
    assert!(found.is_none(), "{found:?}");
}

#[test]
fn focus_attempt_reports_what_happened() {
    use astradock_gpui_prototype::services::instance::FocusAttempt;
    let focused = FocusAttempt::Focused { hwnd: 0x1234 };
    assert!(focused.found());
    assert_eq!(focused.hwnd(), Some(0x1234));

    let not_focused = FocusAttempt::FoundButNotFocused { hwnd: 0x5678 };
    assert!(not_focused.found(), "找到了但没激活也算找到了");
    assert_eq!(not_focused.hwnd(), Some(0x5678));

    let missing = FocusAttempt::NotFound;
    assert!(!missing.found());
    assert_eq!(missing.hwnd(), None);
}
