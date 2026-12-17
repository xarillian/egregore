//! SQLite schema, append-only fact logging, and native `pins` persistence.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::mask::Masker;

/// Shared cross-project scope name used with `--everywhere`.
pub const EVERYWHERE: &str = "everywhere";

const SCHEMA: &str = r"
CREATE TABLE IF NOT EXISTS sessions (
  id TEXT PRIMARY KEY,
  harness TEXT NOT NULL,
  project TEXT NOT NULL,
  cwd TEXT NOT NULL,
  title TEXT,
  role TEXT,
  parent_session_id TEXT,
  started_at TEXT,
  ended_at TEXT
);
CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  seq INTEGER NOT NULL,
  at TEXT NOT NULL,
  kind TEXT NOT NULL,
  tool TEXT,
  call_id TEXT,
  content TEXT NOT NULL,
  UNIQUE (session_id, seq)
);
CREATE INDEX IF NOT EXISTS events_by_call ON events (session_id, call_id);
CREATE VIRTUAL TABLE IF NOT EXISTS events_fts USING fts5(
  content, content='events', content_rowid='id', tokenize='porter unicode61'
);
CREATE TRIGGER IF NOT EXISTS events_fts_insert AFTER INSERT ON events BEGIN
  INSERT INTO events_fts (rowid, content) VALUES (new.id, new.content);
END;
CREATE TABLE IF NOT EXISTS requests (
  id INTEGER PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  request_key TEXT NOT NULL,
  at TEXT NOT NULL,
  model TEXT NOT NULL,
  input_tokens INTEGER NOT NULL,
  cache_read_tokens INTEGER NOT NULL,
  cache_write_tokens INTEGER NOT NULL,
  output_tokens INTEGER NOT NULL,
  UNIQUE (session_id, request_key)
);
CREATE TABLE IF NOT EXISTS watermarks (
  source TEXT PRIMARY KEY,
  offset INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS facts (
  id INTEGER PRIMARY KEY,
  project TEXT NOT NULL,
  fact TEXT NOT NULL,
  written_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  superseded_by INTEGER REFERENCES facts(id)
);
CREATE TABLE IF NOT EXISTS fact_sources (
  fact_id INTEGER NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
  event_id INTEGER NOT NULL REFERENCES events(id),
  PRIMARY KEY (fact_id, event_id)
);
CREATE VIRTUAL TABLE IF NOT EXISTS facts_fts USING fts5(
  fact, content='facts', content_rowid='id', tokenize='porter unicode61'
);
CREATE TRIGGER IF NOT EXISTS facts_fts_insert AFTER INSERT ON facts BEGIN
  INSERT INTO facts_fts (rowid, fact) VALUES (new.id, new.fact);
END;
CREATE TRIGGER IF NOT EXISTS facts_fts_delete AFTER DELETE ON facts BEGIN
  INSERT INTO facts_fts (facts_fts, rowid, fact) VALUES ('delete', old.id, old.fact);
END;
CREATE TRIGGER IF NOT EXISTS facts_fts_update AFTER UPDATE ON facts BEGIN
  INSERT INTO facts_fts (facts_fts, rowid, fact) VALUES ('delete', old.id, old.fact);
  INSERT INTO facts_fts (rowid, fact) VALUES (new.id, new.fact);
END;
CREATE TABLE IF NOT EXISTS accesses (
  fact_id INTEGER NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
  session_id TEXT NOT NULL,
  at TEXT NOT NULL,
  PRIMARY KEY (fact_id, session_id)
);
CREATE TABLE IF NOT EXISTS event_reads (
  event_id INTEGER NOT NULL REFERENCES events(id),
  session_id TEXT NOT NULL,
  at TEXT NOT NULL,
  PRIMARY KEY (event_id, session_id)
);
CREATE TABLE IF NOT EXISTS event_vectors (
  event_id INTEGER NOT NULL REFERENCES events(id),
  chunk INTEGER NOT NULL,
  model TEXT NOT NULL,
  vector BLOB NOT NULL,
  PRIMARY KEY (event_id, chunk, model)
);
CREATE TABLE IF NOT EXISTS fact_vectors (
  fact_id INTEGER NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
  model TEXT NOT NULL,
  vector BLOB NOT NULL,
  PRIMARY KEY (fact_id, model)
);
CREATE TABLE IF NOT EXISTS fact_changes (
  fact_id INTEGER NOT NULL,
  project TEXT NOT NULL
);
CREATE TRIGGER IF NOT EXISTS facts_changed AFTER UPDATE ON facts BEGIN
  INSERT INTO fact_changes (fact_id, project) VALUES (old.id, old.project);
END;
CREATE TRIGGER IF NOT EXISTS facts_deleted AFTER DELETE ON facts BEGIN
  INSERT INTO fact_changes (fact_id, project) VALUES (old.id, old.project);
END;
CREATE TABLE IF NOT EXISTS pins (
  fact_id INTEGER PRIMARY KEY REFERENCES facts(id) ON DELETE CASCADE,
  pinned_at TEXT NOT NULL,
  expires_at TEXT
);
";

/// Usage report views, created after column migrations because they read `sessions.role`.
///
/// `CREATE VIEW IF NOT EXISTS` leaves an existing view as it is, so a change to a view's SQL also needs
/// a `DROP VIEW` for databases that already hold the old view. `session_roles` gives each session its
/// effective role: a subagent session takes its parent's. Context is the whole prompt of a request:
/// uncached input, cache reads, and cache writes.
const VIEWS: &str = r"
CREATE VIEW IF NOT EXISTS session_roles AS
SELECT s.id AS session_id, s.project AS project, s.harness AS harness,
       COALESCE(parent.role, s.role, 'other') AS role
FROM sessions s
LEFT JOIN sessions parent ON parent.id = s.parent_session_id;
CREATE VIEW IF NOT EXISTS usage_by_role AS
SELECT sr.project AS project,
       sr.role AS role,
       sr.harness AS harness,
       r.model AS model,
       COUNT(*) AS requests,
       SUM(r.input_tokens) AS input_tokens,
       SUM(r.cache_read_tokens) AS cache_read_tokens,
       SUM(r.cache_write_tokens) AS cache_write_tokens,
       SUM(r.output_tokens) AS output_tokens
FROM requests r
JOIN session_roles sr ON sr.session_id = r.session_id
GROUP BY sr.project, sr.role, sr.harness, r.model;
CREATE VIEW IF NOT EXISTS session_context AS
SELECT sr.session_id AS session_id,
       sr.project AS project,
       sr.role AS role,
       sr.harness AS harness,
       COUNT(*) AS requests,
       (SELECT f.input_tokens + f.cache_read_tokens + f.cache_write_tokens
        FROM requests f WHERE f.session_id = sr.session_id ORDER BY f.id LIMIT 1) AS first_context,
       MAX(r.input_tokens + r.cache_read_tokens + r.cache_write_tokens) AS max_context
FROM requests r
JOIN session_roles sr ON sr.session_id = r.session_id
GROUP BY sr.session_id;
";

/// Stored fact record joined with its cited event IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub id: i64,
    pub project: String,
    pub fact: String,
    pub written_at: String,
    pub superseded_by: Option<i64>,
    pub sources: Vec<i64>,
}

/// Active pinned fact returned for session injection or `memory pinned`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedFact {
    pub id: i64,
    pub project: String,
    pub fact: String,
    pub sources: Vec<i64>,
    pub pinned_at: String,
    pub expires_at: Option<String>,
}

/// Parameters for [`record_fact`].
#[derive(Debug, Clone)]
pub struct RecordFactInput<'a> {
    pub project: &'a str,
    pub fact: &'a str,
    pub sources: &'a [i64],
    pub supersedes_id: Option<i64>,
    pub session_id: Option<&'a str>,
    pub at: &'a str,
}

/// Outcome returned by [`record_fact`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedFact {
    pub id: i64,
    pub project: String,
    pub fact: String,
    pub sources: Vec<i64>,
    pub superseded_project: Option<String>,
}

/// Returns the default SQLite path (`$ONEIRONAUTICS_DB` or `$HOME/.agents/insights/memory.db`).
///
/// # Errors
///
/// Returns [`Error::Validation`] if neither `ONEIRONAUTICS_DB` nor `HOME` is set.
pub fn default_db_path() -> Result<PathBuf> {
    if let Ok(explicit) = std::env::var("ONEIRONAUTICS_DB")
        && !explicit.trim().is_empty()
    {
        return Ok(PathBuf::from(explicit));
    }
    let home =
        std::env::var_os("HOME").ok_or_else(|| Error::Validation("HOME is not set; pass --db <path>".to_owned()))?;
    Ok(PathBuf::from(home).join(".agents").join("insights").join("memory.db"))
}

/// Opens (or initializes) the memory SQLite database at `path` in WAL mode with foreign keys enabled.
///
/// # Errors
///
/// Returns [`Error::Io`] or [`Error::Sqlite`] if directory creation, opening, or migration fails.
pub fn open_log(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(path)?;
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;")?;
    conn.execute_batch(SCHEMA)?;
    add_missing_columns(&conn)?;
    conn.execute_batch(VIEWS)?;
    Ok(conn)
}

fn add_missing_columns(conn: &Connection) -> Result<()> {
    let session_cols = table_columns(conn, "sessions")?;
    if !session_cols.iter().any(|c| c == "title") {
        conn.execute_batch("ALTER TABLE sessions ADD COLUMN title TEXT")?;
    }
    if !session_cols.iter().any(|c| c == "role") {
        conn.execute_batch("ALTER TABLE sessions ADD COLUMN role TEXT")?;
    }
    let fact_cols = table_columns(conn, "facts")?;
    if !fact_cols.iter().any(|c| c == "superseded_by") {
        conn.execute_batch("ALTER TABLE facts ADD COLUMN superseded_by INTEGER REFERENCES facts(id)")?;
    }
    Ok(())
}

fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let pragma = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&pragma)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    let mut cols = Vec::new();
    for col in rows {
        cols.push(col?);
    }
    Ok(cols)
}

/// Returns a human-readable scope heading (`everywhere` or the basename of the project path).
#[must_use]
pub fn scope_title(scope: &str) -> &str {
    if scope == EVERYWHERE {
        return EVERYWHERE;
    }
    Path::new(scope).file_name().and_then(|s| s.to_str()).unwrap_or(scope)
}

/// Loads a fact by ID along with its cited source event IDs.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn fact_of(conn: &Connection, id: i64) -> Result<Option<Fact>> {
    let row = conn
        .query_row("SELECT id, project, fact, written_at, superseded_by FROM facts WHERE id = ?1", [id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })
        .optional()?;

    let Some((fact_id, project, fact, written_at, superseded_by)) = row else {
        return Ok(None);
    };
    let sources = sources_of(conn, fact_id)?;
    Ok(Some(Fact { id: fact_id, project, fact, written_at, superseded_by, sources }))
}

/// Lists event IDs cited by `fact_id` in ascending order.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn sources_of(conn: &Connection, fact_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT event_id FROM fact_sources WHERE fact_id = ?1 ORDER BY event_id")?;
    let rows = stmt.query_map([fact_id], |r| r.get::<_, i64>(0))?;
    let mut out = Vec::new();
    for id in rows {
        out.push(id?);
    }
    Ok(out)
}

/// Inserts an append-only fact citing existing events, optionally superseding an older fact.
///
/// # Errors
///
/// Returns [`Error::Validation`], [`Error::Mask`], or [`Error::Sqlite`] when validation or writes fail.
pub fn record_fact(conn: &mut Connection, masker: &dyn Masker, input: &RecordFactInput<'_>) -> Result<RecordedFact> {
    let text = input.fact.trim();
    if text.is_empty() {
        return Err(Error::Validation("fact text cannot be empty".to_owned()));
    }

    let mut seen = HashSet::new();
    let mut unique_sources = Vec::new();
    for &id in input.sources {
        if id <= 0 {
            return Err(Error::Validation("give one or more positive event IDs with --from".to_owned()));
        }
        if seen.insert(id) {
            unique_sources.push(id);
        }
    }
    if unique_sources.is_empty() {
        return Err(Error::Validation("give one or more positive event IDs with --from".to_owned()));
    }

    let sources_json = serde_json::to_string(&unique_sources)?;
    let mut existing = HashSet::new();
    {
        let mut stmt = conn.prepare("SELECT id FROM events WHERE id IN (SELECT value FROM json_each(?1))")?;
        let rows = stmt.query_map([&sources_json], |r| r.get::<_, i64>(0))?;
        for id in rows {
            existing.insert(id?);
        }
    }
    let missing: Vec<String> = unique_sources.iter().filter(|id| !existing.contains(id)).map(i64::to_string).collect();
    if !missing.is_empty() {
        return Err(Error::Validation(format!("unknown event {}", missing.join(", "))));
    }

    let mut superseded_project = None;
    if let Some(target_id) = input.supersedes_id {
        let target: Option<(String, Option<i64>)> = conn
            .query_row("SELECT project, superseded_by FROM facts WHERE id = ?1", [target_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((proj, replaced_by)) = target else {
            return Err(Error::Validation(format!("no fact {target_id}")));
        };
        if let Some(next_id) = replaced_by {
            return Err(Error::Validation(format!("fact {target_id} is already superseded by fact {next_id}")));
        }
        superseded_project = Some(proj);
    }

    let masked = masker.mask_secrets(&[text.to_owned()])?;
    let masked_fact = masked.into_iter().next().unwrap_or_default();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let fact_id: i64 = tx.query_row(
        "INSERT INTO facts (project, fact) VALUES (?1, ?2) RETURNING id",
        params![input.project, &masked_fact],
        |r| r.get(0),
    )?;

    {
        let mut insert_source = tx.prepare("INSERT INTO fact_sources (fact_id, event_id) VALUES (?1, ?2)")?;
        for &event_id in &unique_sources {
            insert_source.execute(params![fact_id, event_id])?;
        }
    }

    if let Some(target_id) = input.supersedes_id {
        tx.execute("UPDATE facts SET superseded_by = ?1 WHERE id = ?2", params![fact_id, target_id])?;
    }

    tx.execute(
        "INSERT OR IGNORE INTO accesses (fact_id, session_id, at)
         SELECT ?1, session_id, MAX(at)
         FROM event_reads
         WHERE event_id IN (SELECT value FROM json_each(?2))
         GROUP BY session_id",
        params![fact_id, &sources_json],
    )?;

    if let Some(sid) = input.session_id {
        tx.execute(
            "INSERT INTO accesses (fact_id, session_id, at) VALUES (?1, ?2, ?3)
             ON CONFLICT (fact_id, session_id) DO UPDATE SET at = excluded.at",
            params![fact_id, sid, input.at],
        )?;
    }

    tx.commit()?;
    Ok(RecordedFact {
        id: fact_id,
        project: input.project.to_owned(),
        fact: masked_fact,
        sources: unique_sources,
        superseded_project,
    })
}

/// Pins an active fact in SQLite with an optional expiration timestamp.
///
/// # Errors
///
/// Returns [`Error::Validation`] if the fact is missing or superseded, or [`Error::Sqlite`] on DB error.
pub fn pin_fact(
    conn: &Connection,
    fact_id: i64,
    pinned_at: &str,
    expires_at: Option<&str>,
    now_iso: &str,
) -> Result<Fact> {
    let Some(fact) = fact_of(conn, fact_id)? else {
        return Err(Error::Validation(format!("no fact {fact_id}")));
    };
    if let Some(next_id) = fact.superseded_by {
        return Err(Error::Validation(format!("fact {fact_id} is superseded by fact {next_id}; pin that one")));
    }
    prune_expired_pins(conn, now_iso)?;
    conn.execute(
        "INSERT INTO pins (fact_id, pinned_at, expires_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (fact_id) DO UPDATE SET pinned_at = excluded.pinned_at, expires_at = excluded.expires_at",
        params![fact_id, pinned_at, expires_at],
    )?;
    Ok(fact)
}

/// Removes a pin on `fact_id` and returns whether a pin row existed.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if deletion fails.
pub fn forget_fact(conn: &Connection, fact_id: i64) -> Result<bool> {
    let changed = conn.execute("DELETE FROM pins WHERE fact_id = ?1", [fact_id])?;
    Ok(changed > 0)
}

/// Deletes pins whose `expires_at` timestamp is at or before `now_iso`.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if deletion fails.
pub fn prune_expired_pins(conn: &Connection, now_iso: &str) -> Result<usize> {
    let changed = conn.execute("DELETE FROM pins WHERE expires_at IS NOT NULL AND expires_at <= ?1", [now_iso])?;
    Ok(changed)
}

/// Lists active non-superseded pins for `scope`, newest `pinned_at` first.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn pinned_in(conn: &Connection, scope: &str, now_iso: &str, limit: usize) -> Result<Vec<PinnedFact>> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT f.id, f.project, f.fact, p.pinned_at, p.expires_at
         FROM pins p
         JOIN facts f ON f.id = p.fact_id
         WHERE f.project = ?1
           AND f.superseded_by IS NULL
           AND (p.expires_at IS NULL OR p.expires_at > ?2)
         ORDER BY p.pinned_at DESC, f.id DESC
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![scope, now_iso, limit_i], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (id, project, fact, pinned_at, expires_at) = row?;
        let sources = sources_of(conn, id)?;
        out.push(PinnedFact { id, project, fact, sources, pinned_at, expires_at });
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
struct RedisPinnedEntry {
    pinned_at: String,
    expires_at: Option<String>,
}

/// Imports existing `memory:pinned:*` entries from a running local Redis into SQLite `pins`.
///
/// # Errors
///
/// Returns [`Error::Validation`], [`Error::Json`], or [`Error::Sqlite`] if `redis-cli` or DB writes fail.
pub fn migrate_redis_pins(conn: &mut Connection, now_iso: &str) -> Result<usize> {
    let keys_out = run_redis_json(&["KEYS", "memory:pinned:*"])?;
    let keys: Vec<String> = serde_json::from_str(&keys_out)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut imported = 0usize;

    for key in keys {
        let entries_out = run_redis_json(&["HGETALL", &key])?;
        let map: BTreeMap<String, String> = serde_json::from_str(&entries_out)?;
        for (raw_id, raw_json) in map {
            let Ok(fact_id) = raw_id.parse::<i64>() else {
                continue;
            };
            let entry: RedisPinnedEntry = serde_json::from_str(&raw_json)?;
            if entry.expires_at.as_deref().is_some_and(|exp| exp <= now_iso) {
                continue;
            }
            let active: Option<Option<i64>> =
                tx.query_row("SELECT superseded_by FROM facts WHERE id = ?1", [fact_id], |r| r.get(0)).optional()?;
            if !matches!(active, Some(None)) {
                continue;
            }
            let rows = tx.execute(
                "INSERT INTO pins (fact_id, pinned_at, expires_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (fact_id) DO NOTHING",
                params![fact_id, entry.pinned_at, entry.expires_at],
            )?;
            imported += rows;
        }
    }

    tx.commit()?;
    Ok(imported)
}

fn run_redis_json(args: &[&str]) -> Result<String> {
    let output = Command::new("redis-cli")
        .args(["-3", "--json"])
        .args(args)
        .output()
        .map_err(|err| Error::Validation(format!("failed to execute redis-cli: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Validation(format!("redis-cli {} failed: {}", args.join(" "), stderr.trim())));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
