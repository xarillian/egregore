use std::collections::BTreeSet;

use crate::daemon::effect::{Intent, MessagePurpose};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::daemon::{CiRepairCandidate, FailedLints, WaitReason};
use crate::ports::{HeadCi, OpenPullRequest, RepoId};
use crate::triage::lints::{LINTS, is_lint_failure};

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

/// Returns the fingerprinted pull requests in `project` whose head CI or lints failed long enough ago to repair: the
/// failure outlived the project's repair delay with no newer run, no agent works on the branch, and the head has attempts
/// left, which failed lints and failed CI share. A failed review triage run is never repaired.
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
            let failed = failed_check(world, project, pr)?;
            let fingerprint = world.pr_fingerprint(&project.repo, pr)?;
            let attempts = world.ci_repair_attempts(&project.repo, pr.number, &pr.head_sha);
            let due = attempts < project.ci.max_repair_attempts
                && !busy.contains(&(project.repo.clone(), pr.head_ref.clone()))
                && world.snapshot.now_epoch_secs >= failed.at_epoch_secs.saturating_add(min_age_secs);
            due.then(|| CiRepairCandidate {
                repo: project.repo.clone(),
                pr_number: pr.number,
                title: pr.title.clone(),
                head_sha: pr.head_sha.clone(),
                head_ref: pr.head_ref.clone(),
                workflow_name: failed.workflow_name,
                run_url: failed.run_url,
                run_id: failed.run_id,
                failed_at_epoch_secs: failed.at_epoch_secs,
                attempt: attempts.saturating_add(1),
                fingerprint: fingerprint.clone(),
                lints: failed.lints,
            })
        })
        .collect()
}

/// The check on a pull request's head that CI repair hands to an agent.
struct FailedCheck {
    workflow_name: String,
    run_url: String,
    run_id: Option<u64>,
    at_epoch_secs: u64,
    lints: Option<FailedLints>,
}

/// Returns the check to repair on `pr`'s head: failed lints first, or else a failed CI run with no newer one.
///
/// Failed lints wait a pass when their report could not be read, and are left to the maintainer on a head that awaits
/// reapproval, since an earlier approval cleared them. A GitLab pipeline that the lints keep from passing is left alone.
fn failed_check(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Option<FailedCheck> {
    match project.uncleared_lints(pr) {
        Some(status) if is_lint_failure(&status.verdict) && !world.awaits_reapproval(&project.repo, pr) => {
            let report = project.lint_reports.as_ref()?.get(&pr.number)?.clone();
            Some(FailedCheck {
                workflow_name: LINTS.to_owned(),
                run_url: status.target_url.clone(),
                run_id: None,
                at_epoch_secs: status.created_at_epoch_secs,
                lints: Some(FailedLints { description: status.verdict.description.clone(), report }),
            })
        }
        Some(_) | None if project.lints_hold_pipeline(pr) => None,
        Some(_) | None => failed_run(&pr.ci),
    }
}

fn failed_run(ci: &HeadCi) -> Option<FailedCheck> {
    let HeadCi::Failed(failure) = ci else {
        return None;
    };
    let repairable = !failure.workflow_name.eq_ignore_ascii_case("review triage") && !failure.has_newer_run;
    repairable.then(|| FailedCheck {
        workflow_name: failure.workflow_name.clone(),
        run_url: failure.run_url.clone(),
        run_id: failure.run_id,
        at_epoch_secs: failure.failed_at_epoch_secs,
        lints: None,
    })
}

/// Logs that the repair of `candidate` waits for a later pass because of `reason`.
fn repair_waiting(candidate: CiRepairCandidate, reason: WaitReason) -> Intent {
    let repo = candidate.repo.clone();
    Intent::launch_waiting(repo, MessagePurpose::CiRepair(Box::new(candidate)).describe(), reason)
}
