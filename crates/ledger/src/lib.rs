#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! SQLite operational ledger implementing [`LedgerStore`].

mod daemon_state;
mod decisions;
mod runs;
mod schema;
mod snags;
mod stage_store;
mod triage;

#[cfg(test)]
mod tests;

use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension as _, params};

use egregore_domain::config::TrackerKind;
use egregore_domain::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
use egregore_domain::error::{Error, Result};
use egregore_domain::fingerprint::Fingerprint;
use egregore_domain::ports::{
    ActivityMark, BranchUpdate, ClassifierOverrideStat, DaemonPollingState, DecisionFilter, DecisionNotificationRecord,
    DecisionRecord, DeliveryStatus, DigestSnapshot, HeldMessage, IssueId, LedgerStore, NewDecision, OverrideRecord,
    ProjectMirrorState, RepoId, Resolution, RunRecord, SnagInput, SnagRecord, SpecReviewOutcome, SpecSubmission,
    StackedBase, StatusVerdict, TriageVerdictRecord, WatchedState,
};

pub use stage_store::SqliteStageStore;

/// Persistent SQLite ledger backing Egregore telemetry and factory tuning.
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
        let conn = Connection::open(path).map_err(|err| Error::Database(err.to_string()))?;
        schema::init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Opens an in-memory SQLite ledger for unit and integration tests.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(|err| Error::Database(err.to_string()))?;
        schema::init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Returns the default XDG-aligned ledger path (`~/.local/share/egregore/egregore.db`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `XDG_DATA_HOME` and `HOME` are both unset.
    pub fn default_path() -> Result<PathBuf> {
        default_xdg_ledger_path()
    }

    pub(crate) fn load_watched_state(&self, repo_key: &str) -> Result<Option<WatchedState>> {
        let row: Option<(String, String, String)> = self
            .conn
            .query_row(
                "SELECT issue_labels, pr_labels, agent_states FROM observed_watch WHERE repo = ?1",
                params![repo_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        row.map(|(issue_labels, pr_labels, agent_states)| {
            Ok(WatchedState {
                issue_labels: from_json(&issue_labels)?,
                pr_labels: from_json(&pr_labels)?,
                agent_states: from_json(&agent_states)?,
            })
        })
        .transpose()
    }
}

fn default_xdg_ledger_path() -> Result<PathBuf> {
    if let Ok(xdg) = env::var("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        return Ok(PathBuf::from(xdg).join("egregore").join("egregore.db"));
    }
    let home = env::var("HOME")
        .map_err(|err| Error::Config(format!("neither XDG_DATA_HOME nor HOME is set for ledger path: {err}")))?;
    Ok(PathBuf::from(home).join(".local").join("share").join("egregore").join("egregore.db"))
}

pub(crate) fn to_json(value: &impl serde::Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|err| Error::Database(err.to_string()))
}

pub(crate) fn from_json<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T> {
    serde_json::from_str(raw).map_err(|err| Error::Database(err.to_string()))
}

pub(crate) fn pr_number_param(pr_number: u64) -> Result<i64> {
    i64::try_from(pr_number).map_err(|err| Error::Database(format!("PR number out of range: {err}")))
}

pub(crate) fn epoch_to_sql(epoch_secs: u64) -> Result<i64> {
    i64::try_from(epoch_secs).map_err(|err| Error::Database(format!("timestamp out of range: {err}")))
}

pub(crate) fn sql_to_opt_epoch(raw: Option<i64>) -> Result<Option<u64>> {
    raw.map(sql_to_epoch).transpose()
}

pub(crate) fn sql_to_epoch(at: i64) -> Result<u64> {
    u64::try_from(at).map_err(|err| Error::Database(format!("timestamp out of range: {err}")))
}

impl LedgerStore for SqliteLedger {
    fn record_triage_verdict(&self, record: &TriageVerdictRecord) -> Result<()> {
        self.do_record_triage_verdict(record)
    }
    fn record_override(&self, record: &OverrideRecord) -> Result<()> {
        self.do_record_override(record)
    }
    fn held_classifiers_for_sha(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<Option<String>> {
        self.do_held_classifiers_for_sha(repo, pr_number, head_sha)
    }
    fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>> {
        self.do_classifier_override_stats()
    }
    fn record_run_start(&self, record: &RunRecord) -> Result<()> {
        self.do_record_run_start(record)
    }
    fn record_fingerprint(&self, repo: &RepoId, issue: &IssueId, fingerprint: &Fingerprint) -> Result<Fingerprint> {
        self.do_record_fingerprint(repo, issue, fingerprint)
    }
    fn fingerprints(&self, repo: &RepoId, tracker: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>> {
        self.do_fingerprints(repo, tracker)
    }
    fn is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool> {
        self.do_is_harness_in_cooldown(harness, now_epoch_secs)
    }
    fn set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64, reason: &str) -> Result<()> {
        self.do_set_harness_cooldown(harness, until_epoch_secs, reason)
    }
    fn ci_repair_attempts(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<u32> {
        self.do_ci_repair_attempts(repo, pr_number, head_sha)
    }
    fn record_ci_repair_attempt(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        workflow_name: &str,
        failed_at: &str,
    ) -> Result<u32> {
        self.do_record_ci_repair_attempt(repo, pr_number, head_sha, workflow_name, failed_at)
    }
    fn handed_over_verdict(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<Option<StatusVerdict>> {
        self.do_handed_over_verdict(repo, pr_number, head_sha)
    }
    fn record_handed_over_verdict(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        verdict: &StatusVerdict,
    ) -> Result<()> {
        self.do_record_handed_over_verdict(repo, pr_number, head_sha, verdict)
    }
    fn record_spec_submission(&self, submission: &SpecSubmission) -> Result<()> {
        self.do_record_spec_submission(submission)
    }
    fn spec_submitted(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        self.do_spec_submitted(repo, issue, episode)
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
    fn applied_effects(&self, kind: &str, subject: &str) -> Result<Vec<AppliedEffect>> {
        self.do_applied_effects(kind, subject)
    }
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
        self.do_load_agent_activity()
    }
    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()> {
        self.do_save_agent_activity(marks)
    }
    fn count_effects(&self, kind: &str, subject: &str) -> Result<u64> {
        self.do_count_effects(kind, subject)
    }
    fn load_project_mirror(&self, repo: &RepoId) -> Result<ProjectMirrorState> {
        self.do_load_project_mirror(repo)
    }
    fn save_project_mirror(&self, repo: &RepoId, state: &ProjectMirrorState) -> Result<()> {
        self.do_save_project_mirror(repo, state)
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
    fn replace_held_messages(&self, repo: &str, held: &[HeldMessage], at_epoch_secs: u64) -> Result<()> {
        self.do_replace_held_messages(repo, held, at_epoch_secs)
    }
    fn held_messages(&self, repo: &str) -> Result<Vec<(HeldMessage, u64)>> {
        self.do_held_messages(repo)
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
    fn last_digest_cursor(&self) -> Result<Option<String>> {
        self.do_last_digest_cursor()
    }
    fn record_digest_sent(&self, sent_at: &str, cursor_at: &str) -> Result<()> {
        self.do_record_digest_sent(sent_at, cursor_at)
    }
    fn digest_snapshot(&self, since_iso: Option<&str>) -> Result<DigestSnapshot> {
        self.do_digest_snapshot(since_iso)
    }
    fn record_decision(&self, decision: &NewDecision) -> Result<u64> {
        self.do_record_decision(decision)
    }
    fn get_decision(&self, id: u64) -> Result<Option<DecisionRecord>> {
        self.do_get_decision(id)
    }
    fn list_decisions(&self, filter: DecisionFilter) -> Result<Vec<DecisionRecord>> {
        self.do_list_decisions(filter)
    }
    fn pending_decisions_count(&self, repo: &RepoId, issue: &IssueId) -> Result<u64> {
        self.do_pending_decisions_count(repo, issue)
    }
    fn record_decision_answer(
        &self,
        id: u64,
        answer: &str,
        answered_at_epoch_secs: u64,
        delivery: DeliveryStatus,
    ) -> Result<()> {
        self.do_record_decision_answer(id, answer, answered_at_epoch_secs, delivery)
    }
    fn set_decision_delivery(&self, id: u64, delivery: DeliveryStatus) -> Result<()> {
        self.do_set_decision_delivery(id, delivery)
    }
    fn open_pull_request_on_branch(&self, repo: &RepoId, branch: &str) -> Result<Option<u64>> {
        self.do_open_pull_request_on_branch(repo, branch)
    }
    fn effects_of_kind(&self, kind: &str) -> Result<Vec<RecordedEffect>> {
        self.do_effects_of_kind(kind)
    }
    fn is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool> {
        self.do_is_model_in_cooldown(harness, model, now_epoch_secs)
    }
    fn set_model_cooldown(&self, harness: &str, model: &str, until_epoch_secs: u64, reason: &str) -> Result<()> {
        self.do_set_model_cooldown(harness, model, until_epoch_secs, reason)
    }
    fn record_spec_review(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        episode: u64,
        outcome: SpecReviewOutcome,
        reviewed_at_epoch_secs: u64,
    ) -> Result<()> {
        self.do_record_spec_review(repo, issue, episode, outcome, reviewed_at_epoch_secs)
    }
    fn spec_reviewed(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        self.do_spec_reviewed(repo, issue, episode)
    }
    fn record_decision_notification(&self, record: &DecisionNotificationRecord) -> Result<()> {
        self.do_record_decision_notification(record)
    }
    fn list_decision_notifications(&self, channel: &str) -> Result<Vec<DecisionNotificationRecord>> {
        self.do_list_decision_notifications(channel)
    }
    fn notification_cursor(&self, channel: &str, external_channel_id: &str) -> Result<Option<String>> {
        self.do_notification_cursor(channel, external_channel_id)
    }
    fn set_notification_cursor(&self, channel: &str, external_channel_id: &str, cursor: &str) -> Result<()> {
        self.do_set_notification_cursor(channel, external_channel_id, cursor)
    }
    fn daemon_polling_state(&self) -> Result<DaemonPollingState> {
        self.load_daemon_polling_state()
    }
    fn set_daemon_polling_state(&self, state: DaemonPollingState, updated_at: u64) -> Result<()> {
        self.store_daemon_polling_state(state, updated_at)
    }
}
