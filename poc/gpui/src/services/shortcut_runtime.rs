//! Bridges schema-4 bindings and the native shortcut services.

use std::sync::Arc;

use crate::{config, shortcuts};
use shortcuts::{
    AppKind, ConfigLoader, EntryResolver, GroupLaunchCoordinator, LaunchBackend, LaunchOutcome,
    LaunchResult, PlanBinding, PlanMember, ShortcutEntry,
};

macro_rules! convert_target {
    ($source:path, $destination:path, $target:expr) => {{
        use $destination as Destination;
        use $source as Source;
        match $target {
            Source::Exe { target, args, cwd } => Destination::Exe { target, args, cwd },
            Source::Lnk {
                path,
                target,
                args,
                cwd,
                icon_location,
            } => Destination::Lnk {
                path,
                target,
                args,
                cwd,
                icon_location,
            },
            Source::AppsFolder { app_user_model_id } => {
                Destination::AppsFolder { app_user_model_id }
            }
            Source::Url { url } => Destination::Url { url },
            Source::Folder { path } => Destination::Folder { path },
        }
    }};
}

pub fn resolve_member(source: &str) -> Result<config::ProgramMember, String> {
    let entry = shortcuts::resolve(source)?;
    if !entry.target_exists {
        return Err("快捷方式指向的目标已不存在".into());
    }
    let resolved_target = entry
        .persistent_target()
        .map(|target| convert_target!(AppKind, config::AppKind, target));
    Ok(config::ProgramMember {
        member_id: config::synthetic_member_id(&entry.source),
        kind: entry.kind.kind_str().to_owned(),
        source: entry.source,
        name: entry.name,
        resolved_target,
        ..Default::default()
    })
}

pub fn plan_binding(binding: &config::SlotBinding) -> PlanBinding {
    PlanBinding {
        binding_id: binding.id.clone(),
        launch_all: binding.program_mode == Some(config::ProgramMode::Multiple),
        members: config::programs_of(binding)
            .into_iter()
            .map(|member| PlanMember {
                member_id: member.member_id,
                name: member.name,
                source: member.source,
                resolved_target: member
                    .resolved_target
                    .map(|target| convert_target!(config::AppKind, AppKind, target)),
            })
            .collect(),
    }
}

struct Snapshot(Arc<config::Settings>);

impl ConfigLoader for Snapshot {
    fn load_binding(&self, monitor_id: &str, binding_id: &str) -> Result<PlanBinding, String> {
        let binding = self
            .0
            .profile(monitor_id)
            .and_then(|profile| {
                profile
                    .shortcuts
                    .iter()
                    .find(|binding| binding.id == binding_id)
            })
            .ok_or_else(|| "该显示器的快捷方式绑定已不存在".to_owned())?;
        Ok(plan_binding(binding))
    }
}

struct NativeBackend;

impl EntryResolver for NativeBackend {
    fn resolve(&self, member: &PlanMember) -> Result<AppKind, String> {
        shortcuts::resolve(&member.source).map(|entry| entry.kind)
    }
}

impl LaunchBackend for NativeBackend {
    fn launch_source(&self, entry: &ShortcutEntry) -> LaunchOutcome {
        shortcuts::launch(entry)
    }

    fn launch_resolved(&self, entry: &ShortcutEntry) -> LaunchOutcome {
        shortcuts::launch_resolved(entry)
    }
}

pub struct ShortcutLauncher(GroupLaunchCoordinator<NativeBackend>);

impl Default for ShortcutLauncher {
    fn default() -> Self {
        Self(GroupLaunchCoordinator::new(NativeBackend))
    }
}

impl ShortcutLauncher {
    /// Call on a background thread. One coordinator owns in-flight launches across windows.
    pub fn launch(
        &self,
        settings: Arc<config::Settings>,
        monitor_id: &str,
        binding_id: &str,
    ) -> LaunchResult {
        shortcuts::execute_launch(
            &shortcuts::canonical_guard_instance(monitor_id),
            monitor_id,
            &Snapshot(settings),
            &NativeBackend,
            &self.0,
            binding_id,
        )
    }
}

/// Parsed off the UI thread. Only the live application store applies patches.
#[derive(Debug, Default)]
pub struct BackfillLog {
    pub patches: Vec<crate::app_state::backfill::TargetPatch>,
    pub failed: Vec<(String, String)>,
}

pub fn collect_legacy_targets(
    requests: impl IntoIterator<Item = crate::app_state::backfill::TargetRequest>,
    mut resolve: impl FnMut(&str) -> Result<config::ProgramMember, String>,
) -> BackfillLog {
    let mut log = BackfillLog::default();
    for request in requests {
        match resolve(&request.source).and_then(|member| {
            member
                .resolved_target
                .ok_or_else(|| "目标或启动元数据不完整".to_owned())
        }) {
            Ok(target) => log
                .patches
                .push(crate::app_state::backfill::TargetPatch { request, target }),
            Err(reason) => log
                .failed
                .push((request.binding_id, reason.chars().take(80).collect())),
        }
    }
    log
}

pub fn backfill_startup(settings: &config::Settings) -> Option<super::job::Job<BackfillLog>> {
    let requests = crate::app_state::backfill::pending_targets(settings);
    if requests.is_empty() {
        return None;
    }
    Some(super::job::Job::spawn(move |cancel, tx| {
        let pending = requests.into_iter().take_while(|_| !cancel.is_cancelled());
        let _ = tx.send(collect_legacy_targets(pending, resolve_member));
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use config::{MonitorProfile, ProgramMode, SlotBinding};

    #[test]
    fn legacy_binding_preserves_the_saved_windows_target() {
        let binding = SlotBinding {
            id: "legacy".to_owned(),
            name: "App".to_owned(),
            source: r"C:\Start\App.lnk".to_owned(),
            kind: "lnk".to_owned(),
            resolved_target: Some(config::AppKind::Lnk {
                path: r"C:\Start\App.lnk".into(),
                target: r"C:\Program Files\App\app.exe".into(),
                args: vec!["with spaces".into()],
                cwd: Some(r"C:\Program Files\App".into()),
                icon_location: Some((r"C:\Program Files\App\app.exe".into(), -3)),
            }),
            ..Default::default()
        };
        let mut settings = config::Settings::default();
        settings.monitors.push(MonitorProfile {
            id: "screen-a".into(),
            shortcuts: vec![binding],
            ..Default::default()
        });
        let source = Snapshot(Arc::new(settings));
        assert!(source.load_binding("screen-b", "legacy").is_err());
        let plan = source.load_binding("screen-a", "legacy").unwrap();
        assert!(!plan.launch_all);
        assert_eq!(plan.members.len(), 1);
        assert!(matches!(&plan.members[0].resolved_target,
            Some(AppKind::Lnk { args, icon_location: Some((_, -3)), .. }) if args == &["with spaces"]));
    }

    #[test]
    fn configured_multi_member_order_is_the_launch_order() {
        let binding = SlotBinding {
            id: "group".into(),
            program_mode: Some(ProgramMode::Multiple),
            programs: Some(
                ["second", "first"]
                    .map(|id| config::ProgramMember {
                        member_id: id.into(),
                        source: format!("C:\\{id}.exe"),
                        ..Default::default()
                    })
                    .to_vec(),
            ),
            ..Default::default()
        };
        let plan = plan_binding(&binding);
        assert!(plan.launch_all);
        assert_eq!(
            plan.members
                .into_iter()
                .map(|member| member.member_id)
                .collect::<Vec<_>>(),
            ["second", "first"]
        );
    }
}
