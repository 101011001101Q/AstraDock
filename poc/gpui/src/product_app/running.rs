//! Turns only open, predictably visible Dock slots into process-status demands.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use astradock_gpui_prototype::{
    config::{self, MonitorProfile, ProgramMember},
    services::{
        process_snapshot::SystemClock,
        process_snapshot_win32::Win32ProcessBackend,
        running_status::{
            DemandKey, GroupDemand, MemberDemand, RunningStatus, RunningStatusSampler,
            SamplerCommand, SamplerEvent, StatusSnapshot, TargetSpec, UnsupportedTarget,
        },
    },
};

const POLL_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct RunningSampler {
    sampler: RunningStatusSampler,
    demands: Vec<GroupDemand>,
    results: BTreeMap<DemandKey, StatusSnapshot>,
    next_poll: Option<Instant>,
}

impl RunningSampler {
    pub fn new() -> Self {
        Self {
            sampler: RunningStatusSampler::start(Win32ProcessBackend::new(), SystemClock),
            demands: Vec::new(),
            results: BTreeMap::new(),
            next_poll: None,
        }
    }

    pub fn update(&mut self, demands: Vec<GroupDemand>) {
        let now = Instant::now();
        if demands != self.demands {
            self.results.retain(|(monitor, binding), status| {
                let unchanged = |demand: &&GroupDemand| {
                    &demand.monitor_id == monitor
                        && &demand.binding_id == binding
                        && demand.generation == status.generation
                };
                demands.iter().find(unchanged) == self.demands.iter().find(unchanged)
                    && demands.iter().any(|demand| unchanged(&demand))
            });
            self.next_poll = (!demands.is_empty()).then_some(now);
            self.sampler.send(SamplerCommand::Update(demands.clone()));
            self.demands = demands;
        }
        while let Some(event) = self.sampler.try_recv() {
            if let SamplerEvent::Polled { statuses, .. } = event {
                self.results = statuses
                    .into_iter()
                    .filter(|((monitor, binding), status)| {
                        self.demands.iter().any(|demand| {
                            &demand.monitor_id == monitor
                                && &demand.binding_id == binding
                                && demand.generation == status.generation
                        })
                    })
                    .collect();
            }
        }
        if self.next_poll.is_some_and(|deadline| now >= deadline) {
            self.sampler.send(SamplerCommand::Poll);
            self.next_poll = Some(now + POLL_INTERVAL);
        }
    }

    pub fn running_on(&self, monitor_id: &str) -> BTreeSet<String> {
        self.results
            .iter()
            .filter_map(|((monitor, binding), snapshot)| {
                (monitor == monitor_id && snapshot.status == RunningStatus::Running)
                    .then(|| binding.clone())
            })
            .collect()
    }

    pub fn shutdown(&mut self) {
        self.sampler.shutdown();
    }
}

pub(super) fn demands(
    profile: &MonitorProfile,
    visible_slots: impl IntoIterator<Item = u32>,
    generation: u64,
) -> Vec<GroupDemand> {
    if !profile.running_indicator_enabled || !profile.enabled {
        return Vec::new();
    }
    visible_slots
        .into_iter()
        .filter_map(|slot| {
            profile
                .shortcuts
                .iter()
                .find(|binding| binding.slot == slot)
        })
        .map(|binding| GroupDemand {
            monitor_id: profile.id.clone(),
            binding_id: binding.id.clone(),
            generation,
            enabled: true,
            visible: true,
            members: config::programs_of(binding)
                .into_iter()
                .map(|member| MemberDemand {
                    target: demand_target(&member),
                    member_id: member.member_id,
                })
                .collect(),
        })
        .collect()
}

fn demand_target(member: &ProgramMember) -> TargetSpec {
    use config::AppKind;
    let target = match &member.resolved_target {
        Some(AppKind::Exe { target, .. } | AppKind::Lnk { target, .. }) => {
            return TargetSpec::Executable {
                image_path: target.to_string_lossy().into_owned(),
            };
        }
        Some(AppKind::Url { .. }) => UnsupportedTarget::Url,
        Some(AppKind::Folder { .. }) => UnsupportedTarget::Folder,
        Some(AppKind::AppsFolder { .. }) => UnsupportedTarget::Uwp,
        None => match member.kind.as_str() {
            "exe" => {
                return TargetSpec::Executable {
                    image_path: member.source.clone(),
                }
            }
            "url" => UnsupportedTarget::Url,
            "folder" => UnsupportedTarget::Folder,
            "appsFolder" => UnsupportedTarget::Uwp,
            _ => UnsupportedTarget::Unresolved,
        },
    };
    TargetSpec::Unsupported { kind: target }
}
