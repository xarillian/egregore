//! Pure policy reconcilers transforming [`WorldView`] into idempotent [`Intent`] values.

mod board_mail;
mod change_reviews;
mod ci_repair;
mod claim_release;
mod dispatch;
mod issue_questions;
mod issue_return;
mod lint_holds;
mod mention_notices;
mod missing_claims;
mod offer_added;
mod resume_stopped;
mod review_judgement;
mod spec_handover;
mod stacked_prs;
mod stage_guard;
mod stalled_runs;
mod triage_dispatch;
mod verdict_handover;
mod worktree_cleanup;

#[cfg(test)]
mod chosen_issue_tests;
#[cfg(test)]
mod tests;

pub use board_mail::{BoardMail, BoardMailDelivery, join_letters, letter_key};
pub use change_reviews::ChangeReviews;
pub(crate) use change_reviews::{OpenReviewStep, is_of_change, next_of_open};
pub use ci_repair::{CiRepair, WaitingRepair, delayed_ci_failures, waiting_repairs};
pub(crate) use ci_repair::{ci_repair, has_repair_cause, sent_back};
pub use claim_release::ClaimRelease;
pub use dispatch::{Dispatch, forecast_dispatch};
pub(crate) use dispatch::{launch_hold, unchosen_launch_hold};
pub use issue_questions::IssueQuestions;
pub use issue_return::{IssueReturn, returned_issues_to_look_up};
pub use lint_holds::LintHolds;
pub use mention_notices::MentionNotices;
pub use missing_claims::MissingClaims;
pub use offer_added::OfferAdded;
pub use resume_stopped::ResumeStopped;
pub(crate) use review_judgement::judgement_due;
pub use review_judgement::{JudgementCause, ReviewJudgement, failed_judgements};
pub use spec_handover::SpecHandover;
pub(crate) use spec_handover::{DenialRoute, aeon_to_ask, denial, denial_route, handover_fingerprint, review_hold};
pub use stacked_prs::StackedPullRequests;
pub use stage_guard::StageGuard;
pub use stalled_runs::StalledRuns;
pub use triage_dispatch::TriageDispatch;
pub(crate) use triage_dispatch::is_triage_due;
pub(crate) use verdict_handover::unheard_verdict;
pub use verdict_handover::{VerdictHandover, VerdictNotice, format_verdict_message};
pub use worktree_cleanup::WorktreeCleanup;

use crate::daemon::comment_handover::CommentHandover;
use crate::daemon::conflict_handover::ConflictHandover;
use crate::daemon::effect::Intent;
use crate::daemon::issue_triage::IssueTriage;
use crate::daemon::merge_queue::MergeQueue;
use crate::daemon::stall::StallWatch;
use crate::daemon::world::WorldView;

/// Pure policy component deciding which effects a pass should apply given the current [`WorldView`].
pub trait Reconciler {
    /// Returns the name used in daemon logs when reporting a failure from this reconciler.
    fn name(&self) -> &'static str;

    /// Returns the ordered intents called for by `world`, without mutating state or performing I/O.
    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent>;
}

/// Default daemon reconcilers in execution order, which is also the order free harness slots go in: agents that were
/// asked to stop come first, then verdict handover, then board mail, then stall nudges to resting agents, then the sessions
/// and new agents that follow a stall, then agents
/// with work on an open pull request (stacked pull request messages, branch-update notices, CI repair, conflict
/// handover, comment handover), then the reviews of changes, which finish started work, then spec handovers, then new issues in queue order. Release and cleanup run first to
/// free labels and slots, and the stall watch stops stalled agents as well as nudging resting ones. The merge queue's
/// merges and branch updates, the review judgements, the mention notices, and the lint holds put on the board take no
/// slot. Stalled runs come right after the stall watch, and before every reconciler that starts an agent, so that an ended
/// stall frees its work in the same pass. Review
/// judgement comes before the merge queue, which merges by the verdict on the next pass. Conflict handover follows CI
/// repair, so an agent whose pull request is both red and conflicting hears of CI first and of the conflict on a later
/// pass. Comment handover holds back comments on an issue whose spec awaits handover, so they reach the implementing
/// agent instead of waking the finished spec agent. Issue return precedes dispatch, so an issue it reclaims for a
/// reopened pull request gets no new agent in the same pass. Issue triage runs just before dispatch, on the offered
/// issues dispatch would launch, so dispatch claims those that pass in the same pass. Issue questions run before issue
/// triage, so an issue whose text changed while it waited for the operator is triaged again in the same pass. Missing
/// claims are apart from dispatch, so neither a claim the tracker refuses nor a launch that fails holds back the other.
/// They come before issue return, so the ledger has the claim of an issue whose pull request then moves it on. Added
/// issues are offered before the issue questions and issue triage, which read the stage of an issue.
pub const DEFAULT_RECONCILERS: [&dyn Reconciler; 25] = [
    &ClaimRelease,
    &WorktreeCleanup,
    &ResumeStopped,
    &VerdictHandover,
    &BoardMailDelivery,
    &MentionNotices,
    &StallWatch,
    &StalledRuns,
    &StackedPullRequests,
    &MissingClaims,
    &IssueReturn,
    &ReviewJudgement,
    &MergeQueue,
    &TriageDispatch,
    &CiRepair,
    &LintHolds,
    &ConflictHandover,
    &CommentHandover,
    &ChangeReviews,
    &SpecHandover,
    &StageGuard,
    &OfferAdded,
    &IssueQuestions,
    &IssueTriage,
    &Dispatch,
];
