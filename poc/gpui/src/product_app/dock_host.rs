use std::path::Path;
use std::sync::{mpsc, Arc};

use astradock_gpui_prototype::{
    app_state::slot_ops,
    config::{self, Anchor, MonitorProfile},
    services::{
        click_sound,
        shortcut_runtime::{self, ShortcutLauncher},
    },
    settings::params::normalize_enable_shortcut_drop,
    styles::PRODUCT_DOCK_STYLE,
};

use super::settings_host::{enqueue_launch, Store};
use crate::dock_app::{AnchorRequest, DockHost, DropRequest, HostError, LaunchRequest, ReorderRequest};
use crate::log_line;

pub(super) struct ProfileHost {
    pub actions: std::rc::Rc<DockActions>,
    pub monitor_id: String,
    pub instance: String,
}

impl ProfileHost {
    fn check(&self, instance: &str) -> Result<(), HostError> {
        if instance == self.instance { Ok(()) } else { Err(HostError("Dock 实例已变化".into())) }
    }
}

impl DockHost for ProfileHost {
    fn empty_click(&self, instance: &str, slot_id: &str) {
        if self.check(instance).is_ok() {
            if let Some(slot) = config::slot_index_of_id(slot_id) {
                let empty = self.actions.store.borrow().snapshot().profile(&self.monitor_id)
                    .is_some_and(|profile| profile.shortcuts.iter().all(|binding| {
                        binding.slot != slot || binding.source.trim().is_empty()
                    }));
                if empty { let _ = self.actions.click(&self.monitor_id, slot); }
            }
        }
    }

    fn launch(&self, request: &LaunchRequest) -> Result<(), HostError> {
        self.check(&request.instance)?;
        let slot = config::slot_index_of_id(&request.slot_id)
            .ok_or_else(|| HostError("无效槽位".into()))?;
        let current = self.actions.store.borrow().snapshot().profile(&self.monitor_id)
            .and_then(|profile| profile.shortcuts.iter().find(|binding| binding.slot == slot))
            .is_some_and(|binding| binding.id == request.binding_id && !binding.source.trim().is_empty());
        if !current { return Err(HostError("快捷方式已变化".into())); }
        self.actions.click(&self.monitor_id, slot).map_err(HostError)
    }

    fn reorder(&self, request: &ReorderRequest) -> Result<(), HostError> {
        self.check(&request.instance)?;
        self.actions.reorder(&self.monitor_id, &request.order).map_err(HostError)
    }

    fn move_anchor(&self, request: &AnchorRequest) -> Result<(), HostError> {
        self.check(&request.instance)?;
        self.actions.move_dock(&self.monitor_id, Anchor { x: request.norm_x, y: request.norm_y }).map_err(HostError)
    }

    fn drop_paths(&self, request: &DropRequest) -> Result<(), HostError> {
        self.check(&request.instance)?;
        let [path] = request.paths.as_slice() else {
            return Err(HostError("只接受一个文件或文件夹".into()));
        };
        let slot = config::slot_index_of_id(&request.slot_id)
            .ok_or_else(|| HostError("无效槽位".into()))?;
        self.actions.drop_shortcut(&self.monitor_id, slot, Path::new(path)).map_err(HostError)
    }
}

pub(super) struct DockActions {
    pub store: Store,
    pub launcher: Arc<ShortcutLauncher>,
    pub clicks: mpsc::Sender<String>,
}

pub(super) fn dock_enabled(profile: &MonitorProfile) -> bool {
    profile.enabled && astradock_gpui_prototype::settings::params::effective_bool(&profile.params, "enableDock")
}

impl DockActions {
    pub fn click(&self, monitor_id: &str, slot: u32) -> Result<(), String> {
        let snapshot = self.store.borrow().snapshot().clone();
        let profile = snapshot
            .profile(monitor_id)
            .filter(|profile| dock_enabled(profile))
            .ok_or_else(|| "Dock 所属屏已停用".to_owned())?;
        if !slot_is_displayed(profile, slot) {
            return Err("槽位已不可用".into());
        }
        if let Some(sound) = profile
            .sound
            .as_ref()
            .filter(|sound| sound.enabled && sound.volume > 0.)
        {
            let sound = sound.clone();
            let _ = std::thread::Builder::new()
                .name("astradock-click-sound".into())
                .spawn(move || {
                    if let Err(error) = click_sound::play(&sound, false) {
                        log_line(&error);
                    }
                });
        }
        self.clicks
            .send(monitor_id.to_owned())
            .map_err(|error| error.to_string())?;
        if let Some(binding) = profile
            .shortcuts
            .iter()
            .find(|binding| binding.slot == slot && !binding.source.trim().is_empty())
        {
            let id = binding.id.clone();
            enqueue_launch(self.launcher.clone(), snapshot, monitor_id.to_owned(), id)?;
        }
        Ok(())
    }

    pub fn drop_shortcut(&self, monitor_id: &str, slot: u32, path: &Path) -> Result<(), String> {
        {
            let state = self.store.borrow();
            let profile = state
                .snapshot()
                .profile(monitor_id)
                .ok_or("目标显示器已不可用")?;
            ensure_drop_slot(profile, slot)?;
        }
        if !astradock_gpui_prototype::windows::product_drop::is_supported_source(path) {
            return Err("只接受一个 .lnk、.url、.exe 文件或文件夹".into());
        }
        let source = path.to_str().ok_or("文件路径无法表示为文本")?;
        let member = shortcut_runtime::resolve_member(source)?;
        self.change(monitor_id, move |profile| {
            ensure_drop_slot(profile, slot)?;
            profile.shortcuts.retain(|binding| binding.slot != slot || !binding.source.trim().is_empty());
            slot_ops::add_binding(
                profile,
                slot,
                member.name,
                member.source,
                member.kind,
                member.resolved_target,
            )
        })
    }

    pub fn reorder(&self, monitor_id: &str, order: &[String]) -> Result<(), String> {
        self.change(monitor_id, |profile| {
            slot_ops::reorder_slots(profile, order)
        })
    }

    pub fn move_dock(&self, monitor_id: &str, anchor: Anchor) -> Result<(), String> {
        self.change(monitor_id, |profile| {
            match PRODUCT_DOCK_STYLE {
                "orbit" => profile.layout.cluster_anchor = Some(anchor.clamped()),
                "eightway" => return Err("壁纸八向样式的位置固定在当前屏幕中心".into()),
                _ => profile.set_standard_anchor(anchor),
            }
            Ok(())
        })
    }

    fn change(
        &self,
        monitor_id: &str,
        change: impl FnOnce(&mut MonitorProfile) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut state = self.store.borrow_mut();
        let baseline = state.snapshot().clone();
        let mut candidate = (*baseline).clone();
        let profile = candidate
            .profile_mut(monitor_id)
            .filter(|profile| profile.enabled)
            .ok_or_else(|| "Dock 所属屏已停用".to_owned())?;
        change(profile)?;
        state
            .apply_settings_edit(&baseline, &candidate)
            .map(|_| ())
            .map_err(|error| error.message)
    }
}

fn slot_is_displayed(profile: &MonitorProfile, slot: u32) -> bool {
    let capacity = match PRODUCT_DOCK_STYLE {
        "orbit" => 7,
        "eightway" => 8,
        _ => profile.slot_count,
    };
    slot < profile.slot_count
        && slot_ops::normalized_display_order(profile)
            .iter()
            .take(capacity as usize)
            .any(|id| config::slot_index_of_id(id) == Some(slot))
}

fn ensure_drop_slot(profile: &MonitorProfile, slot: u32) -> Result<(), String> {
    if !dock_enabled(profile) || !normalize_enable_shortcut_drop(profile.params.get("enableShortcutDrop"))
    {
        return Err("该屏已关闭 Dock 或快捷方式拖入".into());
    }
    if !slot_is_displayed(profile, slot)
        || profile.shortcuts.iter().any(|binding| binding.slot == slot && !binding.source.trim().is_empty())
    {
        return Err("只能拖入当前可见的空槽".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use astradock_gpui_prototype::{app_state::AppState, config::Settings};

    use super::*;
    fn test_actions(dir: &std::path::Path, id: &str, enabled: bool, drop: bool) -> DockActions {
        let mut profile = MonitorProfile { id: id.into(), enabled, slot_count: 12, ..Default::default() };
        profile.params.insert("enableShortcutDrop".into(), serde_json::Value::Bool(drop));
        config::save_to_dir(dir, &config::Settings { monitors: vec![profile], ..Default::default() }).unwrap();
        let (clicks, _) = mpsc::channel();
        DockActions {
            store: Rc::new(RefCell::new(AppState::open(dir, Some(id.into())))),
            launcher: Arc::new(ShortcutLauncher::default()),
            clicks,
        }
    }

    #[test]
    fn drop_rejects_disabled_profile_and_disabled_toggle() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("demo.lnk");
        std::fs::write(&source, "x").unwrap();
        let off = test_actions(dir.path(), "off", true, false);
        assert!(off.drop_shortcut("off", 0, &source).is_err());
        let disabled = test_actions(dir.path(), "disabled", false, true);
        assert!(disabled.drop_shortcut("disabled", 0, &source).is_err());
    }


    #[test]
    fn ensure_drop_slot_enforces_visibility_and_toggle() {
        let mut profile = MonitorProfile { id: "screen".into(), enabled: true, slot_count: 2, ..Default::default() };
        profile.params.insert("enableShortcutDrop".into(), serde_json::Value::Bool(true));
        assert!(ensure_drop_slot(&profile, 0).is_ok());
        profile.shortcuts.push(astradock_gpui_prototype::config::SlotBinding { slot: 0, name: "A".into(), source: "C:/A.exe".into(), ..Default::default() });
        assert!(ensure_drop_slot(&profile, 0).is_err(), "已绑定槽必须拒绝");
        assert!(ensure_drop_slot(&profile, 5).is_err(), "不可见/越界槽必须拒绝");
        profile.params.insert("enableShortcutDrop".into(), serde_json::Value::Bool(false));
        assert!(ensure_drop_slot(&profile, 1).is_err(), "关闭开关必须拒绝");
    }


    #[test]
    fn standard_dock_actions_use_all_slots_and_preserve_the_saved_style() {
        let directory = tempfile::tempdir().unwrap();
        for (index, saved_style) in ["orbit", "eightway"].into_iter().enumerate() {
            let config_dir = directory.path().join(index.to_string());
            std::fs::create_dir(&config_dir).unwrap();
            let id = "screen";
            let mut profile = MonitorProfile {
                id: id.into(), enabled: true, slot_count: 12, ..Default::default()
            };
            profile.layout.dock_style = Some(saved_style.into());
            let cluster_anchor = Anchor { x: 0.2, y: 0.3 };
            profile.layout.cluster_anchor = Some(cluster_anchor);
            config::save_to_dir(&config_dir, &Settings {
                monitors: vec![profile], ..Default::default()
            }).unwrap();
            let (clicks, received) = mpsc::channel();
            let actions = DockActions {
                store: Rc::new(RefCell::new(AppState::open(&config_dir, Some(id.into())))),
                launcher: Arc::new(ShortcutLauncher::default()),
                clicks,
            };
            let source = config_dir.join("快捷 测试.url");
            std::fs::write(&source, "[InternetShortcut]\r\nURL=https://example.com/\r\n").unwrap();
            actions.click(id, 11).unwrap();
            assert_eq!(received.try_recv().unwrap(), id);
            actions.drop_shortcut(id, 11, &source).unwrap();
            assert!(actions.drop_shortcut(id, 11, &source).is_err());
            assert!(actions.drop_shortcut(id, 12, &source).is_err());
            let anchor = Anchor { x: 0.4, y: 0.6 };
            actions.move_dock(id, anchor).unwrap();
            let outcome = config::load_from_dir(&config_dir);
            let written = outcome.settings.profile(id).unwrap();
            assert_eq!(written.layout.dock_style.as_deref(), Some(saved_style));
            assert_eq!(written.layout.anchor, anchor);
            assert_eq!(written.params.get("defaultPositionX").and_then(serde_json::Value::as_f64), Some(40.));
            assert_eq!(written.params.get("defaultPositionY").and_then(serde_json::Value::as_f64), Some(40.));
            assert_eq!(written.layout.cluster_anchor, Some(cluster_anchor));
            assert_eq!(written.shortcuts.len(), 1);
            assert_eq!(written.shortcuts[0].slot, 11);
            assert_eq!(written.shortcuts[0].source, source.to_str().unwrap());
            assert!(source.is_file());
            actions.change(id, |profile| {
                profile.params.insert("enableDock".into(), false.into());
                Ok(())
            }).unwrap();
            assert!(actions.click(id, 11).is_err());
            assert!(actions.drop_shortcut(id, 10, &source).is_err());
        }
    }
}
