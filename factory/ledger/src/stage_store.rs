//! SQLite implementation of [`StageStore`] over the ledger database.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use rusqlite::params;

use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{IssueId, RepoId, Stage, StageStore};

use crate::SqliteLedger;
use crate::issue_tracker_kind;

/// Ledger-backed stage store for a tracker whose forge cannot hold an issue's stage.
///
/// It opens its own connection to the ledger file, so the daemon and the commands that read it share one database
/// without sharing a connection.
pub struct SqliteStageStore {
    ledger: Mutex<SqliteLedger>,
}

impl std::fmt::Debug for SqliteStageStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteStageStore").finish_non_exhaustive()
    }
}

impl SqliteStageStore {
    /// Opens the stage store on the ledger at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] or [`Error::Database`] when the ledger cannot be opened.
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self { ledger: Mutex::new(SqliteLedger::open(path)?) })
    }

    /// Opens the stage store on an in-memory ledger, for tests.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the ledger cannot be opened.
    pub fn open_in_memory() -> Result<Self> {
        Ok(Self { ledger: Mutex::new(SqliteLedger::open_in_memory()?) })
    }

    fn with<T>(&self, work: impl FnOnce(&rusqlite::Connection) -> Result<T>) -> Result<T> {
        let ledger = self.ledger.lock().map_err(|err| Error::Database(format!("stage store lock failed: {err}")))?;
        work(&ledger.conn)
    }
}

impl StageStore for SqliteStageStore {
    fn stages(&self, repo: &RepoId, tracker: TrackerKind) -> Result<BTreeMap<IssueId, Stage>> {
        self.with(|conn| {
            let mut statement = conn
                .prepare("SELECT tracker_kind, issue, stage FROM issue_stages WHERE repo = ?1")
                .map_err(|err| Error::Database(err.to_string()))?;
            let rows = statement
                .query_map(params![repo.to_string()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                })
                .map_err(|err| Error::Database(err.to_string()))?;
            let mut stages = BTreeMap::new();
            for row in rows {
                let (kind, issue, stage) = row.map_err(|err| Error::Database(err.to_string()))?;
                let Some(kind) = TrackerKind::parse(&kind) else {
                    return Err(Error::Database(format!("unknown tracker kind `{kind}` in a stored issue stage")));
                };
                if kind != tracker {
                    continue;
                }
                let issue = IssueId::parse_for_tracker(&issue, tracker)?;
                let stage = Stage::parse(&stage)
                    .ok_or_else(|| Error::Database(format!("unknown stage `{stage}` for {issue}")))?;
                stages.insert(issue, stage);
            }
            Ok(stages)
        })
    }

    fn set_stage(&self, repo: &RepoId, issue: &IssueId, stage: Stage) -> Result<()> {
        let kind = issue_tracker_kind(issue);
        self.with(|conn| {
            conn.execute(
                "INSERT INTO issue_stages (repo, tracker_kind, issue, stage) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(repo, tracker_kind, issue) DO UPDATE SET
                 stage = excluded.stage,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
                params![repo.to_string(), kind.as_str(), issue.to_string(), stage.as_str()],
            )
            .map(drop)
            .map_err(|err| Error::Database(err.to_string()))
        })
    }

    fn clear_stage(&self, repo: &RepoId, issue: &IssueId) -> Result<()> {
        let kind = issue_tracker_kind(issue);
        self.with(|conn| {
            conn.execute(
                "DELETE FROM issue_stages WHERE repo = ?1 AND tracker_kind = ?2 AND issue = ?3",
                params![repo.to_string(), kind.as_str(), issue.to_string()],
            )
            .map(drop)
            .map_err(|err| Error::Database(err.to_string()))
        })
    }
}
