//! Effects that take the review of a change from its request to its end.

use std::path::PathBuf;

use egregore_factory_rules::adversarial_review::{
    AgentModel, ChangeReview, ClaimedChange, ReviewId, ReviewQuestion, ReviewState,
};
use egregore_factory_rules::config::AdversarialReviewConfig;
use egregore_factory_rules::daemon::QueuedIssue;
use egregore_factory_rules::daemon::effect::ReviewLaunch;
use egregore_factory_rules::daemon::review_moves::{Hearing, ReviewMove, ReviewStep, ReviewsSoFar, reviews_so_far};
use egregore_factory_rules::daemon::world::{PassOverlay, WorldSnapshot, is_reviewer_of};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::ports::{AgentLaunchSpec, AgentWork, ReviewInquiry};

use super::launch::AgentCheckout;
use super::{Applied, Executor, Outcome, attempt};
use crate::claim::claim_episode;
use crate::prompts::{ReviewerContext, assemble_reviewer_prompt};
use crate::servitor::Servitor;

impl Executor<'_> {
    /// Takes a review one step further, unless an agent or the operator moved it since the pass read it.
    pub(super) fn advance_review(
        &self,
        moved: &ReviewMove,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
    ) -> Outcome<Applied> {
        let ReviewMove { review, step } = moved;
        if self.has_moved_on(review)? {
            return Ok(Applied::Deferred);
        }
        let (id, now) = (&review.id, self.now_epoch_secs);
        overlay.advance_review(id);
        match step {
            ReviewStep::Ask(inquiry) => self.ask_about_review(inquiry, overlay)?,
            ReviewStep::WithdrawQuestion { why } => {
                self.withdraw_review_question(review, why)?;
                attempt("close review question", self.deps.ledger.close_review_question(id, None))?;
                self.log_review(id, "question withdrawn", *why)?;
            }
            ReviewStep::KeepWaiting(case) => {
                attempt("close review question", self.deps.ledger.close_review_question(id, Some(*case)))?;
                self.log_review(id, "waits on", "the operator lets it wait")?;
            }
            ReviewStep::Restart => {
                self.close_reviewer(review, snapshot, overlay)?;
                attempt("restart review", self.deps.ledger.restart_review(id))?;
                self.log_review(id, "requested again", "another reviewer reads the same commit")?;
            }
            ReviewStep::End { end, why, hearing } => {
                self.withdraw_review_question(review, why)?;
                attempt("end review", self.deps.ledger.end_review(id, *end, now))?;
                if *hearing == Hearing::NotNeeded {
                    attempt("settle review", self.deps.ledger.record_review_delivery(id, now))?;
                }
                self.log_review(id, ReviewState::from(*end).as_str(), *why)?;
                self.close_ended_reviewer(review, snapshot, overlay)?;
            }
            ReviewStep::CloseReviewer => self.close_ended_reviewer(review, snapshot, overlay)?,
            ReviewStep::Settle => attempt("settle review", self.deps.ledger.record_review_delivery(id, now))?,
        }
        Ok(Applied::Done)
    }

    /// Returns whether `review` no longer stands where the pass read it, such as when its report came in since.
    pub(super) fn has_moved_on(&self, review: &ChangeReview) -> Outcome<bool> {
        let stored = attempt("read change reviews", self.deps.ledger.reviews_of(&review.id.change))?;
        let stands = |stored: &ChangeReview| {
            stored.id == review.id
                && stored.state == review.state
                && stored.commit == review.commit
                && stored.terminal == review.terminal
                && stored.question == review.question
        };
        Ok(!stored.iter().any(stands))
    }

    fn ask_about_review(&self, inquiry: &ReviewInquiry, overlay: &mut PassOverlay) -> Outcome<()> {
        let ReviewInquiry { id, case, .. } = inquiry;
        let thread = attempt("ask about review", self.deps.board.ask_about_review(inquiry, self.now_epoch_secs))?;
        let question = ReviewQuestion { thread, case: *case };
        attempt("record review question", self.deps.ledger.record_review_question(id, &question))?;
        self.log_review(id, "asked the operator", format!("on {}", question.thread))?;
        overlay.ask_about_review(id, question.thread);
        Ok(())
    }

    /// Closes the open question about `review` with `why`. One that the operator answered keeps the answer.
    fn withdraw_review_question(&self, review: &ChangeReview, why: &str) -> Outcome<()> {
        let Some(question) = &review.question else { return Ok(()) };
        let withdrawn = self.deps.board.withdraw_question(&question.thread, why, self.now_epoch_secs);
        attempt("withdraw review question", withdrawn)
    }

    /// Closes what is left of the reviewer of a review that has ended, and records that nothing is.
    fn close_ended_reviewer(
        &self,
        review: &ChangeReview,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
    ) -> Outcome<()> {
        self.close_reviewer(review, snapshot, overlay)?;
        let closed = self.deps.ledger.record_reviewer_closed(&review.id, self.now_epoch_secs);
        attempt("record reviewer closed", closed)
    }

    /// Closes the terminal of the reviewer, if it is open, and removes its copy.
    fn close_reviewer(
        &self,
        review: &ChangeReview,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
    ) -> Outcome<()> {
        if let Some(terminal) = &review.terminal
            && !overlay.killed_terminals.contains(terminal)
            && snapshot.terminals.iter().any(|listed| is_reviewer_of(listed, review))
        {
            self.close_reviewer_terminal(terminal, overlay)?;
        }
        attempt("remove review copy", self.deps.worktrees.remove_copy(&self.review_copy(&review.id)?))
    }

    pub(super) fn close_reviewer_terminal(&self, terminal: &str, overlay: &mut PassOverlay) -> Outcome<()> {
        attempt("close reviewer", self.deps.launcher.kill_and_remove(terminal))?;
        self.end_run(terminal, "review ended")?;
        overlay.close_terminals(&[terminal.to_owned()]);
        Ok(())
    }

    /// Returns the folder that holds the commit which review `id` covers.
    fn review_copy(&self, id: &ReviewId) -> Outcome<PathBuf> {
        let ReviewId { change: ClaimedChange { repo, issue, episode }, number } = id;
        let copies = attempt("find review copies", self.deps.worktrees.review_copies_dir())?;
        Ok(copies.join(format!("{}-{}-{episode}-{number}", repo.folder_name(), issue.worktree_slug())))
    }

    /// Builds the launch of a reviewer in a copy of the reviewed commit. A copy that fails counts as a failed start. A failed
    /// read of the issue or the spec does not, because a later pass can succeed without the operator.
    pub(super) fn reviewer(
        &self,
        launch: &ReviewLaunch,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
    ) -> Outcome<AgentLaunchSpec> {
        let ReviewLaunch { review, title, entry } = launch;
        let ClaimedChange { repo, issue, .. } = &review.id.change;
        let project = self.project(repo)?;
        let description = attempt("read issue", project.tracker.get_issue(issue))?.body.unwrap_or_default();
        let spec = self.stored_spec(repo, issue)?;
        let copy = self.review_copy(&review.id)?;
        let copied =
            self.deps.worktrees.copy_commit(&project.path, &review.commit, &project.config.default_branch, &copy);
        if copied.is_err() {
            self.record_failed_reviewer_start(launch, overlay)?;
        }
        let base = attempt("copy commit for review", copied)?;
        let prompt = assemble_reviewer_prompt(&ReviewerContext {
            review,
            title,
            description: &description,
            copy: &copy,
            base: &base,
            steps: &project.config.adversarial_review.steps,
            spec_ref: spec.as_ref().map(|(reference, body)| (reference.as_str(), body.as_str())),
        });
        let servitor = Servitor::for_review(issue, review.id.number, title, &self.taken_names(snapshot, overlay));
        let checkout = AgentCheckout {
            worktree: copy,
            branch: review.branch.clone(),
            fingerprint: None,
            issue: Some(issue.to_string()),
        };
        self.launch_spec(project, servitor, entry, &AgentWork::Review(issue.clone()), prompt, checkout)
    }

    pub(super) fn record_reviewer_start(
        &self,
        launch: &ReviewLaunch,
        terminal: &str,
        overlay: &mut PassOverlay,
    ) -> Outcome<()> {
        let ReviewLaunch { review, entry, .. } = launch;
        let reviewer = AgentModel { harness: entry.harness.clone(), model: Some(entry.model.clone()) };
        let started = self.deps.ledger.record_reviewer_start(&review.id, &reviewer, terminal, self.now_epoch_secs);
        overlay.advance_review(&review.id);
        attempt("record reviewer start", started)
    }

    /// Counts a reviewer that did not start, so that the operator is asked once this repeats.
    pub(super) fn record_failed_reviewer_start(&self, launch: &ReviewLaunch, overlay: &mut PassOverlay) -> Outcome<()> {
        let id = &launch.review.id;
        overlay.advance_review(id);
        attempt("record failed reviewer start", self.deps.ledger.record_failed_reviewer_start(id))
    }

    /// Records that the implementing agent heard how review `id` ended.
    pub(super) fn record_review_delivery(&self, id: &ReviewId, overlay: &mut PassOverlay) -> Outcome<()> {
        overlay.advance_review(id);
        attempt("record review delivery", self.deps.ledger.record_review_delivery(id, self.now_epoch_secs))
    }

    /// Returns the reviews of `issue` for an implementing agent that takes its change over, or `None` when it has none. An
    /// issue without a claim starts a new change.
    pub(super) fn reviews_so_far(
        &self,
        issue: &QueuedIssue,
        settings: &AdversarialReviewConfig,
    ) -> Outcome<Option<ReviewsSoFar>> {
        if !settings.enabled || !issue.stage.is_claimed() {
            return Ok(None);
        }
        let claimed = claim_episode(self.deps.ledger, &issue.repo, &issue.issue_id);
        let Some(episode) = attempt("count claim effects", claimed)? else { return Ok(None) };
        let change = ClaimedChange { repo: issue.repo.clone(), issue: issue.issue_id.clone(), episode };
        let reviews = attempt("read change reviews", self.deps.ledger.reviews_of(&change))?;
        Ok(reviews_so_far(settings, &reviews))
    }

    fn log_review(&self, id: &ReviewId, event: &str, why: impl Into<String>) -> Outcome<()> {
        self.log(&DaemonEvent::ReviewMoved { id, event, why: why.into() })
    }
}
