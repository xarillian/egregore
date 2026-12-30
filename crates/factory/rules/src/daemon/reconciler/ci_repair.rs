use std::collections::BTreeSet;

use crate::daemon::effect::{Intent, MessagePurpose};
use crate::daemon::failure_streak::repair_starts_at;
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::lint_gate::maintainer_approved;
use crate::daemon::repair_fingerprint::repair_fingerprint;
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::work_state::{Condition, Repair, issue_of_pull_request};
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::daemon::{CiRepairCandidate, FailedLints, RepairCause};
use crate::ports::{CiFailure, CommitStatus, HeadCi, OpenPullRequest, RepoId, StatusVerdict};
use crate::triage::lints::{LINTS, is_lint_failure};
use crate::triage::review_rules::{REVIEW_TRIAGE, is_sent_back};

use super::Reconciler;

/// Reconciles open pull requests whose head CI or lint failure has outlived the grace period, and those that review
/// triage sent back.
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
            match world.fingerprinted_agent(candidate.fingerprint.as_fingerprint()) {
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
            let fingerprint = candidate.fingerprint.as_fingerprint();
            let planned =
                world.launch_checkout(&candidate.repo, fingerprint, &candidate.head_ref).and_then(|checkout| {
                    let entry = slots.take(world, Role::Implementation, &candidate.repo)?;
                    Ok((checkout.map(|c| c.path.clone()), entry))
                });
            if let Ok((checkout, entry)) = planned {
                intents.push(Intent::repair_ci(candidate, checkout, entry));
            }
        }
        intents
    }
}

/// The check on a pull request's head that CI repair hands to an agent.
#[derive(Clone)]
struct FailedCheck {
    workflow_name: String,
    run_url: String,
    run_id: Option<u64>,
    /// When the check failed on the current head.
    at_epoch_secs: u64,
    /// When the consecutive failures of the check began, on this head or an earlier one.
    failing_since_epoch_secs: u64,
    cause: RepairCause,
}

/// CI repair that waits out the project's repair delay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingRepair {
    pub repo: RepoId,
    pub pr_number: u64,
    pub head_sha: String,
    pub workflow_name: String,
    /// When the consecutive failures of the workflow began (Unix epoch seconds).
    pub failing_since_epoch_secs: u64,
    /// When the repair can start (Unix epoch seconds).
    pub starts_at: u64,
}

/// Returns the repairs of open pull requests that only the repair delay holds.
#[must_use]
pub fn waiting_repairs(world: &WorldView<'_>) -> Vec<WaitingRepair> {
    let of_project = |project| {
        delayed_checks(world, project).into_iter().map(|(pr, failed, starts_at)| WaitingRepair {
            repo: project.repo.clone(),
            pr_number: pr.number,
            head_sha: pr.head_sha.clone(),
            workflow_name: failed.workflow_name,
            failing_since_epoch_secs: failed.failing_since_epoch_secs,
            starts_at,
        })
    };
    world.snapshot.projects.iter().flat_map(of_project).collect()
}

/// Returns the open pull requests of `project` whose CI repair only the repair delay holds, each with the failure on
/// its head. An earlier run of the failed workflow can start these repairs sooner.
#[must_use]
pub fn delayed_ci_failures<'a>(
    world: &WorldView<'_>,
    project: &'a ProjectWorld,
) -> Vec<(&'a OpenPullRequest, &'a CiFailure)> {
    let failure_of = |(pr, failed, _): (&'a OpenPullRequest, FailedCheck, u64)| match &pr.ci {
        HeadCi::Failed(failure) if failed.cause == RepairCause::Workflow => Some((pr, failure)),
        HeadCi::Failed(_) | HeadCi::Unfinished | HeadCi::Passed | HeadCi::Other(_) => None,
    };
    delayed_checks(world, project).into_iter().filter_map(failure_of).collect()
}

/// Returns the failed checks of `project` whose repair only the repair delay holds, with when each repair starts.
fn delayed_checks<'a>(
    world: &WorldView<'_>,
    project: &'a ProjectWorld,
) -> Vec<(&'a OpenPullRequest, FailedCheck, u64)> {
    let busy = world.busy_branches();
    let delayed = |pr: &'a OpenPullRequest| {
        let failed = failed_check(world, project, pr)?.ok()?;
        match repair_of(world, project, pr, Ok(failed.clone()), &busy) {
            Err(Condition::CiRepairDelay { starts_at }) => Some((pr, failed, starts_at)),
            Ok(_) | Err(_) => None,
        }
    };
    project.open_prs.as_ref().into_iter().flatten().filter_map(delayed).collect()
}

/// Returns the repair that `pr`'s failed lints, failed CI, or sent-back change is due, or what holds it. `None` when its
/// head has none that a repair takes.
///
/// A repair is due once the check kept failing for the project's repair delay with no newer run, no agent works on the
/// branch, and the head has attempts left, which failed lints and failed CI share. A change that review triage sent back
/// waits for no delay, goes to an agent once per head, and counts its attempts over every head of the pull request.
pub(crate) fn ci_repair(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
    busy: &BTreeSet<(RepoId, String)>,
) -> Option<Result<CiRepairCandidate, Condition>> {
    let failed = failed_check(world, project, pr)?;
    Some(repair_of(world, project, pr, failed, busy))
}

/// Returns whether `pr`'s head has failed lints, failed CI, or a sent-back change that a repair takes, now or once a
/// newer run ends.
pub(crate) fn has_failed_check(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    failed_check(world, project, pr).is_some()
}

/// Returns the check to repair on `pr`'s head, failed lints before failed CI before a sent-back change, or what keeps a
/// failed one from repair.
///
/// Failed lints are left to the maintainer on a head that awaits reapproval, since an earlier approval cleared them. A
/// GitLab pipeline that the lints keep from passing is left alone.
fn failed_check(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
) -> Option<Result<FailedCheck, Condition>> {
    match project.uncleared_lints(pr) {
        Some(status) if is_lint_failure(&status.verdict) && !world.awaits_reapproval(&project.repo, pr) => {
            Some(Ok(failed_lints(project, pr, status)))
        }
        Some(_) | None if project.lints_hold_pipeline(pr) => None,
        Some(_) | None => failed_run(project, pr)
            .or_else(|| sent_back(world, project, pr).map(|verdict| Ok(returned_change(verdict)))),
    }
}

/// Returns the verdict of review triage that sends `pr`'s head back to its agent. A head whose CI has yet to pass, that
/// the maintainer approved, or that awaits their fresh approval goes to no agent.
pub(crate) fn sent_back<'a>(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &'a OpenPullRequest,
) -> Option<&'a StatusVerdict> {
    let verdict = pr.review_triage.as_ref()?;
    let returned = pr.ci == HeadCi::Passed
        && is_sent_back(verdict)
        && verdict.is_trusted_triage_status(project.forge, &project.maintainer)
        && !maintainer_approved(pr, project.forge, &project.maintainer)
        && !world.awaits_reapproval(&project.repo, pr);
    returned.then_some(verdict)
}

fn returned_change(verdict: &StatusVerdict) -> FailedCheck {
    FailedCheck {
        workflow_name: REVIEW_TRIAGE.to_owned(),
        run_url: String::new(),
        run_id: None,
        at_epoch_secs: 0,
        failing_since_epoch_secs: 0,
        cause: RepairCause::SentBack(verdict.clone()),
    }
}

fn failed_lints(project: &ProjectWorld, pr: &OpenPullRequest, status: &CommitStatus) -> FailedCheck {
    let report = project.lint_reports.as_ref().and_then(|reports| reports.get(&pr.number)).cloned().flatten();
    FailedCheck {
        workflow_name: LINTS.to_owned(),
        run_url: status.target_url.clone(),
        run_id: None,
        at_epoch_secs: status.created_at_epoch_secs,
        failing_since_epoch_secs: status.created_at_epoch_secs,
        cause: RepairCause::Lints(FailedLints { description: status.verdict.description.clone(), report }),
    }
}

fn failed_run(project: &ProjectWorld, pr: &OpenPullRequest) -> Option<Result<FailedCheck, Condition>> {
    let HeadCi::Failed(failure) = &pr.ci else {
        return None;
    };
    if failure.has_newer_run {
        return Some(Err(Condition::Ci));
    }
    let failing_since = project.failing_since.as_ref().and_then(|since| since.get(&pr.number)).copied();
    Some(Ok(FailedCheck {
        workflow_name: failure.workflow_name.clone(),
        run_url: failure.run_url.clone(),
        run_id: failure.run_id,
        at_epoch_secs: failure.failed_at_epoch_secs,
        failing_since_epoch_secs: failing_since.unwrap_or(failure.failed_at_epoch_secs),
        cause: RepairCause::Workflow,
    }))
}

fn repair_of(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
    failed: Result<FailedCheck, Condition>,
    busy: &BTreeSet<(RepoId, String)>,
) -> Result<CiRepairCandidate, Condition> {
    let fingerprint = repair_fingerprint(world, project, pr)?;
    let failed = failed?;
    if busy.contains(&(project.repo.clone(), pr.head_ref.clone())) {
        return Err(failed.cause.working());
    }
    let attempts = match &failed.cause {
        RepairCause::Workflow | RepairCause::Lints(_) => check_attempts(world, project, pr, &failed)?,
        RepairCause::SentBack(verdict) => send_back_attempts(world, project, pr, verdict)?,
    };
    Ok(CiRepairCandidate {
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
        fingerprint,
        issue: issue_of_pull_request(world, project, pr),
        cause: failed.cause,
    })
}

/// Returns the repairs of failed lints and failed CI already spent on `pr`'s head.
///
/// # Errors
///
/// Returns the wait of a head with no attempt left, or whose repair delay goes on.
fn check_attempts(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
    failed: &FailedCheck,
) -> Result<u32, Condition> {
    let attempts = world.ci_repair_attempts(&project.repo, pr.number, &pr.head_sha);
    if attempts >= project.ci.max_repair_attempts {
        return Err(Condition::RepairAttemptsUsedUp { repair: Repair::Ci, attempts: u64::from(attempts) });
    }
    let starts_at = repair_starts_at(&project.ci, failed.failing_since_epoch_secs);
    if world.snapshot.now_epoch_secs < starts_at {
        return Err(Condition::CiRepairDelay { starts_at });
    }
    Ok(attempts)
}

/// Returns how many heads of `pr` an agent already took back. Every push has a new head, so only a count over all of them
/// ends the exchange between review triage and the agent.
///
/// # Errors
///
/// Returns the operator's wait on a head that an agent took back and left as it is, or on a pull request with no attempt
/// left.
fn send_back_attempts(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
    verdict: &StatusVerdict,
) -> Result<u32, Condition> {
    let taken_back = world.taken_back_heads(&project.repo, pr.number);
    if taken_back.is_some_and(|heads| heads.contains(&pr.head_sha)) {
        return Err(Condition::HeldByReviewTriage { reason: verdict.description.clone() });
    }
    let attempts = taken_back.map_or(0, BTreeSet::len);
    match u32::try_from(attempts) {
        Ok(attempts) if attempts < project.ci.max_repair_attempts => Ok(attempts),
        Ok(_) | Err(_) => {
            let attempts = u64::try_from(attempts).unwrap_or(u64::MAX);
            Err(Condition::RepairAttemptsUsedUp { repair: Repair::Review, attempts })
        }
    }
}

/// Returns the pull requests in `project`'s filter whose head is due a repair. A repair of failed lints waits a
/// pass when their report could not be read.
fn due_repairs(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    busy: &BTreeSet<(RepoId, String)>,
) -> Vec<CiRepairCandidate> {
    let (Some(open_prs), Some(_checkouts)) = (project.open_prs.as_ref(), project.checkouts.as_ref()) else {
        return Vec::new();
    };
    let report_read = |candidate: &CiRepairCandidate| {
        let reports = project.lint_reports.as_ref();
        !matches!(candidate.cause, RepairCause::Lints(_))
            || reports.is_some_and(|reports| reports.contains_key(&candidate.pr_number))
    };
    open_prs.iter().filter_map(|pr| ci_repair(world, project, pr, busy)?.ok()).filter(report_read).collect()
}
