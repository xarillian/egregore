//! `egregore spec submit` and `review`: store and review factory issue specs in `divining` (`egregore.db`).

use std::fmt;

use egregore_factory_rules::config::{TrackerKind, TriageOnFail};
use egregore_factory_rules::daemon::comment_handover::AgentMarker;
use egregore_factory_rules::daemon::effect::{EffectKind, parse_episode_event};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    IssueId, IssueTracker, LedgerStore, NewStoredSpec, RepoId, SentBackBy, SpecReviewOutcome, SpecStore,
};
use egregore_factory_rules::spec::{SpecCheckReport, check_spec_alignment};

use crate::claim::current_episode;

/// Spec the daemon asked the aeon to review, still unreviewed and inside its review window.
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
/// Returns ledger or spec store errors.
pub fn pending_spec_reviews(
    ledger: &dyn LedgerStore,
    specs: &dyn SpecStore,
    projects: &[SpecReviewProject],
    now_epoch_secs: u64,
) -> Result<Vec<PendingSpecReview>> {
    let mut pending = Vec::new();
    for request in ledger.effects_of_kind(EffectKind::SpecReviewRequest)? {
        let Some((project, issue)) = projects.iter().find_map(|project| {
            let issue = request.subject.strip_prefix(&format!("{} ", project.repo))?;
            Some((project, IssueId::parse_for_tracker(issue, project.tracker).ok()?))
        }) else {
            continue;
        };
        let Some(episode) = parse_episode_event(&request.event) else {
            continue;
        };
        let closes_at_epoch_secs = request.applied_at.saturating_add(project.window_minutes.saturating_mul(60));
        if now_epoch_secs >= closes_at_epoch_secs || specs.spec_reviewed(&project.repo, &issue, episode)? {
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

/// What a submission does when the claim episode's spec already has a review verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reviewed {
    Replace,
    Refuse,
}

/// Ports a spec submission writes through.
pub struct SpecDesk<'a> {
    pub tracker: &'a dyn IssueTracker,
    pub ledger: &'a dyn LedgerStore,
    pub specs: &'a dyn SpecStore,
    pub log: &'a dyn DaemonLog,
}

impl fmt::Debug for SpecDesk<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpecDesk").finish_non_exhaustive()
    }
}

impl SpecDesk<'_> {
    /// Stores `spec` in `divining` (`egregore.db`) against the issue's current claim episode and `commit`, posts a
    /// `spec_draft` thread onto the board, and returns the episode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] for an empty spec or an issue the daemon never claimed, and any tracker,
    /// ledger, spec store, or log failure.
    pub fn submit(&self, repo: &RepoId, issue: &IssueId, spec: &str, commit: &str, now_epoch_secs: u64) -> Result<u64> {
        self.store(repo, issue, spec, commit, now_epoch_secs, Reviewed::Replace)
    }

    /// Submits `spec` as [`SpecDesk::submit`] does, unless the claim episode's spec already has a review verdict, so a
    /// new submission cannot replace the text a reviewer approved.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] for a reviewed spec, and every error [`SpecDesk::submit`] returns.
    pub fn submit_unreviewed(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        spec: &str,
        commit: &str,
        now_epoch_secs: u64,
    ) -> Result<u64> {
        self.store(repo, issue, spec, commit, now_epoch_secs, Reviewed::Refuse)
    }

    fn store(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        spec: &str,
        commit: &str,
        now_epoch_secs: u64,
        reviewed: Reviewed,
    ) -> Result<u64> {
        if spec.trim().is_empty() {
            return Err(Error::Validation("the spec is empty".to_owned()));
        }
        let episode = current_episode(self.ledger, repo, issue)?;
        let title = self.tracker.get_issue(issue)?.title;
        // Check after the slow tracker call, so a verdict given meanwhile still counts.
        if reviewed == Reviewed::Refuse && self.specs.spec_reviewed(repo, issue, episode)? {
            return Err(Error::Validation(format!(
                "the spec for {repo} {issue} was already reviewed in claim episode {episode}, so it takes no new \
                 submission"
            )));
        }
        let saved = self.specs.save_spec(&NewStoredSpec {
            repo: repo.clone(),
            issue: issue.clone(),
            episode,
            commit_sha: commit.to_owned(),
            author_id: format!("spec-{issue}"),
            body: spec.to_owned(),
            created_at: now_epoch_secs,
        })?;
        self.specs.post_spec_draft(&saved, &title)?;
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
    /// Returns [`Error::Validation`] if no spec was submitted, or tracker, ledger, spec store, or log failures.
    pub fn review_approve(&self, repo: &RepoId, issue: &IssueId, now_epoch_secs: u64) -> Result<SpecReviewResult> {
        let episode = self.require_submitted_episode(repo, issue)?;
        let body = self.tracker.get_issue(issue)?.body.unwrap_or_default();
        let spec = self
            .specs
            .latest_spec(repo, issue, Some(episode))?
            .ok_or_else(|| {
                Error::Validation(format!(
                    "{repo} {issue} has no stored spec in episode {episode}. Pass --revise <file>"
                ))
            })?
            .body;
        let check = check_spec_alignment(&body, &spec);
        let outcome = SpecReviewOutcome::Approved;
        self.specs.record_spec_verdict(repo, issue, episode, outcome, now_epoch_secs)?;
        self.log.record(&DaemonEvent::SpecReviewed { repo, issue_id: issue, episode, outcome })?;
        Ok(SpecReviewResult { episode, outcome, check })
    }

    /// Stores `revised_spec` as a new revision in `egregore.db` and records the spec as reviewed for the current claim
    /// episode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `revised_spec` is empty or no spec was submitted, or tracker, ledger, spec
    /// store, or log failures.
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
        let commit_sha = self.specs.latest_spec(repo, issue, Some(episode))?.map(|s| s.commit_sha).unwrap_or_default();
        let check = check_spec_alignment(fetched.body.as_deref().unwrap_or_default(), revised_spec);
        self.specs.save_spec(&NewStoredSpec {
            repo: repo.clone(),
            issue: issue.clone(),
            episode,
            commit_sha,
            author_id: "maintainer".to_owned(),
            body: revised_spec.to_owned(),
            created_at: now_epoch_secs,
        })?;
        let outcome = SpecReviewOutcome::Revised;
        self.specs.record_spec_verdict(repo, issue, episode, outcome, now_epoch_secs)?;
        self.log.record(&DaemonEvent::SpecReviewed { repo, issue_id: issue, episode, outcome })?;
        Ok(SpecReviewResult { episode, outcome, check })
    }

    fn require_submitted_episode(&self, repo: &RepoId, issue: &IssueId) -> Result<u64> {
        let episode = current_episode(self.ledger, repo, issue)?;
        if !self.specs.spec_submitted(repo, issue, episode)? {
            return Err(Error::Validation(format!("{repo} {issue} has no submitted spec in claim episode {episode}")));
        }
        Ok(episode)
    }
}
