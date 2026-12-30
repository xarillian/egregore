//! `egregore spec submit` and `review`: store and review factory issue specs in `divining` (`egregore.db`).

use std::fmt;

use egregore_factory_rules::config::{SpecApproval, TrackerKind, TriageOnFail};
use egregore_factory_rules::daemon::comment_handover::CommentSignature;
use egregore_factory_rules::daemon::work_state::Condition;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    IssueId, IssueTracker, LedgerStore, NewStoredSpec, RepoId, SentBackBy, SpecReview, SpecReviewOutcome, SpecRuling,
    SpecStore, SpecVerdict, StoredSpec,
};
use egregore_factory_rules::spec::{SpecCheckReport, check_spec_alignment};

use crate::claim::current_episode;

/// Submitted spec whose hand-over waits for a verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSpecReview {
    pub spec: StoredSpec,
    pub review: SpecReview,
}

/// A project whose specs `pending_spec_reviews` lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecReviewProject {
    pub repo: RepoId,
    pub tracker: TrackerKind,
}

/// Lists the specs of `projects` that wait for the aeon or the operator to rule on them, oldest first, from the
/// issues the daemon last saw waiting for that ruling.
///
/// # Errors
///
/// Returns ledger or spec store errors.
pub fn pending_spec_reviews(
    ledger: &dyn LedgerStore,
    specs: &dyn SpecStore,
    projects: &[SpecReviewProject],
) -> Result<Vec<PendingSpecReview>> {
    let reviews =
        [Condition::SpecWithAeon, Condition::NoLiveAeon, Condition::SpecWithOperator].map(|condition| condition.name());
    let mut pending = Vec::new();
    for SpecReviewProject { repo, tracker } in projects {
        let waits = ledger.waits(repo)?;
        let waiting = waits.iter().filter(|wait| reviews.contains(&wait.condition.as_str()));
        for issue in waiting.filter_map(|wait| IssueId::parse_for_tracker(&wait.work, *tracker).ok()) {
            let Some(spec) = specs.latest_spec(repo, &issue, None)? else { continue };
            let review = specs.spec_review(&spec)?;
            if !matches!(review, SpecReview::Ruled(_)) {
                pending.push(PendingSpecReview { spec, review });
            }
        }
    }
    pending.sort_by_key(|review| review.spec.created_at);
    Ok(pending)
}

/// Result of `egregore spec review`, carrying the reviewed episode, outcome, alignment report, and where the review stands
/// after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecReviewResult {
    pub episode: u64,
    pub outcome: SpecReviewOutcome,
    pub check: SpecCheckReport,
    pub review: SpecReview,
}

/// Ports a spec submission writes through.
pub struct SpecDesk<'a> {
    pub tracker: &'a dyn IssueTracker,
    pub ledger: &'a dyn LedgerStore,
    pub specs: &'a dyn SpecStore,
    pub log: &'a dyn DaemonLog,
    /// The project's `[spec] approval` as written, whatever `[aeon]` this machine has. A command may not read the config
    /// that the daemon runs with.
    pub approval: SpecApproval,
}

impl fmt::Debug for SpecDesk<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpecDesk").finish_non_exhaustive()
    }
}

impl SpecDesk<'_> {
    /// Stores `spec` in `divining` (`egregore.db`) against the issue's current claim episode and `commit`, and returns
    /// the episode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] for an empty spec, an issue the daemon never claimed, or a spec that is approved or
    /// waits for the operator, and any ledger, spec store, or log failure.
    pub fn submit(&self, repo: &RepoId, issue: &IssueId, spec: &str, commit: &str, now_epoch_secs: u64) -> Result<u64> {
        if spec.trim().is_empty() {
            return Err(Error::Validation("the spec is empty".to_owned()));
        }
        let episode = current_episode(self.ledger, repo, issue)?;
        self.refuse_replacing(repo, issue, episode)?;
        self.specs.save_spec(&NewStoredSpec {
            repo: repo.clone(),
            issue: issue.clone(),
            episode,
            commit_sha: commit.to_owned(),
            author_id: format!("spec-{issue}"),
            body: spec.to_owned(),
            created_at: now_epoch_secs,
        })?;
        self.log.record(&DaemonEvent::SpecSubmitted { repo, issue_id: issue, episode, commit })?;
        Ok(episode)
    }

    /// Sends the issue back to under-specified with `reason` as the comment, ending in `signature`, and writes no spec.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] for an empty reason, and any tracker or log failure.
    pub fn block(&self, repo: &RepoId, issue: &IssueId, reason: &str, signature: &CommentSignature) -> Result<()> {
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(Error::Validation("--blocked needs a reason".to_owned()));
        }
        // Sign the reason so comment hand-over knows this send-back is the spec agent's own comment.
        let signed = format!("{reason}\n\n{signature}");
        self.tracker.mark_not_ready(issue, SentBackBy::SpecAgent, &[signed], TriageOnFail::MoveAndComment)?;
        self.log.record(&DaemonEvent::SpecBlocked { repo, issue_id: issue, reason })
    }

    /// Approves the submitted spec for `issue`'s current claim episode as `by`, after checking alignment against
    /// acceptance criteria and `## Decided`. With [`SpecApproval::Both`], posts it on the board for the operator to approve
    /// too.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if only the operator approves specs, no spec was submitted, or it is not this
    /// reviewer's to rule on, or tracker, ledger, spec store, or log failures.
    pub fn review_approve(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        by: &str,
        now_epoch_secs: u64,
    ) -> Result<SpecReviewResult> {
        self.refuse_unless_reviewed_here()?;
        let spec = self.submitted_spec(repo, issue)?;
        let body = self.tracker.get_issue(issue)?.body.unwrap_or_default();
        let check = check_spec_alignment(&body, &spec.body);
        let outcome = SpecReviewOutcome::Approved;
        let review = self.approve_or_post(&spec, outcome, by, now_epoch_secs)?;
        Ok(SpecReviewResult { episode: spec.episode, outcome, check, review })
    }

    /// Stores `revised_spec` as a new revision in `egregore.db` and approves it as `by`. With [`SpecApproval::Both`], posts
    /// the new revision on the board for the operator to approve too.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if only the operator approves specs, `revised_spec` is empty, no spec was submitted,
    /// or it is approved or waits for the operator, or tracker, ledger, spec store, or log failures.
    pub fn review_revise(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        revised_spec: &str,
        by: &str,
        now_epoch_secs: u64,
    ) -> Result<SpecReviewResult> {
        self.refuse_unless_reviewed_here()?;
        if revised_spec.trim().is_empty() {
            return Err(Error::Validation("the revised spec is empty".to_owned()));
        }
        let submitted = self.submitted_spec(repo, issue)?;
        self.refuse_replacing(repo, issue, submitted.episode)?;
        let body = self.tracker.get_issue(issue)?.body.unwrap_or_default();
        let check = check_spec_alignment(&body, revised_spec);
        let revised = self.specs.save_spec(&NewStoredSpec {
            repo: repo.clone(),
            issue: issue.clone(),
            episode: submitted.episode,
            commit_sha: submitted.commit_sha,
            author_id: by.to_owned(),
            body: revised_spec.to_owned(),
            created_at: now_epoch_secs,
        })?;
        let outcome = SpecReviewOutcome::Revised;
        let review = self.approve_or_post(&revised, outcome, by, now_epoch_secs)?;
        Ok(SpecReviewResult { episode: revised.episode, outcome, check, review })
    }

    /// Denies the submitted spec for `issue`'s current claim episode as `by`, and returns the episode. The daemon takes
    /// `reason` to the issue's spec agent, which submits a new revision.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if only the operator approves specs, `reason` is empty, no spec was submitted, or it
    /// is not this reviewer's to rule on, or ledger, spec store, or log failures.
    pub fn review_deny(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        reason: &str,
        by: &str,
        now_epoch_secs: u64,
    ) -> Result<u64> {
        self.refuse_unless_reviewed_here()?;
        let spec = self.submitted_spec(repo, issue)?;
        let ruling = SpecRuling {
            verdict: SpecVerdict::Denied,
            by: by.to_owned(),
            reason: reason.trim().to_owned(),
            at: now_epoch_secs,
        };
        self.specs.rule_on_spec(&spec, &ruling)?;
        self.record_review(&spec, SpecReviewOutcome::Denied, Some(&ruling.reason))?;
        Ok(spec.episode)
    }

    /// Refuses every ruling made at this desk while only the operator approves specs, which they do on the board.
    fn refuse_unless_reviewed_here(&self) -> Result<()> {
        if self.approval == SpecApproval::Operator {
            return Err(Error::Validation(format!(
                "`[spec] approval` is `{}`, so only the operator rules on this project's specs, on the board",
                self.approval.as_str()
            )));
        }
        Ok(())
    }

    /// Approves `spec` as `by`, or posts it on the board when the operator must approve it too, and returns where its review
    /// then stands.
    fn approve_or_post(&self, spec: &StoredSpec, outcome: SpecReviewOutcome, by: &str, at: u64) -> Result<SpecReview> {
        if self.approval == SpecApproval::Both {
            let why = format!(
                "{by} approved this spec. `[spec] approval` is `{}`, so it needs your approval too.",
                self.approval.as_str()
            );
            self.specs.send_spec_to_operator(spec, by, &why, at)?;
            self.record_review(spec, outcome, None)?;
            self.log.record(&DaemonEvent::SpecSentToOperator { repo: &spec.repo, issue_id: &spec.issue })?;
            return Ok(SpecReview::WithOperator);
        }
        let ruling = approval(by, at);
        self.specs.rule_on_spec(spec, &ruling)?;
        self.record_review(spec, outcome, None)?;
        Ok(SpecReview::Ruled(ruling))
    }

    fn record_review(&self, spec: &StoredSpec, outcome: SpecReviewOutcome, reason: Option<&str>) -> Result<()> {
        let StoredSpec { repo, issue, episode, .. } = spec;
        self.log.record(&DaemonEvent::SpecReviewed { repo, issue_id: issue, episode: *episode, outcome, reason })
    }

    fn submitted_spec(&self, repo: &RepoId, issue: &IssueId) -> Result<StoredSpec> {
        let episode = current_episode(self.ledger, repo, issue)?;
        self.specs.latest_spec(repo, issue, Some(episode))?.ok_or_else(|| {
            Error::Validation(format!("{repo} {issue} has no submitted spec in claim episode {episode}"))
        })
    }

    /// Refuses a new revision of a spec that is approved, or that the operator has on the board.
    fn refuse_replacing(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<()> {
        let Some(spec) = self.specs.latest_spec(repo, issue, Some(episode))? else { return Ok(()) };
        match self.specs.spec_review(&spec)? {
            SpecReview::Ruled(SpecRuling { verdict: SpecVerdict::Approved, by, .. }) => {
                Err(Error::Validation(format!("{by} already approved the spec for {repo} {issue}")))
            }
            SpecReview::WithOperator => {
                Err(Error::Validation(format!("the spec for {repo} {issue} waits for the operator on the board")))
            }
            SpecReview::Ruled(_) | SpecReview::WithAeon => Ok(()),
        }
    }
}

fn approval(by: &str, at: u64) -> SpecRuling {
    SpecRuling { verdict: SpecVerdict::Approved, by: by.to_owned(), reason: String::new(), at }
}
