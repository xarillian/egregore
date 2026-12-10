//! SQLite operational ledger implementing [`LedgerStore`].

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension as _, params};

use egregore_domain::config::{ForgeKind, TrackerKind};
use egregore_domain::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
use egregore_domain::error::{Error, Result};
use egregore_domain::fingerprint::Fingerprint;
use egregore_domain::ports::{
    ActivityMark, BranchUpdate, ClassifierOverrideStat, DecisionAnswer, DecisionFilter, DecisionLinks,
    DecisionNotificationRecord, DecisionRecord, DeliveryStatus, DigestSnapshot, HeldMessage, IssueId, LedgerStore,
    NewDecision, ObservedPr, OverrideRecord, ProjectMirrorState, RepoId, RequestedFile, Resolution, RunRecord,
    SnagInput, SnagKind, SnagRecord, SpecReviewOutcome, SpecSubmission, StackedBase, StatusVerdict,
    TriageVerdictRecord, WatchedState,
};

const SCHEMA_SQL: &str = r"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    issue_number INTEGER NOT NULL,
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    effort TEXT NOT NULL,
    worktree TEXT NOT NULL,
    branch TEXT NOT NULL,
    started_at TEXT NOT NULL,
    ended_at TEXT,
    outcome TEXT
);

CREATE TABLE IF NOT EXISTS triage_verdicts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    repo TEXT NOT NULL,
    target_number INTEGER NOT NULL,
    head_sha TEXT,
    verdict TEXT NOT NULL,
    reasons_json TEXT NOT NULL,
    classifiers_json TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

CREATE TABLE IF NOT EXISTS overrides (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_sha TEXT NOT NULL,
    method TEXT NOT NULL,
    classifiers_json TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    UNIQUE(repo, pr_number, head_sha, method)
);

CREATE TABLE IF NOT EXISTS ci_failures (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_sha TEXT NOT NULL,
    workflow_name TEXT NOT NULL,
    failed_at TEXT NOT NULL,
    repair_attempts INTEGER NOT NULL DEFAULT 0,
    UNIQUE(repo, pr_number, head_sha)
);

CREATE TABLE IF NOT EXISTS verdict_handovers (
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_sha TEXT NOT NULL,
    state TEXT NOT NULL,
    description TEXT NOT NULL,
    creator TEXT,
    handed_over_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, pr_number, head_sha)
);

CREATE TABLE IF NOT EXISTS harness_state (
    harness TEXT PRIMARY KEY,
    active_slots INTEGER NOT NULL DEFAULT 0,
    cooldown_until TEXT,
    last_error TEXT
);

CREATE TABLE IF NOT EXISTS snags (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    fingerprint TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    repo TEXT NOT NULL,
    model TEXT NOT NULL,
    summary TEXT NOT NULL,
    hypothesis TEXT,
    occurrences INTEGER NOT NULL DEFAULT 1,
    github_issue_number INTEGER,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

CREATE TABLE IF NOT EXISTS digests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sent_at TEXT NOT NULL,
    cursor_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS daemon_actions (
    kind TEXT NOT NULL,
    subject TEXT NOT NULL,
    event TEXT NOT NULL,
    applied_at INTEGER NOT NULL,
    PRIMARY KEY (kind, subject, event)
);

CREATE TABLE IF NOT EXISTS spec_submissions (
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    episode INTEGER NOT NULL,
    commit_sha TEXT NOT NULL,
    submitted_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, issue, episode)
);

CREATE TABLE IF NOT EXISTS agent_activity (
    terminal TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    status_message TEXT,
    foreground TEXT,
    since INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS fingerprints (
    repo TEXT NOT NULL,
    tracker_kind TEXT NOT NULL,
    issue TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    minted_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, tracker_kind, issue)
);

CREATE TABLE IF NOT EXISTS resolutions (
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    episode INTEGER NOT NULL,
    branch TEXT NOT NULL,
    resolved_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, issue, episode)
);

CREATE TABLE IF NOT EXISTS mirror_cursors (
    repo TEXT PRIMARY KEY,
    comments_cursor INTEGER,
    closed_prs_cursor INTEGER
);

CREATE TABLE IF NOT EXISTS observed_prs (
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_sha TEXT NOT NULL,
    head_ref TEXT NOT NULL,
    base_ref TEXT NOT NULL,
    ci_key TEXT NOT NULL,
    review_triage_state TEXT,
    review_triage_description TEXT,
    review_triage_creator TEXT,
    PRIMARY KEY (repo, pr_number)
);

CREATE TABLE IF NOT EXISTS branch_updates (
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    old_head_sha TEXT NOT NULL,
    default_tip_sha TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    was_approved INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (repo, pr_number, old_head_sha)
);

CREATE TABLE IF NOT EXISTS observed_watch (
    repo TEXT PRIMARY KEY,
    issue_labels TEXT NOT NULL,
    pr_labels TEXT NOT NULL,
    agent_states TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS stacked_pull_requests (
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    base_ref TEXT NOT NULL,
    recorded_at INTEGER NOT NULL,
    PRIMARY KEY (repo, pr_number, base_ref)
);

CREATE TABLE IF NOT EXISTS held_messages (
    repo TEXT NOT NULL,
    terminal TEXT NOT NULL,
    about TEXT NOT NULL,
    reason TEXT NOT NULL,
    held_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS decisions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    tracker_kind TEXT NOT NULL,
    issue TEXT NOT NULL,
    terminal TEXT NOT NULL,
    question TEXT NOT NULL,
    options_json TEXT NOT NULL,
    recommendation TEXT NOT NULL,
    context TEXT NOT NULL,
    asked_at INTEGER NOT NULL,
    answer TEXT,
    answered_at INTEGER,
    delivery TEXT
);

CREATE TABLE IF NOT EXISTS model_cooldowns (
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    cooldown_until INTEGER NOT NULL,
    last_error TEXT NOT NULL,
    PRIMARY KEY (harness, model)
);

CREATE TABLE IF NOT EXISTS spec_reviews (
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    episode INTEGER NOT NULL,
    outcome TEXT NOT NULL,
    reviewed_at INTEGER NOT NULL,
    PRIMARY KEY (repo, issue, episode)
);

CREATE TABLE IF NOT EXISTS decision_notifications (
    decision_id INTEGER NOT NULL,
    channel TEXT NOT NULL,
    external_channel_id TEXT NOT NULL,
    external_message_id TEXT NOT NULL,
    PRIMARY KEY (decision_id, channel)
);

CREATE TABLE IF NOT EXISTS notification_cursors (
    channel TEXT NOT NULL,
    external_channel_id TEXT NOT NULL,
    cursor TEXT NOT NULL,
    PRIMARY KEY (channel, external_channel_id)
);
";

/// Persistent SQLite ledger backing Egregore telemetry and factory tuning.
pub struct SqliteLedger {
    conn: Connection,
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
        init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Opens an in-memory SQLite ledger for unit and integration tests.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(|err| Error::Database(err.to_string()))?;
        init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Returns the default XDG-aligned ledger path (`~/.local/share/egregore/egregore.db`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `XDG_DATA_HOME` and `HOME` are both unset.
    pub fn default_path() -> Result<PathBuf> {
        crate::xdg_path("XDG_DATA_HOME", &[".local", "share"], "egregore.db", "ledger path")
    }

    fn load_watched_state(&self, repo_key: &str) -> Result<Option<WatchedState>> {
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

/// Runs the baseline schema and idempotently adds columns introduced in newer releases.
fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_SQL).map_err(|err| Error::Database(err.to_string()))?;
    ensure_column(conn, "verdict_handovers", "creator", "TEXT")?;
    ensure_column(conn, "observed_prs", "review_triage_creator", "TEXT")?;
    ensure_column(conn, "branch_updates", "was_approved", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(conn, "decisions", "why", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(conn, "decisions", "files_json", "TEXT NOT NULL DEFAULT '[]'")?;
    ensure_column(conn, "decisions", "forge", "TEXT")?;
    ensure_column(conn, "decisions", "repo_web_url", "TEXT")?;
    ensure_column(conn, "decisions", "issue_url", "TEXT")?;
    ensure_column(conn, "decisions", "issue_title", "TEXT")?;
    Ok(())
}

fn ensure_column(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<()> {
    let mut stmt =
        conn.prepare(&format!("PRAGMA table_info({table})")).map_err(|err| Error::Database(err.to_string()))?;
    let mut rows = stmt.query([]).map_err(|err| Error::Database(err.to_string()))?;
    while let Some(row) = rows.next().map_err(|err| Error::Database(err.to_string()))? {
        let name: String = row.get(1).map_err(|err| Error::Database(err.to_string()))?;
        if name == column {
            return Ok(());
        }
    }
    conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"), [])
        .map_err(|err| Error::Database(err.to_string()))?;
    Ok(())
}

/// Saves `watched` for `repo_key`, or deletes the row when there is no baseline.
fn save_watched_state(conn: &Connection, repo_key: &str, watched: Option<&WatchedState>) -> Result<()> {
    let Some(watched) = watched else {
        conn.execute("DELETE FROM observed_watch WHERE repo = ?1", params![repo_key])
            .map_err(|err| Error::Database(err.to_string()))?;
        return Ok(());
    };
    conn.execute(
        "INSERT INTO observed_watch (repo, issue_labels, pr_labels, agent_states) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(repo) DO UPDATE SET
             issue_labels = excluded.issue_labels,
             pr_labels = excluded.pr_labels,
             agent_states = excluded.agent_states",
        params![
            repo_key,
            to_json(&watched.issue_labels)?,
            to_json(&watched.pr_labels)?,
            to_json(&watched.agent_states)?
        ],
    )
    .map_err(|err| Error::Database(err.to_string()))?;
    Ok(())
}

fn to_json(value: &impl serde::Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|err| Error::Database(format!("encode watched state: {err}")))
}

fn from_json<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T> {
    serde_json::from_str(raw).map_err(|err| Error::Database(format!("decode watched state: {err}")))
}

impl LedgerStore for SqliteLedger {
    fn record_triage_verdict(&self, record: &TriageVerdictRecord) -> Result<()> {
        let target_number = i64::try_from(record.target_number)
            .map_err(|err| Error::Validation(format!("target number out of range: {err}")))?;
        self.conn
            .execute(
                "INSERT INTO triage_verdicts (kind, repo, target_number, head_sha, verdict, reasons_json, classifiers_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    record.kind,
                    record.repo,
                    target_number,
                    record.head_sha,
                    record.verdict,
                    record.reasons_json,
                    record.classifiers_json,
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn record_override(&self, record: &OverrideRecord) -> Result<()> {
        let pr_number = i64::try_from(record.pr_number)
            .map_err(|err| Error::Validation(format!("PR number out of range: {err}")))?;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO overrides (repo, pr_number, head_sha, method, classifiers_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![record.repo, pr_number, record.head_sha, record.method, record.classifiers_json],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn held_classifiers_for_sha(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<Option<String>> {
        let pr_i64 =
            i64::try_from(pr_number).map_err(|err| Error::Validation(format!("PR number out of range: {err}")))?;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT classifiers_json
                 FROM triage_verdicts
                 WHERE kind = 'review' AND repo = ?1 AND target_number = ?2 AND head_sha = ?3 AND verdict = 'action_required'
                 ORDER BY id DESC
                 LIMIT 1",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut rows = stmt.query(params![repo, pr_i64, head_sha]).map_err(|err| Error::Database(err.to_string()))?;
        match rows.next().map_err(|err| Error::Database(err.to_string()))? {
            Some(row) => Ok(Some(row.get(0).map_err(|err| Error::Database(err.to_string()))?)),
            None => Ok(None),
        }
    }

    fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>> {
        let mut counts: BTreeMap<(String, String), (u64, u64)> = BTreeMap::new();

        let mut verdict_stmt = self
            .conn
            .prepare(
                "SELECT repo, classifiers_json FROM triage_verdicts WHERE kind = 'review' AND verdict = 'action_required'",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut verdict_rows = verdict_stmt.query([]).map_err(|err| Error::Database(err.to_string()))?;
        while let Some(row) = verdict_rows.next().map_err(|err| Error::Database(err.to_string()))? {
            let repo: String = row.get(0).map_err(|err| Error::Database(err.to_string()))?;
            let raw_json: String = row.get(1).map_err(|err| Error::Database(err.to_string()))?;
            let held: Vec<String> = serde_json::from_str(&raw_json)
                .map_err(|err| Error::Database(format!("corrupt classifiers_json in triage_verdicts: {err}")))?;
            for classifier in held {
                let entry = counts.entry((repo.clone(), classifier)).or_insert((0, 0));
                entry.0 += 1;
            }
        }

        let mut override_stmt = self
            .conn
            .prepare("SELECT repo, classifiers_json FROM overrides")
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut override_rows = override_stmt.query([]).map_err(|err| Error::Database(err.to_string()))?;
        while let Some(row) = override_rows.next().map_err(|err| Error::Database(err.to_string()))? {
            let repo: String = row.get(0).map_err(|err| Error::Database(err.to_string()))?;
            let raw_json: String = row.get(1).map_err(|err| Error::Database(err.to_string()))?;
            let held: Vec<String> = serde_json::from_str(&raw_json)
                .map_err(|err| Error::Database(format!("corrupt classifiers_json in overrides: {err}")))?;
            for classifier in held {
                let entry = counts.entry((repo.clone(), classifier)).or_insert((0, 0));
                entry.1 += 1;
            }
        }

        let mut stats: Vec<ClassifierOverrideStat> = counts
            .into_iter()
            .map(|((repo, classifier), (holds, overrides))| ClassifierOverrideStat {
                repo,
                classifier,
                holds,
                overrides,
            })
            .collect();
        stats.sort_by(|a, b| b.overrides.cmp(&a.overrides).then_with(|| b.holds.cmp(&a.holds)));
        Ok(stats)
    }

    fn record_run_start(&self, record: &RunRecord) -> Result<()> {
        let issue_num = i64::try_from(record.issue_number)
            .map_err(|err| Error::Validation(format!("issue number out of range: {err}")))?;
        self.conn
            .execute(
                "INSERT INTO runs (repo, issue_number, harness, model, effort, worktree, branch, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    record.repo,
                    issue_num,
                    record.harness,
                    record.model,
                    record.effort,
                    record.worktree,
                    record.branch,
                    record.started_at,
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn record_fingerprint(&self, repo: &RepoId, issue: &IssueId, fingerprint: &Fingerprint) -> Result<Fingerprint> {
        let (repo, tracker, issue) = (repo.to_string(), issue_tracker_kind(issue).as_str(), issue.to_string());
        self.conn
            .execute(
                "INSERT INTO fingerprints (repo, tracker_kind, issue, fingerprint) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(repo, tracker_kind, issue) DO NOTHING",
                params![repo, tracker, issue, fingerprint.as_str()],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let stored: String = self
            .conn
            .query_row(
                "SELECT fingerprint FROM fingerprints WHERE repo = ?1 AND tracker_kind = ?2 AND issue = ?3",
                params![repo, tracker, issue],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        parse_fingerprint(&stored)
    }

    fn fingerprints(&self, repo: &RepoId, tracker: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT issue, fingerprint FROM fingerprints WHERE repo = ?1 AND tracker_kind = ?2 ORDER BY issue")
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![repo.to_string(), tracker.as_str()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut fingerprints = Vec::new();
        for row in rows {
            let (issue, fingerprint) = row.map_err(|err| Error::Database(err.to_string()))?;
            fingerprints.push((IssueId::parse_for_tracker(&issue, tracker)?, parse_fingerprint(&fingerprint)?));
        }
        Ok(fingerprints)
    }

    fn is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool> {
        let mut stmt = self
            .conn
            .prepare("SELECT cooldown_until FROM harness_state WHERE harness = ?1")
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut rows = stmt.query(params![harness]).map_err(|err| Error::Database(err.to_string()))?;
        let Some(row) = rows.next().map_err(|err| Error::Database(err.to_string()))? else {
            return Ok(false);
        };
        let until: Option<String> = row.get(0).map_err(|err| Error::Database(err.to_string()))?;
        Ok(until.and_then(|s| s.parse::<u64>().ok()).is_some_and(|deadline| now_epoch_secs < deadline))
    }

    fn set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64, reason: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO harness_state (harness, active_slots, cooldown_until, last_error)
                 VALUES (?1, 0, ?2, ?3)
                 ON CONFLICT(harness) DO UPDATE SET cooldown_until = excluded.cooldown_until, last_error = excluded.last_error",
                params![harness, until_epoch_secs.to_string(), reason],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn ci_repair_attempts(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<u32> {
        let pr_i64 =
            i64::try_from(pr_number).map_err(|err| Error::Validation(format!("PR number out of range: {err}")))?;
        let count: Option<i64> = self
            .conn
            .query_row(
                "SELECT repair_attempts FROM ci_failures WHERE repo = ?1 AND pr_number = ?2 AND head_sha = ?3",
                params![repo, pr_i64, head_sha],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(count.and_then(|v| u32::try_from(v).ok()).unwrap_or(0))
    }

    fn record_ci_repair_attempt(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        workflow_name: &str,
        failed_at: &str,
    ) -> Result<u32> {
        let pr_i64 =
            i64::try_from(pr_number).map_err(|err| Error::Validation(format!("PR number out of range: {err}")))?;
        let updated: i64 = self
            .conn
            .query_row(
                "INSERT INTO ci_failures (repo, pr_number, head_sha, workflow_name, failed_at, repair_attempts)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1)
                 ON CONFLICT(repo, pr_number, head_sha) DO UPDATE SET
                     repair_attempts = ci_failures.repair_attempts + 1,
                     failed_at = excluded.failed_at
                 RETURNING repair_attempts",
                params![repo, pr_i64, head_sha, workflow_name, failed_at],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        u32::try_from(updated).map_err(|err| Error::Database(format!("repair attempt count overflow: {err}")))
    }

    fn handed_over_verdict(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<Option<StatusVerdict>> {
        self.conn
            .query_row(
                "SELECT state, description, creator FROM verdict_handovers WHERE repo = ?1 AND pr_number = ?2 AND head_sha = ?3",
                params![repo, pr_number_param(pr_number)?, head_sha],
                |r| Ok(StatusVerdict { state: r.get(0)?, description: r.get(1)?, creator: r.get(2)? }),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))
    }

    fn record_handed_over_verdict(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        verdict: &StatusVerdict,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO verdict_handovers (repo, pr_number, head_sha, state, description, creator)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(repo, pr_number, head_sha) DO UPDATE SET
                     state = excluded.state,
                     description = excluded.description,
                     creator = excluded.creator,
                     handed_over_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
                params![
                    repo,
                    pr_number_param(pr_number)?,
                    head_sha,
                    verdict.state,
                    verdict.description,
                    verdict.creator
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn record_spec_submission(&self, submission: &SpecSubmission) -> Result<()> {
        let SpecSubmission { repo, issue, episode, commit } = submission;
        let episode =
            i64::try_from(*episode).map_err(|err| Error::Database(format!("claim episode overflow: {err}")))?;
        self.conn
            .execute(
                "INSERT INTO spec_submissions (repo, issue, episode, commit_sha) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(repo, issue, episode) DO UPDATE SET
                     commit_sha = excluded.commit_sha,
                     submitted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
                params![repo.to_string(), issue.to_string(), episode, commit],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn spec_submitted(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        let episode =
            i64::try_from(episode).map_err(|err| Error::Database(format!("claim episode overflow: {err}")))?;
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM spec_submissions WHERE repo = ?1 AND issue = ?2 AND episode = ?3)",
                params![repo.to_string(), issue.to_string(), episode],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))
    }

    fn record_resolution(&self, resolution: &Resolution) -> Result<()> {
        let Resolution { repo, issue, episode, branch } = resolution;
        let episode =
            i64::try_from(*episode).map_err(|err| Error::Database(format!("claim episode overflow: {err}")))?;
        self.conn
            .execute(
                "INSERT INTO resolutions (repo, issue, episode, branch) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(repo, issue, episode) DO UPDATE SET
                     branch = excluded.branch,
                     resolved_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
                params![repo.to_string(), issue.to_string(), episode, branch],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn resolution_on_branch(&self, repo: &RepoId, branch: &str, tracker: TrackerKind) -> Result<Option<Resolution>> {
        let row: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT issue, episode FROM resolutions WHERE repo = ?1 AND branch = ?2
                 ORDER BY resolved_at DESC, episode DESC LIMIT 1",
                params![repo.to_string(), branch],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        let Some((issue, episode)) = row else {
            return Ok(None);
        };
        let episode =
            u64::try_from(episode).map_err(|err| Error::Database(format!("negative claim episode: {err}")))?;
        Ok(Some(Resolution {
            repo: repo.clone(),
            issue: IssueId::parse_for_tracker(&issue, tracker)?,
            episode,
            branch: branch.to_owned(),
        }))
    }

    fn is_effect_applied(&self, key: &EffectKey) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM daemon_actions WHERE kind = ?1 AND subject = ?2 AND event = ?3)",
                params![key.kind, key.subject, key.event],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))
    }

    fn record_effect(&self, key: &EffectKey, applied_at: u64) -> Result<()> {
        let applied_at = epoch_to_sql(applied_at)?;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO daemon_actions (kind, subject, event, applied_at) VALUES (?1, ?2, ?3, ?4)",
                params![key.kind, key.subject, key.event, applied_at],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn applied_effects(&self, kind: &str, subject: &str) -> Result<Vec<AppliedEffect>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT event, applied_at FROM daemon_actions WHERE kind = ?1 AND subject = ?2 ORDER BY applied_at, event",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![kind, subject], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut effects = Vec::new();
        for row in rows {
            let (event, applied_at) = row.map_err(|err| Error::Database(err.to_string()))?;
            effects.push(AppliedEffect { event, applied_at: sql_to_epoch(applied_at)? });
        }
        Ok(effects)
    }

    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
        let mut stmt = self
            .conn
            .prepare("SELECT terminal, state, status_message, foreground, since FROM agent_activity ORDER BY terminal")
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    ActivityMark {
                        terminal: r.get(0)?,
                        state: r.get(1)?,
                        status_message: r.get(2)?,
                        foreground: r.get(3)?,
                        since: 0,
                    },
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut marks = Vec::new();
        for row in rows {
            let (mark, since) = row.map_err(|err| Error::Database(err.to_string()))?;
            marks.push(ActivityMark { since: sql_to_epoch(since)?, ..mark });
        }
        Ok(marks)
    }

    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()> {
        let tx = self.conn.unchecked_transaction().map_err(|err| Error::Database(err.to_string()))?;
        tx.execute("DELETE FROM agent_activity", []).map_err(|err| Error::Database(err.to_string()))?;
        for mark in marks {
            tx.execute(
                "INSERT INTO agent_activity (terminal, state, status_message, foreground, since) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![mark.terminal, mark.state, mark.status_message, mark.foreground, epoch_to_sql(mark.since)?],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        }
        tx.commit().map_err(|err| Error::Database(err.to_string()))
    }

    fn count_effects(&self, kind: &str, subject: &str) -> Result<u64> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM daemon_actions WHERE kind = ?1 AND subject = ?2",
                params![kind, subject],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        u64::try_from(count).map_err(|err| Error::Database(format!("negative effect count: {err}")))
    }

    fn load_project_mirror(&self, repo: &RepoId) -> Result<ProjectMirrorState> {
        let repo_key = repo.to_string();
        let cursors: Option<(Option<i64>, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT comments_cursor, closed_prs_cursor FROM mirror_cursors WHERE repo = ?1",
                params![repo_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        let (comments_cursor, closed_prs_cursor) = match cursors {
            Some((c, p)) => (sql_to_opt_epoch(c)?, sql_to_opt_epoch(p)?),
            None => (None, None),
        };

        let mut stmt = self
            .conn
            .prepare(
                "SELECT pr_number, head_sha, head_ref, base_ref, ci_key, review_triage_state, review_triage_description, review_triage_creator
                 FROM observed_prs WHERE repo = ?1 ORDER BY pr_number",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut rows = stmt.query(params![repo_key]).map_err(|err| Error::Database(err.to_string()))?;
        let mut observed_prs = Vec::new();
        while let Some(row) = rows.next().map_err(|err| Error::Database(err.to_string()))? {
            let number_i64: i64 = row.get(0).map_err(|err| Error::Database(err.to_string()))?;
            let number = u64::try_from(number_i64).map_err(|err| Error::Database(format!("PR number error: {err}")))?;
            let state: Option<String> = row.get(5).map_err(|err| Error::Database(err.to_string()))?;
            let description: Option<String> = row.get(6).map_err(|err| Error::Database(err.to_string()))?;
            let creator: Option<String> = row.get(7).map_err(|err| Error::Database(err.to_string()))?;
            let review_triage =
                state.map(|state| StatusVerdict { state, description: description.unwrap_or_default(), creator });
            observed_prs.push(ObservedPr {
                number,
                head_sha: row.get(1).map_err(|err| Error::Database(err.to_string()))?,
                head_ref: row.get(2).map_err(|err| Error::Database(err.to_string()))?,
                base_ref: row.get(3).map_err(|err| Error::Database(err.to_string()))?,
                ci_key: row.get(4).map_err(|err| Error::Database(err.to_string()))?,
                review_triage,
            });
        }

        let watched = self.load_watched_state(&repo_key)?;
        Ok(ProjectMirrorState { comments_cursor, closed_prs_cursor, observed_prs, watched })
    }

    fn save_project_mirror(&self, repo: &RepoId, state: &ProjectMirrorState) -> Result<()> {
        let repo_key = repo.to_string();
        let comments_cursor = state.comments_cursor.map(epoch_to_sql).transpose()?;
        let closed_prs_cursor = state.closed_prs_cursor.map(epoch_to_sql).transpose()?;
        let tx = self.conn.unchecked_transaction().map_err(|err| Error::Database(err.to_string()))?;
        tx.execute(
            "INSERT INTO mirror_cursors (repo, comments_cursor, closed_prs_cursor) VALUES (?1, ?2, ?3)
             ON CONFLICT(repo) DO UPDATE SET
                 comments_cursor = excluded.comments_cursor,
                 closed_prs_cursor = excluded.closed_prs_cursor",
            params![repo_key, comments_cursor, closed_prs_cursor],
        )
        .map_err(|err| Error::Database(err.to_string()))?;
        tx.execute("DELETE FROM observed_prs WHERE repo = ?1", params![repo_key])
            .map_err(|err| Error::Database(err.to_string()))?;
        for pr in &state.observed_prs {
            let number =
                i64::try_from(pr.number).map_err(|err| Error::Validation(format!("PR number overflow: {err}")))?;
            let triage_state = pr.review_triage.as_ref().map(|v| v.state.as_str());
            let triage_desc = pr.review_triage.as_ref().map(|v| v.description.as_str());
            let triage_creator = pr.review_triage.as_ref().and_then(|v| v.creator.as_deref());
            tx.execute(
                "INSERT INTO observed_prs (
                    repo, pr_number, head_sha, head_ref, base_ref, ci_key, review_triage_state, review_triage_description, review_triage_creator
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    repo_key,
                    number,
                    pr.head_sha,
                    pr.head_ref,
                    pr.base_ref,
                    pr.ci_key,
                    triage_state,
                    triage_desc,
                    triage_creator
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        }
        save_watched_state(&tx, &repo_key, state.watched.as_ref())?;
        tx.commit().map_err(|err| Error::Database(err.to_string()))
    }

    fn record_branch_update(&self, repo: &RepoId, update: &BranchUpdate) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO branch_updates (repo, pr_number, old_head_sha, default_tip_sha, updated_at, was_approved)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(repo, pr_number, old_head_sha) DO UPDATE SET
                     default_tip_sha = excluded.default_tip_sha,
                     updated_at = excluded.updated_at,
                     was_approved = excluded.was_approved",
                params![
                    repo.to_string(),
                    pr_number_param(update.pr_number)?,
                    update.old_head_sha,
                    update.default_tip_sha,
                    epoch_to_sql(update.updated_at)?,
                    i64::from(update.was_approved)
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn latest_branch_updates(&self, repo: &RepoId) -> Result<Vec<BranchUpdate>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT pr_number, old_head_sha, default_tip_sha, updated_at, was_approved FROM branch_updates AS b
                 WHERE repo = ?1 AND rowid = (
                     SELECT rowid FROM branch_updates
                     WHERE repo = b.repo AND pr_number = b.pr_number
                     ORDER BY updated_at DESC, rowid DESC LIMIT 1
                 )
                 ORDER BY pr_number",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![repo.to_string()], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(|err| Error::Database(err.to_string()))?;
        rows.map(|row| {
            let (number, old_head_sha, default_tip_sha, at, approved) =
                row.map_err(|err| Error::Database(err.to_string()))?;
            let pr_number = u64::try_from(number).map_err(|err| Error::Database(format!("PR number error: {err}")))?;
            let updated_at = u64::try_from(at).map_err(|err| Error::Database(format!("negative timestamp: {err}")))?;
            Ok(BranchUpdate { pr_number, old_head_sha, default_tip_sha, updated_at, was_approved: approved != 0 })
        })
        .collect()
    }

    fn record_stacked_base(&self, repo: &RepoId, pr_number: u64, base_ref: &str, recorded_at: u64) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO stacked_pull_requests (repo, pr_number, base_ref, recorded_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![repo.to_string(), pr_number_param(pr_number)?, base_ref, epoch_to_sql(recorded_at)?],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn stacked_bases(&self, repo: &RepoId) -> Result<Vec<StackedBase>> {
        let mut stmt = self
            .conn
            .prepare("SELECT pr_number, base_ref FROM stacked_pull_requests WHERE repo = ?1 ORDER BY pr_number, recorded_at, base_ref")
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![repo.to_string()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(|err| Error::Database(err.to_string()))?;
        rows.map(|row| {
            let (number, base_ref) = row.map_err(|err| Error::Database(err.to_string()))?;
            let pr_number = u64::try_from(number).map_err(|err| Error::Database(format!("PR number error: {err}")))?;
            Ok(StackedBase { pr_number, base_ref })
        })
        .collect()
    }

    fn replace_held_messages(&self, repo: &str, held: &[HeldMessage], at_epoch_secs: u64) -> Result<()> {
        let held_since: BTreeMap<(String, String), u64> = self
            .held_messages(repo)?
            .into_iter()
            .map(|(message, held_at)| ((message.terminal, message.about), held_at))
            .collect();
        let tx = self.conn.unchecked_transaction().map_err(|err| Error::Database(err.to_string()))?;
        tx.execute("DELETE FROM held_messages WHERE repo = ?1", params![repo])
            .map_err(|err| Error::Database(err.to_string()))?;
        for message in held {
            let key = (message.terminal.clone(), message.about.clone());
            let held_at = held_since.get(&key).copied().unwrap_or(at_epoch_secs);
            tx.execute(
                "INSERT INTO held_messages (repo, terminal, about, reason, held_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![repo, message.terminal, message.about, message.reason, epoch_to_sql(held_at)?],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        }
        tx.commit().map_err(|err| Error::Database(err.to_string()))
    }

    fn held_messages(&self, repo: &str) -> Result<Vec<(HeldMessage, u64)>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT terminal, about, reason, held_at FROM held_messages WHERE repo = ?1
                 ORDER BY held_at, terminal, about",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![repo], |r| {
                let message = HeldMessage { terminal: r.get(0)?, about: r.get(1)?, reason: r.get(2)? };
                Ok((message, r.get::<_, i64>(3)?))
            })
            .map_err(|err| Error::Database(err.to_string()))?;
        rows.map(|row| {
            let (message, held_at) = row.map_err(|err| Error::Database(err.to_string()))?;
            let held_at =
                u64::try_from(held_at).map_err(|err| Error::Database(format!("negative timestamp: {err}")))?;
            Ok((message, held_at))
        })
        .collect()
    }

    fn upsert_snag(&self, fingerprint: &str, input: &SnagInput) -> Result<SnagRecord> {
        let row = self
            .conn
            .query_row(
                "INSERT INTO snags (fingerprint, kind, repo, model, summary, hypothesis)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(fingerprint) DO UPDATE SET
                     occurrences = snags.occurrences + 1,
                     model = excluded.model,
                     hypothesis = COALESCE(excluded.hypothesis, snags.hypothesis),
                     updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                 RETURNING fingerprint, kind, repo, model, summary, hypothesis, occurrences, github_issue_number, updated_at",
                params![fingerprint, input.kind.as_str(), input.repo, input.model, input.summary, input.hypothesis],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                        r.get::<_, String>(8)?,
                    ))
                },
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(SnagRecord {
            fingerprint: row.0,
            kind: parse_snag_kind(&row.1),
            repo: row.2,
            model: row.3,
            summary: row.4,
            hypothesis: row.5,
            occurrences: u64::try_from(row.6.max(0)).unwrap_or(1),
            github_issue_number: row.7.and_then(|n| u64::try_from(n).ok()),
            updated_at: row.8,
        })
    }

    fn link_snag_issue(&self, fingerprint: &str, issue_number: u64) -> Result<()> {
        let num = i64::try_from(issue_number)
            .map_err(|err| Error::Validation(format!("issue number out of range: {err}")))?;
        self.conn
            .execute(
                "UPDATE snags SET github_issue_number = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE fingerprint = ?2",
                params![num, fingerprint],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn list_recent_snags(&self, limit: usize) -> Result<Vec<SnagRecord>> {
        let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT fingerprint, kind, repo, model, summary, hypothesis, occurrences, github_issue_number, updated_at
                 FROM snags
                 ORDER BY updated_at DESC, id DESC
                 LIMIT ?1",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut rows = stmt.query([limit_i]).map_err(|err| Error::Database(err.to_string()))?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().map_err(|err| Error::Database(err.to_string()))? {
            let kind_str: String = r.get(1).map_err(|err| Error::Database(err.to_string()))?;
            let occ: i64 = r.get(6).map_err(|err| Error::Database(err.to_string()))?;
            let issue_num: Option<i64> = r.get(7).map_err(|err| Error::Database(err.to_string()))?;
            out.push(SnagRecord {
                fingerprint: r.get(0).map_err(|err| Error::Database(err.to_string()))?,
                kind: parse_snag_kind(&kind_str),
                repo: r.get(2).map_err(|err| Error::Database(err.to_string()))?,
                model: r.get(3).map_err(|err| Error::Database(err.to_string()))?,
                summary: r.get(4).map_err(|err| Error::Database(err.to_string()))?,
                hypothesis: r.get(5).map_err(|err| Error::Database(err.to_string()))?,
                occurrences: u64::try_from(occ.max(0)).unwrap_or(1),
                github_issue_number: issue_num.and_then(|n| u64::try_from(n).ok()),
                updated_at: r.get(8).map_err(|err| Error::Database(err.to_string()))?,
            });
        }
        Ok(out)
    }

    fn last_digest_cursor(&self) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT cursor_at FROM digests ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
            .optional()
            .map_err(|err| Error::Database(err.to_string()))
    }

    fn record_digest_sent(&self, sent_at: &str, cursor_at: &str) -> Result<()> {
        self.conn
            .execute("INSERT INTO digests (sent_at, cursor_at) VALUES (?1, ?2)", params![sent_at, cursor_at])
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn digest_snapshot(&self, since_iso: Option<&str>) -> Result<DigestSnapshot> {
        let cutoff = since_iso.unwrap_or("1970-01-01T00:00:00Z");
        let runs_started: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM runs WHERE started_at >= ?1", [cutoff], |r| r.get(0))
            .map_err(|err| Error::Database(err.to_string()))?;
        let issue_triages: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM triage_verdicts WHERE kind = 'issue' AND created_at >= ?1",
                [cutoff],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let review_triages: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM triage_verdicts WHERE kind = 'review' AND created_at >= ?1",
                [cutoff],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let ci_repairs: i64 = self
            .conn
            .query_row("SELECT COALESCE(SUM(repair_attempts), 0) FROM ci_failures", [], |r| r.get(0))
            .map_err(|err| Error::Database(err.to_string()))?;
        let override_stats = self.classifier_override_stats()?;
        let recent_snags = self.list_recent_snags(10)?;

        Ok(DigestSnapshot {
            since: since_iso.map(str::to_owned),
            runs_started: u64::try_from(runs_started.max(0)).unwrap_or(0),
            issue_triages: u64::try_from(issue_triages.max(0)).unwrap_or(0),
            review_triages: u64::try_from(review_triages.max(0)).unwrap_or(0),
            ci_repairs: u64::try_from(ci_repairs.max(0)).unwrap_or(0),
            override_stats,
            recent_snags,
        })
    }

    fn record_decision(&self, decision: &NewDecision) -> Result<u64> {
        let tracker_kind = issue_tracker_kind(&decision.issue);
        let options_json = serde_json::to_string(&decision.options)
            .map_err(|err| Error::Database(format!("failed to encode decision options: {err}")))?;
        let files_json = serde_json::to_string(&decision.files)
            .map_err(|err| Error::Database(format!("failed to encode requested files: {err}")))?;
        let asked_at = epoch_to_sql(decision.asked_at_epoch_secs)?;
        let links = &decision.links;
        self.conn
            .execute(
                "INSERT INTO decisions
                 (repo, tracker_kind, issue, terminal, question, why, options_json, recommendation, context,
                  files_json, forge, repo_web_url, issue_url, issue_title, asked_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![
                    decision.repo.to_string(),
                    tracker_kind.as_str(),
                    decision.issue.to_string(),
                    decision.terminal,
                    decision.question,
                    decision.why,
                    options_json,
                    decision.recommendation,
                    decision.context,
                    files_json,
                    links.forge.map(ForgeKind::as_str),
                    links.repo_web_url,
                    links.issue_url,
                    links.issue_title,
                    asked_at,
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        u64::try_from(self.conn.last_insert_rowid())
            .map_err(|err| Error::Database(format!("invalid decision rowid: {err}")))
    }

    fn get_decision(&self, id: u64) -> Result<Option<DecisionRecord>> {
        let row = self
            .conn
            .query_row(
                &format!("SELECT {DECISION_COLUMNS} FROM decisions WHERE id = ?1"),
                params![decision_id_param(id)?],
                RawDecisionRow::read,
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        row.map(decode_decision_row).transpose()
    }

    fn list_decisions(&self, filter: DecisionFilter) -> Result<Vec<DecisionRecord>> {
        let filter_clause = match filter {
            DecisionFilter::PendingOnly => "WHERE answer IS NULL",
            DecisionFilter::All => "",
        };
        let sql = format!("SELECT {DECISION_COLUMNS} FROM decisions {filter_clause} ORDER BY asked_at ASC, id ASC");
        let mut stmt = self.conn.prepare(&sql).map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt.query_map([], RawDecisionRow::read).map_err(|err| Error::Database(err.to_string()))?;
        let mut decisions = Vec::new();
        for row in rows {
            let raw = row.map_err(|err| Error::Database(err.to_string()))?;
            decisions.push(decode_decision_row(raw)?);
        }
        Ok(decisions)
    }

    fn pending_decisions_count(&self, repo: &RepoId, issue: &IssueId) -> Result<u64> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM decisions WHERE repo = ?1 AND tracker_kind = ?2 AND issue = ?3 AND answer IS NULL",
                params![repo.to_string(), issue_tracker_kind(issue).as_str(), issue.to_string()],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        u64::try_from(count.max(0)).map_err(|err| Error::Database(format!("negative count: {err}")))
    }

    fn record_decision_answer(
        &self,
        id: u64,
        answer: &str,
        answered_at_epoch_secs: u64,
        delivery: DeliveryStatus,
    ) -> Result<()> {
        let changed = self
            .conn
            .execute(
                "UPDATE decisions
                 SET answer = ?1, answered_at = ?2, delivery = ?3
                 WHERE id = ?4 AND answer IS NULL",
                params![answer, epoch_to_sql(answered_at_epoch_secs)?, delivery.as_str(), decision_id_param(id)?],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        if changed != 1 {
            return Err(Error::Database(format!("decision {id} could not be updated as pending")));
        }
        Ok(())
    }

    fn set_decision_delivery(&self, id: u64, delivery: DeliveryStatus) -> Result<()> {
        let changed = self
            .conn
            .execute(
                "UPDATE decisions SET delivery = ?1 WHERE id = ?2 AND answer IS NOT NULL",
                params![delivery.as_str(), decision_id_param(id)?],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        if changed != 1 {
            return Err(Error::Database(format!("decision {id} could not update delivery status")));
        }
        Ok(())
    }

    fn open_pull_request_on_branch(&self, repo: &RepoId, branch: &str) -> Result<Option<u64>> {
        let number: Option<i64> = self
            .conn
            .query_row(
                "SELECT pr_number FROM observed_prs WHERE repo = ?1 AND head_ref = ?2 ORDER BY pr_number DESC LIMIT 1",
                params![repo.to_string(), branch],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        number.map(|n| u64::try_from(n).map_err(|err| Error::Database(format!("invalid PR number: {err}")))).transpose()
    }

    fn effects_of_kind(&self, kind: &str) -> Result<Vec<RecordedEffect>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT subject, event, applied_at FROM daemon_actions WHERE kind = ?1
                 ORDER BY applied_at ASC, subject ASC, event ASC",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt
            .query_map(params![kind], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut effects = Vec::new();
        for row in rows {
            let (subject, event, applied_at) = row.map_err(|err| Error::Database(err.to_string()))?;
            effects.push(RecordedEffect { subject, event, applied_at: sql_to_epoch(applied_at)? });
        }
        Ok(effects)
    }

    fn is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool> {
        let until: Option<i64> = self
            .conn
            .query_row(
                "SELECT cooldown_until FROM model_cooldowns WHERE harness = ?1 AND model = ?2",
                params![harness, model],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(until.is_some_and(|ts| u64::try_from(ts.max(0)).unwrap_or(0) > now_epoch_secs))
    }

    fn set_model_cooldown(&self, harness: &str, model: &str, until_epoch_secs: u64, reason: &str) -> Result<()> {
        let until = epoch_to_sql(until_epoch_secs)?;
        self.conn
            .execute(
                "INSERT INTO model_cooldowns (harness, model, cooldown_until, last_error)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(harness, model) DO UPDATE SET
                     cooldown_until = excluded.cooldown_until,
                     last_error = excluded.last_error",
                params![harness, model, until, reason],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn record_spec_review(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        episode: u64,
        outcome: SpecReviewOutcome,
        reviewed_at_epoch_secs: u64,
    ) -> Result<()> {
        let ep = i64::try_from(episode).map_err(|err| Error::Validation(format!("episode out of range: {err}")))?;
        let reviewed_at = epoch_to_sql(reviewed_at_epoch_secs)?;
        self.conn
            .execute(
                "INSERT INTO spec_reviews (repo, issue, episode, outcome, reviewed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(repo, issue, episode) DO UPDATE SET
                     outcome = excluded.outcome,
                     reviewed_at = excluded.reviewed_at",
                params![repo.to_string(), issue.to_string(), ep, outcome.as_str(), reviewed_at],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn spec_reviewed(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        let ep = i64::try_from(episode).map_err(|err| Error::Validation(format!("episode out of range: {err}")))?;
        let outcome: Option<String> = self
            .conn
            .query_row(
                "SELECT outcome FROM spec_reviews WHERE repo = ?1 AND issue = ?2 AND episode = ?3",
                params![repo.to_string(), issue.to_string(), ep],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        if let Some(raw) = outcome {
            let _outcome = SpecReviewOutcome::parse(&raw)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn record_decision_notification(&self, record: &DecisionNotificationRecord) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO decision_notifications (decision_id, channel, external_channel_id, external_message_id)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(decision_id, channel) DO UPDATE SET
                     external_channel_id = excluded.external_channel_id,
                     external_message_id = excluded.external_message_id",
                params![
                    decision_id_param(record.decision_id)?,
                    record.channel,
                    record.external_channel_id,
                    record.external_message_id,
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn list_decision_notifications(&self, channel: &str) -> Result<Vec<DecisionNotificationRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT decision_id, channel, external_channel_id, external_message_id
                 FROM decision_notifications
                 WHERE channel = ?1
                 ORDER BY decision_id ASC",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut rows = stmt.query([channel]).map_err(|err| Error::Database(err.to_string()))?;
        let mut records = Vec::new();
        while let Some(r) = rows.next().map_err(|err| Error::Database(err.to_string()))? {
            let raw_id: i64 = r.get(0).map_err(|err| Error::Database(err.to_string()))?;
            let decision_id =
                u64::try_from(raw_id).map_err(|err| Error::Database(format!("invalid decision ID: {err}")))?;
            records.push(DecisionNotificationRecord {
                decision_id,
                channel: r.get(1).map_err(|err| Error::Database(err.to_string()))?,
                external_channel_id: r.get(2).map_err(|err| Error::Database(err.to_string()))?,
                external_message_id: r.get(3).map_err(|err| Error::Database(err.to_string()))?,
            });
        }
        Ok(records)
    }

    fn notification_cursor(&self, channel: &str, external_channel_id: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT cursor FROM notification_cursors WHERE channel = ?1 AND external_channel_id = ?2",
                params![channel, external_channel_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))
    }

    fn set_notification_cursor(&self, channel: &str, external_channel_id: &str, cursor: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO notification_cursors (channel, external_channel_id, cursor)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(channel, external_channel_id) DO UPDATE SET cursor = excluded.cursor",
                params![channel, external_channel_id, cursor],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }
}

/// Columns [`RawDecisionRow::read`] reads, in its order.
const DECISION_COLUMNS: &str = "id, repo, tracker_kind, issue, terminal, question, why, options_json, recommendation, \
                                context, files_json, forge, repo_web_url, issue_url, issue_title, asked_at, answer, \
                                answered_at, delivery";

struct RawDecisionRow {
    id: i64,
    repo: String,
    tracker_kind: String,
    issue: String,
    terminal: String,
    question: String,
    why: String,
    options_json: String,
    recommendation: String,
    context: String,
    files_json: String,
    forge: Option<String>,
    repo_web_url: Option<String>,
    issue_url: Option<String>,
    issue_title: Option<String>,
    asked_at: i64,
    answer: Option<String>,
    answered_at: Option<i64>,
    delivery: Option<String>,
}

impl RawDecisionRow {
    fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            repo: r.get(1)?,
            tracker_kind: r.get(2)?,
            issue: r.get(3)?,
            terminal: r.get(4)?,
            question: r.get(5)?,
            why: r.get(6)?,
            options_json: r.get(7)?,
            recommendation: r.get(8)?,
            context: r.get(9)?,
            files_json: r.get(10)?,
            forge: r.get(11)?,
            repo_web_url: r.get(12)?,
            issue_url: r.get(13)?,
            issue_title: r.get(14)?,
            asked_at: r.get(15)?,
            answer: r.get(16)?,
            answered_at: r.get(17)?,
            delivery: r.get(18)?,
        })
    }
}

fn issue_tracker_kind(issue: &IssueId) -> TrackerKind {
    match issue {
        IssueId::GitHub(_) => TrackerKind::GitHub,
        IssueId::GitLab(_) => TrackerKind::GitLab,
        IssueId::Linear(_) => TrackerKind::Linear,
    }
}

fn decision_id_param(id: u64) -> Result<i64> {
    i64::try_from(id).map_err(|err| Error::Validation(format!("decision ID out of range: {err}")))
}

fn decode_decision_row(raw: RawDecisionRow) -> Result<DecisionRecord> {
    let id = u64::try_from(raw.id).map_err(|err| Error::Database(format!("invalid decision ID: {err}")))?;
    let repo = RepoId::parse(&raw.repo)?;
    let kind = TrackerKind::parse(&raw.tracker_kind)
        .ok_or_else(|| Error::Database(format!("unknown tracker kind `{}` in decision {id}", raw.tracker_kind)))?;
    let issue = IssueId::parse_for_tracker(&raw.issue, kind)?;
    let options: Vec<String> = serde_json::from_str(&raw.options_json)
        .map_err(|err| Error::Database(format!("invalid options JSON in decision {id}: {err}")))?;
    let files: Vec<RequestedFile> = serde_json::from_str(&raw.files_json)
        .map_err(|err| Error::Database(format!("invalid files JSON in decision {id}: {err}")))?;
    let forge = raw
        .forge
        .as_deref()
        .map(|kind| {
            ForgeKind::parse(kind).ok_or_else(|| Error::Database(format!("unknown forge `{kind}` in decision {id}")))
        })
        .transpose()?;
    let asked_at_epoch_secs = sql_to_epoch(raw.asked_at)?;
    let answer = match (raw.answer, raw.answered_at, raw.delivery) {
        (None, None, None) => None,
        (Some(text), Some(answered_at), Some(delivery_raw)) => {
            let delivery = DeliveryStatus::parse(&delivery_raw)
                .ok_or_else(|| Error::Database(format!("unknown delivery status `{delivery_raw}` in decision {id}")))?;
            Some(DecisionAnswer { text, answered_at_epoch_secs: sql_to_epoch(answered_at)?, delivery })
        }
        _ => {
            return Err(Error::Database(format!("partially populated answer columns in decision {id}")));
        }
    };
    Ok(DecisionRecord {
        id,
        repo,
        issue,
        terminal: raw.terminal,
        question: raw.question,
        why: raw.why,
        options,
        recommendation: raw.recommendation,
        context: raw.context,
        files,
        links: DecisionLinks {
            forge,
            repo_web_url: raw.repo_web_url,
            issue_url: raw.issue_url,
            issue_title: raw.issue_title,
        },
        asked_at_epoch_secs,
        answer,
    })
}

fn parse_fingerprint(raw: &str) -> Result<Fingerprint> {
    Fingerprint::parse(raw).ok_or_else(|| Error::Database(format!("stored fingerprint `{raw}` does not parse")))
}

fn pr_number_param(pr_number: u64) -> Result<i64> {
    i64::try_from(pr_number).map_err(|err| Error::Validation(format!("PR number out of range: {err}")))
}

fn parse_snag_kind(raw: &str) -> SnagKind {
    if raw.eq_ignore_ascii_case("improvement") { SnagKind::Improvement } else { SnagKind::Repair }
}

fn epoch_to_sql(epoch_secs: u64) -> Result<i64> {
    i64::try_from(epoch_secs).map_err(|err| Error::Validation(format!("time out of range: {err}")))
}

fn sql_to_opt_epoch(raw: Option<i64>) -> Result<Option<u64>> {
    raw.map(sql_to_epoch).transpose()
}

fn sql_to_epoch(at: i64) -> Result<u64> {
    u64::try_from(at).map_err(|err| Error::Database(format!("negative timestamp: {err}")))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use egregore_domain::config::ForgeKind;
    use egregore_domain::config::TrackerKind;
    use egregore_domain::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
    use egregore_domain::fingerprint::Fingerprint;
    use egregore_domain::ports::{
        ActivityMark, BranchUpdate, ClassifierOverrideStat, DecisionLinks, HeldMessage, IssueId, LedgerStore,
        NewDecision, ObservedPr, OverrideRecord, ProjectMirrorState, RepoId, RequestedFile, Resolution, SpecSubmission,
        StackedBase, StatusVerdict, TriageVerdictRecord, WatchedState,
    };

    use super::SqliteLedger;

    #[test]
    fn the_first_fingerprint_recorded_for_an_issue_wins_and_lists_by_repository() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let (repo, other) = (RepoId::parse("acme/app").expect("repo"), RepoId::parse("acme/other").expect("repo"));
        let first = Fingerprint::parse("gdpn-1a2b3c").expect("fingerprint");
        let renamed = Fingerprint::parse("rnmd-1a2b3c").expect("fingerprint");

        let stored = ledger.record_fingerprint(&repo, &IssueId::GitHub(7), &first).expect("record");
        let kept = ledger.record_fingerprint(&repo, &IssueId::GitHub(7), &renamed).expect("record again");
        ledger.record_fingerprint(&other, &IssueId::GitHub(7), &renamed).expect("record other");

        assert_eq!((stored, kept), (first.clone(), first.clone()));
        assert_eq!(ledger.fingerprints(&repo, TrackerKind::GitHub).expect("list"), [(IssueId::GitHub(7), first)]);
    }

    #[test]
    fn fingerprints_recorded_under_another_tracker_stay_out_of_the_list() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let repo = RepoId::parse("acme/app").expect("repo");
        let github = Fingerprint::parse("gdpn-1a2b3c").expect("fingerprint");
        let linear = Fingerprint::parse("lnr-4d5e6f").expect("fingerprint");
        ledger.record_fingerprint(&repo, &IssueId::GitHub(12), &github).expect("record github");
        ledger.record_fingerprint(&repo, &IssueId::Linear("OPS-3".to_owned()), &linear).expect("record linear");

        let listed = ledger.fingerprints(&repo, TrackerKind::Linear).expect("list after a tracker change");

        assert_eq!(listed, [(IssueId::Linear("OPS-3".to_owned()), linear)]);
    }

    fn approval_request() -> NewDecision {
        NewDecision {
            repo: RepoId::parse("acme/app").expect("repo"),
            issue: IssueId::GitHub(7),
            terminal: "t10".to_owned(),
            question: "Approve changes to 1 file?".to_owned(),
            why: String::new(),
            options: vec!["Approve".to_owned(), "Refuse".to_owned()],
            recommendation: String::new(),
            context: "The pane mod runs commands".to_owned(),
            files: vec![RequestedFile {
                path: ".agents/guardrails".to_owned(),
                reason: "Guard herdr/mods/".to_owned(),
            }],
            links: DecisionLinks {
                forge: Some(ForgeKind::GitLab),
                repo_web_url: Some("https://gitlab.example.com/acme/app".to_owned()),
                issue_url: Some("https://gitlab.example.com/acme/app/-/issues/7".to_owned()),
                issue_title: Some("Guard the pane mod".to_owned()),
            },
            asked_at_epoch_secs: 100,
        }
    }

    #[test]
    fn an_approval_request_keeps_its_files_why_and_links() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let request = approval_request();

        let id = ledger.record_decision(&request).expect("record");

        let stored = ledger.get_decision(id).expect("get").expect("stored");
        assert_eq!(stored.files, request.files);
        assert_eq!(stored.links, request.links);
        assert_eq!(stored.why, request.why);
        assert!(stored.is_approval());
    }

    #[test]
    fn a_decision_asked_before_the_scheme_reads_back_with_no_why_files_or_links() {
        let path = std::env::temp_dir().join(format!("egregore-old-decisions-{}.db", std::process::id()));
        let old = rusqlite::Connection::open(&path).expect("old ledger");
        old.execute_batch(
            "CREATE TABLE decisions (
                id INTEGER PRIMARY KEY AUTOINCREMENT, repo TEXT NOT NULL, tracker_kind TEXT NOT NULL,
                issue TEXT NOT NULL, terminal TEXT NOT NULL, question TEXT NOT NULL, options_json TEXT NOT NULL,
                recommendation TEXT NOT NULL, context TEXT NOT NULL, asked_at INTEGER NOT NULL, answer TEXT,
                answered_at INTEGER, delivery TEXT);
             INSERT INTO decisions (repo, tracker_kind, issue, terminal, question, options_json, recommendation,
                context, asked_at) VALUES ('acme/app', 'github', '7', 't10', 'Where?', '[\"A\",\"B\"]', 'A', '', 100);",
        )
        .expect("old schema");
        drop(old);

        let ledger = SqliteLedger::open(&path).expect("migrated ledger");
        let stored = ledger.get_decision(1).expect("get").expect("stored");
        std::fs::remove_file(&path).expect("remove scratch ledger");

        assert_eq!(stored.question, "Where?");
        assert_eq!(stored.why, "");
        assert!(stored.files.is_empty());
        assert_eq!(stored.links, DecisionLinks::default());
    }

    fn open_pull_request(number: u64, head_ref: &str) -> ObservedPr {
        ObservedPr {
            number,
            head_sha: "abc".to_owned(),
            head_ref: head_ref.to_owned(),
            base_ref: "main".to_owned(),
            ci_key: "passed".to_owned(),
            review_triage: None,
        }
    }

    #[test]
    fn the_open_pull_request_on_a_branch_is_found_only_in_its_own_project() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let app = RepoId::parse("acme/app").expect("repo");
        let other = RepoId::parse("acme/other").expect("repo");
        let mirror = ProjectMirrorState {
            observed_prs: vec![open_pull_request(9, "egregore/issue-7"), open_pull_request(10, "egregore/issue-8")],
            ..ProjectMirrorState::default()
        };

        ledger.save_project_mirror(&app, &mirror).expect("save mirror");

        assert_eq!(ledger.open_pull_request_on_branch(&app, "egregore/issue-7").expect("query"), Some(9));
        assert_eq!(ledger.open_pull_request_on_branch(&app, "egregore/issue-9").expect("query"), None);
        assert_eq!(ledger.open_pull_request_on_branch(&other, "egregore/issue-7").expect("query"), None);
    }

    #[test]
    fn effects_of_one_kind_list_every_subject_oldest_first() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let key = |kind, subject: &str| EffectKey { kind, subject: subject.to_owned(), event: "episode 0".to_owned() };
        ledger.record_effect(&key("spec-review-request", "acme/app 8"), 300).expect("later");
        ledger.record_effect(&key("spec-review-request", "acme/app 7"), 100).expect("earlier");
        ledger.record_effect(&key("claim", "acme/app 7"), 50).expect("other kind");

        let effects = ledger.effects_of_kind("spec-review-request").expect("query");

        assert_eq!(
            effects,
            [
                RecordedEffect { subject: "acme/app 7".to_owned(), event: "episode 0".to_owned(), applied_at: 100 },
                RecordedEffect { subject: "acme/app 8".to_owned(), event: "episode 0".to_owned(), applied_at: 300 },
            ]
        );
    }

    fn verdict(state: &str, description: &str) -> StatusVerdict {
        StatusVerdict {
            state: state.to_owned(),
            description: description.to_owned(),
            creator: Some("github-actions[bot]".to_owned()),
        }
    }

    #[test]
    fn a_handed_over_verdict_replaces_the_last_one_for_its_head_only() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let held = verdict("failure", "Classifier held diff");
        let bypassed = verdict("success", "Bypassed by the maintainer");

        ledger.record_handed_over_verdict("acme/app", 106, "sha-1", &held).expect("record hold");
        ledger.record_handed_over_verdict("acme/app", 106, "sha-1", &bypassed).expect("record bypass");
        ledger.record_handed_over_verdict("acme/app", 106, "sha-2", &held).expect("record next head");

        assert_eq!(ledger.handed_over_verdict("acme/app", 106, "sha-1").expect("read"), Some(bypassed));
        assert_eq!(ledger.handed_over_verdict("acme/app", 106, "sha-2").expect("read"), Some(held));
        assert_eq!(ledger.handed_over_verdict("acme/app", 107, "sha-1").expect("read"), None);
    }

    #[test]
    fn a_spec_submission_counts_only_for_its_own_issue_and_claim_episode() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let repo = RepoId::parse("acme/app").expect("repo");
        let submission = |commit: &str| SpecSubmission {
            repo: repo.clone(),
            issue: IssueId::GitHub(7),
            episode: 1,
            commit: commit.to_owned(),
        };

        ledger.record_spec_submission(&submission("aaa")).expect("first submission");
        ledger.record_spec_submission(&submission("bbb")).expect("resubmission replaces it");

        assert!(ledger.spec_submitted(&repo, &IssueId::GitHub(7), 1).expect("query"));
        assert!(!ledger.spec_submitted(&repo, &IssueId::GitHub(7), 0).expect("earlier episode"));
        assert!(!ledger.spec_submitted(&repo, &IssueId::GitHub(8), 1).expect("other issue"));
        let commits: Vec<String> = ledger
            .conn
            .prepare("SELECT commit_sha FROM spec_submissions")
            .and_then(|mut stmt| stmt.query_map([], |r| r.get(0))?.collect())
            .expect("rows");
        assert_eq!(commits, ["bbb"]);
    }

    #[test]
    fn a_branch_reports_its_latest_resolution_and_no_other_branch_or_repo_sees_it() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let repo = RepoId::parse("acme/app").expect("repo");
        let resolution = |issue: IssueId, episode: u64, branch: &str| Resolution {
            repo: repo.clone(),
            issue,
            episode,
            branch: branch.to_owned(),
        };
        let reopened = resolution(IssueId::GitLab(7), 1, "egregore/issue-7");

        ledger.record_resolution(&resolution(IssueId::GitLab(7), 0, "egregore/issue-7")).expect("first close");
        ledger.record_resolution(&reopened).expect("close after a reopen");
        ledger.record_resolution(&resolution(IssueId::Linear("OPS-3".to_owned()), 0, "ops-3")).expect("linear");

        assert_eq!(
            ledger.resolution_on_branch(&repo, "egregore/issue-7", TrackerKind::GitLab).expect("query"),
            Some(reopened)
        );
        assert_eq!(
            ledger.resolution_on_branch(&repo, "ops-3", TrackerKind::Linear).expect("query").map(|r| r.issue),
            Some(IssueId::Linear("OPS-3".to_owned()))
        );
        assert_eq!(
            ledger.resolution_on_branch(&repo, "egregore/issue-8", TrackerKind::GitLab).expect("other branch"),
            None
        );
        let other_repo = RepoId::parse("acme/other").expect("repo");
        assert_eq!(
            ledger.resolution_on_branch(&other_repo, "egregore/issue-7", TrackerKind::GitLab).expect("other repo"),
            None
        );
    }

    #[test]
    fn a_stacked_pull_request_keeps_every_base_it_was_recorded_on_within_its_own_project() {
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let (app, other) = (RepoId::parse("acme/app").expect("repo"), RepoId::parse("acme/other").expect("repo"));

        ledger.record_stacked_base(&app, 105, "egregore/issue-87", 100).expect("record");
        ledger.record_stacked_base(&app, 101, "egregore/issue-87", 100).expect("record");
        ledger.record_stacked_base(&app, 105, "egregore/issue-80", 200).expect("one level down");
        ledger.record_stacked_base(&app, 105, "egregore/issue-87", 300).expect("again");
        ledger.record_stacked_base(&other, 7, "feature/base", 100).expect("record");

        assert_eq!(
            ledger.stacked_bases(&app).expect("bases"),
            vec![
                StackedBase { pr_number: 101, base_ref: "egregore/issue-87".to_owned() },
                StackedBase { pr_number: 105, base_ref: "egregore/issue-87".to_owned() },
                StackedBase { pr_number: 105, base_ref: "egregore/issue-80".to_owned() },
            ]
        );
        assert_eq!(ledger.stacked_bases(&other).expect("bases").len(), 1);
    }

    fn held(terminal: &str, about: &str, reason: &str) -> HeldMessage {
        HeldMessage { terminal: terminal.to_owned(), about: about.to_owned(), reason: reason.to_owned() }
    }

    #[test]
    fn held_messages_are_replaced_per_project_and_keep_the_time_they_were_first_held() {
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let repair = held("t13", "CI repair for pull request #145", "no free claude slot (2 of 2 held)");
        let comments = held("t14", "1 comment on pull request #12", "claude is cooling down after a rate limit");
        let elsewhere = held("t2", "CI repair for pull request #7", "no free claude slot (1 of 1 held)");
        ledger.replace_held_messages("acme/app", std::slice::from_ref(&repair), 100).expect("first pass");
        ledger.replace_held_messages("acme/other", std::slice::from_ref(&elsewhere), 100).expect("other project");

        let still_full = held("t13", "CI repair for pull request #145", "no free claude slot (3 of 2 held)");
        ledger.replace_held_messages("acme/app", &[still_full.clone(), comments.clone()], 400).expect("second pass");

        assert_eq!(ledger.held_messages("acme/app").expect("read"), [(still_full, 100), (comments, 400)]);
        assert_eq!(ledger.held_messages("acme/other").expect("read"), [(elsewhere.clone(), 100)]);

        ledger.replace_held_messages("acme/app", &[], 700).expect("everything went out");

        assert_eq!(ledger.held_messages("acme/app").expect("read"), []);
        assert_eq!(ledger.held_messages("acme/other").expect("read"), [(elsewhere, 100)]);
    }

    #[test]
    fn each_pull_request_reports_only_its_latest_branch_update_within_its_own_project() {
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let (app, other) = (RepoId::parse("acme/app").expect("repo"), RepoId::parse("acme/other").expect("repo"));
        let update = |pr_number, old: &str, tip: &str, updated_at| BranchUpdate {
            pr_number,
            old_head_sha: old.to_owned(),
            default_tip_sha: tip.to_owned(),
            updated_at,
            was_approved: pr_number == 7,
        };

        ledger.record_branch_update(&app, &update(7, "a", "tip-1", 100)).expect("first update");
        ledger.record_branch_update(&app, &update(7, "b", "tip-2", 200)).expect("second update");
        ledger.record_branch_update(&app, &update(5, "c", "tip-1", 150)).expect("other pull request");
        ledger.record_branch_update(&app, &update(5, "c", "tip-3", 300)).expect("same head, newer tip");
        ledger.record_branch_update(&other, &update(7, "z", "tip-9", 400)).expect("other project");

        assert_eq!(
            ledger.latest_branch_updates(&app).expect("updates"),
            vec![update(5, "c", "tip-3", 300), update(7, "b", "tip-2", 200)]
        );
        assert_eq!(ledger.latest_branch_updates(&other).expect("updates"), vec![update(7, "z", "tip-9", 400)]);
    }

    #[test]
    fn applied_effects_and_mirror_states_round_trip_per_project() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let first = EffectKey { kind: "claim", subject: "acme/app #7".to_owned(), event: "episode 0".to_owned() };
        let second = EffectKey { kind: "claim", subject: "acme/app #7".to_owned(), event: "episode 1".to_owned() };

        ledger.record_effect(&first, 100).expect("record");
        ledger.record_effect(&first, 200).expect("idempotent insert");
        ledger.record_effect(&second, 300).expect("record second");

        assert!(ledger.is_effect_applied(&first).expect("query"));
        assert_eq!(ledger.count_effects("claim", "acme/app #7").expect("count"), 2);

        let repo = RepoId::parse("acme/app").expect("repo");
        assert_eq!(ledger.load_project_mirror(&repo).expect("empty mirror"), ProjectMirrorState::default());

        let state = ProjectMirrorState {
            comments_cursor: Some(500),
            closed_prs_cursor: Some(450),
            observed_prs: vec![ObservedPr {
                number: 9,
                head_sha: "abc".to_owned(),
                head_ref: "feat/x".to_owned(),
                base_ref: "main".to_owned(),
                ci_key: "passed".to_owned(),
                review_triage: Some(StatusVerdict {
                    state: "success".to_owned(),
                    description: "Pass".to_owned(),
                    creator: Some("github-actions[bot]".to_owned()),
                }),
            }],
            watched: None,
        };
        ledger.save_project_mirror(&repo, &state).expect("save mirror");
        assert_eq!(ledger.load_project_mirror(&repo).expect("load mirror"), state);

        let replaced = ProjectMirrorState {
            comments_cursor: Some(600),
            closed_prs_cursor: Some(600),
            observed_prs: Vec::new(),
            watched: None,
        };
        ledger.save_project_mirror(&repo, &replaced).expect("replace mirror");
        assert_eq!(ledger.load_project_mirror(&repo).expect("reload"), replaced);
    }

    #[test]
    fn applied_effects_list_every_event_of_one_kind_and_subject_oldest_first() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let key =
            |kind, subject: &str, event: &str| EffectKey { kind, subject: subject.to_owned(), event: event.to_owned() };
        ledger.record_effect(&key("nudge", "acme/app implement #7 t1", "same status since 50"), 300).expect("later");
        ledger.record_effect(&key("nudge", "acme/app implement #7 t1", "no pull request"), 100).expect("earlier");
        ledger.record_effect(&key("stop", "acme/app implement #7 t1", "no pull request"), 400).expect("other kind");
        ledger.record_effect(&key("nudge", "acme/app spec #7 t2", "no spec in episode 0"), 200).expect("other subject");

        let nudges = ledger.applied_effects("nudge", "acme/app implement #7 t1").expect("query");

        assert_eq!(
            nudges,
            [
                AppliedEffect { event: "no pull request".to_owned(), applied_at: 100 },
                AppliedEffect { event: "same status since 50".to_owned(), applied_at: 300 },
            ]
        );
        assert!(ledger.applied_effects("nudge", "acme/app implement #8 t1").expect("query").is_empty());
    }

    #[test]
    fn saved_activity_marks_replace_every_earlier_mark() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let mark = |terminal: &str, message: Option<&str>, since| ActivityMark {
            terminal: terminal.to_owned(),
            state: "working".to_owned(),
            status_message: message.map(str::to_owned),
            foreground: Some("cargo test".to_owned()),
            since,
        };
        ledger.save_agent_activity(&[mark("t-gone", Some("Reading"), 10), mark("t1", None, 20)]).expect("first save");

        ledger.save_agent_activity(&[mark("t1", Some("Running tests"), 30)]).expect("second save");

        assert_eq!(ledger.load_agent_activity().expect("load"), [mark("t1", Some("Running tests"), 30)]);
    }

    #[test]
    fn a_watched_baseline_round_trips_and_no_baseline_stays_none() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let repo = RepoId::parse("acme/app").expect("repo");
        let watched = WatchedState {
            issue_labels: BTreeMap::from([
                ("#12".to_owned(), vec!["egregore:triage".to_owned(), "p2".to_owned()]),
                ("OPS-7".to_owned(), Vec::new()),
            ]),
            pr_labels: BTreeMap::from([(9, vec!["egregore:bypass".to_owned()])]),
            agent_states: BTreeMap::from([("t7".to_owned(), "working".to_owned())]),
        };
        let with_baseline = ProjectMirrorState { watched: Some(watched), ..ProjectMirrorState::default() };

        ledger.save_project_mirror(&repo, &ProjectMirrorState::default()).expect("save without baseline");
        assert_eq!(ledger.load_project_mirror(&repo).expect("load").watched, None);
        ledger.save_project_mirror(&repo, &with_baseline).expect("save baseline");
        assert_eq!(ledger.load_project_mirror(&repo).expect("load"), with_baseline);
        ledger.save_project_mirror(&repo, &ProjectMirrorState::default()).expect("drop baseline");
        assert_eq!(ledger.load_project_mirror(&repo).expect("load").watched, None);
    }

    #[test]
    fn records_verdicts_and_aggregates_classifier_override_stats() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");

        ledger
            .record_triage_verdict(&TriageVerdictRecord {
                kind: "review".into(),
                repo: "xarillian/chorus-rust".into(),
                target_number: 68,
                head_sha: Some("sha1".into()),
                verdict: "action_required".into(),
                reasons_json: "[\"Jev held diff\"]".into(),
                classifiers_json: "[\"diff\",\"panics\"]".into(),
            })
            .expect("insert verdict 1");

        ledger
            .record_triage_verdict(&TriageVerdictRecord {
                kind: "review".into(),
                repo: "xarillian/chorus-rust".into(),
                target_number: 69,
                head_sha: Some("sha2".into()),
                verdict: "action_required".into(),
                reasons_json: "[\"Jev held diff\"]".into(),
                classifiers_json: "[\"diff\"]".into(),
            })
            .expect("insert verdict 2");

        let held_for_sha1 =
            ledger.held_classifiers_for_sha("xarillian/chorus-rust", 68, "sha1").expect("query held classifiers");
        assert_eq!(held_for_sha1.as_deref(), Some("[\"diff\",\"panics\"]"));

        ledger
            .record_override(&OverrideRecord {
                repo: "xarillian/chorus-rust".into(),
                pr_number: 68,
                head_sha: "sha1".into(),
                method: "bypass".into(),
                classifiers_json: "[\"diff\",\"panics\"]".into(),
            })
            .expect("insert override");

        let stats = ledger.classifier_override_stats().expect("stats");
        assert_eq!(
            stats,
            vec![
                ClassifierOverrideStat {
                    repo: "xarillian/chorus-rust".into(),
                    classifier: "diff".into(),
                    holds: 2,
                    overrides: 1,
                },
                ClassifierOverrideStat {
                    repo: "xarillian/chorus-rust".into(),
                    classifier: "panics".into(),
                    holds: 1,
                    overrides: 1,
                },
            ]
        );
    }

    #[test]
    fn decisions_round_trip_oldest_first_and_preserve_tracker_issue_variants() {
        use egregore_domain::ports::{DecisionFilter, DeliveryStatus, NewDecision};

        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let gh_repo = RepoId::parse("acme/gh").expect("gh repo");
        let gl_repo = RepoId::parse("acme/gl").expect("gl repo");
        let lin_repo = RepoId::parse("linear/workspace").expect("lin repo");

        let d1 = ledger
            .record_decision(&NewDecision {
                repo: gh_repo.clone(),
                issue: IssueId::GitHub(42),
                terminal: "t10".to_owned(),
                question: "First?".to_owned(),
                why: String::new(),
                options: vec!["A".to_owned(), "B".to_owned()],
                recommendation: "A".to_owned(),
                context: "Context 1".to_owned(),
                files: Vec::new(),
                links: egregore_domain::ports::DecisionLinks::default(),
                asked_at_epoch_secs: 200,
            })
            .expect("d1");
        let d2 = ledger
            .record_decision(&NewDecision {
                repo: gl_repo,
                issue: IssueId::GitLab(42),
                terminal: "t11".to_owned(),
                question: "Earlier?".to_owned(),
                why: String::new(),
                options: vec!["X".to_owned(), "Y".to_owned()],
                recommendation: "Y".to_owned(),
                context: "Context 2".to_owned(),
                files: Vec::new(),
                links: egregore_domain::ports::DecisionLinks::default(),
                asked_at_epoch_secs: 100,
            })
            .expect("d2");
        let d3 = ledger
            .record_decision(&NewDecision {
                repo: lin_repo,
                issue: IssueId::Linear("ENG-7".to_owned()),
                terminal: "t12".to_owned(),
                question: "Third?".to_owned(),
                why: String::new(),
                options: vec!["P".to_owned(), "Q".to_owned()],
                recommendation: "P".to_owned(),
                context: String::new(),
                files: Vec::new(),
                links: egregore_domain::ports::DecisionLinks::default(),
                asked_at_epoch_secs: 300,
            })
            .expect("d3");

        assert_eq!(ledger.pending_decisions_count(&gh_repo, &IssueId::GitHub(42)).expect("count"), 1);

        let pending = ledger.list_decisions(DecisionFilter::PendingOnly).expect("pending");
        let ids: Vec<u64> = pending.iter().map(|d| d.id).collect();
        assert_eq!(ids, [d2, d1, d3]);
        assert_eq!(pending[0].issue, IssueId::GitLab(42));
        assert_eq!(pending[1].issue, IssueId::GitHub(42));
        assert_eq!(pending[2].issue, IssueId::Linear("ENG-7".to_owned()));

        ledger.record_decision_answer(d1, "Pick A", 500, DeliveryStatus::Undelivered).expect("answer d1");
        assert_eq!(ledger.pending_decisions_count(&gh_repo, &IssueId::GitHub(42)).expect("count after answer"), 0);
        assert!(ledger.record_decision_answer(d1, "Pick B", 510, DeliveryStatus::Delivered).is_err());

        ledger.set_decision_delivery(d1, DeliveryStatus::Delivered).expect("deliver d1");
        let fetched = ledger.get_decision(d1).expect("get").expect("present");
        let ans = fetched.answer.expect("answered");
        assert_eq!(ans.text, "Pick A");
        assert_eq!(ans.answered_at_epoch_secs, 500);
        assert_eq!(ans.delivery, DeliveryStatus::Delivered);

        let pending_after = ledger.list_decisions(DecisionFilter::PendingOnly).expect("pending after");
        assert_eq!(pending_after.iter().map(|d| d.id).collect::<Vec<_>>(), [d2, d3]);

        let all = ledger.list_decisions(DecisionFilter::All).expect("all");
        assert_eq!(all.iter().map(|d| d.id).collect::<Vec<_>>(), [d2, d1, d3]);
    }

    #[test]
    fn model_cooldowns_spec_reviews_and_notification_tables_round_trip() {
        use egregore_domain::ports::{DecisionNotificationRecord, SpecReviewOutcome};

        let ledger = SqliteLedger::open_in_memory().expect("ledger");

        assert!(!ledger.is_model_in_cooldown("claude", "fable", 1_000).expect("initially clear"));
        ledger.set_model_cooldown("claude", "fable", 1_500, "usage allowance").expect("set cooldown");
        assert!(ledger.is_model_in_cooldown("claude", "fable", 1_499).expect("before deadline"));
        assert!(!ledger.is_model_in_cooldown("claude", "fable", 1_500).expect("at deadline"));
        assert!(!ledger.is_model_in_cooldown("claude", "opus", 1_100).expect("other model clear"));

        let repo = RepoId::parse("acme/app").expect("repo");
        let issue = IssueId::GitHub(125);
        assert!(!ledger.spec_reviewed(&repo, &issue, 2).expect("not reviewed"));
        ledger.record_spec_review(&repo, &issue, 2, SpecReviewOutcome::Revised, 2_000).expect("revise");
        assert!(ledger.spec_reviewed(&repo, &issue, 2).expect("reviewed"));
        ledger.record_spec_review(&repo, &issue, 2, SpecReviewOutcome::Approved, 2_100).expect("approve");
        assert!(ledger.spec_reviewed(&repo, &issue, 2).expect("still reviewed"));

        ledger
            .record_decision_notification(&DecisionNotificationRecord {
                decision_id: 7,
                channel: "discord".to_owned(),
                external_channel_id: "dm-1".to_owned(),
                external_message_id: "msg-100".to_owned(),
            })
            .expect("record notif");
        let list = ledger.list_decision_notifications("discord").expect("list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].external_message_id, "msg-100");

        assert_eq!(ledger.notification_cursor("discord", "dm-1").expect("empty cursor"), None);
        ledger.set_notification_cursor("discord", "dm-1", "msg-100").expect("set cursor");
        assert_eq!(ledger.notification_cursor("discord", "dm-1").expect("cursor").as_deref(), Some("msg-100"));
        ledger.set_notification_cursor("discord", "dm-1", "msg-101").expect("update cursor");
        assert_eq!(ledger.notification_cursor("discord", "dm-1").expect("updated").as_deref(), Some("msg-101"));
    }
}
