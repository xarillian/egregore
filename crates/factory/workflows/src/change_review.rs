//! `egregore review`: the implementing agent has its change reviewed and answers the findings, and the reviewer reports.

use std::fmt;

use egregore_factory_rules::adversarial_review::{
    AgentModel, ChangeReview, ClaimedChange, FindingAnswer, FindingId, ReviewId, ReviewState, ReviewsState,
    check_quotable, next_review, parse_report, pull_request_section, reviews_state,
};
use egregore_factory_rules::config::AdversarialReviewConfig;
use egregore_factory_rules::daemon::review_moves::{request_step, step_after_answers};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{IssueId, LedgerStore, RepoId, ReviewRequest};

use crate::claim::{claim_episode, current_episode};

/// The ports that the reviews of one issue's change go through.
pub struct ReviewDesk<'a> {
    pub repo: &'a RepoId,
    pub issue: &'a IssueId,
    pub ledger: &'a dyn LedgerStore,
    pub log: &'a dyn DaemonLog,
    /// The settings in the main checkout of the project.
    pub settings: &'a AdversarialReviewConfig,
    /// Reads the number of the open pull request of the change from the forge.
    pub open_pull_request: &'a dyn Fn() -> Result<Option<u64>>,
}

impl fmt::Debug for ReviewDesk<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReviewDesk").finish_non_exhaustive()
    }
}

/// The commit that an implementing agent has reviewed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedChange {
    pub branch: String,
    pub commit: String,
    pub author: AgentModel,
}

/// What the reviews of a change mean for its pull request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullRequestReviews {
    /// What the reviews still need before the pull request can open, and how the agent gets it.
    pub missing: Option<String>,
    /// The section that the pull request gets.
    pub section: Option<String>,
}

impl ReviewDesk<'_> {
    /// Stores the next review of the change at the commit that `read_change` returns, and returns what to tell the
    /// implementing agent. An open review is named instead, and nothing is stored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] when the step is off, the reviews have ended, a finding has no answer, the change has a
    /// pull request, or the daemon never claimed the issue, and any failure of `read_change`, the forge, the ledger, or the
    /// log.
    pub fn request(
        &self,
        read_change: impl FnOnce() -> Result<CommittedChange>,
        now_epoch_secs: u64,
    ) -> Result<String> {
        let Self { issue, settings, .. } = self;
        if !settings.enabled {
            return Err(refused(
                "this project has no adversarial review. Open the pull request with `egregore pr open`",
            ));
        }
        let change = self.current_change()?;
        let state = reviews_state(&self.ledger.reviews_of(&change)?, settings.reviews);
        let number = match state {
            ReviewsState::AwaitsRequest { number } => number,
            ReviewsState::AwaitsReport { number } => {
                return Ok(format!(
                    "Review {number} of {issue} is already open, so this request stored nothing. {END_TURN}"
                ));
            }
            ReviewsState::AwaitsAnswers { .. } => return Err(refused(&self.missing(&state))),
            ReviewsState::Ended => {
                return Err(refused("the reviews have ended. Open the pull request with `egregore pr open`"));
            }
        };
        if let Some(open) = (self.open_pull_request)()? {
            return Err(refused(&format!(
                "{issue} has pull request #{open}, and a review comes before the pull request"
            )));
        }
        let CommittedChange { branch, commit, author } = read_change()?;
        let request = ReviewRequest { id: ReviewId { change, number }, branch, commit, author };
        self.ledger.request_review(&request, now_epoch_secs)?;
        self.record(&request.id, "requested", format!("commit {}", request.commit))?;
        Ok(format!("Requested review {number} of {issue} at commit {}. {END_TURN}", request.commit))
    }

    /// Stores what the reviewer in `terminal` found, or that it found nothing when `report` is `None`, and returns what to
    /// tell it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] when the terminal's review is no longer open or [`parse_report`] refuses the report, and
    /// any ledger or log failure.
    pub fn submit(&self, terminal: &str, report: Option<&str>, now_epoch_secs: u64) -> Result<String> {
        let runs_here = |review: &ChangeReview| {
            review.state == ReviewState::Running && review.terminal.as_deref() == Some(terminal)
        };
        let review = self.reviews()?.into_iter().find(runs_here).ok_or_else(|| {
            refused(&format!(
                "the review of {} is no longer open, so no one needs this report. End your turn",
                self.issue
            ))
        })?;
        let findings = report.map(parse_report).transpose()?.unwrap_or_default();
        self.ledger.record_report(&review.id, &findings, now_epoch_secs)?;
        let count = match findings.len() {
            0 => "no findings".to_owned(),
            1 => "1 finding".to_owned(),
            count => format!("{count} findings"),
        };
        self.record(&review.id, "reported", count.clone())?;
        Ok(format!(
            "Stored review {} of {} with {count}. Stop here: egregore closes this terminal.",
            review.id.number, self.issue
        ))
    }

    /// Stores what the implementing agent decided about `finding`, and returns what it does next.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] for an unknown finding, a reason that is empty or that [`check_quotable`] refuses, or a
    /// second answer once the pull request is open, and any forge, ledger, or log failure.
    pub fn answer(&self, finding: FindingId, answer: &FindingAnswer) -> Result<String> {
        if let FindingAnswer::Declined { reason } = answer {
            if reason.trim().is_empty() {
                return Err(refused("--declined needs a reason"));
            }
            check_quotable(reason)?;
        }
        let change = self.current_change()?;
        let reviews = self.ledger.reviews_of(&change)?;
        let mut findings = reviews.iter().flat_map(|review| &review.findings);
        let Some(known) = findings.find(|known| known.id == finding) else {
            return Err(refused(&format!("the reviews of {} have no finding {finding}", self.issue)));
        };
        if known.answer.is_some()
            && let Some(open) = (self.open_pull_request)()?
        {
            return Err(refused(&format!("finding {finding} already has the answer that pull request #{open} shows")));
        }
        self.ledger.answer_finding(&change, finding, answer)?;
        let (event, why) = match answer {
            FindingAnswer::ActedOn => ("finding acted on", finding.to_string()),
            FindingAnswer::Declined { reason } => ("finding declined", format!("{finding}: {reason}")),
        };
        self.record(&ReviewId { change, number: finding.review }, event, why)?;
        self.told_after_answer(finding)
    }

    fn told_after_answer(&self, finding: FindingId) -> Result<String> {
        let reviews = self.reviews()?;
        let next = match reviews_state(&reviews, self.settings.reviews) {
            ReviewsState::AwaitsAnswers { findings } => {
                let ids: Vec<String> = findings.iter().map(ToString::to_string).collect();
                format!("Answer the rest too: {}.", ids.join(", "))
            }
            ReviewsState::AwaitsReport { .. } | ReviewsState::AwaitsRequest { .. } | ReviewsState::Ended => {
                let next = next_review(&reviews, self.settings.reviews).filter(|_| self.settings.enabled);
                format!("Every finding has an answer now, so {}", step_after_answers(&self.issue_arg(), next))
            }
        };
        Ok(format!("Stored your answer to finding {finding}. {next}"))
    }

    /// Returns what the pull request of the change still waits for and what it says about the reviews. A project without the
    /// step and an issue that the daemon never claimed have neither.
    ///
    /// # Errors
    ///
    /// Returns any ledger failure.
    pub fn for_pull_request(&self) -> Result<PullRequestReviews> {
        if !self.settings.enabled || claim_episode(self.ledger, self.repo, self.issue)?.is_none() {
            return Ok(PullRequestReviews::default());
        }
        let reviews = self.reviews()?;
        let state = reviews_state(&reviews, self.settings.reviews);
        if state == ReviewsState::Ended {
            return Ok(PullRequestReviews { missing: None, section: pull_request_section(&reviews) });
        }
        Ok(PullRequestReviews { missing: Some(self.missing(&state)), section: None })
    }

    /// Says what `state` lacks, and the command that the implementing agent runs for it.
    fn missing(&self, state: &ReviewsState) -> String {
        let issue = self.issue_arg();
        let step = match state {
            ReviewsState::AwaitsRequest { number } => request_step(&issue, *number),
            ReviewsState::AwaitsReport { .. } => END_TURN.to_owned(),
            ReviewsState::AwaitsAnswers { .. } => {
                format!("Answer each with `egregore review answer {issue} --finding <id>`.")
            }
            ReviewsState::Ended => String::new(),
        };
        format!("{state}. {step}")
    }

    fn issue_arg(&self) -> String {
        self.issue.to_string().trim_start_matches('#').to_owned()
    }

    fn current_change(&self) -> Result<ClaimedChange> {
        let episode = current_episode(self.ledger, self.repo, self.issue)?;
        Ok(ClaimedChange { repo: self.repo.clone(), issue: self.issue.clone(), episode })
    }

    fn reviews(&self) -> Result<Vec<ChangeReview>> {
        self.ledger.reviews_of(&self.current_change()?)
    }

    fn record(&self, id: &ReviewId, event: &str, why: String) -> Result<()> {
        self.log.record(&DaemonEvent::ReviewMoved { id, event, why })
    }
}

const END_TURN: &str = "End your turn: egregore messages you when the review ends.";

fn refused(why: &str) -> Error {
    Error::Validation(why.to_owned())
}
