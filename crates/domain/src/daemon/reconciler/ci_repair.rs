use std::collections::BTreeSet;

use crate::daemon::effect::{Intent, MessagePurpose};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::daemon::{WaitReason, select_ci_repairs};
use crate::ports::{HeadCi, OpenPrCiStatus, RepoId};

use super::Reconciler;

/// Reconciles open pull requests whose head CI failure has outlived the grace period.
#[derive(Debug, Clone, Copy, Default)]
pub struct CiRepair;

impl Reconciler for CiRepair {
    fn name(&self) -> &'static str {
        "CI repair"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let busy = world.busy_branches();
        let repairs: Vec<_> = world
            .snapshot
            .projects
            .iter()
            .flat_map(|project| {
                select_ci_repairs(
                    &failed_prs(world, project),
                    &busy,
                    project.ci.repair_delay_minutes,
                    project.ci.max_repair_attempts,
                    world.snapshot.now_epoch_secs,
                )
            })
            .collect();
        let mut ready_messages = Vec::new();
        let mut cold_launches = Vec::new();
        let mut intents = Vec::new();
        for candidate in repairs {
            match world.fingerprinted_agent(&candidate.fingerprint) {
                ImplementingAgent::Ready(terminal) => ready_messages.push((candidate, terminal)),
                ImplementingAgent::Absent => cold_launches.push(candidate),
                ImplementingAgent::Errored(terminal) => {
                    let work = MessagePurpose::CiRepair(Box::new(candidate.clone())).describe();
                    let reason = WaitReason::AgentErrored { terminal: terminal.address.clone() };
                    intents.push(Intent::launch_waiting(candidate.repo, work, reason));
                }
                ImplementingAgent::Busy => {}
            }
        }

        let mut slots = Slots::from_world(world);
        let mut messaged_terminals = BTreeSet::new();
        let mut claimed_branches = BTreeSet::new();

        for (candidate, terminal) in ready_messages {
            if !messaged_terminals.insert(terminal.address.as_str())
                || !claimed_branches.insert((candidate.repo.clone(), candidate.head_ref.clone()))
            {
                continue;
            }
            intents.push(match slots.grant(world, terminal) {
                Ok(()) => Intent::message_ci_repair(candidate, terminal.address.clone()),
                Err(reason) => {
                    let repo = candidate.repo.clone();
                    let purpose = MessagePurpose::CiRepair(Box::new(candidate));
                    Intent::hold_message(repo, &terminal.address, &purpose, &reason)
                }
            });
        }

        for candidate in cold_launches {
            if !claimed_branches.insert((candidate.repo.clone(), candidate.head_ref.clone())) {
                continue;
            }
            let checkout = match world.launch_checkout(&candidate.repo, &candidate.fingerprint, &candidate.head_ref) {
                Ok(checkout) => checkout.map(|c| c.path.clone()),
                Err(reason) => {
                    let work = MessagePurpose::CiRepair(Box::new(candidate.clone())).describe();
                    intents.push(Intent::launch_waiting(candidate.repo, work, reason));
                    continue;
                }
            };
            let entry = match slots.take(world, Role::Implementation, &candidate.repo) {
                Ok(entry) => entry,
                Err(reason) => {
                    let work = MessagePurpose::CiRepair(Box::new(candidate.clone())).describe();
                    intents.push(Intent::launch_waiting(candidate.repo, work, reason));
                    continue;
                }
            };
            intents.push(Intent::repair_ci(candidate, checkout, entry));
        }
        intents
    }
}

fn failed_prs(world: &WorldView<'_>, project: &ProjectWorld) -> Vec<(RepoId, OpenPrCiStatus, u32)> {
    let (Some(open_prs), Some(_checkouts)) = (project.open_prs.as_ref(), project.checkouts.as_ref()) else {
        return Vec::new();
    };
    let mut failed = Vec::new();
    {
        for pr in open_prs {
            let (HeadCi::Failed(failure), Some(fingerprint)) = (&pr.ci, world.pr_fingerprint(&project.repo, pr)) else {
                continue;
            };
            let attempts = world.ci_repair_attempts(&project.repo, pr.number, &pr.head_sha);
            let status = OpenPrCiStatus {
                pr_number: pr.number,
                title: pr.title.clone(),
                head_sha: pr.head_sha.clone(),
                head_ref: pr.head_ref.clone(),
                workflow_name: failure.workflow_name.clone(),
                run_url: failure.run_url.clone(),
                failed_at_epoch_secs: failure.failed_at_epoch_secs,
                has_newer_run: failure.has_newer_run,
                fingerprint: fingerprint.clone(),
            };
            failed.push((project.repo.clone(), status, attempts));
        }
    }
    failed
}
