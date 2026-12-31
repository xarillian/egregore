//! The work a resume starts whichever step its issue is at, read from the reconcilers that start it.

use std::collections::BTreeSet;

use crate::daemon::comment_handover::{BranchWork, CommentBatch, CommentHandover};
use crate::daemon::effect::{Effect, Intent, LaunchIntent, MessagePurpose, PullRequestEvent};
use crate::daemon::reconciler::{BoardMailDelivery, IssueReturn, Reconciler, StackedPullRequests, StageGuard};
use crate::daemon::world::WorldView;
use crate::ports::{IssueId, OpenPullRequest, RepoId};

use super::issue_of_agent;

/// The issues, pull requests, and branches that a comment, news from the board, a stage to revert or move, or a merged
/// pull request underneath calls on the daemon to act on. Work that no slot can take is not among them.
#[derive(Debug, Default)]
pub(super) struct ResumeWork {
    issues: BTreeSet<(RepoId, IssueId)>,
    pull_requests: BTreeSet<(RepoId, u64)>,
    branches: BTreeSet<(RepoId, String)>,
}

impl ResumeWork {
    pub(super) fn planned(world: &WorldView<'_>) -> Self {
        let reconcilers: [&dyn Reconciler; 5] =
            [&CommentHandover, &BoardMailDelivery, &StageGuard, &IssueReturn, &StackedPullRequests];
        let mut work = Self::default();
        for intent in reconcilers.iter().flat_map(|reconciler| reconciler.reconcile(world)) {
            work.add(world, intent);
        }
        work
    }

    /// Returns whether the daemon has work on `issue` in `repo` or on `pr`, its open pull request.
    pub(super) fn includes(&self, repo: &RepoId, issue: &IssueId, pr: Option<&OpenPullRequest>) -> bool {
        self.issues.contains(&(repo.clone(), issue.clone()))
            || pr.is_some_and(|pr| {
                self.pull_requests.contains(&(repo.clone(), pr.number))
                    || self.branches.contains(&(repo.clone(), pr.head_ref.clone()))
            })
    }

    fn add(&mut self, world: &WorldView<'_>, intent: Intent) {
        let repo = intent.repo;
        match intent.effect {
            Effect::RevertReadyStage { issue_id, .. } | Effect::OfferIssue { issue_id } => {
                self.issues.insert((repo, issue_id));
            }
            // A move to review changes a label and no step.
            Effect::MoveIssueStage(moved) if moved.cause != PullRequestEvent::AwaitsReview => {
                self.issues.insert((repo, moved.issue_id));
            }
            Effect::ChangePullRequestBase { pr_number, .. } => {
                self.pull_requests.insert((repo, pr_number));
            }
            Effect::MessageAgent { terminal, purpose } => self.add_message(world, &terminal, purpose),
            // An archon has no terminal for `add_message` to find, and gets none of the purposes that look for one.
            Effect::MailArchon { owned, purpose } => self.add_message(world, &owned.archon, purpose),
            Effect::LaunchAgent(launch) => {
                if let LaunchIntent::Comments { batch, .. } = *launch {
                    self.add_comments(batch);
                }
            }
            Effect::MoveIssueStage(_)
            | Effect::RemoveWorktree { .. }
            | Effect::RemoveIssueLabels { .. }
            | Effect::ClaimIssue { .. }
            | Effect::TriageIssue { .. }
            | Effect::RecheckIssueQuestion { .. }
            | Effect::WithdrawIssueQuestion { .. }
            | Effect::SendSpecToOperator { .. }
            | Effect::WithdrawSpec { .. }
            | Effect::MergePullRequest { .. }
            | Effect::UpdatePullRequestBranch { .. }
            | Effect::DispatchTriage { .. }
            | Effect::JudgeReview { .. }
            | Effect::PostReviewVerdict { .. }
            | Effect::RecordPause { .. }
            | Effect::RecordStackedBase { .. }
            | Effect::ConcludeHandover
            | Effect::SkipComment { .. }
            | Effect::NotifyReapprovalNeeded { .. }
            // A lint hold on the board tells the operator of it and moves no step.
            | Effect::PostLintHold { .. }
            | Effect::PostMentionNotice(_)
            | Effect::MailLetter { .. }
            | Effect::HoldMessage(_)
            | Effect::StopAgent(_)
            | Effect::AskAboutStall { .. }
            | Effect::EndStall(_)
            // The step of the issue reads where its review stands, see `Pass::open_review_wait`.
            | Effect::AdvanceReview(_)
            | Effect::CloseStrayReviewer { .. }
            | Effect::SendBackStalled { .. }
            | Effect::RecordUsageLimit(_) => {}
        }
    }

    fn add_message(&mut self, world: &WorldView<'_>, terminal: &str, purpose: MessagePurpose) {
        match purpose {
            MessagePurpose::Comments { batch, .. } => self.add_comments(*batch),
            MessagePurpose::StackSettled(settlement) => {
                self.pull_requests.insert((settlement.repo, settlement.pr_number));
            }
            // A working agent's issue waits for that agent, whatever news it has yet to hear.
            MessagePurpose::BoardMail(_) => {
                let resting = world
                    .active_terminals()
                    .find(|listed| listed.address == terminal && !world.is_terminal_busy(listed));
                self.issues.extend(resting.and_then(|agent| issue_of_agent(world, agent)));
            }
            MessagePurpose::CiRepair { .. }
            | MessagePurpose::Conflict(_)
            | MessagePurpose::SpecReview(_)
            | MessagePurpose::SpecDenied(_)
            | MessagePurpose::Nudge(_)
            | MessagePurpose::BranchUpdated(_)
            | MessagePurpose::Verdict(_)
            | MessagePurpose::ReviewOutcome(_)
            // An agent asked to stop is read from its stop request, see `Pass::work_wait`.
            | MessagePurpose::Continue(_) => {}
        }
    }

    fn add_comments(&mut self, batch: CommentBatch) {
        if let BranchWork::Issue { issue, .. } = batch.work {
            self.issues.insert((batch.repo.clone(), issue));
        }
        self.branches.insert((batch.repo, batch.branch));
    }
}
