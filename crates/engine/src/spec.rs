//! `egregore spec submit`: a spec agent hands its spec, or the reason it cannot write one, back to the factory.

use std::fmt;

use egregore_domain::daemon::comment_handover::AgentMarker;
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    DaemonLog, IssueId, IssueTracker, LedgerStore, RepoId, SentBackBy, SpecReviewOutcome, SpecSubmission,
};
use egregore_domain::spec::{SpecCheckReport, check_spec_alignment, extract_spec};

use crate::claim::current_episode;

/// Result of `egregore spec review`, carrying the reviewed episode, outcome, and alignment report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecReviewResult {
    pub episode: u64,
    pub outcome: SpecReviewOutcome,
    pub check: SpecCheckReport,
}

/// Ports a spec submission writes through.
pub struct SpecDesk<'a> {
    pub tracker: &'a dyn IssueTracker,
    pub ledger: &'a dyn LedgerStore,
    pub log: &'a dyn DaemonLog,
}

impl fmt::Debug for SpecDesk<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpecDesk").finish_non_exhaustive()
    }
}

impl SpecDesk<'_> {
    /// Writes `spec` into the issue's spec section and records it against the issue's current claim episode and
    /// `commit`, the default-branch commit the spec was written against. Returns the episode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] for an empty spec or an issue the daemon never claimed, and any tracker, ledger,
    /// or log failure.
    pub fn submit(&self, repo: &RepoId, issue: &IssueId, spec: &str, commit: &str) -> Result<u64> {
        if spec.trim().is_empty() {
            return Err(Error::Validation("the spec is empty".to_owned()));
        }
        let episode = current_episode(self.ledger, repo, issue)?;
        self.tracker.write_spec(issue, spec)?;
        let submission =
            SpecSubmission { repo: repo.clone(), issue: issue.clone(), episode, commit: commit.to_owned() };
        self.ledger.record_spec_submission(&submission)?;
        self.log.record(&DaemonEvent::SpecSubmitted { repo, issue_id: issue, episode, commit })?;
        Ok(episode)
    }

    /// Sends the issue back to under-specified with `reason` as the comment, writing no spec.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] for an empty reason, and any tracker or log failure.
    pub fn block(&self, repo: &RepoId, issue: &IssueId, reason: &str) -> Result<()> {
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(Error::Validation("--blocked needs a reason".to_owned()));
        }
        // Sign the reason so comment hand-over knows this send-back is the spec agent's own comment.
        let signed = format!("{reason}\n\n{}", AgentMarker::for_issue(issue));
        self.tracker.mark_not_ready(issue, SentBackBy::SpecAgent, &[signed])?;
        self.log.record(&DaemonEvent::SpecBlocked { repo, issue_id: issue, reason })
    }

    /// Approves the submitted spec for `issue`'s current claim episode after checking alignment against acceptance
    /// criteria and `## Decided`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if no spec was submitted or none can be read from the issue description, or
    /// tracker, ledger, or log failures.
    pub fn review_approve(&self, repo: &RepoId, issue: &IssueId, now_epoch_secs: u64) -> Result<SpecReviewResult> {
        let episode = self.require_submitted_episode(repo, issue)?;
        let body = self.tracker.get_issue(issue)?.body.unwrap_or_default();
        let spec = extract_spec(&body).ok_or_else(|| {
            Error::Validation(format!("{repo} {issue} has no spec section to approve; pass --revise <file>"))
        })?;
        let check = check_spec_alignment(&body, &spec);
        let outcome = SpecReviewOutcome::Approved;
        self.ledger.record_spec_review(repo, issue, episode, outcome, now_epoch_secs)?;
        self.log.record(&DaemonEvent::SpecReviewed { repo, issue_id: issue, episode, outcome })?;
        Ok(SpecReviewResult { episode, outcome, check })
    }

    /// Replaces `issue`'s spec section with `revised_spec` and records the spec as reviewed for the current claim
    /// episode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `revised_spec` is empty or no spec was submitted, or tracker, ledger, or log
    /// failures.
    pub fn review_revise(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        revised_spec: &str,
        now_epoch_secs: u64,
    ) -> Result<SpecReviewResult> {
        if revised_spec.trim().is_empty() {
            return Err(Error::Validation("the revised spec is empty".to_owned()));
        }
        let episode = self.require_submitted_episode(repo, issue)?;
        let body = self.tracker.get_issue(issue)?.body.unwrap_or_default();
        let check = check_spec_alignment(&body, revised_spec);
        self.tracker.write_spec(issue, revised_spec)?;
        let outcome = SpecReviewOutcome::Revised;
        self.ledger.record_spec_review(repo, issue, episode, outcome, now_epoch_secs)?;
        self.log.record(&DaemonEvent::SpecReviewed { repo, issue_id: issue, episode, outcome })?;
        Ok(SpecReviewResult { episode, outcome, check })
    }

    fn require_submitted_episode(&self, repo: &RepoId, issue: &IssueId) -> Result<u64> {
        let episode = current_episode(self.ledger, repo, issue)?;
        if !self.ledger.spec_submitted(repo, issue, episode)? {
            return Err(Error::Validation(format!("{repo} {issue} has no submitted spec in claim episode {episode}")));
        }
        Ok(episode)
    }
}
