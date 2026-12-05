//! Runs product settings, tray and desktop windows in one GPUI application.

mod dock_host;
mod running;
mod settings_host;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use astradock_gpui_prototype::{
    app_state::{configured_profile_on_screen, AppState},
    config::{self, MonitorProfile, QuickSummonSettings, Settings},
    dock::params::MonitorRect,
    services::{
        activation::Activation,
        product_startup, product_win32,
        shortcut_runtime::{backfill_startup, ShortcutLauncher},
        summon_runtime::{SummonRuntime, SummonTarget},
        tray::{self, TrayEffect, TrayEvent},
        tray_win32::TrayThread,
    },
    settings::{self, shortcuts::parse_hotkey},
    settings_window,
    styles::preview::DockPreviewRenderer,
    windows::{
        desktop_layer::{self, DesktopLayerMode},
        monitor_identity::{self, ConnectedMonitor},
        monitors::{self, MonitorTarget},
        product_hotkey::ProductHotkey,
        reveal_overlay::RevealOverlay,
        summon::{ScreenBounds, SummonAction},
    },
};
use gpui::{App, Application, Timer, WindowHandle};
use gpui_component::Root;
use windows::core::{w, PCWSTR};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK};

use crate::{
    dock_app::{self, DockRoot},
    log_line, raw_hwnd_impl,
};
use dock_host::{DockActions, ProfileHost};
use settings_host::{HotkeyRegistration, NativeSettingsHost, SettingsSource, Store};

const TOPOLOGY_INTERVAL: Duration = Duration::from_secs(1);
const EVENT_INTERVAL: Duration = Duration::from_millis(16);
const RUNNING_STATUS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Display {
    identity: ConnectedMonitor,
    target: MonitorTarget,
}

fn displays() -> Vec<Display> {
    let targets = monitors::win32::enumerate();
    let primary = targets
        .iter()
        .find(|target| target.primary)
        .map(|target| target.device.as_str());
    let identities = monitor_identity::win32::enumerate_with_primary(primary);
    targets
        .into_iter()
        .filter_map(|target| {
            let mut matches = identities
                .iter()
                .filter(|id| id.device.eq_ignore_ascii_case(&target.device));
            let identity = matches.next()?.clone();
            if matches.next().is_some() || identity.id.is_empty() {
                return None;
            }
            Some(Display { identity, target })
        })
        .collect()
}

fn display_profile_id<'a>(
    settings: &'a Settings,
    display: &'a Display,
    connected: &[ConnectedMonitor],
) -> &'a str {
    configured_profile_on_screen(settings, &display.identity.id, connected)
        .map_or(&display.identity.id, |profile| &profile.id)
}

struct DockWindow {
    handle: WindowHandle<DockRoot>,
    target: MonitorTarget,
    profile: MonitorProfile,
    created: Instant,
    visible_slots: Vec<u32>,
    running_generation: u64,
    running_bindings: BTreeSet<String>,
}

struct NativeSummon {
    instance: String,
    hwnd: isize,
    raise: bool,
}

struct Runtime {
    store: Store,
    displayed: Vec<Display>,
    windows: BTreeMap<String, DockWindow>,
    settings: Option<WindowHandle<Root>>,
    preview_monitors: Rc<RefCell<BTreeMap<String, MonitorRect>>>,
    reveal_preview: Rc<RefCell<Option<String>>>,
    reveal_overlay: RevealOverlay,
    launcher: Arc<ShortcutLauncher>,
    hotkey: HotkeyRegistration,
    hotkey_config: Option<QuickSummonSettings>,
    summon: SummonRuntime,
    pending_summon: Vec<NativeSummon>,
    pending_surfaces: Vec<(WindowHandle<DockRoot>, dock_app::SurfaceRequest)>,
    dock_actions: Rc<DockActions>,
    dock_clicks: mpsc::Receiver<String>,
    running: Option<running::RunningSampler>,
    running_generation: u64,
    next_running: Instant,
    tray: TrayThread,
    activation: Activation,
    /// F04：后台只解析出补丁；主线程在共享 store 上复核并发布。
    backfill: Option<astradock_gpui_prototype::services::job::Job<
        astradock_gpui_prototype::services::shortcut_runtime::BackfillLog,
    >>,
    last_revision: Option<u64>,
    next_topology: Instant,
    progman: Option<isize>,
    open_settings_first: bool,
}

impl Runtime {
    fn new(config_dir: PathBuf, activation: Activation, force_settings: bool) -> Self {
        let displayed = displays();
        let primary = displayed
            .iter()
            .find(|display| display.target.primary)
            .map(|display| display.identity.id.clone());
        let first_run = !config::settings_path(&config_dir).exists();
        let mut state = AppState::open(config_dir, primary);
        let autostart = astradock_gpui_prototype::services::autostart::status()
            .is_ok_and(|status| status.is_effective());
        state.set_connected_monitors(
            displayed
                .iter()
                .map(|display| display.identity.clone())
                .collect(),
        );
        let backfill = if let Some(reason) = state.read_only() {
            log_line(&format!("settings: {reason}"));
            None
        } else {
            backfill_startup(state.snapshot())
        };
        let store = Rc::new(RefCell::new(state));
        let launcher = Arc::new(ShortcutLauncher::default());
        let (clicks, dock_clicks) = mpsc::channel();
        let dock_actions = Rc::new(DockActions {
            store: store.clone(),
            launcher: launcher.clone(),
            clicks,
        });
        Self {
            store,
            displayed,
            windows: BTreeMap::new(),
            settings: None,
            preview_monitors: Rc::new(RefCell::new(BTreeMap::new())),
            reveal_preview: Rc::new(RefCell::new(None)),
            reveal_overlay: RevealOverlay::default(),
            launcher,
            hotkey: Rc::new(RefCell::new(ProductHotkey::default())),
            hotkey_config: None,
            summon: SummonRuntime::default(),
            pending_summon: Vec::new(),
            pending_surfaces: Vec::new(),
            dock_actions,
            dock_clicks,
            running: None,
            running_generation: 0,
            next_running: Instant::now(),
            tray: TrayThread::start(product_win32::tray_icon_raw(), true),
            activation,
            backfill,
            last_revision: None,
            next_topology: Instant::now() + TOPOLOGY_INTERVAL,
            progman: progman(),
            open_settings_first: force_settings || (first_run && !autostart),
        }
    }

    fn step(&mut self, cx: &mut App) -> bool {
        use astradock_gpui_prototype::services::job::JobPoll;

        match self.backfill.as_ref().map(|job| job.poll()) {
            Some(JobPoll::Item(result)) => {
                self.backfill = None;
                for (id, reason) in result.failed {
                    log_line(&format!("shortcut backfill: {id}: {reason}"));
                }
                if !result.patches.is_empty() {
                    match self.store.borrow_mut().apply_target_patches(&result.patches) {
                        Ok(changed) => log_line(&format!("shortcut backfill: {changed} 项已转换")),
                        Err(error) => log_line(&format!("shortcut backfill: {error}")),
                    }
                }
            }
            Some(JobPoll::Closed) => self.backfill = None,
            _ => {}
        }
        if self.activation.take_requested() {
            self.open_settings(cx);
        }
        while let Some(event) = self.tray.try_recv() {
            let effect = match event {
                TrayEvent::Menu(action) => tray::plan_menu(action, self.tray.enabled()),
                TrayEvent::LeftClick => tray::plan_left_click(self.tray.enabled()),
                TrayEvent::RegistrationFailed(reason) => {
                    log_line(&format!("tray: {reason}"));
                    self.open_settings(cx);
                    continue;
                }
            };
            if !self.apply_tray(effect, cx) {
                return false;
            }
        }
        if self.open_settings_first {
            self.open_settings_first = false;
            self.open_settings(cx);
        }

        if Instant::now() >= self.next_topology {
            self.next_topology = Instant::now() + TOPOLOGY_INTERVAL;
            let latest = displays();
            if latest != self.displayed {
                self.cancel_summon(cx);
                self.store.borrow_mut().set_connected_monitors(
                    latest
                        .iter()
                        .map(|display| display.identity.clone())
                        .collect(),
                );
                self.displayed = latest;
                self.last_revision = None;
            }
            self.recover_desktop_windows(cx);
        }

        let revision = self.store.borrow().revision();
        if self.last_revision != Some(revision) {
            self.reconcile(cx);
            self.last_revision = Some(revision);
            self.refresh_settings(cx);
        }
        while let Ok(id) = self.dock_clicks.try_recv() {
            let action = self.summon.own_slot_clicked(&id);
            self.apply_summon(action, cx);
        }
        for dock in self.windows.values() {
            let request = dock.handle.update(cx, |view, _, context| {
                view.poll_pointer(context);
                view.take_surface_request()
            });
            if let Ok(Some(request)) = request {
                self.pending_surfaces.push((dock.handle, request));
            }
        }
        self.poll_summon(cx);
        self.sample_running(cx);
        self.update_reveal_overlay(cx);
        true
    }

    fn apply_tray(&mut self, effect: TrayEffect, cx: &mut App) -> bool {
        match effect {
            TrayEffect::SetEnabled(enabled) => {
                self.cancel_summon(cx);
                self.tray.set_enabled(enabled);
                self.last_revision = None;
            }
            TrayEffect::Reload | TrayEffect::ResetDesktopLayer => {
                self.cancel_summon(cx);
                if effect == TrayEffect::Reload {
                    if let Err(error) = self.store.borrow_mut().reload() {
                        log_line(&format!("reload: {error}"));
                    }
                }
                // Refresh the real desktop attachment while preserving the historical setting.
                let current = std::mem::take(&mut self.windows);
                for entry in current.into_values() {
                    close_dock(entry, cx);
                }
                self.last_revision = None;
            }
            TrayEffect::OpenSettings => self.open_settings(cx),
            TrayEffect::OpenLog => {
                if let Err(error) = astradock_gpui_prototype::shortcuts::launch_win32::shell_execute(
                    &crate::log_directory().to_string_lossy(),
                    "explore",
                    None,
                ) {
                    log_line(&format!("log directory: {error}"));
                }
            }
            TrayEffect::Quit => return false,
        }
        true
    }

    fn open_settings(&mut self, cx: &mut App) {
        if self.settings.as_ref().is_some_and(|handle| {
            handle
                .update(cx, |_, window, _| {
                    window.activate_window();
                })
                .is_ok()
        }) {
            return;
        }
        // This window opens on the overview. A preview belongs to its previous owner.
        self.reveal_preview.borrow_mut().take();
        let snapshot = self.store.borrow().snapshot().clone();
        let connected = self.store.borrow().connected_monitors().to_vec();
        let connected_ids: Vec<_> = self
            .displayed
            .iter()
            .map(|display| display_profile_id(&snapshot, display, &connected).to_owned())
            .collect();
        let primary_id = self
            .displayed
            .iter()
            .find(|display| display.target.primary)
            .map(|display| display_profile_id(&snapshot, display, &connected));
        let owner = Rc::new(Cell::new(None));
        let host = NativeSettingsHost {
            store: self.store.clone(),
            hotkey: self.hotkey.clone(),
            launcher: self.launcher.clone(),
            monitor: primary_id.unwrap_or_default().to_owned(),
            window: owner.clone(),
            reveal_preview: self.reveal_preview.clone(),
        };
        let preview_displays = self.preview_monitors.clone();
        let preview = DockPreviewRenderer::new(move |id| {
            preview_displays.borrow().get(id).copied()
        });
        match settings_window::open_settings(
            cx,
            Rc::new(SettingsSource {
                store: self.store.clone(),
            }),
            Rc::new(RefCell::new(host)),
            Rc::new(preview),
            &connected_ids,
            primary_id,
        ) {
            Ok(handle) => {
                let _ = handle.update(cx, |_, window, _| owner.set(raw_hwnd_impl(window)));
                self.settings = Some(handle);
                self.refresh_settings(cx);
            }
            Err(error) => log_line(&format!("settings window: {error}")),
        }
    }

    fn refresh_settings(&self, cx: &mut App) {
        let Some(handle) = &self.settings else { return; };
        let snapshot = self.store.borrow().snapshot().clone();
        let connected = self.store.borrow().connected_monitors().to_vec();
        let mut geometry = BTreeMap::new();
        let labels = self.displayed.iter().map(|display| {
            let id = display_profile_id(&snapshot, display, &connected).to_owned();
            let rect = display.target.rect;
            geometry.insert(id.clone(), MonitorRect::new(rect.left, rect.top, rect.right, rect.bottom));
            let device = display.target.device.rsplit('\\').next().unwrap_or(&display.target.device);
            let label = format!(
                "{} · {}×{} · {:.0}%",
                if display.target.primary { "主屏" } else { device },
                display.target.rect.width(), display.target.rect.height(), display.target.scale() * 100.,
            );
            (id, (label, display.target.scale() as f32))
        }).collect();
        *self.preview_monitors.borrow_mut() = geometry;
        let _ = handle.update(cx, |root, window, cx| {
            if let Ok(view) = root.view().clone().downcast::<settings::view::SettingsView>() {
                view.update(cx, |view, cx| view.refresh_configuration(&labels, window, cx));
            }
        });
    }

    fn reconcile(&mut self, cx: &mut App) {
        let snapshot = self.store.borrow().snapshot().clone();
        if self.hotkey_config != snapshot.quick_summon {
            self.cancel_summon(cx);
            self.hotkey_config = snapshot.quick_summon.clone();
            let registration = snapshot
                .quick_summon
                .as_ref()
                .filter(|spec| spec.enabled)
                .and_then(|spec| spec.shortcut.as_deref())
                .map(parse_hotkey)
                .transpose();
            let result =
                registration.and_then(|hotkey| self.hotkey.borrow_mut().set(hotkey.as_ref()));
            if let Err(error) = result {
                log_line(&format!("summon: {error}"));
            }
        }

        let connected: Vec<_> = self
            .displayed
            .iter()
            .map(|display| display.identity.clone())
            .collect();
        let mut desired = BTreeSet::new();
        if self.tray.enabled() {
            let displays = self.displayed.clone();
            for display in displays {
                if let Some(profile) =
                    configured_profile_on_screen(&snapshot, &display.identity.id, &connected)
                        .filter(|profile| dock_host::dock_enabled(profile))
                {
                    desired.insert(profile.id.clone());
                    let mut rendering_profile = profile.clone();
                    rendering_profile.layout.dock_style =
                        Some(astradock_gpui_prototype::styles::PRODUCT_DOCK_STYLE.into());
                    self.show_dock(display.target, rendering_profile, cx);
                }
            }
        }
        let removed: Vec<_> = self
            .windows
            .keys()
            .filter(|id| !desired.contains(*id))
            .cloned()
            .collect();
        for id in removed {
            self.remove_dock(&id, cx);
        }
    }

    fn recover_desktop_windows(&mut self, cx: &mut App) {
        let current_progman = progman();
        if self.progman != current_progman {
            self.cancel_summon(cx);
            self.progman = current_progman;
            self.last_revision = None;
        }
        let mut failed = Vec::new();
        for (profile_id, entry) in &self.windows {
            if self.summon.raised_instance() == Some(profile_id) {
                continue;
            }
            let placement = entry.handle.update(cx, |dock, window, _| {
                dock.is_mounted().then(|| raw_hwnd_impl(window)).flatten()
            });
            let Ok(Some(hwnd)) = placement else {
                if entry.created.elapsed() >= Duration::from_secs(3) {
                    failed.push(profile_id.clone());
                }
                continue;
            };
            let native = desktop_layer::win32::readback(hwnd, DesktopLayerMode::AboveIcons);
            if !desktop_layer::win32::alive(hwnd)
                || (current_progman.is_some() && !native.dock_is_above_icons)
            {
                failed.push(profile_id.clone());
            }
        }
        if !failed.is_empty() {
            for id in failed {
                self.remove_dock(&id, cx);
            }
            self.last_revision = None;
        }
    }

    fn show_dock(&mut self, target: MonitorTarget, profile: MonitorProfile, cx: &mut App) {
        if let Some(entry) = self
            .windows
            .get_mut(&profile.id)
            .filter(|entry| entry.target == target)
        {
            if entry.profile == profile {
                return;
            }
            let changed = entry.handle.update(cx, |dock, window, context| {
                dock.set_profile(profile.clone(), window, context);
            });
            if changed.is_ok() {
                self.running_generation += 1;
                entry.running_generation = self.running_generation;
                entry.profile = profile;
                return;
            }
        }
        self.remove_dock(&profile.id, cx);
        let host = Rc::new(ProfileHost {
            actions: self.dock_actions.clone(),
            monitor_id: profile.id.clone(),
            instance: target.instance_id(),
        });
        match dock_app::open_dock(
            cx,
            target.clone(),
            profile.clone(),
            host,
            true,
        ) {
            Ok(handle) => {
                self.running_generation += 1;
                self.windows.insert(
                    profile.id.clone(),
                    DockWindow {
                        handle,
                        target,
                        profile,
                        created: Instant::now(),
                        visible_slots: Vec::new(),
                        running_generation: self.running_generation,
                        running_bindings: BTreeSet::new(),
                    },
                );
            }
            Err(error) => log_line(&format!("dock: {error}")),
        }
    }

    fn sample_running(&mut self, cx: &mut App) {
        let now = Instant::now();
        if now < self.next_running {
            return;
        }
        self.next_running = now + RUNNING_STATUS_INTERVAL;
        let mut demands = Vec::new();
        for dock in self.windows.values_mut() {
            let slots = if dock.profile.running_indicator_enabled {
                dock.handle
                    .update(cx, |view, _, _| view.visible_slots())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            if slots != dock.visible_slots {
                self.running_generation += 1;
                dock.running_generation = self.running_generation;
                dock.visible_slots = slots;
            }
            demands.extend(running::demands(
                &dock.profile,
                dock.visible_slots.iter().copied(),
                dock.running_generation,
            ));
        }
        if !demands.is_empty() && self.running.is_none() {
            self.running = Some(running::RunningSampler::new());
        }
        if let Some(sampler) = &mut self.running {
            sampler.update(demands);
            for dock in self.windows.values_mut() {
                let running = sampler.running_on(&dock.profile.id);
                if running != dock.running_bindings {
                    let _ = dock.handle.update(cx, |view, window, context| {
                        for binding in &dock.profile.shortcuts {
                            let id = format!("i{}", binding.slot + 1);
                            view.set_running(&id, Some(running.contains(&binding.id)), window, context);
                        }
                    });
                    dock.running_bindings = running;
                }
            }
        }
    }

    fn remove_dock(&mut self, id: &str, cx: &mut App) {
        if self.summon.raised_instance() == Some(id) {
            self.cancel_summon(cx);
        }
        if let Some(entry) = self.windows.remove(id) {
            close_dock(entry, cx);
        }
    }

    fn poll_summon(&mut self, cx: &mut App) {
        let pressed = self.hotkey.borrow().take_press();
        if !pressed && self.summon.raised_instance().is_none() {
            return;
        }
        let targets = self
            .windows
            .iter()
            .filter_map(|(id, entry)| {
                let hwnd = entry
                    .handle
                    .update(cx, |dock, window, _| {
                        dock.is_mounted().then(|| raw_hwnd_impl(window)).flatten()
                    })
                    .ok()??;
                Some(SummonTarget {
                    hwnd,
                    screen: ScreenBounds {
                        instance: id.clone(),
                        rect: (entry.target.rect.left, entry.target.rect.top, entry.target.rect.right, entry.target.rect.bottom),
                    },
                })
            })
            .collect::<Vec<_>>();
        let action = self.summon.poll(pressed, &targets);
        self.apply_summon(action, cx);
    }

    fn cancel_summon(&mut self, cx: &mut App) {
        let action = self.summon.cancel();
        self.apply_summon(action, cx);
    }

    fn apply_summon(&mut self, action: SummonAction, cx: &mut App) {
        let (instance, raise) = match action {
            SummonAction::None => return,
            SummonAction::Raise { instance } => (instance, true),
            SummonAction::Restore { instance, .. } => (instance, false),
        };
        let Some(entry) = self.windows.get(&instance) else {
            if raise {
                let _ = self.summon.cancel();
            }
            return;
        };
        let hwnd = entry
            .handle
            .update(cx, |dock, window, context| {
                let hwnd = raw_hwnd_impl(window)?;
                if raise {
                    dock.set_summoned(true, window, context);
                }
                Some(hwnd)
            })
            .ok()
            .flatten();
        if let Some(hwnd) = hwnd {
            self.pending_summon.push(NativeSummon {
                instance,
                hwnd,
                raise,
            });
        } else if raise {
            let _ = self.summon.cancel();
        }
    }

    fn settle_summon(&mut self, cx: &mut gpui::AsyncApp) {
        for pending in std::mem::take(&mut self.pending_summon) {
            // Changing Win32 parent or style synchronously dispatches GPUI resize
            // callbacks, so the app must be unborrowed for this transition.
            let result = if pending.raise {
                if self.summon.raised_instance() != Some(pending.instance.as_str()) {
                    continue;
                }
                SummonRuntime::raise(pending.hwnd)
            } else {
                SummonRuntime::restore(pending.hwnd)
            };
            if let Err(error) = &result {
                log_line(&format!("summon: {error}"));
            }
            let raised = pending.raise && result.is_ok();
            if pending.raise && !raised {
                let _ = self.summon.cancel();
            }
            let visible = result.is_ok() || {
                let readback = desktop_layer::win32::readback(pending.hwnd, DesktopLayerMode::AboveIcons);
                readback.visible && readback.dock_is_above_icons
            };
            let _ = cx.update(|app| {
                if let Some(entry) = self.windows.get(&pending.instance) {
                    let _ = entry.handle.update(app, |dock, window, context| {
                        if raw_hwnd_impl(window) == Some(pending.hwnd) {
                            dock.finish_native_summon(raised, visible, window, context);
                        }
                    });
                }
            });
        }
        for (window, request) in std::mem::take(&mut self.pending_surfaces) {
            dock_app::apply_surface_request(window, request, cx);
        }
    }

    fn shutdown(&mut self, cx: &mut App) {
        self.pending_surfaces.clear();
        self.reveal_overlay.clear();
        self.cancel_summon(cx);
        let _ = self.hotkey.borrow_mut().set(None);
        self.tray.shutdown();
        if let Some(sampler) = &mut self.running {
            sampler.shutdown();
        }
    }

    fn update_reveal_overlay(&mut self, cx: &mut App) {
        let requested = self.reveal_preview.borrow().clone();
        let zone = requested.as_deref().and_then(|id| {
            if !self.settings.as_ref().is_some_and(|settings| settings.update(cx, |_, _, _| ()).is_ok()) {
                self.reveal_preview.borrow_mut().take();
                return None;
            }
            self.windows.get(id)?.handle.update(cx, |dock, _, _| dock.reveal_zone()).ok().flatten()
        });
        if let (Some(zone), Some(parent)) = (zone, desktop_layer::win32::find_progman()) {
            let rect = windows::Win32::Foundation::RECT {
                left: zone.left, top: zone.top, right: zone.right, bottom: zone.bottom,
            };
            if let Err(error) = self.reveal_overlay.update(parent, rect) {
                self.reveal_overlay.clear();
                *self.reveal_preview.borrow_mut() = None;
                log_line(&format!("reveal overlay: {error}"));
            }
        } else {
            self.reveal_overlay.clear();
        }
    }
}

fn close_dock(entry: DockWindow, cx: &mut App) {
    let _ = entry
        .handle
        .update(cx, |_, window, _| window.remove_window());
}

fn progman() -> Option<isize> {
    desktop_layer::win32::find_progman().map(|handle| handle.0 as isize)
}

pub(crate) fn run(open_settings: bool, auto_exit_ms: Option<u64>) -> Result<(), String> {
    let _guard = match product_startup::claim_instance()? {
        product_startup::InstanceClaim::Run(guard) => guard,
        product_startup::InstanceClaim::Activated => return Ok(()),
        product_startup::InstanceClaim::OtherVersionRunning => {
            let message = w!("请先从系统托盘退出正在运行的 AstraDock，再双击打开此版本。");
            log_line("startup: an existing AstraDock instance uses the legacy activation protocol");
            unsafe {
                MessageBoxW(None, message, w!("AstraDock 已在运行"), MB_OK | MB_ICONINFORMATION);
            }
            return Ok(());
        }
    };
    let activation = Activation::listen()?;
    let config_dir = product_startup::config_dir()?;
    Application::new()
        .with_assets(gpui_component_assets::Assets)
        .run(move |cx| {
            settings::view::init(cx);
            let keeper = match settings_window::keep_tray_alive(cx) {
                Ok(keeper) => keeper,
                Err(error) => {
                    startup_error(&error);
                    cx.quit();
                    return;
                }
            };
            let mut runtime = Runtime::new(config_dir, activation, open_settings);
            let cutoff = auto_exit_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
            cx.spawn(async move |cx| {
                let _keeper = keeper;
                loop {
                    let running = cx.update(|app| {
                        if cutoff.is_some_and(|cutoff| Instant::now() >= cutoff)
                            || !runtime.step(app)
                        {
                            runtime.shutdown(app);
                            app.quit();
                            false
                        } else {
                            true
                        }
                    });
                    runtime.settle_summon(cx);
                    if !matches!(running, Ok(true)) {
                        break;
                    }
                    Timer::after(EVENT_INTERVAL).await;
                }
            })
            .detach();
        });
    Ok(())
}

pub(crate) fn startup_error(error: &str) {
    log_line(&format!("startup failed: {error}"));
    let text: Vec<u16> = error.encode_utf16().chain(Some(0)).collect();
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            w!("AstraDock 无法启动"),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HWND;

    #[test]
    fn settings_can_enable_a_newly_connected_screen_on_first_run() {
        let scratch = tempfile::tempdir().unwrap();
        let monitor = monitor_identity::win32::compose(r"\\.\DISPLAY7", None, true);
        let id = monitor.id.clone();
        let second = monitor_identity::win32::compose(r"\\.\DISPLAY8", None, false);
        let second_id = second.id.clone();
        let mut state = AppState::open(scratch.path(), Some(id.clone()));
        state.set_connected_monitors(vec![monitor, second]);
        assert!(state.snapshot().monitors.is_empty());
        let store = Rc::new(RefCell::new(state));
        let source = SettingsSource { store: store.clone() };
        let mut session = settings::SettingsSession::open(&source, &[id.clone()], Some(&id), None);
        assert!(!session.profile().enabled);
        session.set_monitor_enabled(true).unwrap();
        session.save(&source).unwrap();
        assert!(store.borrow().snapshot().profile(&id).unwrap().enabled);
        assert!(store.borrow().snapshot().profile(&second_id).is_none());
        assert!(store.borrow().view().profile(&second_id).is_some());
        assert!(config::load_from_dir(scratch.path()).settings.profile(&id).unwrap().enabled);
    }

    #[test]
    #[ignore = "opens an isolated Dock on the interactive Windows desktop for resource sampling"]
    fn windows_sample_idle_dock_resources() {
        let config_dir = tempfile::tempdir().unwrap();
        let primary = displays().into_iter().find(|display| display.target.primary)
            .expect("a primary display with a known identity");
        let mut profile = MonitorProfile {
            id: primary.identity.id, enabled: true, slot_count: 12, ..Default::default()
        };
        let running = std::env::var_os("ASTRADOCK_PROBE_RUNNING").is_some();
        profile.running_indicator_enabled = running;
        let icon = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../AstraDock.ico");
        for slot in 0..12 {
            let path = config_dir.path().join(format!("folder-{slot}"));
            std::fs::create_dir(&path).unwrap();
            let (path, kind, target) = if slot == 0 && running {
                let exe = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("explorer.exe");
                (exe.clone(), "exe", config::AppKind::Exe { target: exe, args: vec![], cwd: None })
            } else {
                (path.clone(), "folder", config::AppKind::Folder { path })
            };
            profile.shortcuts.push(config::SlotBinding {
                id: format!("sample-{slot}"),
                slot,
                name: format!("Sample {}", slot + 1),
                source: path.to_string_lossy().into_owned(),
                kind: kind.into(),
                resolved_target: Some(target),
                user_icon_override: Some(icon.to_string_lossy().into_owned()),
                ..Default::default()
            });
        }
        let autohide = std::env::var_os("ASTRADOCK_PROBE_HIDE").is_some();
        profile.params.insert("autoHideDock".into(), autohide.into());
        profile.params.insert("enableDock".into(), true.into());
        profile.layout.anchor = config::Anchor { x: 0.50, y: 0.10 };
        config::save_to_dir(config_dir.path(), &Settings {
            monitors: vec![profile], ..Default::default()
        }).unwrap();
        let directory = config_dir.path().to_path_buf();
        let (tx, rx) = mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            settings::view::init(cx);
            let _keeper = settings_window::keep_tray_alive(cx).unwrap();
            let mut runtime = Runtime::new(directory, Activation::isolated().unwrap(), false);
            cx.spawn(async move |cx| {
                let start = Instant::now();
                let mut sampling_started = false;
                let mut initial_animation_samples = None;
                loop {
                    let elapsed = start.elapsed();
                    let alive = cx.update(|app| {
                        if elapsed >= Duration::from_secs(12) || !runtime.step(app) {
                            runtime.shutdown(app);
                            app.quit();
                            return false;
                        }
                        if running && sampling_started && elapsed >= Duration::from_secs(10) {
                            if let Some((first_geometry, first_breath)) = initial_animation_samples.take() {
                                let (geometry, breath) = runtime.windows.values().find_map(|entry| {
                                    entry.handle.update(app, |dock, _, _| dock.animation_samples()).ok()
                                }).expect("running Dock must stay mounted during the sample");
                                println!("ASTRADOCK_ANIMATION geometry={first_geometry}..{geometry} breath={first_breath}..{breath}");
                                assert_eq!(first_geometry, geometry, "running outline rebuilt idle geometry");
                                assert!(breath > first_breath, "running outline did not animate");
                            }
                        }
                        if !sampling_started && elapsed >= Duration::from_secs(3) {
                            let mounted = runtime.windows.values().any(|entry| {
                                entry.handle.update(app, |dock, _, _| dock.is_mounted()).unwrap_or(false)
                            });
                            let drawing_pulse = runtime.windows.values().any(|entry| !entry.running_bindings.is_empty());
                            if running {
                                initial_animation_samples = Some(runtime.windows.values().find_map(|entry| {
                                    entry.handle.update(app, |dock, _, _| dock.animation_samples()).ok()
                                }).expect("running Dock must be mounted before sampling"));
                            }
                            let valid = mounted && (!running || drawing_pulse);
                            let _ = tx.send(valid);
                            let client = runtime.windows.values().find_map(|entry| {
                                let hwnd = entry.handle.update(app, |dock, _, _| dock.hwnd()).ok()?;
                                crate::actual_client_px(hwnd)
                            }).expect("mounted Dock client");
                            println!("ASTRADOCK_SAMPLE_READY {valid} pulse={drawing_pulse} client={}x{}", client.0, client.1);
                            sampling_started = true;
                        }
                        true
                    }).unwrap_or(false);
                    if !alive { break; }
                    runtime.settle_summon(cx);
                    Timer::after(EVENT_INTERVAL).await;
                }
            }).detach();
        });
        assert!(rx.try_recv().unwrap());
    }

    fn native_reveal_borders() -> Vec<(i32, i32, i32, i32)> {
        use windows::{core::BOOL, Win32::Foundation::{HWND, LPARAM, RECT}};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumChildWindows, GetClassNameW, GetWindowLongPtrW, GetWindowRect,
            GetWindowThreadProcessId, IsWindowVisible, GWL_EXSTYLE, WS_EX_NOACTIVATE,
            WS_EX_TRANSPARENT,
        };

        let mut bounds = Vec::new();
        unsafe extern "system" fn visit(hwnd: HWND, state: LPARAM) -> BOOL {
            let mut owner = 0;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
            let mut name = [0u16; 64];
            let len = unsafe { GetClassNameW(hwnd, &mut name) }.max(0) as usize;
            if owner == std::process::id()
                && name[..len].iter().copied().eq("AstraDock.Gpui.RevealOverlay".encode_utf16())
                && unsafe { IsWindowVisible(hwnd) }.as_bool()
            {
                let mut rect = RECT::default();
                let flags = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
                let required = (WS_EX_NOACTIVATE | WS_EX_TRANSPARENT).0;
                if flags & required == required && unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
                    let bounds = unsafe { &mut *(state.0 as *mut Vec<(i32, i32, i32, i32)>) };
                    bounds.push((rect.left, rect.top, rect.right, rect.bottom));
                }
            }
            BOOL(1)
        }
        let shell = desktop_layer::win32::find_progman().unwrap();
        unsafe {
            let _ = EnumChildWindows(Some(shell), Some(visit), LPARAM(&mut bounds as *mut _ as isize));
        }
        bounds.sort();
        bounds
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop and briefly shows the settings window"]
    fn windows_smoke_mounts_the_product_dock_and_opens_native_settings() {
        let config_dir = tempfile::tempdir().unwrap();
        let (cursor_x, cursor_y) = astradock_gpui_prototype::windows::summon::win32::cursor_position()
            .expect("cursor on the interactive desktop");
        let display = displays().into_iter().find(|display| {
            let rect = display.target.rect;
            cursor_x >= rect.left && cursor_x < rect.right && cursor_y >= rect.top && cursor_y < rect.bottom
        }).expect("active screen with stable identity under the cursor");
        let mut profile = MonitorProfile {
            id: display.identity.id, enabled: true, slot_count: 1, ..Default::default()
        };
        let rect = display.target.rect;
        let away_from_cursor = if cursor_x < rect.left + rect.width() / 2 { 0.72 } else { 0.28 };
        profile.layout.anchor = config::Anchor { x: away_from_cursor, y: 0.22 };
        profile.layout.dock_style = Some("orbit".into());
        profile.params.insert("autoHideDock".into(), serde_json::Value::Bool(false));
        profile.params.insert("baseOpacity".into(), serde_json::json!(0.65));
        config::save_to_dir(config_dir.path(), &Settings {
            monitors: vec![profile], ..Default::default()
        }).unwrap();
        let directory = config_dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            settings::view::init(cx);
            let _lifetime = settings_window::keep_tray_alive(cx).unwrap();
            let mut runtime = Runtime::new(directory, Activation::isolated().unwrap(), false);
            runtime.step(cx);
            runtime.open_settings(cx);
            cx.spawn(async move |cx| {
                Timer::after(Duration::from_millis(700)).await;
                let first = cx.update(|app| {
                    let settings_shown = runtime.settings.as_ref().is_some_and(|settings| {
                        settings.update(app, |_, window, _| raw_hwnd_impl(window)).ok().flatten()
                            .is_some_and(|hwnd| desktop_layer::win32::readback(hwnd, DesktopLayerMode::AboveIcons).visible)
                    });
                    let dock_shown = runtime.windows.values().any(|entry| {
                        entry.handle.update(app, |dock, _, _| {
                            (dock.is_mounted() && dock.has_native_drop_target(), dock.hwnd(), dock.visible_slots(), dock.backdrop_hwnd())
                        })
                            .is_ok_and(|(mounted, hwnd, slots, backdrop)| {
                                let state = desktop_layer::win32::readback(hwnd, DesktopLayerMode::AboveIcons);
                                let backdrop_visible = backdrop.is_some_and(|hwnd| {
                                    let base = desktop_layer::win32::readback(hwnd, DesktopLayerMode::AboveIcons);
                                    base.visible && base.dock_is_above_icons && base.parent == state.parent
                                });
                                mounted && state.visible && state.dock_is_above_icons && slots == [0] && backdrop_visible
                            })
                    });
                    let configured_style = runtime.store.borrow().snapshot().monitors[0].layout.dock_style.clone();
                    let shown_style = runtime.windows.values().next().and_then(|entry| entry.profile.layout.dock_style.clone());
                    (settings_shown, dock_shown, configured_style, shown_style)
                }).unwrap_or_default();
                let target = cx.update(|app| {
                    let (id, entry) = runtime.windows.iter().next()?;
                    let hwnd = entry.handle.update(app, |dock, _, _| dock.hwnd()).ok()?;
                    let rect = entry.target.rect;
                    Some(SummonTarget {
                        hwnd,
                        screen: ScreenBounds {
                            instance: id.clone(),
                            rect: (rect.left, rect.top, rect.right, rect.bottom),
                        },
                    })
                }).unwrap().expect("mounted Dock can be selected for summon");
                let previous_focus = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
                let action = runtime.summon.poll(true, std::slice::from_ref(&target));
                cx.update(|app| runtime.apply_summon(action, app)).unwrap();
                runtime.settle_summon(cx);
                let elevated = desktop_layer::win32::readback(target.hwnd, DesktopLayerMode::AboveIcons);
                let raised_backdrop = cx.update(|app| {
                    runtime.windows[&target.screen.instance].handle.update(app, |dock, _, _| dock.backdrop_hwnd())
                }).unwrap().unwrap();
                let backdrop_raised = raised_backdrop.is_some_and(|base| {
                    use windows::Win32::UI::WindowsAndMessaging::{GetWindow, GW_HWNDNEXT};
                    let own = astradock_gpui_prototype::windows::input_region::win32::hwnd_from_raw(target.hwnd);
                    let next = unsafe { GetWindow(own, GW_HWNDNEXT) }.ok().map(|hwnd| hwnd.0 as isize);
                    let state = desktop_layer::win32::readback(base, DesktopLayerMode::AboveIcons);
                    state.topmost && state.visible && state.parent == 0 && next == Some(base)
                });
                let focus_stayed = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } == previous_focus;
                let action = runtime.summon.poll(true, std::slice::from_ref(&target));
                cx.update(|app| runtime.apply_summon(action, app)).unwrap();
                runtime.settle_summon(cx);
                let restored = desktop_layer::win32::readback(target.hwnd, DesktopLayerMode::AboveIcons);
                let restored_backdrop = cx.update(|app| {
                    runtime.windows[&target.screen.instance].handle.update(app, |dock, _, _| dock.backdrop_hwnd())
                }).unwrap().unwrap();
                let backdrop_restored = restored_backdrop.is_some_and(|base| {
                    let state = desktop_layer::win32::readback(base, DesktopLayerMode::AboveIcons);
                    state.visible && state.dock_is_above_icons && !state.topmost && state.parent == restored.parent
                });
                let hover_cleared = cx.update(|app| {
                    let entry = &runtime.windows[&target.screen.instance];
                    entry.handle.update(app, |dock, _, context| {
                        dock.test_hover_clears_without_a_mouse_move(context)
                    }).unwrap_or(false)
                }).unwrap_or(false);
                let (initial_borders, widened_borders, expanded_borders, closed_cleanly, reused_zone) = cx.update(|app| {
                    let id = target.screen.instance.clone();
                    *runtime.reveal_preview.borrow_mut() = Some(id.clone());
                    runtime.update_reveal_overlay(app);
                    let initial = native_reveal_borders();
                    let reused_zone = runtime.windows[&id].handle.update(app, |dock, _, _| {
                        let (rebuilds, hits) = dock.reveal_zone_counts();
                        let before = dock.reveal_zone();
                        let equal = (0..16).all(|_| dock.reveal_zone() == before);
                        let (after_rebuilds, after_hits) = dock.reveal_zone_counts();
                        before.is_some() && equal && rebuilds == after_rebuilds && after_hits == hits + 17
                    }).unwrap();
                    let mut expand = |key: &str| {
                        let mut store = runtime.store.borrow_mut();
                        let baseline = store.snapshot().clone();
                        let mut next = (*baseline).clone();
                        next.profile_mut(&id).unwrap().params
                            .insert(key.into(), serde_json::json!(80));
                        store.apply_settings_edit(&baseline, &next).unwrap();
                        drop(store);
                        runtime.reconcile(app);
                        runtime.update_reveal_overlay(app);
                        native_reveal_borders()
                    };
                    let widened = expand("triggerPaddingX");
                    let expanded = expand("triggerPaddingY");
                    runtime.settings.unwrap().update(app, |_, window, _| window.remove_window()).unwrap();
                    runtime.update_reveal_overlay(app);
                    let cleared = runtime.reveal_preview.borrow().is_none() && native_reveal_borders().is_empty();
                    (initial, widened, expanded, cleared, reused_zone)
                }).unwrap();
                let reopened = cx.update(|app| {
                    runtime.open_settings(app);
                    runtime.update_reveal_overlay(app);
                    native_reveal_borders()
                }).unwrap();
                let border_thickness = |borders: &[(i32, i32, i32, i32)]| {
                    borders.len() == 4 && borders.iter().all(|&(l, t, r, b)| (r-l).min(b-t) == 2)
                };
                let dimensions = |borders: &[(i32, i32, i32, i32)]| {
                    let width = borders.iter().map(|rect| rect.2).max().unwrap_or(0)
                        - borders.iter().map(|rect| rect.0).min().unwrap_or(0);
                    let height = borders.iter().map(|rect| rect.3).max().unwrap_or(0)
                        - borders.iter().map(|rect| rect.1).min().unwrap_or(0);
                    (width, height)
                };
                let original_size = dimensions(&initial_borders);
                let widened_size = dimensions(&widened_borders);
                let expanded_size = dimensions(&expanded_borders);
                let reveal_preview = (
                    border_thickness(&initial_borders),
                    border_thickness(&widened_borders)
                        && widened_size.0 > original_size.0 && widened_size.1 == original_size.1,
                    border_thickness(&expanded_borders)
                        && expanded_size.0 == widened_size.0 && expanded_size.1 > widened_size.1,
                    closed_cleanly,
                    reopened.is_empty(),
                    reused_zone,
                );
                let visibility_switch = cx.update(|app| {
                    let id = &target.screen.instance;
                    {
                        let mut store = runtime.store.borrow_mut();
                        let baseline = store.snapshot().clone();
                        let mut next = (*baseline).clone();
                        next.profile_mut(id).unwrap().params.insert("enableDock".into(), false.into());
                        store.apply_settings_edit(&baseline, &next).unwrap();
                    }
                    runtime.step(app);
                    runtime.store.borrow().snapshot().profile(id).unwrap().enabled
                        && !runtime.windows.contains_key(id)
                }).unwrap_or(false);
                let _ = tx.send((
                    hover_cleared,
                    reveal_preview,
                    first,
                    elevated.topmost && elevated.visible && elevated.parent == 0 && backdrop_raised,
                    focus_stayed,
                    restored.visible && restored.dock_is_above_icons && !restored.topmost && backdrop_restored,
                    visibility_switch,
                ));
                let _ = cx.update(|app| {
                    runtime.shutdown(app);
                    app.quit();
                });
            }).detach();
        });
        assert_eq!(rx.try_recv().unwrap(), (
            true,
            (true, true, true, true, true, true),
            (true, true, Some("orbit".into()), Some("original".into())), true, true, true, true,
        ));
    }

    fn native_settings_window(
        handle: WindowHandle<Root>,
        cx: &mut gpui::AsyncApp,
    ) -> Result<(HWND, f32), String> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        handle.update(cx, |_, window, _| {
            let raw = HasWindowHandle::window_handle(window)
                .map_err(|error| error.to_string())?;
            let RawWindowHandle::Win32(raw) = raw.as_raw() else {
                return Err("settings window is not Win32".into());
            };
            Ok((HWND(raw.hwnd.get() as *mut core::ffi::c_void), window.scale_factor()))
        }).map_err(|error| error.to_string())?
    }

    async fn click_settings(
        handle: WindowHandle<Root>,
        cx: &mut gpui::AsyncApp,
        position: gpui::Point<gpui::Pixels>,
    ) -> Result<(), String> {
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::WindowsAndMessaging::{SendMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE},
        };
        let (hwnd, scale) = native_settings_window(handle, cx)?;
        let coordinate = |axis: gpui::Pixels| -> Result<u16, String> {
            i16::try_from((f32::from(axis) * scale).round() as i32)
                .map(|px| px as u16)
                .map_err(|error| error.to_string())
        };
        let coords = u32::from(coordinate(position.x)?) | u32::from(coordinate(position.y)?) << 16;
        let param = Some(LPARAM(coords as isize));
        unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), param) };
        Timer::after(std::time::Duration::from_millis(32)).await;
        unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), param) };
        Timer::after(std::time::Duration::from_millis(32)).await;
        unsafe { SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), param) };
        Timer::after(std::time::Duration::from_millis(90)).await;
        Ok(())
    }

    #[test]
    #[ignore = "opens isolated settings and Dock windows on the interactive Windows desktop"]
    fn windows_overview_enable_on_secondary_monitor_mounts_that_dock() {
        let displays = displays();
        let Some(primary) = displays.iter().find(|display| display.target.primary).cloned() else {
            return;
        };
        let Some(secondary) = displays.iter().find(|display| !display.target.primary).cloned() else {
            eprintln!("skip: needs two physical displays");
            return;
        };
        let primary_id = primary.identity.id.clone();
        let secondary_id = secondary.identity.id.clone();
        let secondary_rect = secondary.target.rect;
        let config_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().to_path_buf();
        let mut primary_profile = astradock_gpui_prototype::config::MonitorProfile {
            id: primary_id.clone(),
            enabled: true,
            slot_count: 12,
            ..Default::default()
        };
        primary_profile.params.insert("enableDock".into(), true.into());
        primary_profile.params.insert("autoHideDock".into(), false.into());
        let mut secondary_profile = astradock_gpui_prototype::config::MonitorProfile {
            id: secondary_id.clone(),
            enabled: false,
            slot_count: 12,
            ..Default::default()
        };
        // This is the state a legacy or half-enabled screen can have: the old
        // taskbar flag is off while the per-screen join flag is also off.
        secondary_profile.params.insert("enableDock".into(), false.into());
        secondary_profile.params.insert("autoHideDock".into(), false.into());
        astradock_gpui_prototype::config::save_to_dir(&config_path, &astradock_gpui_prototype::config::Settings {
            monitors: vec![primary_profile, secondary_profile],
            ..Default::default()
        }).unwrap();
        let (tx, rx) = mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            settings::view::init(cx);
            let _keeper = settings_window::keep_tray_alive(cx).unwrap();
            let mut runtime = Runtime::new(config_path.clone(), Activation::isolated().unwrap(), false);
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    for _ in 0..3 {
                        cx.update(|app| runtime.step(app)).map_err(|error| error.to_string())?;
                        Timer::after(std::time::Duration::from_millis(120)).await;
                    }
                    if cx.update(|app| runtime.windows.contains_key(&secondary_id)).map_err(|error| error.to_string())? {
                        return Err("secondary Dock mounted before the user enabled it".into());
                    }
                    cx.update(|app| runtime.open_settings(app)).map_err(|error| error.to_string())?;
                    Timer::after(std::time::Duration::from_millis(550)).await;
                    let handle = cx.update(|app| runtime.settings).map_err(|error| error.to_string())?
                        .ok_or("settings window missing")?;
                    handle.update(cx, |root, _, app| {
                        let view = root.view().clone().downcast::<settings::view::SettingsView>().unwrap();
                        view.update(app, |view, cx| {
                            view.navigate_page(settings::params::Page::Overview);
                            cx.notify();
                        });
                    }).map_err(|error| error.to_string())?;
                    Timer::after(std::time::Duration::from_millis(400)).await;
                    let point = handle.update(cx, |root, _, app| {
                        let view = root.view().clone().downcast::<settings::view::SettingsView>().unwrap();
                        view.update(app, |view, _| view.test_overview_toggle_center(&secondary_id))
                    }).map_err(|error| error.to_string())?
                        .ok_or("missing secondary overview toggle")?;
                    click_settings(handle, cx, point).await?;
                    Timer::after(std::time::Duration::from_millis(550)).await;
                    let saved = astradock_gpui_prototype::config::load_from_dir(&config_path).settings;
                    let profile = saved.profile(&secondary_id).ok_or("secondary profile missing")?;
                    if !profile.enabled {
                        return Err("secondary enabled flag was not persisted".into());
                    }
                    if !settings::params::effective_bool(&profile.params, "enableDock") {
                        return Err("secondary enableDock was not persisted".into());
                    }
                    cx.update(|app| runtime.step(app)).map_err(|error| error.to_string())?;
                    Timer::after(std::time::Duration::from_millis(450)).await;
                    cx.update(|app| runtime.step(app)).map_err(|error| error.to_string())?;
                    Timer::after(std::time::Duration::from_millis(200)).await;
                    let entry = cx.update(|app| {
                        runtime.windows.get(&secondary_id).map(|entry| {
                            (entry.handle.update(app, |dock, _, _| dock.hwnd()).ok(), entry.target.rect)
                        })
                    }).map_err(|error| error.to_string())?
                        .ok_or("secondary Dock window was not mounted")?;
                    let hwnd = entry.0.ok_or("secondary Dock hwnd missing")?;
                    if entry.1 != secondary_rect {
                        return Err(format!(
                            "Runtime placed the secondary Dock on {:?}, expected {:?}",
                            entry.1, secondary_rect
                        ));
                    }
                    let readback = desktop_layer::win32::readback(hwnd, DesktopLayerMode::AboveIcons);
                    if !readback.visible || readback.parent == 0 || readback.progman == 0 {
                        return Err(format!(
                            "secondary Dock HWND is not mounted on the desktop: {readback:?}"
                        ));
                    }
                    Ok(())
                }.await;
                let _ = tx.send(result);
                let _ = cx.update(|app| {
                    runtime.shutdown(app);
                    app.quit();
                });
            }).detach();
        });
        rx.try_recv().unwrap().unwrap();
    }

    #[test]
    #[ignore = "opens isolated settings and Dock windows on the interactive Windows desktop"]
    fn windows_behavior_enable_dock_on_secondary_monitor_joins_and_mounts() {
        let displays = displays();
        let Some(primary) = displays.iter().find(|display| display.target.primary).cloned() else {
            return;
        };
        let Some(secondary) = displays.iter().find(|display| !display.target.primary).cloned() else {
            eprintln!("skip: needs two physical displays");
            return;
        };
        let primary_id = primary.identity.id.clone();
        let secondary_id = secondary.identity.id.clone();
        let secondary_rect = secondary.target.rect;
        let config_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().to_path_buf();
        let mut primary_profile = astradock_gpui_prototype::config::MonitorProfile {
            id: primary_id,
            enabled: true,
            slot_count: 12,
            ..Default::default()
        };
        primary_profile.params.insert("enableDock".into(), true.into());
        primary_profile.params.insert("autoHideDock".into(), false.into());
        let mut secondary_profile = astradock_gpui_prototype::config::MonitorProfile {
            id: secondary_id.clone(),
            enabled: false,
            slot_count: 12,
            ..Default::default()
        };
        // The user's saved state: the legacy taskbar flag is on, but the screen
        // was never joined, so the Runtime mount set excludes it.
        secondary_profile.params.insert("enableDock".into(), true.into());
        secondary_profile.params.insert("autoHideDock".into(), false.into());
        astradock_gpui_prototype::config::save_to_dir(&config_path, &astradock_gpui_prototype::config::Settings {
            monitors: vec![primary_profile, secondary_profile],
            ..Default::default()
        }).unwrap();
        let (tx, rx) = mpsc::channel();
        Application::new().with_assets(gpui_component_assets::Assets).run(move |cx| {
            settings::view::init(cx);
            let _keeper = settings_window::keep_tray_alive(cx).unwrap();
            let mut runtime = Runtime::new(config_path.clone(), Activation::isolated().unwrap(), false);
            cx.spawn(async move |cx| {
                let result: Result<(), String> = async {
                    for _ in 0..3 {
                        cx.update(|app| runtime.step(app)).map_err(|error| error.to_string())?;
                        Timer::after(std::time::Duration::from_millis(120)).await;
                    }
                    if cx.update(|app| runtime.windows.contains_key(&secondary_id)).map_err(|error| error.to_string())? {
                        return Err("secondary Dock mounted before the user enabled it".into());
                    }
                    cx.update(|app| runtime.open_settings(app)).map_err(|error| error.to_string())?;
                    Timer::after(std::time::Duration::from_millis(550)).await;
                    let handle = cx.update(|app| runtime.settings).map_err(|error| error.to_string())?
                        .ok_or("settings window missing")?;
                    handle.update(cx, |root, window, app| {
                        let view = root.view().clone().downcast::<settings::view::SettingsView>().unwrap();
                        view.update(app, |view, cx| {
                            view.test_select_monitor(&secondary_id, window, cx);
                            view.navigate_page(settings::params::Page::Behavior);
                            cx.notify();
                        });
                    }).map_err(|error| error.to_string())?;
                    Timer::after(std::time::Duration::from_millis(400)).await;
                    handle.update(cx, |root, window, app| {
                        let view = root.view().clone().downcast::<settings::view::SettingsView>().unwrap();
                        view.update(app, |view, cx| {
                            view.test_apply_behavior_switch("enableDock", true, window, cx);
                        });
                    }).map_err(|error| error.to_string())?;
                    Timer::after(std::time::Duration::from_millis(450)).await;
                    let saved = astradock_gpui_prototype::config::load_from_dir(&config_path).settings;
                    let profile = saved.profile(&secondary_id).ok_or("secondary profile missing")?;
                    if !profile.enabled {
                        return Err("behavior switch did not join the secondary screen".into());
                    }
                    if !settings::params::effective_bool(&profile.params, "enableDock") {
                        return Err("behavior switch did not keep enableDock on".into());
                    }
                    cx.update(|app| runtime.step(app)).map_err(|error| error.to_string())?;
                    Timer::after(std::time::Duration::from_millis(450)).await;
                    cx.update(|app| runtime.step(app)).map_err(|error| error.to_string())?;
                    Timer::after(std::time::Duration::from_millis(200)).await;
                    let entry = cx.update(|app| {
                        runtime.windows.get(&secondary_id).map(|entry| {
                            (entry.handle.update(app, |dock, _, _| dock.hwnd()).ok(), entry.target.rect)
                        })
                    }).map_err(|error| error.to_string())?
                        .ok_or("secondary Dock window was not mounted")?;
                    let hwnd = entry.0.ok_or("secondary Dock hwnd missing")?;
                    if entry.1 != secondary_rect {
                        return Err(format!(
                            "Runtime placed the secondary Dock on {:?}, expected {:?}",
                            entry.1, secondary_rect
                        ));
                    }
                    let readback = desktop_layer::win32::readback(hwnd, DesktopLayerMode::AboveIcons);
                    if !readback.visible || readback.parent == 0 || readback.progman == 0 {
                        return Err(format!(
                            "secondary Dock HWND is not mounted on the desktop: {readback:?}"
                        ));
                    }
                    Ok(())
                }.await;
                let _ = tx.send(result);
                let _ = cx.update(|app| {
                    runtime.shutdown(app);
                    app.quit();
                });
            }).detach();
        });
        rx.try_recv().unwrap().unwrap();
    }
}
