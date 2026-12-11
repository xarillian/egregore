//! Operational SQLite ledger port and persisted telemetry record types.

use std::collections::BTreeMap;

use crate::config::TrackerKind;
use crate::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
use crate::error::Result;
use crate::fingerprint::Fingerprint;

use super::{
    ActivityMark, BranchUpdate, DecisionFilter, DecisionNotificationRecord, DecisionRecord, DeliveryStatus,
    HeldMessage, IssueId, NewDecision, ObservedPr, RepoId, SpecReviewOutcome, StackedBase, StatusVerdict,
};

/// Whether the daemon is actively polling trackers or paused in standby.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonPollingState {
    Polling,
    Paused,
}

/// Triage verdict persisted for analytics and override tracking.
#[derive(Debug, Clone)]
pub struct TriageVerdictRecord {
    pub kind: String,
    pub repo: String,
    pub target_number: u64,
    pub head_sha: Option<String>,
    pub verdict: String,
    pub reasons_json: String,
    pub classifiers_json: String,
}

/// Maintainer override recorded when a held head SHA is later approved.
#[derive(Debug, Clone)]
pub struct OverrideRecord {
    pub repo: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub method: String,
    pub classifiers_json: String,
}

/// Per-classifier hold and override counts reported by `egregore tally`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifierOverrideStat {
    pub repo: String,
    pub classifier: String,
    pub holds: u64,
    pub overrides: u64,
}

/// Persisted per-project mirror cursors and last-observed PR states.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectMirrorState {
    pub comments_cursor: Option<u64>,
    pub closed_prs_cursor: Option<u64>,
    pub observed_prs: Vec<ObservedPr>,
    /// `None` until a pass saves a baseline to compare the next pass against.
    pub watched: Option<WatchedState>,
}

/// Labels and agent states one pass saw, kept so the next pass can report what changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchedState {
    /// Labels of each listed issue, keyed by the issue's display form (`#12`, `OPS-7`), which the ledger can store
    /// without knowing the tracker.
    pub issue_labels: BTreeMap<String, Vec<String>>,
    pub pr_labels: BTreeMap<u64, Vec<String>>,
    /// Status state of each of the project's agent terminals, keyed by terminal address.
    pub agent_states: BTreeMap<String, String>,
}

/// Classification of an agent-reported friction event for self-repair vs self-improvement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnagKind {
    Repair,
    Improvement,
}

impl SnagKind {
    /// Returns the lowercase wire label used in SQLite, CLI, and GitHub labels.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Repair => "repair",
            Self::Improvement => "improvement",
        }
    }
}

/// Input submitted by `egregore report`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnagInput {
    pub kind: SnagKind,
    pub repo: String,
    pub model: String,
    pub summary: String,
    pub hypothesis: Option<String>,
}

/// Persisted snag row deduplicated by fingerprint in SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnagRecord {
    pub fingerprint: String,
    pub kind: SnagKind,
    pub repo: String,
    pub model: String,
    pub summary: String,
    pub hypothesis: Option<String>,
    pub occurrences: u64,
    pub github_issue_number: Option<u64>,
    pub updated_at: String,
}

/// Aggregate operational metrics included in a morning digest email.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DigestSnapshot {
    pub since: Option<String>,
    pub runs_started: u64,
    pub issue_triages: u64,
    pub review_triages: u64,
    pub ci_repairs: u64,
    pub override_stats: Vec<ClassifierOverrideStat>,
    pub recent_snags: Vec<SnagRecord>,
}

/// Dispatched coding run recorded in SQLite.
#[derive(Debug, Clone)]
pub struct RunRecord {
    pub repo: String,
    pub issue_number: u64,
    pub harness: String,
    pub model: String,
    pub effort: String,
    pub worktree: String,
    pub branch: String,
    pub started_at: String,
}

/// Spec submitted by a spec agent, recorded against the claim episode it was written in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecSubmission {
    pub repo: RepoId,
    pub issue: IssueId,
    pub episode: u64,
    /// Default-branch commit the spec was written against.
    pub commit: String,
}

/// Issue an implementing agent closed as already solved, recorded against the claim episode and branch it ran on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub repo: RepoId,
    pub issue: IssueId,
    pub episode: u64,
    /// Branch of the worktree the agent resolved the issue from.
    pub branch: String,
}

/// Persistence port for operational telemetry and override statistics.
pub trait LedgerStore {
    /// Records an issue or review triage verdict.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_triage_verdict(&self, record: &TriageVerdictRecord) -> Result<()>;

    /// Records a maintainer override on a previously held commit SHA.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_override(&self, record: &OverrideRecord) -> Result<()>;

    /// Returns stored failed classifier names for the latest `action_required` verdict on `head_sha`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn held_classifiers_for_sha(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<Option<String>>;

    /// Aggregates hold and override counts per `(repo, classifier)`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query or JSON parse failure.
    fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>>;

    /// Records the start of a dispatched agent run.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on insertion failure.
    fn record_run_start(&self, record: &RunRecord) -> Result<()>;

    /// Stores `fingerprint` for `issue` in `repo` unless one is stored already, and returns the stored one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_fingerprint(&self, repo: &RepoId, issue: &IssueId, fingerprint: &Fingerprint) -> Result<Fingerprint>;

    /// Returns every issue fingerprint stored for `repo`, reading each issue as one of `tracker`'s.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure, or an error for a stored issue or fingerprint that does not parse.
    fn fingerprints(&self, repo: &RepoId, tracker: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>>;

    /// Returns whether `harness` is currently under an active rate-limit cooldown at `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool>;

    /// Records a cooldown deadline (Unix epoch seconds) and error summary for `harness`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64, reason: &str) -> Result<()>;

    /// Returns prior CI repair attempts recorded for `(repo, pr_number, head_sha)`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn ci_repair_attempts(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<u32>;

    /// Records a CI repair dispatch attempt and returns the updated attempt count.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_ci_repair_attempt(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        workflow_name: &str,
        failed_at: &str,
    ) -> Result<u32>;

    /// Returns the commit status verdict last handed to the implementing agent for `(repo, pr_number, head_sha)`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn handed_over_verdict(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<Option<StatusVerdict>>;

    /// Records `verdict` as handed to the implementing agent for `(repo, pr_number, head_sha)`, replacing the last one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_handed_over_verdict(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        verdict: &StatusVerdict,
    ) -> Result<()>;

    /// Records `submission`, replacing an earlier submission for the same issue and claim episode.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_spec_submission(&self, submission: &SpecSubmission) -> Result<()>;

    /// Returns whether a spec was submitted for `issue` in `repo` during claim `episode`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn spec_submitted(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool>;

    /// Records `resolution`, replacing an earlier resolution for the same issue and claim episode.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_resolution(&self, resolution: &Resolution) -> Result<()>;

    /// Returns the latest resolution recorded on `branch` in `repo`, if any, reading its issue as one of `tracker`'s.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure, or an error for a stored issue that does not parse for `tracker`.
    fn resolution_on_branch(&self, repo: &RepoId, branch: &str, tracker: TrackerKind) -> Result<Option<Resolution>>;

    /// Returns whether the daemon has applied the effect named by `key`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn is_effect_applied(&self, key: &EffectKey) -> Result<bool>;

    /// Records that the daemon applied the effect named by `key` at `applied_at` (Unix epoch seconds).
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_effect(&self, key: &EffectKey, applied_at: u64) -> Result<()>;

    /// Returns every applied effect of `kind` on `subject`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn applied_effects(&self, kind: &str, subject: &str) -> Result<Vec<AppliedEffect>>;

    /// Returns the activity marks saved by the last pass.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>>;

    /// Replaces every saved activity mark with `marks`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()>;

    /// Counts the applied effects of `kind` on `subject` across every event.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn count_effects(&self, kind: &str, subject: &str) -> Result<u64>;

    /// Loads the persisted mirror cursors and observed pull requests for `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn load_project_mirror(&self, repo: &RepoId) -> Result<ProjectMirrorState>;

    /// Replaces the persisted mirror cursors and observed pull requests for `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn save_project_mirror(&self, repo: &RepoId, state: &ProjectMirrorState) -> Result<()>;

    /// Records that the daemon asked the forge to bring the default branch into a pull request in `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_branch_update(&self, repo: &RepoId, update: &BranchUpdate) -> Result<()>;

    /// Returns the latest branch update recorded for each pull request in `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn latest_branch_updates(&self, repo: &RepoId) -> Result<Vec<BranchUpdate>>;

    /// Records that pull request `pr_number` in `repo` is stacked on `base_ref`, keeping the bases it was recorded on
    /// before.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_stacked_base(&self, repo: &RepoId, pr_number: u64, base_ref: &str, recorded_at: u64) -> Result<()>;

    /// Returns every base each pull request in `repo` was recorded as stacked on, oldest first per pull request.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn stacked_bases(&self, repo: &RepoId) -> Result<Vec<StackedBase>>;

    /// Replaces `repo`'s held messages with `held`. A message still held keeps the time it was first held, and a new
    /// one is held from `at_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn replace_held_messages(&self, repo: &str, held: &[HeldMessage], at_epoch_secs: u64) -> Result<()>;

    /// Returns `repo`'s held messages, each with the time it was first held.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn held_messages(&self, repo: &str) -> Result<Vec<(HeldMessage, u64)>>;

    /// Inserts or increments a deduplicated snag by `fingerprint`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn upsert_snag(&self, fingerprint: &str, input: &SnagInput) -> Result<SnagRecord>;

    /// Stores the filed GitHub issue number for a deduplicated snag.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on update failure.
    fn link_snag_issue(&self, fingerprint: &str, issue_number: u64) -> Result<()>;

    /// Lists the most recently updated snags.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn list_recent_snags(&self, limit: usize) -> Result<Vec<SnagRecord>>;

    /// Returns the timestamp cursor from the last delivered digest, if any.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn last_digest_cursor(&self) -> Result<Option<String>>;

    /// Records delivery of a digest covering events up to `cursor_at`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_digest_sent(&self, sent_at: &str, cursor_at: &str) -> Result<()>;

    /// Aggregates runs, triages, repairs, classifier overrides, and recent snags since `since_iso`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn digest_snapshot(&self, since_iso: Option<&str>) -> Result<DigestSnapshot>;

    /// Records a new pending decision from an agent and returns its assigned ID.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_decision(&self, decision: &NewDecision) -> Result<u64>;

    /// Returns the decision with `id`, or `None` when no row exists.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query or decode failure.
    fn get_decision(&self, id: u64) -> Result<Option<DecisionRecord>>;

    /// Lists recorded decisions matching `filter`, ordered oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query or decode failure.
    fn list_decisions(&self, filter: DecisionFilter) -> Result<Vec<DecisionRecord>>;

    /// Counts pending decisions for `issue` in `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn pending_decisions_count(&self, repo: &RepoId, issue: &IssueId) -> Result<u64>;

    /// Records an answer on a pending decision.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] if the row is missing, already answered, or cannot be updated.
    fn record_decision_answer(
        &self,
        id: u64,
        answer: &str,
        answered_at_epoch_secs: u64,
        delivery: DeliveryStatus,
    ) -> Result<()>;

    /// Updates the delivery status of an answered decision.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] if the row is missing, unanswered, or cannot be updated.
    fn set_decision_delivery(&self, id: u64, delivery: DeliveryStatus) -> Result<()>;

    /// Returns the number of the open pull request the last mirror pass saw on `branch` in `repo`, if any.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn open_pull_request_on_branch(&self, repo: &RepoId, branch: &str) -> Result<Option<u64>>;

    /// Lists every effect of `kind` the daemon applied, with its subject, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn effects_of_kind(&self, kind: &str) -> Result<Vec<RecordedEffect>>;

    /// Returns whether `(harness, model)` is currently under an active rate-limit cooldown at `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool>;

    /// Records a per-model cooldown deadline (Unix epoch seconds) and error summary.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn set_model_cooldown(&self, harness: &str, model: &str, until_epoch_secs: u64, reason: &str) -> Result<()>;

    /// Records that the demiurge reviewed the spec for `(repo, issue, episode)`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_spec_review(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        episode: u64,
        outcome: SpecReviewOutcome,
        reviewed_at_epoch_secs: u64,
    ) -> Result<()>;

    /// Returns whether the spec for `(repo, issue, episode)` has been reviewed.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn spec_reviewed(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool>;

    /// Records external notification metadata for a decision so replies can be matched back to it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_decision_notification(&self, record: &DecisionNotificationRecord) -> Result<()>;

    /// Lists recorded notifications for `channel`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn list_decision_notifications(&self, channel: &str) -> Result<Vec<DecisionNotificationRecord>>;

    /// Returns the last processed message cursor for `(channel, external_channel_id)`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn notification_cursor(&self, channel: &str, external_channel_id: &str) -> Result<Option<String>>;

    /// Persists the last processed message cursor for `(channel, external_channel_id)`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn set_notification_cursor(&self, channel: &str, external_channel_id: &str, cursor: &str) -> Result<()>;

    /// Returns whether the daemon is currently set to poll trackers or stay paused in standby.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn daemon_polling_state(&self) -> Result<DaemonPollingState> {
        Ok(DaemonPollingState::Polling)
    }

    /// Sets whether the daemon polls trackers or stays paused in standby, recording `updated_at` (Unix epoch seconds).
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn set_daemon_polling_state(&self, _state: DaemonPollingState, _updated_at: u64) -> Result<()> {
        Ok(())
    }
}
