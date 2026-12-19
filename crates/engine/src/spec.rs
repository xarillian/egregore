//! `egregore spec submit`: a spec agent hands its spec, or the reason it cannot write one, back to the factory.

use std::fmt;
use std::path::Path;

use egregore_domain::config::{TrackerKind, TriageOnFail};
use egregore_domain::daemon::comment_handover::AgentMarker;
use egregore_domain::daemon::effect::SPEC_REVIEW_REQUEST;
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    DaemonLog, IssueId, IssueTracker, LedgerStore, RepoId, SentBackBy, SpecReviewOutcome, SpecSubmission,
};
use egregore_domain::spec::{SpecCheckReport, check_spec_alignment};

use crate::claim::current_episode;
use crate::spec_folder::SpecFolder;

/// Spec the daemon asked the demiurge to review, still unreviewed and inside its review window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSpecReview {
    pub repo: RepoId,
    pub issue: IssueId,
    pub episode: u64,
    pub requested_at_epoch_secs: u64,
    /// When the window closes and hand-over goes ahead without a review.
    pub closes_at_epoch_secs: u64,
}

/// A project whose specs `pending_spec_reviews` lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecReviewProject {
    pub repo: RepoId,
    pub tracker: TrackerKind,
    /// Minutes a spec waits for review, from the manifest's `[spec] review_minutes`.
    pub window_minutes: u64,
}

/// Lists the specs of `projects` waiting for review at `now_epoch_secs`, oldest request first. A spec waits from the
/// daemon's review request until it is reviewed or its project's window passes.
///
/// # Errors
///
/// Returns ledger errors.
pub fn pending_spec_reviews(
    ledger: &dyn LedgerStore,
    projects: &[SpecReviewProject],
    now_epoch_secs: u64,
) -> Result<Vec<PendingSpecReview>> {
    let mut pending = Vec::new();
    for request in ledger.effects_of_kind(SPEC_REVIEW_REQUEST)? {
        let Some((project, issue)) = projects.iter().find_map(|project| {
            let issue = request.subject.strip_prefix(&format!("{} ", project.repo))?;
            Some((project, IssueId::parse_for_tracker(issue, project.tracker).ok()?))
        }) else {
            continue;
        };
        let Some(episode) = request.event.strip_prefix("episode ").and_then(|n| n.parse().ok()) else {
            continue;
        };
        let closes_at_epoch_secs = request.applied_at.saturating_add(project.window_minutes.saturating_mul(60));
        if now_epoch_secs >= closes_at_epoch_secs || ledger.spec_reviewed(&project.repo, &issue, episode)? {
            continue;
        }
        pending.push(PendingSpecReview {
            repo: project.repo.clone(),
            issue,
            episode,
            requested_at_epoch_secs: request.applied_at,
            closes_at_epoch_secs,
        });
    }
    Ok(pending)
}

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
    /// Relative directory inside the worktree that holds the spec file.
    pub spec_dir: &'a Path,
    /// The issue's worktree.
    pub worktree: &'a Path,
}

impl fmt::Debug for SpecDesk<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpecDesk").finish_non_exhaustive()
    }
}

impl SpecDesk<'_> {
    /// Writes `spec` to the issue's worktree spec file and records it against the issue's current claim episode and
    /// `commit`, the default-branch commit the spec was written against. Returns the episode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] for an empty spec, a missing worktree, or an issue the daemon never claimed, and
    /// any tracker, file, ledger, or log failure.
    pub fn submit(&self, repo: &RepoId, issue: &IssueId, spec: &str, commit: &str, now_epoch_secs: u64) -> Result<u64> {
        if spec.trim().is_empty() {
            return Err(Error::Validation("the spec is empty".to_owned()));
        }
        let episode = current_episode(self.ledger, repo, issue)?;
        let title = self.tracker.get_issue(issue)?.title;
        self.folder().write(issue, &title, now_epoch_secs, spec)?;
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
        self.tracker.mark_not_ready(issue, SentBackBy::SpecAgent, &[signed], TriageOnFail::MoveAndComment)?;
        self.log.record(&DaemonEvent::SpecBlocked { repo, issue_id: issue, reason })
    }

    /// Approves the submitted spec for `issue`'s current claim episode after checking alignment against acceptance
    /// criteria and `## Decided`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if no spec was submitted or none exists in the worktree, or tracker, ledger, or
    /// log failures.
    pub fn review_approve(&self, repo: &RepoId, issue: &IssueId, now_epoch_secs: u64) -> Result<SpecReviewResult> {
        let episode = self.require_submitted_episode(repo, issue)?;
        let body = self.tracker.get_issue(issue)?.body.unwrap_or_default();
        let folder = self.folder();
        let spec = folder
            .read(issue)?
            .ok_or_else(|| {
                Error::Validation(format!(
                    "{repo} {issue} has no spec file in {}; pass --revise <file>",
                    folder.dir().display()
                ))
            })?
            .text;
        let check = check_spec_alignment(&body, &spec);
        let outcome = SpecReviewOutcome::Approved;
        self.ledger.record_spec_review(repo, issue, episode, outcome, now_epoch_secs)?;
        self.log.record(&DaemonEvent::SpecReviewed { repo, issue_id: issue, episode, outcome })?;
        Ok(SpecReviewResult { episode, outcome, check })
    }

    /// Replaces `issue`'s worktree spec file with `revised_spec` and records the spec as reviewed for the current claim
    /// episode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `revised_spec` is empty, no spec was submitted, or the worktree is missing, or
    /// tracker, ledger, or log failures.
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
        let fetched = self.tracker.get_issue(issue)?;
        let check = check_spec_alignment(fetched.body.as_deref().unwrap_or_default(), revised_spec);
        self.folder().write(issue, &fetched.title, now_epoch_secs, revised_spec)?;
        let outcome = SpecReviewOutcome::Revised;
        self.ledger.record_spec_review(repo, issue, episode, outcome, now_epoch_secs)?;
        self.log.record(&DaemonEvent::SpecReviewed { repo, issue_id: issue, episode, outcome })?;
        Ok(SpecReviewResult { episode, outcome, check })
    }

    fn folder(&self) -> SpecFolder {
        SpecFolder::new(self.worktree, self.spec_dir)
    }

    fn require_submitted_episode(&self, repo: &RepoId, issue: &IssueId) -> Result<u64> {
        let episode = current_episode(self.ledger, repo, issue)?;
        if !self.ledger.spec_submitted(repo, issue, episode)? {
            return Err(Error::Validation(format!("{repo} {issue} has no submitted spec in claim episode {episode}")));
        }
        Ok(episode)
    }
}
