//! SQLite operational ledger implementing [`LedgerStore`].

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{ClassifierOverrideStat, LedgerStore, OverrideRecord, RunRecord, TriageVerdictRecord};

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
        conn.execute_batch(SCHEMA_SQL).map_err(|err| Error::Database(err.to_string()))?;
        Ok(Self { conn })
    }

    /// Opens an in-memory SQLite ledger for unit and integration tests.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(|err| Error::Database(err.to_string()))?;
        conn.execute_batch(SCHEMA_SQL).map_err(|err| Error::Database(err.to_string()))?;
        Ok(Self { conn })
    }

    /// Returns the default XDG-aligned ledger path (`~/.local/share/egregore/egregore.db`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `XDG_DATA_HOME` and `HOME` are both unset.
    pub fn default_path() -> Result<PathBuf> {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
            && !xdg.is_empty()
        {
            return Ok(PathBuf::from(xdg).join("egregore").join("egregore.db"));
        }
        let home = std::env::var("HOME")
            .map_err(|err| Error::Config(format!("neither XDG_DATA_HOME nor HOME is set for ledger path: {err}")))?;
        Ok(PathBuf::from(home).join(".local").join("share").join("egregore").join("egregore.db"))
    }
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
}

#[cfg(test)]
mod tests {
    use egregore_domain::ports::{ClassifierOverrideStat, LedgerStore, OverrideRecord, TriageVerdictRecord};

    use super::SqliteLedger;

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
}
