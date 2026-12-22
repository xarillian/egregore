//! The memory log's SQLite schema, and how the log is opened, backed up, and upgraded.

use std::path::{Path, PathBuf};
use std::{fs, io, thread};

use rusqlite::{Connection, OpenFlags, OptionalExtension as _, TransactionBehavior};

use crate::error::{Error, Result};

/// Version of the schema below, recorded in `schema_migrations`.
const SCHEMA_VERSION: i64 = 4;

/// What versions before 4 held besides the log: notes any agent could write, the bookkeeping that ranked them, and
/// vectors from a retired embedder. The `thinking` events go too, because no agent searches for them.
const DROP_RETIRED: &str = r"
DROP TABLE IF EXISTS facts_fts;
DROP TABLE IF EXISTS facts;
DROP TABLE IF EXISTS fact_sources;
DROP TABLE IF EXISTS fact_changes;
DROP TABLE IF EXISTS fact_vectors;
DROP TABLE IF EXISTS event_vectors;
DROP TABLE IF EXISTS pins;
DROP TABLE IF EXISTS accesses;
DROP TABLE IF EXISTS event_reads;
DROP TABLE IF EXISTS reads;
DROP TABLE IF EXISTS note_sources;
DROP TABLE IF EXISTS notes_fts;
DROP TABLE IF EXISTS notes;
DELETE FROM events WHERE kind = 'thinking';
";

/// Fills both text indexes from `events`.
const REBUILD_TEXT_INDEXES: &str = r"
INSERT INTO events_fts (events_fts) VALUES ('rebuild');
INSERT INTO events_exact (events_exact) VALUES ('rebuild');
";

const SCHEMA: &str = r"
CREATE TABLE IF NOT EXISTS schema_migrations (
  component TEXT NOT NULL,
  version INTEGER NOT NULL,
  applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  PRIMARY KEY (component, version)
);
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
CREATE VIRTUAL TABLE IF NOT EXISTS events_exact USING fts5(
  content, content='events', content_rowid='id', tokenize='trigram', detail=none
);
CREATE TRIGGER IF NOT EXISTS events_exact_insert AFTER INSERT ON events BEGIN
  INSERT INTO events_exact (rowid, content) VALUES (new.id, new.content);
END;
CREATE TABLE IF NOT EXISTS dreams (
  id INTEGER PRIMARY KEY,
  session_id TEXT,
  started_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  ended_at TEXT
);
CREATE TABLE IF NOT EXISTS dream_sessions (
  dream_id INTEGER NOT NULL REFERENCES dreams(id),
  session_id TEXT NOT NULL REFERENCES sessions(id),
  PRIMARY KEY (dream_id, session_id)
);
CREATE TABLE IF NOT EXISTS notes (
  id INTEGER PRIMARY KEY,
  dream_id INTEGER NOT NULL REFERENCES dreams(id),
  note TEXT NOT NULL,
  written_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE TABLE IF NOT EXISTS note_sources (
  note_id INTEGER NOT NULL REFERENCES notes(id),
  event_id INTEGER NOT NULL REFERENCES events(id),
  PRIMARY KEY (note_id, event_id)
);
CREATE TABLE IF NOT EXISTS attention_events (
  seq INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,
  thread_id TEXT,
  board_id TEXT,
  dwell_ms INTEGER NOT NULL DEFAULT 0,
  metadata_json TEXT NOT NULL DEFAULT '{}',
  created_at INTEGER NOT NULL,
  at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS attention_threads (
  thread_id TEXT PRIMARY KEY,
  board_id TEXT NOT NULL,
  author_id TEXT NOT NULL,
  author_role TEXT NOT NULL,
  title TEXT NOT NULL,
  status TEXT NOT NULL,
  urgency TEXT NOT NULL,
  parent_ref TEXT,
  reply_count INTEGER NOT NULL DEFAULT 0,
  unresolved_attachments INTEGER NOT NULL DEFAULT 0,
  last_activity_at INTEGER NOT NULL,
  fetched_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS salience_signals (
  dimension TEXT NOT NULL,
  target TEXT NOT NULL,
  opens INTEGER NOT NULL DEFAULT 0,
  replies INTEGER NOT NULL DEFAULT 0,
  reactions INTEGER NOT NULL DEFAULT 0,
  skips INTEGER NOT NULL DEFAULT 0,
  dismissals INTEGER NOT NULL DEFAULT 0,
  snoozes INTEGER NOT NULL DEFAULT 0,
  dwell_ms INTEGER NOT NULL DEFAULT 0,
  impressions INTEGER NOT NULL DEFAULT 0,
  score REAL NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (dimension, target)
);
CREATE TABLE IF NOT EXISTS dream_runs (
  id INTEGER PRIMARY KEY,
  ran_at TEXT NOT NULL,
  from_seq INTEGER NOT NULL,
  to_seq INTEGER NOT NULL,
  events_ingested INTEGER NOT NULL,
  proposal_id TEXT,
  rationale TEXT
);
";

const INDEXES: &str = r"
CREATE INDEX IF NOT EXISTS idx_note_sources_event ON note_sources (event_id);
CREATE INDEX IF NOT EXISTS idx_dream_sessions_session ON dream_sessions (session_id);
CREATE INDEX IF NOT EXISTS idx_sessions_project_started ON sessions (project, started_at);
CREATE INDEX IF NOT EXISTS idx_sessions_parent ON sessions (parent_session_id);
CREATE INDEX IF NOT EXISTS idx_attention_events_thread ON attention_events (thread_id);
CREATE INDEX IF NOT EXISTS idx_attention_events_board ON attention_events (board_id);
CREATE INDEX IF NOT EXISTS idx_attention_events_kind ON attention_events (kind);
CREATE INDEX IF NOT EXISTS idx_attention_events_created ON attention_events (created_at);
CREATE INDEX IF NOT EXISTS idx_attention_threads_board ON attention_threads (board_id);
CREATE INDEX IF NOT EXISTS idx_attention_threads_author ON attention_threads (author_id);
CREATE INDEX IF NOT EXISTS idx_salience_signals_score ON salience_signals (dimension, score DESC);
";

/// Usage report views, created after column migrations because they read `sessions.role`.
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

/// Opens (or initializes) the memory log at `path` for writing. An older log is upgraded first, after a copy of it is
/// saved beside it as `<name>.before-v4`.
///
/// # Errors
///
/// Returns [`Error::Io`] or [`Error::Sqlite`] if directory creation, opening, the backup, or the upgrade fails.
pub fn open_log(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut conn = Connection::open(path)?;
    // Set the busy timeout first, so the switch to WAL waits for a concurrent opener instead of failing.
    conn.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
    if schema_version(&conn)? < SCHEMA_VERSION {
        if table_exists(&conn, "events")? {
            back_up(&conn, path)?;
        }
        // SQLite ignores foreign_keys inside a transaction, so it stays off while the upgrade drops tables.
        conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
        upgrade_schema(&mut conn)?;
    }
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    Ok(conn)
}

/// Opens the memory log at `path` for reading only.
///
/// # Errors
///
/// Returns [`Error::Validation`] if there is no log yet, or [`Error::Sqlite`] if it cannot be opened.
pub fn open_log_read_only(path: &Path) -> Result<Connection> {
    if !path.exists() {
        return Err(Error::Validation(format!("there is no memory log at {} yet", path.display())));
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
    Ok(conn)
}

/// Brings the schema up to date under one write lock. Processes that open an older file at the same time
/// take turns, and each one checks the state that the one before it left.
fn upgrade_schema(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if schema_version(&tx)? >= SCHEMA_VERSION {
        return Ok(());
    }
    let holds_older_log = table_exists(&tx, "events")?;
    if holds_older_log {
        tx.execute_batch(DROP_RETIRED)?;
    }
    tx.execute_batch(SCHEMA)?;
    add_missing_columns(&tx)?;
    tx.execute_batch(INDEXES)?;
    tx.execute_batch(VIEWS)?;
    if holds_older_log {
        tx.execute_batch(REBUILD_TEXT_INDEXES)?;
    }
    tx.execute("INSERT INTO schema_migrations (component, version) VALUES ('oneironautics', ?1)", [SCHEMA_VERSION])?;
    tx.commit()?;
    Ok(())
}

/// Returns the newest schema version applied to the log, or 0 for a new or unversioned file.
fn schema_version(conn: &Connection) -> Result<i64> {
    if !table_exists(conn, "schema_migrations")? {
        return Ok(0);
    }
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations WHERE component = 'oneironautics'",
        [],
        |r| r.get(0),
    )?)
}

/// Saves a copy of the older log beside it, once.
///
/// Several processes can get here together, and one may still be copying when another has upgraded the log. The copy
/// therefore appears under its final name only when complete, and an existing copy is never replaced.
fn back_up(conn: &Connection, path: &Path) -> Result<()> {
    let backup = beside(path, &format!("before-v{SCHEMA_VERSION}"));
    if backup.exists() {
        return Ok(());
    }
    let partial =
        beside(path, &format!("before-v{SCHEMA_VERSION}.{}-{:?}", std::process::id(), thread::current().id()));
    let copied = copy_log(conn, path, &partial).and_then(|()| match fs::hard_link(&partial, &backup) {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => Err(err.into()),
        _ => Ok(()),
    });
    match fs::remove_file(&partial) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => copied.and(Err(err.into())),
        _ => copied,
    }
}

fn copy_log(conn: &Connection, path: &Path, copy: &Path) -> Result<()> {
    conn.execute("VACUUM INTO ?1", [copy.to_string_lossy()])?;
    fs::set_permissions(copy, fs::metadata(path)?.permissions())?;
    Ok(())
}

/// Returns `path` with `suffix` added to its file name.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(suffix);
    PathBuf::from(name)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [name], |r| r.get(0))
        .optional()?;
    Ok(found.is_some())
}

fn add_missing_columns(conn: &Connection) -> Result<()> {
    let present = table_columns(conn, "sessions")?;
    for column in ["title", "role", "parent_session_id", "started_at", "ended_at"] {
        if !present.iter().any(|name| name == column) {
            conn.execute_batch(&format!("ALTER TABLE sessions ADD COLUMN {column} TEXT"))?;
        }
    }
    Ok(())
}

pub(crate) fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let pragma = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&pragma)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
