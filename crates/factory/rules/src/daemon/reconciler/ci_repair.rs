use std::collections::BTreeSet;

use crate::daemon::effect::{Intent, MessagePurpose};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::daemon::{CiRepairCandidate, WaitReason};
use crate::ports::{HeadCi, RepoId};
use crate::triage::review_rules::REVIEW_TRIAGE;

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
        let repairs: Vec<CiRepairCandidate> =
            world.snapshot.projects.iter().flat_map(|project| due_repairs(world, project, &busy)).collect();
        let mut ready_messages = Vec::new();
        let mut cold_launches = Vec::new();
        let mut intents = Vec::new();
        for candidate in repairs {
            match world.fingerprinted_agent(&candidate.fingerprint) {
                ImplementingAgent::Ready(terminal) => ready_messages.push((candidate, terminal)),
                ImplementingAgent::Absent => cold_launches.push(candidate),
                ImplementingAgent::Errored(terminal) => {
                    let reason = WaitReason::AgentErrored { terminal: terminal.address.clone() };
                    intents.push(repair_waiting(candidate, reason));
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
            intents.push(slots.deliver(world, terminal, MessagePurpose::CiRepair(Box::new(candidate))));
        }

        for candidate in cold_launches {
            if !claimed_branches.insert((candidate.repo.clone(), candidate.head_ref.clone())) {
                continue;
            }
            let planned = world.launch_checkout(&candidate.repo, &candidate.fingerprint, &candidate.head_ref).and_then(
                |checkout| {
                    let entry = slots.take(world, Role::Implementation, &candidate.repo)?;
                    Ok((checkout.map(|c| c.path.clone()), entry))
                },
            );
            intents.push(match planned {
                Ok((checkout, entry)) => Intent::repair_ci(candidate, checkout, entry),
                Err(reason) => repair_waiting(candidate, reason),
            });
        }
        intents
    }
}

/// Returns the fingerprinted pull requests in `project` whose head CI failed long enough ago to repair: the failure
/// outlived the project's repair delay with no newer run, no agent works on the branch, and the head has attempts left.
/// A failed review triage run is never repaired.
fn due_repairs(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    busy: &BTreeSet<(RepoId, String)>,
) -> Vec<CiRepairCandidate> {
    let (Some(open_prs), Some(_checkouts)) = (project.open_prs.as_ref(), project.checkouts.as_ref()) else {
        return Vec::new();
    };
    let min_age_secs = project.ci.repair_delay_minutes.saturating_mul(60);
    open_prs
        .iter()
        .filter_map(|pr| {
            let HeadCi::Failed(failure) = &pr.ci else {
                return None;
            };
            let fingerprint = world.pr_fingerprint(&project.repo, pr)?;
            let attempts = world.ci_repair_attempts(&project.repo, pr.number, &pr.head_sha);
            let due = !failure.workflow_name.eq_ignore_ascii_case(REVIEW_TRIAGE)
                && !failure.has_newer_run
                && attempts < project.ci.max_repair_attempts
                && !busy.contains(&(project.repo.clone(), pr.head_ref.clone()))
                && world.snapshot.now_epoch_secs >= failure.failed_at_epoch_secs.saturating_add(min_age_secs);
            due.then(|| CiRepairCandidate {
                repo: project.repo.clone(),
                pr_number: pr.number,
                title: pr.title.clone(),
                head_sha: pr.head_sha.clone(),
                head_ref: pr.head_ref.clone(),
                workflow_name: failure.workflow_name.clone(),
                run_url: failure.run_url.clone(),
                run_id: failure.run_id,
                failed_at_epoch_secs: failure.failed_at_epoch_secs,
                attempt: attempts.saturating_add(1),
                fingerprint: fingerprint.clone(),
            })
        })
        .collect()
}

/// Logs that the repair of `candidate` waits for a later pass because of `reason`.
fn repair_waiting(candidate: CiRepairCandidate, reason: WaitReason) -> Intent {
    let repo = candidate.repo.clone();
    Intent::launch_waiting(repo, MessagePurpose::CiRepair(Box::new(candidate)).describe(), reason)
}
