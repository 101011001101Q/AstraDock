//! 隔离夹具：设置窗口在没有主控配置服务时只能读写这里。
//!
//! ## 为什么需要它
//!
//! 设置窗口在接线完成前不能碰真实 settings.json（本批次硬约束）。夹具把
//! 「一份合法 schema 4 配置 + 一个目录 + 一个假 Host」装在一起，让界面的
//! 编辑、保存、错误回执能在真实文件读写路径上被验证 —— 而不是只测内存。
//!
//! 夹具目录由 **调用方传入**（测试用 tempdir，预览用显式副本目录）；
//! 本模块不解析 %APPDATA%、不读环境变量、不默认写仓库里的任何文件。

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::config::{
    normalize_settings, save_to_dir, LoadOutcome, MonitorProfile, ProgramMember, ProgramMode,
    Settings, SlotAppearance, SlotBinding, SCHEMA_VERSION,
};

use super::model::{
    AutostartState, ConfigSource, HotkeyState, IconHandle, IconScope, PreviewSnapshot, SettingsHost,
};
use super::shortcuts::Hotkey;

/// 一份可用于设置页验证的 schema 4 夹具配置。
///
/// 三块屏（主屏启用、副屏启用、一块断开屏保留）、一个 3 成员多程序组、
/// 一条文字外观、一个只在副屏存在的绑定 —— 覆盖「切屏不能串草稿」「组内成员
/// 编辑」「文字/图片互斥」三类回归点。绑定只用系统自带目标与占位 URL，
/// 不含任何真实用户程序路径。
pub fn fixture_settings() -> Settings {
    let mut primary = MonitorProfile {
        id: "MON-A".to_string(),
        enabled: true,
        slot_count: 12,
        ..Default::default()
    };
    primary.params.insert("baseSize".into(), json!(0.62));
    primary.params.insert("hoverSmoothness".into(), json!(42));
    primary.shortcuts.push(SlotBinding {
        id: "b-notepad".to_string(),
        slot: 0,
        name: "记事本".to_string(),
        source: "C:\\Windows\\System32\\notepad.exe".to_string(),
        kind: "exe".to_string(),
        program_mode: Some(ProgramMode::Multiple),
        programs: Some(vec![
            ProgramMember {
                member_id: "m-notepad".to_string(),
                name: "记事本".to_string(),
                source: "C:\\Windows\\System32\\notepad.exe".to_string(),
                kind: "exe".to_string(),
                resolved_target: None,
                unknown: Default::default(),
            },
            ProgramMember {
                member_id: "m-calc".to_string(),
                name: "计算器".to_string(),
                source: "C:\\Windows\\System32\\calc.exe".to_string(),
                kind: "exe".to_string(),
                resolved_target: None,
                unknown: Default::default(),
            },
            ProgramMember {
                member_id: "m-paint".to_string(),
                name: "画图".to_string(),
                source: "C:\\Windows\\System32\\mspaint.exe".to_string(),
                kind: "exe".to_string(),
                resolved_target: None,
                unknown: Default::default(),
            },
        ]),
        ..Default::default()
    });
    primary.shortcuts.push(SlotBinding {
        id: "b-url".to_string(),
        slot: 1,
        name: "示例站点".to_string(),
        source: "https://example.com/".to_string(),
        kind: "url".to_string(),
        ..Default::default()
    });
    primary.slot_appearance.insert(
        "i2".to_string(),
        SlotAppearance {
            kind: "text".to_string(),
            text: "网页".to_string(),
            foreground: "#FFFFFFFF".to_string(),
            background: "#333333FF".to_string(),
            unknown: Default::default(),
        },
    );

    let mut secondary = MonitorProfile {
        id: "MON-B".to_string(),
        enabled: true,
        slot_count: 12,
        ..Default::default()
    };
    secondary.shortcuts.push(SlotBinding {
        id: "b-b".to_string(),
        slot: 5,
        name: "副屏绑定".to_string(),
        source: "https://example.org/".to_string(),
        kind: "url".to_string(),
        ..Default::default()
    });

    let mut offline = MonitorProfile {
        id: "MON-OFF".to_string(),
        enabled: false,
        slot_count: 12,
        ..Default::default()
    };
    offline.shortcuts.push(SlotBinding {
        id: "b-off".to_string(),
        slot: 0,
        name: "断开屏绑定".to_string(),
        source: "C:\\Windows\\System32\\notepad.exe".to_string(),
        kind: "exe".to_string(),
        ..Default::default()
    });

    let mut settings = Settings {
        schema_version: SCHEMA_VERSION,
        monitors: vec![primary, secondary, offline],
        quick_summon: None,
        unknown: Default::default(),
    };
    normalize_settings(&mut settings);
    settings
}

/// 把夹具配置落到调用方给的目录里（只写 settings.json 与 config 层自己的备份）。
pub fn materialize_fixture(dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("创建夹具目录 {} 失败：{e}", dir.display()))?;
    let settings = fixture_settings();
    save_to_dir(dir, &settings)?;
    Ok(dir.join("settings.json"))
}

/// 夹具配置来源：只读写给定目录。
#[derive(Debug, Clone)]
pub struct FixtureConfigSource {
    pub dir: PathBuf,
    pub label: String,
}

impl FixtureConfigSource {
    pub fn new(dir: impl Into<PathBuf>, label: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            label: label.into(),
        }
    }
}

impl ConfigSource for FixtureConfigSource {
    fn load(&self) -> LoadOutcome {
        crate::config::io::load_from_dir(&self.dir)
    }

    fn save(&self, settings: &Settings) -> Result<(), String> {
        save_to_dir(&self.dir, settings)
    }

    fn location(&self) -> String {
        format!("fixture:{} ({})", self.label, self.dir.display())
    }
}

/// 记录「被请求过什么」的假 Host：任何副作用都不会真的发生。
///
/// 设置窗口对平台的每一次请求都会落在 calls 里，测试据此断言
/// 「界面只发出请求、不直接执行」。
#[derive(Debug, Default)]
pub struct RecordingHost {
    pub calls: Vec<String>,
    /// 可以请求失败的开关：方法名 → 错误文本。
    pub failures: std::collections::BTreeMap<String, String>,
    pub icon_result: Option<String>,
    /// 假浏览入口返回的路径（None = 用户取消或宿主未提供）。
    pub shortcut_pick: Option<String>,
    pub folder_pick: Option<String>,
    /// 假导入文件选择返回的路径（None = 用户取消）。
    pub import_pick: Option<std::path::PathBuf>,
    /// 假导出文件选择返回的路径。
    pub export_pick: Option<std::path::PathBuf>,
}

impl RecordingHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fail(&mut self, method: &str, message: &str) {
        self.failures
            .insert(method.to_string(), message.to_string());
    }

    pub fn called(&self, prefix: &str) -> bool {
        self.calls.iter().any(|c| c.starts_with(prefix))
    }

    fn record(&mut self, call: String) {
        self.calls.push(call);
    }

    fn maybe_fail(&mut self, method: &str) -> Result<(), String> {
        match self.failures.get(method) {
            Some(message) => Err(message.clone()),
            None => Ok(()),
        }
    }
}

impl SettingsHost for RecordingHost {
    fn resolve_shortcut(&mut self, source: &str) -> Result<ProgramMember, String> {
        self.record(format!("resolve_shortcut:{source}"));
        self.maybe_fail("resolve_shortcut")?;
        Ok(ProgramMember {
            member_id: crate::config::synthetic_member_id(source),
            name: Path::new(source)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(source)
                .to_string(),
            source: source.to_string(),
            kind: "exe".to_string(),
            resolved_target: None,
            unknown: Default::default(),
        })
    }

    fn request_launch(&mut self, binding_id: &str) -> Result<(), String> {
        self.record(format!("request_launch:{binding_id}"));
        self.maybe_fail("request_launch")
    }

    fn reveal_in_explorer(&mut self, binding_id: &str) -> Result<(), String> {
        self.record(format!("reveal_in_explorer:{binding_id}"));
        self.maybe_fail("reveal_in_explorer")
    }

    fn request_icon(&mut self, binding_id: &str, scope: IconScope) -> Result<IconHandle, String> {
        self.record(format!("request_icon:{binding_id}:{scope:?}"));
        self.maybe_fail("request_icon")?;
        Ok(match &self.icon_result {
            Some(handle) => IconHandle(handle.clone()),
            None => IconHandle(format!("fixture-icon:{binding_id}")),
        })
    }

    fn pick_icon_file(&mut self) -> Result<Option<PathBuf>, String> {
        self.record("pick_icon_file".to_string());
        self.maybe_fail("pick_icon_file")?;
        Ok(None)
    }

    fn autostart_state(&mut self) -> Result<AutostartState, String> {
        self.maybe_fail("autostart_state")?;
        Ok(AutostartState::Disabled)
    }

    fn set_autostart(&mut self, enabled: bool) -> Result<AutostartState, String> {
        self.record(format!("set_autostart:{enabled}"));
        self.maybe_fail("set_autostart")?;
        Ok(if enabled {
            AutostartState::Enabled {
                target: "fixture://AstraDock.exe".to_string(),
            }
        } else {
            AutostartState::Disabled
        })
    }

    fn hotkey_state(&mut self) -> HotkeyState {
        HotkeyState::Unregistered
    }

    fn request_hotkey(&mut self, hotkey: Option<&Hotkey>) -> Result<HotkeyState, String> {
        let label = hotkey
            .map(|h| h.canonical())
            .unwrap_or_else(|| "<none>".to_string());
        self.record(format!("request_hotkey:{label}"));
        self.maybe_fail("request_hotkey")?;
        Ok(match hotkey {
            Some(hotkey) => HotkeyState::Registered {
                hotkey: hotkey.canonical(),
            },
            None => HotkeyState::Unregistered,
        })
    }

    fn pick_shortcut_file(&mut self) -> Result<Option<String>, String> {
        self.record("pick_shortcut_file".to_string());
        self.maybe_fail("pick_shortcut_file")?;
        Ok(self.shortcut_pick.clone())
    }

    fn pick_shortcut_folder(&mut self) -> Result<Option<String>, String> {
        self.record("pick_shortcut_folder".to_string());
        self.maybe_fail("pick_shortcut_folder")?;
        Ok(self.folder_pick.clone())
    }

    fn pick_import_file(&mut self) -> Result<Option<PathBuf>, String> {
        self.record("pick_import_file".to_string());
        self.maybe_fail("pick_import_file")?;
        Ok(self.import_pick.clone())
    }

    fn pick_export_file(&mut self, suggested: &str) -> Result<Option<PathBuf>, String> {
        self.record(format!("pick_export_file:{suggested}"));
        self.maybe_fail("pick_export_file")?;
        Ok(self.export_pick.clone())
    }

    fn preview_snapshot(&mut self, snapshot: &PreviewSnapshot) -> Result<(), String> {
        self.record(format!(
            "preview_snapshot:{}:{}:{}",
            snapshot.monitor_id,
            snapshot.dock_style,
            snapshot.slots.len()
        ));
        self.maybe_fail("preview_snapshot")
    }
}
