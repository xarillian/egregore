//! `egregore review`: the implementing agent has its change reviewed and answers the findings, and the reviewer reports.

use std::fmt;

use egregore_factory_rules::adversarial_review::{
    ClaimedChange, FindingAnswer, FindingId, ReviewId, ReviewsState, check_quotable, next_review, parse_report,
    pull_request_section, reviews_state,
};
use egregore_factory_rules::config::AdversarialReviewConfig;
use egregore_factory_rules::daemon::review_moves::{request_step, step_after_answers};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{CommittedChange, IssueId, LedgerStore, RepoId, ReviewRequest};

use crate::claim::{claim_episode, current_episode};

/// The ports that the reviews of one issue's change go through.
pub struct ReviewDesk<'a> {
    pub repo: &'a RepoId,
    pub issue: &'a IssueId,
    pub ledger: &'a dyn LedgerStore,
    pub log: &'a dyn DaemonLog,
    /// The settings in the main checkout of the project.
    pub settings: &'a AdversarialReviewConfig,
    /// Reads the number of the open pull request of a branch from the forge.
    pub open_pull_request: &'a dyn Fn(&str) -> Result<Option<u64>>,
}

impl fmt::Debug for ReviewDesk<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReviewDesk").finish_non_exhaustive()
    }
}

/// What the reviews of a change mean for its pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullRequestReviews {
    /// The pull request cannot open yet. `missing` says what the reviews still need, and how the agent gets it.
    Open { missing: String },
    /// The pull request can open, and gets `section`. A change without reviews has none.
    Ended { section: Option<String> },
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
        let state = reviews_state(&self.ledger.reviews_of(&change)?, settings);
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
        let committed = read_change()?;
        if let Some(open) = (self.open_pull_request)(&committed.branch)? {
            return Err(refused(&format!(
                "{issue} has pull request #{open}, and a review comes before the pull request"
            )));
        }
        let request = ReviewRequest { id: ReviewId { change, number }, change: committed };
        self.ledger.request_review(&request, now_epoch_secs)?;
        let commit = &request.change.commit;
        self.record(&request.id, "requested", format!("commit {commit}"))?;
        Ok(format!("Requested review {number} of {issue} at commit {commit}. {END_TURN}"))
    }

    /// Stores what the reviewer in `terminal` found, or that it found nothing when `report` is `None`, and returns what to
    /// tell it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] when the terminal's review is no longer open or [`parse_report`] refuses the report, and
    /// any ledger or log failure.
    pub fn submit(&self, terminal: &str, report: Option<&str>, now_epoch_secs: u64) -> Result<String> {
        let reviews = self.ledger.reviews_of(&self.current_change()?)?;
        let review = reviews.into_iter().find(|review| review.runs_in(terminal)).ok_or_else(|| {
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
        let mut findings = reviews.iter().flat_map(|review| review.findings.iter().map(move |known| (review, known)));
        let Some((review, known)) = findings.find(|(_, known)| known.id == finding) else {
            return Err(refused(&format!("the reviews of {} have no finding {finding}", self.issue)));
        };
        if known.answer.is_some()
            && let Some(open) = (self.open_pull_request)(&review.branch)?
        {
            return Err(refused(&format!("finding {finding} already has the answer that pull request #{open} shows")));
        }
        self.ledger.answer_finding(&change, finding, answer)?;
        let (event, why) = match answer {
            FindingAnswer::ActedOn => ("finding acted on", finding.to_string()),
            FindingAnswer::Declined { reason } => ("finding declined", format!("{finding}: {reason}")),
        };
        let told = self.told_after_answer(&change, finding)?;
        self.record(&ReviewId { change, number: finding.review }, event, why)?;
        Ok(told)
    }

    fn told_after_answer(&self, change: &ClaimedChange, finding: FindingId) -> Result<String> {
        let reviews = self.ledger.reviews_of(change)?;
        let next = match reviews_state(&reviews, self.settings) {
            ReviewsState::AwaitsAnswers { findings } => {
                let ids: Vec<String> = findings.iter().map(ToString::to_string).collect();
                format!("Answer the rest too: {}.", ids.join(", "))
            }
            ReviewsState::AwaitsReport { .. } | ReviewsState::AwaitsRequest { .. } | ReviewsState::Ended => {
                let next = next_review(&reviews, self.settings);
                format!("Every finding has an answer now, so {}", step_after_answers(&self.issue.command_arg(), next))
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
        if !self.settings.enabled {
            return Ok(PullRequestReviews::Ended { section: None });
        }
        let Some(episode) = claim_episode(self.ledger, self.repo, self.issue)? else {
            return Ok(PullRequestReviews::Ended { section: None });
        };
        let reviews = self.ledger.reviews_of(&self.change_of(episode))?;
        let state = reviews_state(&reviews, self.settings);
        if state == ReviewsState::Ended {
            return Ok(PullRequestReviews::Ended { section: pull_request_section(&reviews) });
        }
        Ok(PullRequestReviews::Open { missing: self.missing(&state) })
    }

    /// Says what `state` lacks, and the command that the implementing agent runs for it.
    fn missing(&self, state: &ReviewsState) -> String {
        let issue = self.issue.command_arg();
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

    fn current_change(&self) -> Result<ClaimedChange> {
        Ok(self.change_of(current_episode(self.ledger, self.repo, self.issue)?))
    }

    fn change_of(&self, episode: u64) -> ClaimedChange {
        ClaimedChange { repo: self.repo.clone(), issue: self.issue.clone(), episode }
    }

    fn record(&self, id: &ReviewId, event: &str, why: String) -> Result<()> {
        self.log.record(&DaemonEvent::ReviewMoved { id, event, why })
    }
}

const END_TURN: &str = "End your turn: egregore messages you when the review ends.";

fn refused(why: &str) -> Error {
    Error::Validation(why.to_owned())
}
