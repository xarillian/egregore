//! Operational SQLite ledger port and persisted telemetry record types.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::config::TrackerKind;
use crate::daemon::effect::{AppliedEffect, EffectKey, EffectKind};
use crate::error::Result;
use crate::fingerprint::Fingerprint;
use crate::triage::review_rules::CheckConclusion;

use super::{
    BranchUpdate, CommitStatus, DaemonPollingState, IssueId, ObservedPr, RepoId, StackedBase, StateStore,
    StatusVerdict, StopRequest, TerminalInfo,
};

/// A worktree the daemon made for an archon. The archon owns `branch` in `repo`, and does the work on its pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonWorktree {
    pub repo: RepoId,
    pub branch: String,
    /// The name of the archon, as in `[archons.<name>]`.
    pub archon: String,
    pub path: PathBuf,
    pub fingerprint: Fingerprint,
}

/// Triage verdict persisted for analytics and override tracking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageVerdictRecord {
    pub repo: RepoId,
    pub verdict: TriageVerdict,
    /// Why the triage held its target, empty when the target passed.
    pub reasons: Vec<String>,
    /// Names of the classifiers that held the target.
    pub classifiers: Vec<String>,
}

/// What a triage decided, and about which target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriageVerdict {
    /// Issue triage judged the issue whose telemetry number is `number`.
    Issue { number: u64, readiness: IssueReadiness },
    /// Review triage concluded on pull request `number` at `head_sha`, and `description` is the text its status shows.
    Review { number: u64, head_sha: String, conclusion: CheckConclusion, description: String },
}

/// The review verdict stored for a pull request head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredReviewVerdict {
    pub conclusion: CheckConclusion,
    /// The text the head's `Review triage` status shows.
    pub description: String,
    /// Why review triage held the head, empty when the head passed.
    pub reasons: Vec<String>,
    pub recorded_at_epoch_secs: u64,
}

/// The latest review verdict of each pull request head in a repository, by pull request number and head SHA.
pub type ReviewVerdicts = BTreeMap<(u64, String), StoredReviewVerdict>;

impl StoredReviewVerdict {
    /// Returns the verdict in the form the readers of a posted `Review triage` status take.
    #[must_use]
    pub fn status(&self) -> CommitStatus {
        CommitStatus {
            verdict: StatusVerdict::stored(self.conclusion, self.description.clone()),
            target_url: String::new(),
            created_at_epoch_secs: self.recorded_at_epoch_secs,
        }
    }
}

/// The verdict of issue triage that sent an issue back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentBackIssue {
    pub reasons: Vec<String>,
    pub recorded_at_epoch_secs: u64,
}

/// Whether issue triage found an issue ready for an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueReadiness {
    Ready,
    NotReady,
}

/// Maintainer override recorded when a held head SHA is later approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrideRecord {
    pub repo: RepoId,
    pub pr_number: u64,
    pub head_sha: String,
    pub method: String,
    /// Names of the classifiers that held the head the maintainer approved.
    pub classifiers: Vec<String>,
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
    /// The agent whose socket the snag came through. `None` for a snag recorded without the daemon.
    pub reporter: Option<String>,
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
    /// The agent whose socket the snag came through. `None` for a snag recorded without the daemon.
    pub reporter: Option<String>,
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
pub trait LedgerStore: StateStore {
    /// Records an issue or review triage verdict.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_triage_verdict(&self, record: &TriageVerdictRecord) -> Result<()>;

    /// Returns the latest review verdict recorded for each pull request head in `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure or a stored verdict that does not parse.
    fn review_verdicts(&self, repo: &RepoId) -> Result<ReviewVerdicts>;

    /// Returns the issues in `repo` whose newest issue triage verdict sent them back, by
    /// [`IssueId::telemetry_number`].
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure or a stored verdict that does not parse.
    fn issues_sent_back(&self, repo: &RepoId) -> Result<BTreeMap<u64, SentBackIssue>>;

    /// Records a maintainer override on a previously held commit SHA.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_override(&self, record: &OverrideRecord) -> Result<()>;

    /// Returns the names of the classifiers that held the latest `action_required` verdict on `head_sha`, or `None`
    /// when review triage never held it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure or a stored classifier list that does not parse.
    fn held_classifiers_for_sha(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> Result<Option<Vec<String>>>;

    /// Aggregates hold and override counts per `(repo, classifier)`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query or JSON parse failure.
    fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>>;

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

    /// Stores `fingerprint` for pull request `pr_number` in `repo` unless one is stored already, and returns the stored
    /// one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_pull_request_fingerprint(
        &self,
        repo: &RepoId,
        pr_number: u64,
        fingerprint: &Fingerprint,
    ) -> Result<Fingerprint>;

    /// Returns every pull request fingerprint stored for `repo`, by pull request number.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure or for a stored fingerprint that does not parse.
    fn pull_request_fingerprints(&self, repo: &RepoId) -> Result<Vec<(u64, Fingerprint)>>;

    /// Stores that an archon owns a branch and its worktree, replacing an earlier owner of the same branch.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_archon_worktree(&self, worktree: &ArchonWorktree) -> Result<()>;

    /// Returns the worktrees of every archon, by repository and branch.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure, or an error for a stored repository or fingerprint
    /// that does not parse.
    fn archon_worktrees(&self) -> Result<Vec<ArchonWorktree>>;

    /// Removes the record that an archon owns `branch` in `repo`, if there is one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn forget_archon_worktree(&self, repo: &RepoId, branch: &str) -> Result<()>;

    /// Returns prior CI repair attempts recorded for `(repo, pr_number, head_sha)`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn ci_repair_attempts(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> Result<u32>;

    /// Records a CI repair dispatch attempt for `workflow_name` failing at `failed_at` (Unix epoch seconds) and returns
    /// the updated attempt count.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_ci_repair_attempt(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        workflow_name: &str,
        failed_at: u64,
    ) -> Result<u32>;

    /// Returns the commit status verdict last handed to the implementing agent for `(repo, pr_number, head_sha)`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn handed_over_verdict(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> Result<Option<StatusVerdict>>;

    /// Records `verdict` as handed to the implementing agent for `(repo, pr_number, head_sha)`, replacing the last one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_handed_over_verdict(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        verdict: &StatusVerdict,
    ) -> Result<()>;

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

    /// Records the effect named by `key` with `detail`, and replaces the time and the detail of one already recorded.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn renew_effect(&self, key: &EffectKey, applied_at: u64, detail: &str) -> Result<()>;

    /// Deletes the record of the effect named by `key`, if the ledger has one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn forget_effect(&self, key: &EffectKey) -> Result<()>;

    /// Returns every applied effect of `kind` on `subject`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn applied_effects(&self, kind: EffectKind, subject: &str) -> Result<Vec<AppliedEffect>>;

    /// Returns the applied effect that `key` names, or `None` when the ledger has none.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn applied_effect(&self, key: &EffectKey) -> Result<Option<AppliedEffect>> {
        Ok(self.applied_effects(key.kind, &key.subject)?.into_iter().find(|effect| effect.event == key.event))
    }

    /// Counts the applied effects of `kind` on `subject` across every event.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn count_effects(&self, kind: EffectKind, subject: &str) -> Result<u64>;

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

    /// Returns whether the daemon is set to poll trackers, to stand by paused, or to stand by stopped.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn daemon_polling_state(&self) -> Result<DaemonPollingState>;

    /// Sets the daemon's polling state, recording `updated_at` (Unix epoch seconds), and drops the stop requests the
    /// operator resumed, so a later stop asks those agents again.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn set_daemon_polling_state(&self, state: DaemonPollingState, updated_at: u64) -> Result<()>;

    /// Returns every stop request, resumed ones included, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn stop_requests(&self) -> Result<Vec<StopRequest>>;

    /// Records `request`, unless its terminal already has one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_stop_request(&self, request: &StopRequest) -> Result<()>;

    /// Removes the stop request of `terminal`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn clear_stop_request(&self, terminal: &str) -> Result<()>;

    /// Closes the stop request of `terminal` as resumed at `resumed_at` (Unix epoch seconds), keeping it until the
    /// polling state is next set.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn mark_stop_request_resumed(&self, terminal: &str, resumed_at: u64) -> Result<()>;

    /// Removes each stop request that is for none of the agents in `live`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query or write failure.
    fn drop_closed_stop_requests(&self, live: &[TerminalInfo]) -> Result<()>;
}

/// Pure-RAM store holding per-repository mirror cursors and observed pull requests.
pub trait MirrorStore: Sync {
    /// Loads the cached mirror cursors and observed pull requests for `repo`.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store fails.
    fn load_project_mirror(&self, repo: &RepoId) -> Result<ProjectMirrorState>;

    /// Replaces the cached mirror cursors and observed pull requests for `repo`.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store fails.
    fn save_project_mirror(&self, repo: &RepoId, state: &ProjectMirrorState) -> Result<()>;

    /// Returns the number of the open pull request last observed on `branch` in `repo`, if any.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store fails.
    fn open_pull_request_on_branch(&self, repo: &RepoId, branch: &str) -> Result<Option<u64>>;
}
