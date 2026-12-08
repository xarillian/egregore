//! SQLite operational ledger implementing [`LedgerStore`].

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension as _, params};

use egregore_domain::daemon::action::ActionKey;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    ClassifierOverrideStat, DigestSnapshot, LedgerStore, OverrideRecord, RunRecord, SnagInput, SnagKind, SnagRecord,
    TriageVerdictRecord,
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

CREATE TABLE IF NOT EXISTS daemon_actions (
    kind TEXT NOT NULL,
    subject TEXT NOT NULL,
    event TEXT NOT NULL,
    applied_at INTEGER NOT NULL,
    PRIMARY KEY (kind, subject, event)
);

CREATE TABLE IF NOT EXISTS daemon_passes (
    snapshot_at INTEGER NOT NULL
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

    fn is_action_applied(&self, key: &ActionKey) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM daemon_actions WHERE kind = ?1 AND subject = ?2 AND event = ?3)",
                params![key.kind, key.subject, key.event],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))
    }

    fn record_action(&self, key: &ActionKey, applied_at: u64) -> Result<()> {
        let applied_at = epoch_to_sql(applied_at)?;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO daemon_actions (kind, subject, event, applied_at) VALUES (?1, ?2, ?3, ?4)",
                params![key.kind, key.subject, key.event, applied_at],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    fn count_actions(&self, kind: &str, subject: &str) -> Result<u64> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM daemon_actions WHERE kind = ?1 AND subject = ?2",
                params![kind, subject],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        u64::try_from(count).map_err(|err| Error::Database(format!("negative action count: {err}")))
    }

    fn last_pass_at(&self) -> Result<Option<u64>> {
        let latest: Option<i64> = self
            .conn
            .query_row("SELECT MAX(snapshot_at) FROM daemon_passes", [], |r| r.get(0))
            .map_err(|err| Error::Database(err.to_string()))?;
        latest
            .map(|at| u64::try_from(at).map_err(|err| Error::Database(format!("negative pass time: {err}"))))
            .transpose()
    }

    fn record_pass(&self, at: u64) -> Result<()> {
        self.conn
            .execute("INSERT INTO daemon_passes (snapshot_at) VALUES (?1)", params![epoch_to_sql(at)?])
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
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
}

fn parse_snag_kind(raw: &str) -> SnagKind {
    if raw.eq_ignore_ascii_case("improvement") { SnagKind::Improvement } else { SnagKind::Repair }
}

fn epoch_to_sql(epoch_secs: u64) -> Result<i64> {
    i64::try_from(epoch_secs).map_err(|err| Error::Validation(format!("time out of range: {err}")))
}

#[cfg(test)]
mod tests {
    use egregore_domain::daemon::action::ActionKey;
    use egregore_domain::ports::{ClassifierOverrideStat, LedgerStore, OverrideRecord, TriageVerdictRecord};

    use super::SqliteLedger;

    fn claim(subject: &str, episode: u64) -> ActionKey {
        ActionKey { kind: "claim", subject: subject.to_owned(), event: format!("episode {episode}") }
    }

    #[test]
    fn an_applied_action_is_known_by_its_exact_key_and_counted_per_subject() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        let first = claim("acme/app #7", 0);

        ledger.record_action(&first, 100).expect("record");
        ledger.record_action(&first, 200).expect("recording again is harmless");
        ledger.record_action(&claim("acme/app #7", 1), 300).expect("record next episode");

        assert!(ledger.is_action_applied(&first).expect("query"));
        assert!(!ledger.is_action_applied(&claim("acme/app #8", 0)).expect("query other subject"));
        assert!(!ledger.is_action_applied(&ActionKey { kind: "launch", ..first }).expect("query other kind"));
        assert_eq!(ledger.count_actions("claim", "acme/app #7").expect("count"), 2);
        assert_eq!(ledger.count_actions("claim", "acme/app #70").expect("count"), 0);
    }

    #[test]
    fn the_last_pass_is_the_latest_recorded_snapshot() {
        let ledger = SqliteLedger::open_in_memory().expect("in-memory ledger");
        assert_eq!(ledger.last_pass_at().expect("empty"), None);

        ledger.record_pass(500).expect("record");
        ledger.record_pass(800).expect("record");

        assert_eq!(ledger.last_pass_at().expect("latest"), Some(800));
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
}
