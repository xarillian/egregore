#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! SQLite operational ledger implementing durable factory tables of [`LedgerStore`].

mod daemon_state;
mod issue_choices;
mod metrics;
mod query;
mod runs;
mod schema;
mod snags;
mod stage_store;
mod stalls;
mod state;
mod triage;

#[cfg(test)]
mod issue_choices_tests;
#[cfg(test)]
mod stalls_tests;
#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, Transaction, TransactionBehavior};

use egregore_contracts::xdg_path;
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::effect::{AppliedEffect, EffectKey, EffectKind};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    ArchonWorktree, BranchUpdate, ClassifierOverrideStat, DaemonPollingState, IssueId, LedgerStore, OverrideRecord,
    RepoId, Resolution, ReviewVerdicts, SentBackIssue, SnagInput, SnagRecord, StackedBase, StatusVerdict, StopRequest,
    TerminalInfo, TriageVerdictRecord,
};

pub use issue_choices::OpenIssue;
pub use metrics::{
    RecordedIssue, RecordedPullRequest, RecordedRun, RecordedSnag, RecordedStay, RecordedUsageLimit, RecordedVerdict,
    TriageTarget,
};
pub use query::{StateReader, Table};
pub use stage_store::SqliteStageStore;

/// Persistent SQLite ledger backing durable factory telemetry and tuning.
pub struct SqliteLedger {
    pub(crate) conn: Connection,
}

impl fmt::Debug for SqliteLedger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqliteLedger").finish_non_exhaustive()
    }
}

impl SqliteLedger {
    /// Opens or initializes the SQLite ledger at `path` in WAL mode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the parent directory cannot be created or [`Error::Database`] on SQLite failure.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).db()?;
        schema::init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Opens an in-memory SQLite ledger for unit and integration tests.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().db()?;
        schema::init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Returns the default XDG-aligned ledger path (`~/.local/share/egregore/egregore.db`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `XDG_DATA_HOME` and `HOME` are both unset.
    pub fn default_path() -> Result<PathBuf> {
        xdg_path("XDG_DATA_HOME", &[".local", "share"], "egregore.db", "the ledger")
    }
}

/// Converts a SQLite failure into [`Error::Database`].
pub(crate) trait DbResult<T> {
    fn db(self) -> Result<T>;
}

impl<T> DbResult<T> for rusqlite::Result<T> {
    fn db(self) -> Result<T> {
        self.map_err(|err| Error::Database(err.to_string()))
    }
}

/// Begins a transaction that holds the write lock from its start. One that reads first and then writes fails as busy,
/// without waiting, when another connection writes in between.
pub(crate) fn write_transaction(conn: &Connection) -> Result<Transaction<'_>> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate).db()
}

pub(crate) fn pr_number_param(pr_number: u64) -> Result<i64> {
    i64::try_from(pr_number).map_err(|err| Error::Database(format!("PR number out of range: {err}")))
}

pub(crate) fn pr_number_from_sql(pr_number: i64) -> Result<u64> {
    u64::try_from(pr_number).map_err(|err| Error::Database(format!("PR number out of range: {err}")))
}

pub(crate) fn epoch_to_sql(epoch_secs: u64) -> Result<i64> {
    i64::try_from(epoch_secs).map_err(|err| Error::Database(format!("timestamp out of range: {err}")))
}

pub(crate) fn issue_tracker_kind(issue: &IssueId) -> TrackerKind {
    match issue {
        IssueId::GitHub(_) => TrackerKind::GitHub,
        IssueId::GitLab(_) => TrackerKind::GitLab,
        IssueId::Forgejo(_) => TrackerKind::Forgejo,
        IssueId::Linear(_) => TrackerKind::Linear,
    }
}

pub(crate) fn sql_to_epoch(at: i64) -> Result<u64> {
    u64::try_from(at).map_err(|err| Error::Database(format!("timestamp out of range: {err}")))
}

impl LedgerStore for SqliteLedger {
    fn record_triage_verdict(&self, record: &TriageVerdictRecord) -> Result<()> {
        self.do_record_triage_verdict(record)
    }
    fn review_verdicts(&self, repo: &RepoId) -> Result<ReviewVerdicts> {
        self.do_review_verdicts(repo)
    }
    fn issues_sent_back(&self, repo: &RepoId) -> Result<BTreeMap<u64, SentBackIssue>> {
        self.do_issues_sent_back(repo)
    }
    fn record_override(&self, record: &OverrideRecord) -> Result<()> {
        self.do_record_override(record)
    }
    fn held_classifiers_for_sha(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> Result<Option<Vec<String>>> {
        self.do_held_classifiers_for_sha(repo, pr_number, head_sha)
    }
    fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>> {
        self.do_classifier_override_stats()
    }
    fn record_fingerprint(&self, repo: &RepoId, issue: &IssueId, fingerprint: &Fingerprint) -> Result<Fingerprint> {
        self.do_record_fingerprint(repo, issue, fingerprint)
    }
    fn fingerprints(&self, repo: &RepoId, tracker: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>> {
        self.do_fingerprints(repo, tracker)
    }
    fn record_pull_request_fingerprint(
        &self,
        repo: &RepoId,
        pr_number: u64,
        fingerprint: &Fingerprint,
    ) -> Result<Fingerprint> {
        self.do_record_pull_request_fingerprint(repo, pr_number, fingerprint)
    }
    fn pull_request_fingerprints(&self, repo: &RepoId) -> Result<Vec<(u64, Fingerprint)>> {
        self.do_pull_request_fingerprints(repo)
    }
    fn record_archon_worktree(&self, worktree: &ArchonWorktree) -> Result<()> {
        self.do_record_archon_worktree(worktree)
    }
    fn archon_worktrees(&self) -> Result<Vec<ArchonWorktree>> {
        self.do_archon_worktrees()
    }
    fn forget_archon_worktree(&self, repo: &RepoId, branch: &str) -> Result<()> {
        self.do_forget_archon_worktree(repo, branch)
    }
    fn ci_repair_attempts(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> Result<u32> {
        self.do_ci_repair_attempts(repo, pr_number, head_sha)
    }
    fn record_ci_repair_attempt(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        workflow_name: &str,
        failed_at: u64,
    ) -> Result<u32> {
        self.do_record_ci_repair_attempt(repo, pr_number, head_sha, workflow_name, failed_at)
    }
    fn handed_over_verdict(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> Result<Option<StatusVerdict>> {
        self.do_handed_over_verdict(repo, pr_number, head_sha)
    }
    fn record_handed_over_verdict(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        verdict: &StatusVerdict,
    ) -> Result<()> {
        self.do_record_handed_over_verdict(repo, pr_number, head_sha, verdict)
    }
    fn record_resolution(&self, resolution: &Resolution) -> Result<()> {
        self.do_record_resolution(resolution)
    }
    fn resolution_on_branch(&self, repo: &RepoId, branch: &str, tracker: TrackerKind) -> Result<Option<Resolution>> {
        self.do_resolution_on_branch(repo, branch, tracker)
    }
    fn is_effect_applied(&self, key: &EffectKey) -> Result<bool> {
        self.do_is_effect_applied(key)
    }
    fn record_effect(&self, key: &EffectKey, applied_at: u64) -> Result<()> {
        self.do_record_effect(key, applied_at)
    }

    fn renew_effect(&self, key: &EffectKey, applied_at: u64, detail: &str) -> Result<()> {
        self.do_renew_effect(key, applied_at, detail)
    }
    fn forget_effect(&self, key: &EffectKey) -> Result<()> {
        self.do_forget_effect(key)
    }
    fn applied_effects(&self, kind: EffectKind, subject: &str) -> Result<Vec<AppliedEffect>> {
        self.do_applied_effects(kind, subject)
    }
    fn count_effects(&self, kind: EffectKind, subject: &str) -> Result<u64> {
        self.do_count_effects(kind, subject)
    }
    fn record_branch_update(&self, repo: &RepoId, update: &BranchUpdate) -> Result<()> {
        self.do_record_branch_update(repo, update)
    }
    fn latest_branch_updates(&self, repo: &RepoId) -> Result<Vec<BranchUpdate>> {
        self.do_latest_branch_updates(repo)
    }
    fn record_stacked_base(&self, repo: &RepoId, pr_number: u64, base_ref: &str, recorded_at: u64) -> Result<()> {
        self.do_record_stacked_base(repo, pr_number, base_ref, recorded_at)
    }
    fn stacked_bases(&self, repo: &RepoId) -> Result<Vec<StackedBase>> {
        self.do_stacked_bases(repo)
    }
    fn upsert_snag(&self, fingerprint: &str, input: &SnagInput) -> Result<SnagRecord> {
        self.do_upsert_snag(fingerprint, input)
    }
    fn link_snag_issue(&self, fingerprint: &str, issue_number: u64) -> Result<()> {
        self.do_link_snag_issue(fingerprint, issue_number)
    }
    fn list_recent_snags(&self, limit: usize) -> Result<Vec<SnagRecord>> {
        self.do_list_recent_snags(limit)
    }
    fn daemon_polling_state(&self) -> Result<DaemonPollingState> {
        self.load_daemon_polling_state()
    }
    fn set_daemon_polling_state(&self, state: DaemonPollingState, updated_at: u64) -> Result<()> {
        self.store_daemon_polling_state(state, updated_at)
    }
    fn stop_requests(&self) -> Result<Vec<StopRequest>> {
        self.do_stop_requests()
    }
    fn record_stop_request(&self, request: &StopRequest) -> Result<()> {
        self.do_record_stop_request(request)
    }
    fn clear_stop_request(&self, terminal: &str) -> Result<()> {
        self.do_clear_stop_request(terminal)
    }
    fn mark_stop_request_resumed(&self, terminal: &str, resumed_at: u64) -> Result<()> {
        self.do_mark_stop_request_resumed(terminal, resumed_at)
    }
    fn drop_closed_stop_requests(&self, live: &[TerminalInfo]) -> Result<()> {
        self.do_drop_closed_stop_requests(live)
    }
}
