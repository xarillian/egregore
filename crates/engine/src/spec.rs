//! `egregore spec submit`: a spec agent hands its spec, or the reason it cannot write one, back to the factory.

use std::fmt;

use egregore_domain::daemon::comment_handover::AgentMarker;
use egregore_domain::daemon::effect::{CLAIM, issue_subject};
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{DaemonLog, IssueId, IssueTracker, LedgerStore, RepoId, SentBackBy, SpecSubmission};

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
        let episode = self.current_episode(repo, issue)?;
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

    fn current_episode(&self, repo: &RepoId, issue: &IssueId) -> Result<u64> {
        let claims = self.ledger.count_effects(CLAIM, &issue_subject(repo, issue))?;
        claims.checked_sub(1).ok_or_else(|| {
            Error::Validation(format!(
                "{repo} {issue} has no claim in this ledger; only a daemon-claimed issue takes a spec"
            ))
        })
    }
}
