//! 产品级 Win32 适配的集成测试：EXE 图标、文件选择契约、托盘图标来源。
//!
//! 这里只验证**不需要用户交互**的部分：PE 资源、过滤器拼接、结果分类。
//! 弹出真实对话框需要人手点选，属于人工验收项；本文件刻意不弹任何窗口。

use astradock_gpui_prototype::services::product_win32::{
    app_icon, icon_resource_bytes, icon_resource_present, start_product_tray, tray_icon_raw,
    AppIcon, FileFilter, IconLoad, IconSize, PickJob, PickOutcome, SyncDispatch, ThreadComMode,
    APP_ICON_RESOURCE_ID, FILTER_ICON, FILTER_JSON, FILTER_SHORTCUT_TARGET,
    REQUIRED_WINDOWS_FEATURES,
};

#[test]
fn this_test_process_carries_the_product_icon_resource() {
    // 依赖 build.rs 发的全局 rustc-link-arg；没有它这里会失败，
    // 而那正是"图标其实没嵌进去"的早期警报。
    assert!(
        icon_resource_present(),
        "PE 里没有 RT_GROUP_ICON({APP_ICON_RESOURCE_ID})：build.rs 没生效？"
    );
    let bytes = icon_resource_bytes().expect("资源组大小可读");
    assert!(bytes >= 6, "资源组至少含 6 字节头，实际 {bytes}");
}

#[test]
fn the_icon_can_be_loaded_at_both_system_sizes() {
    for size in [IconSize::Small, IconSize::Large] {
        let icon = AppIcon::load(size).expect("应能从本进程资源加载图标");
        assert_ne!(icon.raw(), 0, "{size:?} 句柄不能是空指针");
        assert!(icon.pixels() > 0, "{size:?} 的系统度量应为正");
    }
}

#[test]
fn icon_size_follows_system_metrics_not_hardcoded_pixels() {
    // 高 DPI 下 SM_CXSMICON 会大于 16；写死的话这里会与度量不符。
    assert!(IconSize::Small.pixels() >= 16);
    assert!(IconSize::Large.pixels() >= IconSize::Small.pixels());
}

#[test]
fn tray_icon_comes_from_the_same_resource() {
    let raw = tray_icon_raw().expect("托盘图标必须取自本 EXE");
    assert_ne!(raw, 0);
    // 直接调 app_icon 也应当拿到句柄：两者走同一条资源路径。
    assert!(app_icon(IconSize::Small).is_loaded());
}

#[test]
fn tray_icon_raw_is_cached_across_calls() {
    // 进程级缓存：两次调用拿到同一个句柄。没有缓存时每次 LoadImageW 都会
    // 新建一个 HICON，托盘反复重连就会持续泄漏。
    let first = tray_icon_raw().expect("首次应能加载");
    let second = tray_icon_raw().expect("缓存后仍可用");
    assert_eq!(first, second, "托盘图标必须来自进程级缓存");
}

#[test]
fn tray_start_entry_point_is_callable_shape() {
    // 只验证签名与小图标可得性，**不**真的启动托盘线程：那会往用户 Shell
    // 注册一个可见图标，属于产品入口的副作用，自动测试不碰。
    let _: fn(bool) -> Result<
        astradock_gpui_prototype::services::tray_win32::TrayThread,
        String,
    > = start_product_tray;
    assert!(tray_icon_raw().is_some());
}

#[test]
fn missing_resource_is_reported_not_silently_replaced() {
    // 这是类型层的断言：IconLoad 有专门的 ResourceMissing 分支，说明"资源不在"
    // 与"加载失败"是两种状态，调用方不能把它们并成一句"没有图标"。
    let missing = IconLoad::ResourceMissing {
        reason: "构建期没有链接 .RES".to_string(),
    };
    assert!(!missing.is_loaded());
    assert!(missing.raw().is_none());
    let note = missing.note();
    assert!(note.contains("RT_GROUP_ICON"), "{note}");
    assert!(note.contains("没有链接"), "{note}");
}

#[test]
fn load_failure_carries_the_windows_error_code() {
    let failed = IconLoad::LoadFailed { code: 1815 };
    assert!(!failed.is_loaded());
    assert!(failed.raw().is_none());
    let note = failed.note();
    assert!(note.contains("1815"), "{note}");
}

#[test]
fn shortcut_target_filter_covers_all_three_kinds_in_one_entry() {
    // 现版"添加应用"只接受 exe / lnk / url（目录走 pick_folder）。
    // 三者必须出现在**同一条**过滤器里：拆成三条会让下拉框出现三个
    // 各自只有一种扩展名的条目，用户要先猜该选哪条。
    assert_eq!(FILTER_SHORTCUT_TARGET.pattern().as_deref(), Some("*.exe;*.lnk;*.url"));
    assert_eq!(FILTER_SHORTCUT_TARGET.extensions.len(), 3);
}

#[test]
fn json_filter_is_the_only_one_used_for_import_export() {
    assert_eq!(FILTER_JSON.pattern().as_deref(), Some("*.json"));
    assert_eq!(FILTER_JSON.label, "JSON 配置文件");
}

#[test]
fn icon_filter_accepts_png_jpeg_and_ico() {
    let pattern = FILTER_ICON.pattern().expect("必须有 pattern");
    for expected in ["*.png", "*.jpg", "*.jpeg", "*.ico"] {
        assert!(pattern.contains(expected), "缺 {expected}：{pattern}");
    }
}

#[test]
fn filter_pattern_rejects_wildcards_and_blank_entries() {
    let hostile = FileFilter {
        label: "异常",
        extensions: &["", "  ", "*", "?", ".exe"],
    };
    // 通配符与空白被剔除，只剩合法的那条。
    assert_eq!(hostile.pattern().as_deref(), Some("*.exe"));

    let nothing = FileFilter {
        label: "空",
        extensions: &[],
    };
    assert!(nothing.pattern().is_none());
}

#[test]
fn cancellation_is_not_a_failure_and_carries_no_path() {
    // 用户按"取消"是正常操作：调用方据此静默返回，不弹失败提示。
    assert!(PickOutcome::Cancelled.is_cancelled());
    assert!(PickOutcome::Cancelled.path().is_none());
    assert_eq!(PickOutcome::Cancelled.note(), "用户取消");
}

#[test]
fn failure_is_distinguishable_and_locatable() {
    let failed = PickOutcome::Failed {
        stage: "com-init",
        code: 0x8001_0106u32 as i32,
    };
    assert!(!failed.is_cancelled(), "失败不能被当成取消");
    let note = failed.note();
    assert!(note.contains("com-init"), "{note}");
    // RPC_E_CHANGED_MODE：说明这条线程已被初始化成 MTA —— 定位所需的关键信息。
    assert!(note.contains("80010106"), "{note}");
}

#[test]
fn picked_path_is_returned_verbatim() {
    let outcome = PickOutcome::Picked(std::path::PathBuf::from("C:/Program Files/a b.json"));
    assert_eq!(
        outcome.path(),
        Some(std::path::PathBuf::from("C:/Program Files/a b.json"))
    );
}

#[test]
fn required_feature_list_covers_what_the_module_actually_calls() {
    for feature in [
        "Win32_System_Com",
        "Win32_UI_Shell",
        "Win32_UI_Shell_Common",
        "Win32_Storage_FileSystem",
        "Win32_System_LibraryLoader",
    ] {
        assert!(
            REQUIRED_WINDOWS_FEATURES.contains(&feature),
            "缺 feature：{feature}"
        );
    }
    // 本模块不画任何东西：不该要求图形栈 feature。
    for forbidden in ["Win32_Graphics_Direct3D", "Win32_Graphics_Direct2D"] {
        assert!(!REQUIRED_WINDOWS_FEATURES.contains(&forbidden));
    }
}

#[test]
fn integration_note_names_the_only_allowed_caller() {
    let note = astradock_gpui_prototype::services::product_win32::integration_note();
    assert!(note.contains("设置窗口"), "{note}");
    assert!(note.contains("Dock"), "必须点明不要传 Dock 窗口：{note}");
}


// ---------------------------------------------------------------------------
// 同步分派的线程规则（纯判定，不碰 COM）
// ---------------------------------------------------------------------------

#[test]
fn owner_plus_sta_dispatches_on_the_calling_thread() {
    // 有 owner 且调用线程是 STA：就地弹。Show 自己的模态循环会在本线程泵消息，
    // 对话框发来的 SendMessage 因此有人应答。
    assert_eq!(
        SyncDispatch::plan(Some(0x1234), ThreadComMode::Sta),
        SyncDispatch::CurrentThread
    );
}

#[test]
fn owner_plus_mta_is_refused_instead_of_deadlocking() {
    // 有 owner 但在 MTA 线程上：既不能就地弹（单元不对），也不能丢后台再阻塞
    // 本线程等（本线程不泵消息 -> 互锁）。唯一安全的结果是明确拒绝。
    assert_eq!(
        SyncDispatch::plan(Some(0x1234), ThreadComMode::Mta),
        SyncDispatch::Refuse { stage: "com-mode" }
    );
}

#[test]
fn owner_on_a_thread_that_cannot_become_sta_is_refused() {
    // Uninitialized 表示「连 STA 都初始化不了」（COM 损坏等罕见情况）。
    // 那种线程无法跑对话框的模态循环，因此拒绝，并让调用方改走异步入口。
    assert_eq!(
        SyncDispatch::plan(Some(0x1234), ThreadComMode::Uninitialized),
        SyncDispatch::Refuse { stage: "com-mode" }
    );
}

#[test]
fn no_owner_always_uses_a_worker_thread() {
    // 没有 owner 就没有回调本线程的 SendMessage，后台弹是安全的，而且能让 UI 线程
    // 少停一次。三种单元状态下都应该走 worker。
    for mode in [
        ThreadComMode::Sta,
        ThreadComMode::Mta,
        ThreadComMode::Uninitialized,
    ] {
        assert_eq!(
            SyncDispatch::plan(None, mode),
            SyncDispatch::WorkerThread,
            "owner=None 时必须走后台线程（mode={mode:?}）"
        );
    }
}

// ---------------------------------------------------------------------------
// 异步入口：形状与并发契约（**不**真的弹对话框）
// ---------------------------------------------------------------------------

// 说明：真正的 `PickJob::spawn_*` 会弹出系统模态对话框并阻塞到用户点选，
// 自动测试里调用它会把测试挂死。因此这里只验证**类型契约**：
// 异步入口存在、签名是「立刻返回任务、任务再取结果」，以及分派判定不会把
// 有 owner 的调用放进后台线程。真实弹窗属于人工验收项。

#[test]
fn async_entry_points_have_non_blocking_shapes() {
    // 三个异步入口都必须是「拿任务」，不是「拿结果」。
    let _: fn(&[&FileFilter], Option<isize>) -> PickJob = PickJob::spawn_file;
    let _: fn(Option<isize>) -> PickJob = PickJob::spawn_folder;
    let _: fn(&str, &str, &[&FileFilter], Option<isize>) -> PickJob = PickJob::spawn_save;
}

#[test]
fn async_outcome_types_match_the_sync_ones() {
    // 同步与异步返回同一个 PickOutcome：调用方切换入口时不用改处理逻辑。
    let outcome = PickOutcome::Cancelled;
    assert!(outcome.is_cancelled());
    // PickJob::try_take 的返回类型是 Option<PickOutcome>。
    let take: fn(&PickJob) -> Option<PickOutcome> = PickJob::try_take;
    let _ = take;
}
