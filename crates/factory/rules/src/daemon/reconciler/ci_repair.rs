use std::collections::BTreeSet;

use egregore_contracts::issue_control::SlotGate;

use crate::daemon::comment_handover::{BranchWork, CommentSignature};
use crate::daemon::effect::{Intent, MessagePurpose};
use crate::daemon::failure_streak::repair_starts_at;
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::operator_send_back::{failed_verdict, operator_sent_back, send_back_of};
use crate::daemon::repair_fingerprint::repair_fingerprint;
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::work_state::{Condition, Repair, issue_of_pull_request};
use crate::daemon::world::{MODEL_LABEL, ProjectWorld, WorldView};
use crate::daemon::{CiRepairCandidate, FailedCheck, FailedLints, OperatorSendBack, RepairCause};
use crate::ports::{CiFailure, CommitStatus, HeadCi, OpenPullRequest, RepoId, StatusVerdict};
use crate::triage::lints::{LINTS, is_lint_failure};
use crate::triage::review_rules::is_sent_back;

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
        let is_paused = |candidate: &CiRepairCandidate| {
            candidate.issue.as_ref().is_some_and(|issue| world.is_paused(&candidate.repo, issue))
        };
        let due = |project| {
            let due = due_repairs(world, project, &busy).into_iter().filter(|candidate| !is_paused(candidate));
            due.map(move |candidate| (project, candidate))
        };
        let repairs: Vec<(&ProjectWorld, CiRepairCandidate)> = world.snapshot.projects.iter().flat_map(due).collect();
        let mut ready_messages = Vec::new();
        let mut mail = Vec::new();
        let mut cold_launches = Vec::new();
        for (project, candidate) in repairs {
            match world.fingerprinted_agent(candidate.fingerprint.as_fingerprint()) {
                ImplementingAgent::Ready(terminal) => ready_messages.push((project, candidate, terminal)),
                ImplementingAgent::Absent => cold_launches.push(candidate),
                ImplementingAgent::Archon(owned) => mail.push((project, candidate, owned)),
                ImplementingAgent::Errored(_)
                | ImplementingAgent::BarredArchon(_)
                | ImplementingAgent::Stalled(_)
                | ImplementingAgent::Busy => {}
            }
        }

        let mut slots = Slots::from_world(world);
        let mut intents = Vec::new();
        let mut messaged_terminals = BTreeSet::new();
        let mut claimed_branches = BTreeSet::new();

        for (project, candidate, terminal) in ready_messages {
            if !messaged_terminals.insert(terminal.address.as_str())
                || !claimed_branches.insert((candidate.repo.clone(), candidate.head_ref.clone()))
            {
                continue;
            }
            let model = terminal.labels.get(MODEL_LABEL).map(String::as_str);
            intents.push(slots.deliver(world, terminal, repair_message(project, candidate, model)));
        }

        // An archon owns its branch, so no other candidate claims it.
        for (project, candidate, owned) in mail {
            // Which model the archon wakes on is not known yet.
            intents.push(Intent::mail_archon(repair_message(project, candidate, None), owned));
        }

        for candidate in cold_launches {
            if !claimed_branches.insert((candidate.repo.clone(), candidate.head_ref.clone())) {
                continue;
            }
            let fingerprint = candidate.fingerprint.as_fingerprint();
            let planned =
                world.launch_checkout(&candidate.repo, fingerprint, &candidate.head_ref).and_then(|checkout| {
                    let entry = slots.take(world, &Role::Implementation, &candidate.repo, SlotGate::Respected)?;
                    Ok((checkout.map(|c| c.path.clone()), entry))
                });
            if let Ok((checkout, entry)) = planned {
                intents.push(Intent::repair_ci(candidate, checkout, entry));
            }
        }
        intents
    }
}

/// Returns the message that hands `candidate` to the agent on its branch, which runs `model`.
fn repair_message(project: &ProjectWorld, candidate: CiRepairCandidate, model: Option<&str>) -> MessagePurpose {
    let issues = project.issues.as_slice();
    let work = BranchWork::on_branch(&candidate.head_ref, issues, project.tracker, candidate.pr_number);
    let signature = CommentSignature::new(&project.comment_signature, model, work.marker());
    MessagePurpose::CiRepair { candidate: Box::new(candidate), signature }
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
        HeadCi::Failed(failure) if failed.lints.is_none() => Some((pr, failure)),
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
        let cause = repair_cause(world, project, pr)?.ok()?;
        match (repair_of(world, project, pr, Ok(cause.clone()), &busy), cause) {
            (Err(Condition::CiRepairDelay { starts_at }), RepairCause::Check(failed)) => Some((pr, failed, starts_at)),
            (Ok(_) | Err(_), RepairCause::Check(_) | RepairCause::SentBack(_) | RepairCause::SentBackByOperator(_)) => {
                None
            }
        }
    };
    project.open_prs.as_ref().into_iter().flatten().filter_map(delayed).collect()
}

/// Returns the repair that `pr`'s failed lints, failed CI, or sent-back change is due, or what holds it. `None` when its
/// head has none that a repair takes.
///
/// A repair is due once the check kept failing for the project's repair delay with no newer run, no agent works on the
/// branch, and the head has attempts left, which failed lints and failed CI share. A change that review triage sent back
/// waits for no delay, goes to an agent once per head, and counts its attempts over every head of the pull request. One that
/// the operator sent back waits for no delay either, and goes to an agent once each time.
pub(crate) fn ci_repair(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
    busy: &BTreeSet<(RepoId, String)>,
) -> Option<Result<CiRepairCandidate, Condition>> {
    let cause = repair_cause(world, project, pr)?;
    Some(repair_of(world, project, pr, cause, busy))
}

/// Returns whether `pr`'s head has failed lints, failed CI, or a sent-back change that a repair takes, now or once a
/// newer run ends.
pub(crate) fn has_repair_cause(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    // Count a send-back that no agent may take yet, since the tracker is asked about `[pickup]` only for a cause.
    send_back_of(world, project, pr).is_some() || repair_cause(world, project, pr).is_some()
}

/// Returns why an agent has to change `pr`'s head, or what keeps a failed check from repair. Failed lints come before
/// failed CI, then a change that the operator sent back, then one that review triage sent back.
///
/// Failed lints are left to the maintainer on a head that awaits reapproval, since an earlier approval cleared them. A
/// GitLab pipeline that the lints keep from passing is left alone.
fn repair_cause(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
) -> Option<Result<RepairCause, Condition>> {
    match project.uncleared_lints(pr) {
        Some(status) if is_lint_failure(&status.verdict) && !world.awaits_reapproval(&project.repo, pr) => {
            Some(Ok(RepairCause::Check(failed_lints(project, pr, status))))
        }
        Some(_) | None if project.lints_hold_pipeline(pr) => None,
        Some(_) | None => failed_run(project, pr)
            .map(|failed| failed.map(RepairCause::Check))
            .or_else(|| sent_back_by_operator(world, project, pr).map(|sent| Ok(RepairCause::SentBackByOperator(sent))))
            .or_else(|| sent_back(world, project, pr).map(|verdict| Ok(RepairCause::SentBack(verdict.clone())))),
    }
}

fn sent_back_by_operator(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
) -> Option<OperatorSendBack> {
    let change = operator_sent_back(world, project, pr)?.id;
    Some(OperatorSendBack { change, verdict: failed_verdict(project, pr).cloned() })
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
        && !world.is_approved(project, pr)
        && !world.awaits_reapproval(&project.repo, pr);
    returned.then_some(verdict)
}

fn failed_lints(project: &ProjectWorld, pr: &OpenPullRequest, status: &CommitStatus) -> FailedCheck {
    let report = project.lint_reports.as_ref().and_then(|reports| reports.get(&pr.number)).cloned().flatten();
    FailedCheck {
        workflow_name: LINTS.to_owned(),
        run_url: status.target_url.clone(),
        run_id: None,
        failed_at_epoch_secs: status.created_at_epoch_secs,
        failing_since_epoch_secs: status.created_at_epoch_secs,
        lints: Some(FailedLints { description: status.verdict.description.clone(), report }),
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
        failed_at_epoch_secs: failure.failed_at_epoch_secs,
        failing_since_epoch_secs: failing_since.unwrap_or(failure.failed_at_epoch_secs),
        lints: None,
    }))
}

fn repair_of(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
    cause: Result<RepairCause, Condition>,
    busy: &BTreeSet<(RepoId, String)>,
) -> Result<CiRepairCandidate, Condition> {
    let fingerprint = repair_fingerprint(world, project, pr)?;
    let cause = cause?;
    if busy.contains(&(project.repo.clone(), pr.head_ref.clone())) {
        return Err(cause.working());
    }
    let attempts = match &cause {
        RepairCause::Check(failed) => check_attempts(world, project, pr, failed)?,
        RepairCause::SentBack(verdict) => send_back_attempts(world, project, pr, verdict)?,
        // The operator asked for this one, so it counts against no limit.
        RepairCause::SentBackByOperator(sent) if world.ledger.taken_send_backs.contains(&sent.change) => {
            return Err(cause.working());
        }
        RepairCause::SentBackByOperator(_) => 0,
    };
    Ok(CiRepairCandidate {
        repo: project.repo.clone(),
        pr_number: pr.number,
        title: pr.title.clone(),
        head_sha: pr.head_sha.clone(),
        head_ref: pr.head_ref.clone(),
        attempt: attempts.saturating_add(1),
        fingerprint,
        issue: issue_of_pull_request(world, project, pr),
        cause,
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
    let sent_back = world.sent_back_heads(&project.repo, pr.number);
    if sent_back.is_some_and(|heads| heads.contains(&pr.head_sha)) {
        return Err(Condition::HeldByReviewTriage { reason: verdict.description.clone() });
    }
    let attempts = sent_back.map_or(0, |heads| u32::try_from(heads.len()).unwrap_or(u32::MAX));
    if attempts >= project.ci.max_repair_attempts {
        return Err(Condition::RepairAttemptsUsedUp { repair: Repair::SendBack, attempts: u64::from(attempts) });
    }
    Ok(attempts)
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
        !matches!(&candidate.cause, RepairCause::Check(failed) if failed.lints.is_some())
            || reports.is_some_and(|reports| reports.contains_key(&candidate.pr_number))
    };
    open_prs.iter().filter_map(|pr| ci_repair(world, project, pr, busy)?.ok()).filter(report_read).collect()
}
