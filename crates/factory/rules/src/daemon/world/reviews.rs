//! The reviews of changes as a pass sees them: which one an issue waits for, who does it, and what the operator answered.

use crate::adversarial_review::{ChangeReview, ReviewQuestion, ReviewState, choose_reviewer};
use crate::daemon::roles::PoolEntry;
use crate::ports::{AgentStage, IssueId, RepoId, ReviewAnswer, StalledRun, TerminalInfo};

use super::WorldView;

impl<'a> WorldView<'a> {
    /// Returns the review in the current claim of `issue` whose end its implementing agent has not heard.
    pub(crate) fn pending_review(&self, repo: &RepoId, issue: &IssueId) -> Option<&'a ChangeReview> {
        let episode = self.latest_claim_episode(repo, issue)?;
        self.ledger.change_reviews.iter().find(|review| {
            let change = &review.id.change;
            review.holds_change() && change.repo == *repo && change.issue == *issue && change.episode == episode
        })
    }

    /// Returns the review that the reviewer in `terminal` has yet to report on.
    pub(crate) fn review_in(&self, terminal: &str) -> Option<&'a ChangeReview> {
        self.ledger
            .change_reviews
            .iter()
            .find(|review| review.state == ReviewState::Running && review.terminal.as_deref() == Some(terminal))
    }

    /// Returns the live reviewer of `review`. A terminal without an agent status is a shell and never counts.
    pub(crate) fn reviewer_of(&self, review: &ChangeReview) -> Option<&'a TerminalInfo> {
        let address = review.terminal.as_ref()?;
        self.active_terminals().find(|terminal| terminal.address == *address && !terminal.status_state.is_empty())
    }

    /// Returns what the settings of the project let review `review` now, or `None` when that harness has no slots.
    pub(crate) fn chosen_reviewer(&self, review: &ChangeReview) -> Option<PoolEntry> {
        let settings = &self.project(&review.id.change.repo)?.adversarial_review;
        choose_reviewer(settings, self.config, &review.author.harness, &review.id)
    }

    /// Returns when the harness and the model of `entry` have both stopped cooling down, or `None` while neither cools.
    pub(crate) fn cooling_until(&self, entry: &PoolEntry) -> Option<u64> {
        self.harness_cooling_until(&entry.harness).max(self.model_cooling_until(&entry.harness, &entry.model))
    }

    /// Returns the board thread that asks the operator about `review`.
    pub(crate) fn review_thread(&self, review: &'a ChangeReview) -> Option<&'a str> {
        let asked_now = self.overlay.asked_reviews.get(&review.id);
        let asked_before = || review.question.as_ref().filter(|_| !self.was_review_advanced(review));
        asked_now.or_else(|| asked_before().map(|question| &question.thread)).map(String::as_str)
    }

    /// Returns what the operator answered to `question`.
    pub(crate) fn review_answer(&self, question: &ReviewQuestion) -> ReviewAnswer {
        self.ledger.review_answers.get(&question.thread).copied().unwrap_or(ReviewAnswer::Unanswered)
    }

    /// Returns whether this pass started, moved on, or ended `review`.
    pub(crate) fn was_review_advanced(&self, review: &ChangeReview) -> bool {
        self.overlay.advanced_reviews.contains(&review.id)
    }

    /// Returns the open stalls of reviewers, which [`super::super::reconciler::ChangeReviews`] follows up.
    pub(crate) fn stalled_reviewers(&self) -> impl Iterator<Item = &'a StalledRun> {
        self.open_stalls().filter(|stalled| stalled.run.stage == AgentStage::Review)
    }
}
