use std::collections::BTreeSet;

use crate::config::CiConfig;
use crate::daemon::CiRepairCandidate;
use crate::daemon::effect::{Intent, MessagePurpose};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::work_state::{Condition, Repair};
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::ports::{CiFailure, HeadCi, OpenPullRequest, RepoId};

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
        for candidate in repairs {
            match world.fingerprinted_agent(&candidate.fingerprint) {
                ImplementingAgent::Ready(terminal) => ready_messages.push((candidate, terminal)),
                ImplementingAgent::Absent => cold_launches.push(candidate),
                ImplementingAgent::Errored(_) | ImplementingAgent::Busy => {}
            }
        }

        let mut slots = Slots::from_world(world);
        let mut intents = Vec::new();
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
            if let Ok((checkout, entry)) = planned {
                intents.push(Intent::repair_ci(candidate, checkout, entry));
            }
        }
        intents
    }
}

/// Returns when the repair of `failure` starts (Unix epoch seconds): once it has stood for the project's repair delay.
fn repair_starts_at(ci: &CiConfig, failure: &CiFailure) -> u64 {
    failure.failed_at_epoch_secs.saturating_add(ci.repair_delay_minutes.saturating_mul(60))
}

/// Returns the repair `pr`'s failed CI is due, or what holds it. `None` when CI has not failed on its head.
///
/// A repair is due once the failure outlived the project's repair delay with no newer run, no agent works on the
/// branch, and the head has attempts left. A failed review triage run is never repaired.
pub(crate) fn ci_repair(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
    busy: &BTreeSet<(RepoId, String)>,
) -> Option<Result<CiRepairCandidate, Condition>> {
    let HeadCi::Failed(failure) = &pr.ci else {
        return None;
    };
    Some(repair_of(world, project, pr, failure, busy))
}

fn repair_of(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
    failure: &CiFailure,
    busy: &BTreeSet<(RepoId, String)>,
) -> Result<CiRepairCandidate, Condition> {
    let fingerprint = world.pr_fingerprint(&project.repo, pr).ok_or(Condition::NoFingerprint)?;
    let attempts = world.ci_repair_attempts(&project.repo, pr.number, &pr.head_sha);
    let starts_at = repair_starts_at(&project.ci, failure);
    if failure.workflow_name.eq_ignore_ascii_case("review triage") {
        return Err(Condition::HeldByReviewTriage { reason: failure.run_url.clone() });
    }
    if failure.has_newer_run {
        return Err(Condition::Ci);
    }
    if busy.contains(&(project.repo.clone(), pr.head_ref.clone())) {
        return Err(Condition::FixingCi);
    }
    if attempts >= project.ci.max_repair_attempts {
        return Err(Condition::RepairAttemptsUsedUp { repair: Repair::Ci, attempts: u64::from(attempts) });
    }
    if world.snapshot.now_epoch_secs < starts_at {
        return Err(Condition::CiRepairDelay { starts_at });
    }
    Ok(CiRepairCandidate {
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
}

/// Returns the fingerprinted pull requests in `project` whose head CI is due a repair.
fn due_repairs(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    busy: &BTreeSet<(RepoId, String)>,
) -> Vec<CiRepairCandidate> {
    let (Some(open_prs), Some(_checkouts)) = (project.open_prs.as_ref(), project.checkouts.as_ref()) else {
        return Vec::new();
    };
    open_prs.iter().filter_map(|pr| ci_repair(world, project, pr, busy)?.ok()).collect()
}
