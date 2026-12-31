//! Whether the operator's choices since a pass read them forbid an effect that the pass planned.

use crate::daemon::effect::{Effect, Intent, LaunchIntent, MessagePurpose, ReplacedWork};
use crate::daemon::review_moves::{Hearing, ReviewStep};
use crate::daemon::world::{LedgerSnapshot, WorldView};
use crate::ports::{ChosenIssues, IssueId};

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

/// Returns whether `chosen_now` forbids `intent`, which a reconciler planned from the choices in `world`.
///
/// Forbids the triage, the offer and the first launch of an issue about which the operator chose anything since, work of
/// an agent on a paused issue and the end of that agent, and the merge or the branch update of a held pull request.
#[must_use]
pub fn is_overruled(world: &WorldView<'_>, chosen_now: &ChosenIssues, intent: &Intent) -> bool {
    if *chosen_now == world.ledger.issue_choices {
        return false;
    }
    let ledger = LedgerSnapshot { issue_choices: chosen_now.clone(), ..world.ledger.clone() };
    let now = WorldView { ledger: &ledger, ..*world };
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
            let project = world.project(repo);
            let open = project.and_then(|project| Some((project, project.open_pull_request(*pr_number)?)));
            open.is_some_and(|(project, pr)| now.is_held(project, pr))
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
        | Effect::RevertReadyStage { .. }
        | Effect::SendSpecToOperator { .. }
        | Effect::WithdrawSpec { .. }
        | Effect::HoldMessage(_)
        | Effect::EndStall(_)
        | Effect::CloseStrayReviewer { .. }
        | Effect::SendBackStalled { .. }
        | Effect::RecordUsageLimit(_) => false,
    }
}
