use std::cell::RefCell;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use astradock_gpui_prototype::{
    app_state::AppState,
    config::{self, LoadOutcome, ProgramMember, Settings, SlotBinding},
    services::{
        autostart,
        product_win32::{
            self as dialogs, PickJob, PickOutcome, FILTER_ICON, FILTER_JSON, FILTER_SHORTCUT_TARGET,
        },
        shortcut_runtime::{self, ShortcutLauncher},
    },
    settings::{
        model::{PickReceiver, SettingsFeedback},
        AutostartState, ConfigSource, Hotkey, HotkeyState, IconHandle, IconScope, PreviewSnapshot,
        SettingsHost,
    },
    shortcuts,
    windows::product_hotkey::ProductHotkey,
};
use windows::core::PCWSTR;
use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};

use crate::log_line;

pub(super) type Store = Rc<RefCell<AppState>>;
pub(super) type HotkeyRegistration = Rc<RefCell<ProductHotkey>>;

pub(super) struct SettingsSource {
    pub store: Store,
}

impl SettingsSource {
    fn apply_edit(&self, baseline: &Settings, candidate: &Settings) -> Result<Settings, String> {
        let mut store = self.store.borrow_mut();
        let mut baseline = baseline.clone();
        let mut candidate = candidate.clone();
        // The settings menu includes connected screens whose defaults only live in
        // the topology view. Submit an edited placeholder as a new profile.
        for profile in &store.view().monitors {
            if store.snapshot().profile(&profile.id).is_none()
                && baseline.profile(&profile.id) == Some(profile)
            {
                baseline.monitors.retain(|entry| entry.id != profile.id);
                if candidate.profile(&profile.id) == Some(profile) {
                    candidate.monitors.retain(|entry| entry.id != profile.id);
                }
            }
        }
        store
            .apply_settings_edit(&baseline, &candidate)
            .map_err(|error| error.message)?;
        Ok((**store.view()).clone())
    }
}

impl ConfigSource for SettingsSource {
    fn write_theme(&self, choice: config::WindowThemeChoice) -> Result<(), String> {
        config::write_window_theme(self.store.borrow().config_dir(), choice)
            .then_some(()).ok_or_else(|| "无法保存设置窗口主题".into())
    }

    fn restore_capacity(&self, backup: &Path) -> Result<(), String> {
        let name = backup.file_name().and_then(|name| name.to_str())
            .ok_or_else(|| "请选择 AstraDock 创建的超限备份".to_owned())?;
        let mut store = self.store.borrow_mut();
        let directory = store.config_dir();
        if !same_file_name(backup, &directory.join(name)) {
            return Err("请选择配置目录内的超限备份".into());
        }
        let request = config::cap_resolve::CapRestoreRequest::confirmed(name);
        config::cap_resolve::restore_in_dir(directory, &request).map_err(|error| error.to_string())?;
        let reload = store.reload();
        if reload.is_err() && !matches!(
            config::io::classify_disk_state(store.config_dir()), config::io::DiskState::Oversized(_)
        ) {
            reload.map_err(|error| error.message)?;
        }
        Ok(())
    }

    fn load(&self) -> LoadOutcome {
        let store = self.store.borrow();
        LoadOutcome {
            settings: (**store.view()).clone(),
            degraded: store.read_only().is_some(),
            reason: store.read_only().map(str::to_owned),
            backup: None,
            cap_backup: None,
            cap_exceeded: None,
            warnings: Vec::new(),
        }
    }

    fn export_bytes(&self) -> Result<Vec<u8>, String> {
        let path = config::settings_path(self.store.borrow().config_dir());
        match std::fs::read(&path) {
            Ok(bytes) => Ok(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(config::to_pretty(&Settings::default()).into_bytes())
            }
            Err(error) => Err(format!("无法读取已保存的配置 {}（{error}）", path.display())),
        }
    }

    fn save(&self, settings: &Settings) -> Result<(), String> {
        let baseline = self.store.borrow().view().clone();
        self.apply_edit(&baseline, settings).map(|_| ())
    }

    fn save_edit(&self, baseline: &Settings, candidate: &Settings) -> Result<Settings, String> {
        self.apply_edit(baseline, candidate)
    }

    fn import_transaction(
        &self,
        text: &str,
        monitor: Option<&str>,
    ) -> Option<Result<Settings, String>> {
        Some((|| {
            let target_exists = monitor
                .filter(|id| !id.trim().is_empty())
                .is_some_and(|id| self.store.borrow().view().profile(id).is_some());
            if !target_exists
                && matches!(
                    config::validate_import_text(text).map_err(|error| error.to_string())?,
                    config::import::ImportPayload::LegacySingleProfile(_)
                )
            {
                return Err("导入旧版单屏配置前，请先选择可编辑的显示器。".into());
            }
            // Import the same bytes that the editor validated, even if the selected
            // file is changed by another process while the dialog is closing.
            let mut source = tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
            source
                .write_all(text.as_bytes())
                .map_err(|error| error.to_string())?;
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|error| error.to_string())?
                .as_nanos()
                .to_string();
            let mut store = self.store.borrow_mut();
            store
                .import_for_screen(source.path(), &stamp, monitor)
                .map_err(|error| error.message)?;
            Ok((**store.view()).clone())
        })())
    }

    fn location(&self) -> String {
        self.store.borrow().config_dir().display().to_string()
    }

    fn inspect_capacity(&self) -> Result<config::cap_resolve::CapInspect, String> {
        let store = self.store.borrow();
        config::cap_resolve::inspect_dir_with_primary(store.config_dir(), store.primary_id())
            .map_err(|error| error.to_string())
    }

    fn preview_capacity(&self, request: &config::cap_resolve::CapApplyRequest)
        -> Result<config::cap_resolve::CapPreview, String> {
        let store = self.store.borrow();
        config::cap_resolve::preview_in_dir_with_primary(store.config_dir(), request, store.primary_id())
            .map_err(|error| error.to_string())
    }

    fn apply_capacity(&self, request: &config::cap_resolve::CapApplyRequest) -> Result<(), String> {
        let mut store = self.store.borrow_mut();
        let result = config::cap_resolve::apply_in_dir_with_primary(store.config_dir(), request, store.primary_id())
            .map_err(|error| error.to_string())?;
        match store.reload() {
            Ok(_) => Ok(()),
            Err(_) if result.remaining_over_capacity > 0 => Ok(()),
            Err(error) => Err(error.message),
        }
    }
}

pub(super) struct NativeSettingsHost {
    pub store: Store,
    pub hotkey: HotkeyRegistration,
    pub launcher: Arc<ShortcutLauncher>,
    pub monitor: String,
    pub window: Rc<std::cell::Cell<Option<isize>>>,
    pub reveal_preview: Rc<RefCell<Option<String>>>,
}

impl NativeSettingsHost {
    fn binding(&self, id: &str) -> Result<(Arc<Settings>, SlotBinding), String> {
        let settings = self.store.borrow().snapshot().clone();
        let binding = settings
            .profile(&self.monitor)
            .and_then(|profile| profile.shortcuts.iter().find(|binding| binding.id == id))
            .cloned()
            .ok_or_else(|| "当前编辑屏没有此快捷方式".to_owned())?;
        Ok((settings, binding))
    }
}

impl SettingsHost for NativeSettingsHost {
    fn log_diagnostics(&mut self, message: &str) {
        log_line(message);
    }

    fn set_editor_monitor(&mut self, monitor_id: &str) {
        self.monitor = monitor_id.to_owned();
    }

    fn set_reveal_preview(&mut self, enabled: bool) {
        *self.reveal_preview.borrow_mut() = enabled.then(|| self.monitor.clone());
    }

    fn preview_sound(&mut self, sound: &config::SoundSettings) -> Result<(), String> {
        let sound = sound.clone();
        std::thread::Builder::new().name("astradock-audition".into()).spawn(move || {
            if let Err(error) = astradock_gpui_prototype::services::click_sound::play(&sound, true) {
                log_line(&error);
            }
        }).map(|_| ()).map_err(|error| error.to_string())
    }

    fn preview_sound_feedback(&mut self, sound: &config::SoundSettings) -> Result<Option<SettingsFeedback>, String> {
        let sound = sound.clone();
        spawn_settings_feedback("astradock-audition", move || {
            astradock_gpui_prototype::services::click_sound::play(&sound, true)?;
            Ok(if sound.volume > 0.0 { "已播放试听音效" } else { "当前试听音量为 0" }.into())
        }).map(Some)
    }

    fn resolve_shortcut(&mut self, source: &str) -> Result<ProgramMember, String> {
        shortcut_runtime::resolve_member(source)
    }

    fn request_launch(&mut self, binding_id: &str) -> Result<(), String> {
        let (settings, _) = self.binding(binding_id)?;
        enqueue_launch(
            self.launcher.clone(),
            settings,
            self.monitor.clone(),
            binding_id.to_owned(),
        )
    }

    fn request_launch_feedback(&mut self, binding_id: &str) -> Result<Option<SettingsFeedback>, String> {
        let (settings, _) = self.binding(binding_id)?;
        let launcher = self.launcher.clone();
        let monitor = self.monitor.clone();
        let binding = binding_id.to_owned();
        spawn_settings_feedback("astradock-launch-test", move || {
            let result = launcher.launch(settings, &monitor, &binding);
            if result.already_running {
                return Ok("此快捷方式正在启动".into());
            }
            if let Some(error) = result.outcome.error {
                return Err(error);
            }
            let failed = result.member_outcomes.iter().filter(|member| !member.ok).collect::<Vec<_>>();
            if !failed.is_empty() {
                let detail = failed.iter().filter_map(|member| member.error.as_deref()).collect::<Vec<_>>().join("；");
                return Err(format!("{} 个程序未启动：{}", failed.len(), detail));
            }
            if result.outcome.ok { Ok("系统已接受启动请求".into()) }
            else { Err("Windows 未接受启动请求".into()) }
        }).map(Some)
    }

    fn reveal_in_explorer(&mut self, binding_id: &str) -> Result<(), String> {
        let (_, binding) = self.binding(binding_id)?;
        reveal(&explorer_target(&binding)?)
    }

    fn reveal_in_explorer_async(&mut self, binding_id: &str) -> Option<SettingsFeedback> {
        // Resolve the target on the UI thread, before any Shell COM work.
        let target = match self.binding(binding_id) {
            Ok((_, binding)) => match explorer_target(&binding) {
                Ok(target) => target,
                Err(error) => return Some(immediate_feedback(Err(error))),
            },
            Err(error) => return Some(immediate_feedback(Err(error))),
        };
        Some(match spawn_settings_feedback("astradock-reveal", move || {
            reveal(&target)?;
            Ok("已在资源管理器中定位".into())
        }) {
            Ok(receiver) => receiver,
            Err(error) => immediate_feedback(Err(error)),
        })
    }

    fn request_icon(&mut self, binding_id: &str, scope: IconScope) -> Result<IconHandle, String> {
        let (_, binding) = self.binding(binding_id)?;
        if scope == IconScope::Binding {
            if let Some(path) = &binding.user_icon_override {
                return Ok(IconHandle(path.clone()));
            }
        }
        let members = config::programs_of(&binding);
        let member = match scope {
            IconScope::Member(id) => members.iter().find(|member| member.member_id == id),
            IconScope::Binding | IconScope::OriginalApp => members.first(),
            IconScope::AllMembers => return Err("多个成员使用合成图标预览".into()),
        }
        .ok_or_else(|| "快捷方式没有可预览的程序".to_owned())?;
        Ok(IconHandle(member.source.clone()))
    }

    fn pick_icon_file(&mut self) -> Result<Option<PathBuf>, String> {
        picked(dialogs::pick_file_with_owner(
            &[&FILTER_ICON],
            self.window.get(),
        ))
    }

    fn pick_icon_file_async(&mut self) -> Option<PickReceiver<PathBuf>> {
        let owner = self.window.get();
        Some(spawn_pick_job(
            PickJob::spawn_file(&[&FILTER_ICON], owner),
            picked,
        ))
    }

    fn pick_shortcut_file(&mut self) -> Result<Option<String>, String> {
        picked(dialogs::pick_file_with_owner(
            &[&FILTER_SHORTCUT_TARGET],
            self.window.get(),
        ))
        .map(|path| path.map(|path| path.to_string_lossy().into_owned()))
    }

    fn pick_shortcut_file_async(&mut self) -> Option<PickReceiver<String>> {
        let owner = self.window.get();
        Some(spawn_pick_job(
            PickJob::spawn_file(&[&FILTER_SHORTCUT_TARGET], owner),
            |outcome| picked(outcome).map(|path| path.map(|path| path.to_string_lossy().into_owned())),
        ))
    }

    fn pick_shortcut_folder(&mut self) -> Result<Option<String>, String> {
        picked(dialogs::pick_folder_with_owner(self.window.get()))
            .map(|path| path.map(|path| path.to_string_lossy().into_owned()))
    }

    fn pick_shortcut_folder_async(&mut self) -> Option<PickReceiver<String>> {
        let owner = self.window.get();
        Some(spawn_pick_job(
            PickJob::spawn_folder(owner),
            |outcome| picked(outcome).map(|path| path.map(|path| path.to_string_lossy().into_owned())),
        ))
    }

    fn autostart_state(&mut self) -> Result<AutostartState, String> {
        autostart::status().map(autostart_state)
    }

    fn set_autostart(&mut self, enabled: bool) -> Result<AutostartState, String> {
        autostart::set_enabled(enabled).map(autostart_state)
    }

    fn hotkey_state(&mut self) -> HotkeyState {
        self.hotkey
            .borrow()
            .current()
            .map_or(HotkeyState::Unregistered, |hotkey| {
                HotkeyState::Registered {
                    hotkey: hotkey.canonical(),
                }
            })
    }

    fn request_hotkey(&mut self, hotkey: Option<&Hotkey>) -> Result<HotkeyState, String> {
        let mut store = self.store.borrow_mut();
        let baseline = store.snapshot().clone();
        let mut candidate = (*baseline).clone();
        let config = candidate.quick_summon.get_or_insert_with(Default::default);
        config.enabled = hotkey.is_some();
        config.shortcut = hotkey.map(Hotkey::canonical);
        self.hotkey.borrow_mut().apply(hotkey, || {
            store
                .apply_settings_edit(&baseline, &candidate)
                .map_err(|error| error.message)
        })?;
        drop(store);
        Ok(self.hotkey_state())
    }

    fn pick_import_file(&mut self) -> Result<Option<PathBuf>, String> {
        picked(dialogs::pick_file_with_owner(
            &[&FILTER_JSON],
            self.window.get(),
        ))
    }

    fn pick_import_file_async(&mut self) -> Option<PickReceiver<PathBuf>> {
        let owner = self.window.get();
        Some(spawn_pick_job(PickJob::spawn_file(&[&FILTER_JSON], owner), picked))
    }

    fn pick_export_file_async(&mut self, suggested: &str) -> Option<PickReceiver<PathBuf>> {
        let owner = self.window.get();
        let current = config::settings_path(self.store.borrow().config_dir());
        Some(spawn_pick_job(
            PickJob::spawn_save(suggested, "json", &[&FILTER_JSON], owner),
            move |outcome| {
                let path = picked(outcome)?;
                if path
                    .as_ref()
                    .is_some_and(|path| same_file_name(path, &current))
                {
                    return Err("请选择一个用于备份的文件名，当前配置文件由 AstraDock 管理".into());
                }
                Ok(path)
            },
        ))
    }

    fn pick_export_file(&mut self, suggested: &str) -> Result<Option<PathBuf>, String> {
        let path = picked(dialogs::save_file_with_owner(
            suggested,
            "json",
            &[&FILTER_JSON],
            self.window.get(),
        ))?;
        let current = config::settings_path(self.store.borrow().config_dir());
        if path
            .as_ref()
            .is_some_and(|path| same_file_name(path, &current))
        {
            return Err("请选择一个用于备份的文件名，当前配置文件由 AstraDock 管理".into());
        }
        Ok(path)
    }

    fn preview_snapshot(&mut self, _snapshot: &PreviewSnapshot) -> Result<(), String> {
        Ok(())
    }
}

fn same_file_name(first: &Path, second: &Path) -> bool {
    let first = first.canonicalize().unwrap_or_else(|_| first.to_path_buf());
    let second = second
        .canonicalize()
        .unwrap_or_else(|_| second.to_path_buf());
    first
        .to_string_lossy()
        .eq_ignore_ascii_case(&second.to_string_lossy())
}

fn spawn_pick_job<T: Send + 'static>(
    job: PickJob,
    map: impl FnOnce(PickOutcome) -> Result<Option<T>, String> + Send + 'static,
) -> PickReceiver<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    let failure_tx = tx.clone();
    let slot = Arc::new(Mutex::new(Some(job)));
    let waiter_slot = slot.clone();
    let spawned = std::thread::Builder::new()
        .name("astradock-pick-result".to_string())
        .spawn(move || loop {
            let outcome = {
                let guard = match waiter_slot.lock() {
                    Ok(guard) => guard,
                    Err(_) => {
                        let _ = tx.send(Err("文件选择状态已损坏".into()));
                        return;
                    }
                };
                let Some(job) = guard.as_ref() else {
                    let _ = tx.send(Err("文件选择已取消".into()));
                    return;
                };
                match job.poll() {
                    Ok(Some(outcome)) => Ok(outcome),
                    Ok(None) => Err(None),
                    Err(_) => Err(Some("文件选择线程已退出".to_string())),
                }
            };
            match outcome {
                Ok(outcome) => {
                    let _ = tx.send(map(outcome));
                    return;
                }
                Err(Some(error)) => {
                    let _ = tx.send(Err(error));
                    return;
                }
                Err(None) => std::thread::sleep(std::time::Duration::from_millis(40)),
            }
        });
    if spawned.is_err() {
        let _ = failure_tx.send(Err("无法启动文件选择结果线程".into()));
    }
    PickReceiver::new(rx, move || {
        if let Ok(mut guard) = slot.lock() {
            let _ = guard.take();
        }
    })
}

fn picked(result: PickOutcome) -> Result<Option<PathBuf>, String> {
    match result {
        PickOutcome::Picked(path) => Ok(Some(path)),
        PickOutcome::Cancelled => Ok(None),
        failure => Err(failure.note()),
    }
}

fn autostart_state(status: autostart::AutostartStatus) -> AutostartState {
    let target = status.target.unwrap_or_default();
    if !status.registered {
        AutostartState::Disabled
    } else if status.matches_current {
        AutostartState::Enabled { target }
    } else {
        AutostartState::Mismatched { target }
    }
}

fn reveal(path: &Path) -> Result<(), String> {
    if path.is_dir() {
        let source = path.to_str().ok_or_else(|| "文件夹路径无法表示为文本".to_owned())?;
        let outcome = shortcuts::launch(&shortcuts::resolve(source)?);
        return if outcome.ok { Ok(()) } else {
            Err(outcome.error.unwrap_or_else(|| "资源管理器无法打开该文件夹".to_owned()))
        };
    }
    let com = shortcuts::ComScope::enter();
    if !com.usable() {
        return Err(com
            .note()
            .unwrap_or_else(|| "无法初始化 Windows Shell".into()));
    }
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        let item = ILCreateFromPathW(PCWSTR(path.as_ptr()));
        if item.is_null() {
            return Err("资源管理器无法找到该项".into());
        }
        let result = SHOpenFolderAndSelectItems(item, None, 0);
        ILFree(Some(item));
        result.map_err(|error| error.to_string())
    }
}

fn explorer_target(binding: &SlotBinding) -> Result<PathBuf, String> {
    let resolved_from_source;
    let resolved = if let Some(target) = &binding.resolved_target {
        target
    } else {
        resolved_from_source = shortcut_runtime::resolve_member(&binding.source)?;
        resolved_from_source.resolved_target.as_ref()
            .ok_or_else(|| "没有可定位的目标文件或文件夹".to_owned())?
    };
    let path = resolved.primary_path()
        .ok_or_else(|| "这个快捷方式没有可在资源管理器中定位的路径".to_owned())?;
    if path.exists() {
        Ok(path.clone())
    } else {
        Err("已保存的启动目标不存在".to_owned())
    }
}

fn immediate_feedback(result: Result<String, String>) -> SettingsFeedback {
    let (tx, receiver) = std::sync::mpsc::channel();
    let _ = tx.send(result);
    receiver
}

fn spawn_settings_feedback(
    name: &str,
    work: impl FnOnce() -> Result<String, String> + Send + 'static,
) -> Result<SettingsFeedback, String> {
    let (tx, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new().name(name.into()).spawn(move || {
        let _ = tx.send(work());
    }).map_err(|error| error.to_string())?;
    Ok(receiver)
}

pub(super) fn enqueue_launch(
    launcher: Arc<ShortcutLauncher>,
    settings: Arc<Settings>,
    monitor: String,
    binding: String,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("astradock-launch".into())
        .spawn(move || {
            let outcome = launcher.launch(settings, &monitor, &binding);
            if let Some(error) = outcome.outcome.error {
                log_line(&format!(
                    "shortcut: launch failed for binding {binding}: {error}"
                ));
            }
        })
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_prefers_the_saved_target_even_if_the_original_link_exists() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("fixture.lnk");
        let target = dir.path().join("target.exe");
        std::fs::write(&source, []).unwrap();
        std::fs::write(&target, []).unwrap();
        let binding = SlotBinding {
            source: source.to_string_lossy().into_owned(),
            resolved_target: Some(config::AppKind::Exe {
                target: target.clone(), args: Vec::new(), cwd: None,
            }),
            ..Default::default()
        };
        assert_eq!(explorer_target(&binding).unwrap(), target);
        std::fs::remove_file(target).unwrap();
        assert!(explorer_target(&binding).unwrap_err().contains("目标不存在"));
        assert!(source.exists());
    }

    #[test]
    fn test_launch_reports_the_native_failure_of_a_missing_executable() {
        let dir = tempfile::tempdir().unwrap();
        let monitor = "fixture-monitor".to_owned();
        let missing = dir.path().join("missing.exe");
        let source = missing.to_string_lossy().into_owned();
        let settings = Settings {
            monitors: vec![config::MonitorProfile {
                id: monitor.clone(),
                shortcuts: vec![SlotBinding {
                    id: "fixture-binding".into(),
                    source,
                    kind: "exe".into(),
                    resolved_target: Some(config::AppKind::Exe {
                        target: missing, args: Vec::new(), cwd: None,
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        config::save_to_dir(dir.path(), &settings).unwrap();
        let mut host = NativeSettingsHost {
            store: Rc::new(RefCell::new(AppState::open(dir.path(), Some(monitor.clone())))),
            hotkey: Rc::new(RefCell::new(ProductHotkey::default())),
            launcher: Arc::new(ShortcutLauncher::default()),
            monitor,
            window: Rc::new(std::cell::Cell::new(None)),
            reveal_preview: Rc::new(RefCell::new(None)),
        };
        let receiver = host.request_launch_feedback("fixture-binding").unwrap().unwrap();
        let error = receiver.recv_timeout(std::time::Duration::from_secs(3)).unwrap().unwrap_err();
        assert!(!error.is_empty());
    }

    #[test]
    fn export_reads_the_latest_saved_bytes_and_preserves_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let source = SettingsSource {
            store: Rc::new(RefCell::new(AppState::open(dir.path(), None))),
        };
        assert_eq!(
            source.export_bytes().unwrap(),
            config::to_pretty(&Settings::default()).into_bytes()
        );
        let saved = br#"{"schemaVersion":4,"monitors":[],"unknown":{"extra":true}}"#;
        std::fs::write(config::settings_path(dir.path()), saved).unwrap();
        assert_eq!(source.export_bytes().unwrap(), saved);
    }

    #[test]
    fn legacy_import_requires_a_selected_profile_in_the_product_view() {
        let dir = tempfile::tempdir().unwrap();
        let screen = astradock_gpui_prototype::windows::monitor_identity::win32::compose(
            r"\\.\DISPLAY7", None, true,
        );
        let id = screen.id.clone();
        let mut state = AppState::open(dir.path(), Some(id.clone()));
        state.set_connected_monitors(vec![screen]);
        let source = SettingsSource { store: Rc::new(RefCell::new(state)) };
        let legacy = r#"{"schemaVersion":1,"shortcuts":[],"layout":{}}"#;

        for invalid in [None, Some(""), Some("nonexistent-screen")] {
            let result = source.import_transaction(legacy, invalid).unwrap();
            assert!(result.unwrap_err().contains("选择"), "invalid legacy target {invalid:?}");
            assert!(!config::settings_path(dir.path()).exists());
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }

        let imported = source.import_transaction(legacy, Some(&id)).unwrap().unwrap();
        assert!(imported.profile(&id).is_some());
        assert!(imported.monitors.iter().all(|profile| !profile.id.is_empty()));
        let persisted = config::load_from_dir(dir.path()).settings;
        assert!(persisted.profile(&id).is_some());
    }

    #[test]
    fn full_schema_import_does_not_require_a_selected_screen() {
        let dir = tempfile::tempdir().unwrap();
        let source = SettingsSource {
            store: Rc::new(RefCell::new(AppState::open(dir.path(), None))),
        };
        let full = r#"{"schemaVersion":4,"monitors":[{"id":"MON-A","enabled":false,"slotCount":12,"shortcuts":[]}]}"#;
        let imported = source.import_transaction(full, None).unwrap().unwrap();
        assert!(imported.profile("MON-A").is_some());
    }

    #[test]
    fn legacy_capacity_uses_one_primary_through_preview_apply_and_restore() {
        use astradock_gpui_prototype::config::cap_resolve::CapApplyRequest;
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let screen = astradock_gpui_prototype::windows::monitor_identity::win32::compose(
            r"\\.\DISPLAY7", None, true,
        );
        let id = screen.id.clone();
        let shortcuts: Vec<_> = (0..21).map(|slot| json!({
            "id": format!("b{slot}"),
            "slot": slot,
            "name": format!("应用{slot}"),
            "source": format!("C:\\Apps\\app{slot}.exe"),
            "kind": "exe"
        })).collect();
        let before = serde_json::to_vec_pretty(&json!({
            "schemaVersion": 1, "slotCount": 21, "shortcuts": shortcuts,
        })).unwrap();
        let path = config::settings_path(dir.path());
        std::fs::write(&path, &before).unwrap();

        let mut state = AppState::open(dir.path(), Some(id.clone()));
        state.set_connected_monitors(vec![screen]);
        let source = SettingsSource { store: Rc::new(RefCell::new(state)) };
        assert!(source.load().degraded);
        let inspection = source.inspect_capacity().unwrap();
        assert_eq!(inspection.screens[0].monitor_id, id);
        let backup = PathBuf::from(inspection.backup_path.unwrap());
        let keep: Vec<_> = (0..19).chain([20]).collect();
        let request = CapApplyRequest::confirmed(0, keep, vec!["b19".into()], inspection.baseline);
        assert_eq!(source.preview_capacity(&request).unwrap().slot_count, 20);
        assert_eq!(std::fs::read(&path).unwrap(), before);

        source.apply_capacity(&request).unwrap();
        let committed = source.load();
        assert!(!committed.degraded);
        let chosen = committed.settings.profile(&id).unwrap();
        assert_eq!(chosen.slot_count, 20);
        assert!(chosen.shortcuts.iter().any(|binding| binding.id == "b20" && binding.slot == 19));
        assert_eq!(std::fs::read(&backup).unwrap(), before);

        source.restore_capacity(&backup).unwrap();
        assert!(source.load().degraded);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

}
