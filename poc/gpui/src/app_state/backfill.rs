//! Applies resolved shortcut targets to bindings that still match their sources.

use crate::config::{self, AppKind, Settings};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetRequest {
    pub monitor_id: String,
    pub binding_id: String,
    pub member_id: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TargetPatch {
    pub request: TargetRequest,
    pub target: AppKind,
}

pub fn pending_targets(settings: &Settings) -> Vec<TargetRequest> {
    let mut requests = Vec::new();
    for monitor in &settings.monitors {
        for binding in &monitor.shortcuts {
            for (index, member) in config::programs_of(binding).into_iter().enumerate() {
                if member.source.trim().is_empty()
                    || member.resolved_target.is_some()
                    || (index == 0 && binding.resolved_target.is_some())
                {
                    continue;
                }
                requests.push(TargetRequest {
                    monitor_id: monitor.id.clone(),
                    binding_id: binding.id.clone(),
                    member_id: member.member_id,
                    source: member.source,
                });
            }
        }
    }
    requests
}

pub fn apply_patches(current: &Settings, patches: &[TargetPatch]) -> (Settings, usize) {
    let mut candidate = current.clone();
    let mut changed = 0;
    for TargetPatch { request, target } in patches {
        let Some(binding) = candidate
            .profile_mut(&request.monitor_id)
            .and_then(|profile| {
                profile
                    .shortcuts
                    .iter_mut()
                    .find(|binding| binding.id == request.binding_id)
            })
        else {
            continue;
        };
        let mut members = config::programs_of(binding);
        let Some((index, member)) = members.iter_mut().enumerate().find(|(_, member)| {
            member.member_id == request.member_id && member.source == request.source
        }) else {
            continue;
        };
        if member.resolved_target.is_some() || (index == 0 && binding.resolved_target.is_some()) {
            continue;
        }
        member.resolved_target = Some(target.clone());
        if index == 0 {
            binding.resolved_target = Some(target.clone());
        }
        binding.programs = Some(members);
        changed += 1;
    }
    (candidate, changed)
}
