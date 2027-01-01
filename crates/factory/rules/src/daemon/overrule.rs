//! Whether the operator's choices since a pass read them forbid an effect that the pass planned.

use crate::daemon::effect::{Effect, Intent, LaunchIntent, MessagePurpose, ReplacedWork};
use crate::daemon::operator_send_back::operator_sent_back;
use crate::daemon::review_moves::{Hearing, ReviewStep};
use crate::daemon::world::{LedgerSnapshot, WorldView};
use crate::daemon::{CiRepairCandidate, RepairCause};
use crate::ports::{ChosenIssues, IssueId, PullRequestChanges, StartChoice};

/// Returns whether `step` waits until the operator resumes the issue. The end of a review that no agent waits for, and what
/// follows a review that ended, do not.
const fn waits_out_pause(step: &ReviewStep) -> bool {
    match step {
        ReviewStep::Ask(_)
        | ReviewStep::WithdrawQuestion { .. }
        | ReviewStep::KeepWaiting(_)
        | ReviewStep::Restart
        | ReviewStep::End { hearing: Hearing::Owed, .. } => true,
        ReviewStep::End { hearing: Hearing::NotNeeded, .. } | ReviewStep::CloseReviewer | ReviewStep::Settle => false,
    }
}

/// Returns whether what the operator chose by now forbids `intent`, which a reconciler planned from the choices in `world`.
///
/// Forbids the triage, the offer, the ready-stage revert when triage is skipped or an addition can still be undone, and
/// the first launch of an issue about which the operator chose anything since, work of an agent on a paused issue and
/// the end of that agent, the merge or the branch update of a held pull request, and the hand-over of a send-back that
/// no longer stands.
#[must_use]
pub fn is_overruled(
    world: &WorldView<'_>,
    chosen_now: &ChosenIssues,
    changes_now: &PullRequestChanges,
    intent: &Intent,
) -> bool {
    if *chosen_now == world.ledger.issue_choices && *changes_now == world.ledger.pull_request_changes {
        return false;
    }
    let ledger = LedgerSnapshot {
        issue_choices: chosen_now.clone(),
        pull_request_changes: changes_now.clone(),
        ..world.ledger.clone()
    };
    let now = WorldView { ledger: &ledger, ..*world };
    if repair_of(&intent.effect).is_some_and(|candidate| is_send_back_over(&now, candidate)) {
        return true;
    }
    let repo = &intent.repo;
    let is_paused = |issue: &IssueId| now.is_paused(repo, issue);
    let has_changed = |issue: &IssueId| world.chosen(repo, issue) != now.chosen(repo, issue);
    let is_paused_terminal =
        |address: &str| world.active_terminals().any(|live| live.address == address && now.is_paused_agent(live));
    match &intent.effect {
        Effect::LaunchAgent(launch) => match launch.as_ref() {
            LaunchIntent::Spec(plan) | LaunchIntent::Implement(plan) => has_changed(&plan.issue.issue_id),
            LaunchIntent::HandOver { plan, .. } | LaunchIntent::Respec { plan, .. } => is_paused(&plan.issue.issue_id),
            LaunchIntent::CiRepair { candidate, .. } => candidate.issue.as_ref().is_some_and(is_paused),
            LaunchIntent::ConflictRepair { conflict, .. } => conflict.issue.as_ref().is_some_and(is_paused),
            LaunchIntent::Comments { batch, .. } => now.is_paused_work(&batch.fingerprint),
            LaunchIntent::Resume { issue, .. } => issue.as_ref().is_some_and(is_paused),
            LaunchIntent::Review(launch) => is_paused(&launch.review.id.change.issue),
            LaunchIntent::AfterReview { plan, .. } => is_paused(&plan.issue.issue_id),
            LaunchIntent::Replace(replacement) => match &replacement.work {
                ReplacedWork::Issue { plan, .. } => is_paused(&plan.issue.issue_id),
                ReplacedWork::PullRequest { issue, .. } => issue.as_ref().is_some_and(is_paused),
            },
        },
        Effect::TriageIssue { issue_id } | Effect::OfferIssue { issue_id } => has_changed(issue_id),
        Effect::RevertReadyStage { issue_id, .. } => {
            now.chosen(repo, issue_id).is_some_and(|chosen| chosen.has_start_that(StartChoice::skips_triage))
                || now.just_added(repo, issue_id).is_some()
        }
        // The aeon rules on the spec of a paused issue too.
        Effect::MessageAgent { purpose: MessagePurpose::SpecReview(_), .. } => false,
        Effect::MessageAgent { terminal, .. } => is_paused_terminal(terminal),
        Effect::StopAgent(report) => is_paused_terminal(&report.observation.agent.terminal),
        Effect::AskAboutStall { stalled, .. } => {
            stalled.run.fingerprint.as_ref().is_some_and(|fingerprint| now.is_paused_work(fingerprint))
        }
        Effect::AdvanceReview(moved) => waits_out_pause(&moved.step) && is_paused(&moved.review.id.change.issue),
        Effect::MailLetter { owned, .. } | Effect::MailArchon { owned, .. } => now.is_paused_work(&owned.fingerprint),
        Effect::MergePullRequest { pr_number, .. } | Effect::UpdatePullRequestBranch { pr_number, .. } => {
            world.open_pull_request(repo, *pr_number).is_some_and(|(project, pr)| now.is_held(project, pr))
        }
        Effect::RemoveWorktree { .. }
        | Effect::ClaimIssue { .. }
        | Effect::RemoveIssueLabels { .. }
        | Effect::MoveIssueStage(_)
        | Effect::RecheckIssueQuestion { .. }
        | Effect::WithdrawIssueQuestion { .. }
        | Effect::DispatchTriage { .. }
        | Effect::JudgeReview { .. }
        | Effect::PostReviewVerdict { .. }
        | Effect::RecordPause { .. }
        | Effect::PostLintHold { .. }
        | Effect::PostMentionNotice(_)
        | Effect::RecordStackedBase { .. }
        | Effect::ChangePullRequestBase { .. }
        | Effect::ConcludeHandover
        | Effect::SkipComment { .. }
        | Effect::NotifyReapprovalNeeded { .. }
        | Effect::SendSpecToOperator { .. }
        | Effect::WithdrawSpec { .. }
        | Effect::HoldMessage(_)
        | Effect::EndStall(_)
        | Effect::CloseStrayReviewer { .. }
        | Effect::SendBackStalled { .. }
        | Effect::RecordUsageLimit(_) => false,
    }
}

/// Returns the pull request that `effect` hands to an agent for a repair.
fn repair_of(effect: &Effect) -> Option<&CiRepairCandidate> {
    if let Effect::LaunchAgent(launch) = effect {
        let LaunchIntent::CiRepair { candidate, .. } = launch.as_ref() else { return None };
        return Some(candidate);
    }
    let (Effect::MessageAgent { purpose, .. } | Effect::MailArchon { purpose, .. }) = effect else { return None };
    let MessagePurpose::CiRepair { candidate, .. } = purpose else { return None };
    Some(candidate)
}

/// Returns whether `candidate` is a send-back of the operator that they since replaced, or that nothing calls for now.
fn is_send_back_over(now: &WorldView<'_>, candidate: &CiRepairCandidate) -> bool {
    let RepairCause::SentBackByOperator(sent) = &candidate.cause else { return false };
    let open = now.open_pull_request(&candidate.repo, candidate.pr_number);
    let standing = open.and_then(|(project, pr)| operator_sent_back(now, project, pr));
    standing.is_none_or(|change| change.id != sent.change)
}
