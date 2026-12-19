//! SQLite schema, legacy `facts` -> `notes` migration, append-only note logging, and native `pins` persistence.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};

use crate::error::{Error, Result};
use crate::mask::Masker;

/// Shared cross-project scope name used with `memory note --everywhere`.
pub const EVERYWHERE: &str = "everywhere";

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
CREATE TABLE IF NOT EXISTS notes (
  id INTEGER PRIMARY KEY,
  project TEXT NOT NULL,
  note TEXT NOT NULL,
  written_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  superseded_by INTEGER REFERENCES notes(id)
);
CREATE TABLE IF NOT EXISTS note_sources (
  note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
  event_id INTEGER NOT NULL REFERENCES events(id),
  PRIMARY KEY (note_id, event_id)
);
CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
  note, content='notes', content_rowid='id', tokenize='porter unicode61'
);
CREATE TRIGGER IF NOT EXISTS notes_fts_insert AFTER INSERT ON notes BEGIN
  INSERT INTO notes_fts (rowid, note) VALUES (new.id, new.note);
END;
CREATE TRIGGER IF NOT EXISTS notes_fts_delete AFTER DELETE ON notes BEGIN
  INSERT INTO notes_fts (notes_fts, rowid, note) VALUES ('delete', old.id, old.note);
END;
CREATE TRIGGER IF NOT EXISTS notes_fts_update AFTER UPDATE ON notes BEGIN
  INSERT INTO notes_fts (notes_fts, rowid, note) VALUES ('delete', old.id, old.note);
  INSERT INTO notes_fts (rowid, note) VALUES (new.id, new.note);
END;
CREATE TABLE IF NOT EXISTS accesses (
  note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
  session_id TEXT NOT NULL,
  at TEXT NOT NULL,
  PRIMARY KEY (note_id, session_id)
);
CREATE TABLE IF NOT EXISTS event_reads (
  event_id INTEGER NOT NULL REFERENCES events(id),
  session_id TEXT NOT NULL,
  at TEXT NOT NULL,
  PRIMARY KEY (event_id, session_id)
);
CREATE TABLE IF NOT EXISTS pins (
  note_id INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE,
  pinned_at TEXT NOT NULL,
  expires_at TEXT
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
CREATE INDEX IF NOT EXISTS idx_sessions_project_started ON sessions (project, started_at);
CREATE INDEX IF NOT EXISTS idx_sessions_parent ON sessions (parent_session_id);
CREATE INDEX IF NOT EXISTS idx_notes_project_active ON notes (project, superseded_by);
CREATE INDEX IF NOT EXISTS idx_notes_superseded ON notes (superseded_by);
CREATE INDEX IF NOT EXISTS idx_accesses_at ON accesses (at);
CREATE INDEX IF NOT EXISTS idx_event_reads_at ON event_reads (at);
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

/// Stored note record joined with its cited event IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub id: i64,
    pub project: String,
    pub note: String,
    pub written_at: String,
    pub superseded_by: Option<i64>,
    pub sources: Vec<i64>,
}

/// Active pinned note returned for session injection or `memory pinned`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedNote {
    pub id: i64,
    pub project: String,
    pub note: String,
    pub written_at: String,
    pub sources: Vec<i64>,
    pub pinned_at: String,
    pub expires_at: Option<String>,
}

/// Parameters for [`write_note`].
#[derive(Debug, Clone)]
pub struct WriteNoteInput<'a> {
    pub project: &'a str,
    pub note: &'a str,
    pub sources: &'a [i64],
    pub supersedes_id: Option<i64>,
    pub session_id: Option<&'a str>,
    pub at: &'a str,
}

/// Outcome returned by [`write_note`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenNote {
    pub id: i64,
    pub project: String,
    pub note: String,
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

/// Opens (or initializes) the memory SQLite database at `path`, migrating legacy `facts` schemas to `notes`.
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
    let mut conn = Connection::open(path)?;
    // Set the busy timeout first, so the switch to WAL waits for a concurrent opener instead of failing.
    conn.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
    // SQLite ignores foreign_keys inside a transaction, so it stays off while the upgrade rebuilds tables.
    conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
    let upgraded = upgrade_schema(&mut conn);
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    upgraded?;
    Ok(conn)
}

/// Brings the schema up to date under one write lock. Processes that open an older file at the same time
/// take turns, and each one checks the state that the one before it left.
fn upgrade_schema(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if table_exists(&tx, "facts")? {
        migrate_facts_to_notes(&tx)?;
    }
    drop_legacy_artifacts(&tx)?;
    tx.execute_batch(SCHEMA)?;
    add_missing_columns(&tx)?;
    tx.execute_batch(INDEXES)?;
    tx.execute_batch(VIEWS)?;
    tx.execute("INSERT OR IGNORE INTO schema_migrations (component, version) VALUES ('oneironautics', 2)", [])?;
    tx.execute("INSERT OR IGNORE INTO schema_migrations (component, version) VALUES ('oneironautics', 3)", [])?;
    tx.commit()?;
    Ok(())
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [name], |r| r.get(0))
        .optional()?;
    Ok(found.is_some())
}

fn drop_legacy_artifacts(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DROP TRIGGER IF EXISTS facts_changed;
         DROP TRIGGER IF EXISTS facts_deleted;
         DROP TABLE IF EXISTS fact_changes;
         DROP TABLE IF EXISTS event_vectors;
         DROP TABLE IF EXISTS fact_vectors;",
    )?;
    Ok(())
}

fn migrate_facts_to_notes(tx: &Connection) -> Result<()> {
    tx.execute_batch(
        "DROP TRIGGER IF EXISTS facts_fts_insert;
         DROP TRIGGER IF EXISTS facts_fts_delete;
         DROP TRIGGER IF EXISTS facts_fts_update;
         DROP TRIGGER IF EXISTS facts_changed;
         DROP TRIGGER IF EXISTS facts_deleted;
         DROP TABLE IF EXISTS facts_fts;
         DROP TABLE IF EXISTS fact_changes;
         DROP TABLE IF EXISTS event_vectors;
         DROP TABLE IF EXISTS fact_vectors;

         CREATE TABLE IF NOT EXISTS notes (
           id INTEGER PRIMARY KEY,
           project TEXT NOT NULL,
           note TEXT NOT NULL,
           written_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
           superseded_by INTEGER REFERENCES notes(id)
         );
         CREATE TABLE IF NOT EXISTS note_sources (
           note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
           event_id INTEGER NOT NULL REFERENCES events(id),
           PRIMARY KEY (note_id, event_id)
         );
         INSERT OR IGNORE INTO notes (id, project, note, written_at, superseded_by)
           SELECT id, project, fact, written_at, superseded_by FROM facts;
         INSERT OR IGNORE INTO note_sources (note_id, event_id)
           SELECT fact_id, event_id FROM fact_sources;",
    )?;

    if table_exists(tx, "pins")? && table_columns(tx, "pins")?.iter().any(|c| c == "fact_id") {
        tx.execute_batch(
            "CREATE TABLE pins_new (
               note_id INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE,
               pinned_at TEXT NOT NULL,
               expires_at TEXT
             );
             INSERT OR IGNORE INTO pins_new (note_id, pinned_at, expires_at)
               SELECT fact_id, pinned_at, expires_at FROM pins;
             DROP TABLE pins;
             ALTER TABLE pins_new RENAME TO pins;",
        )?;
    }

    if table_exists(tx, "accesses")? && table_columns(tx, "accesses")?.iter().any(|c| c == "fact_id") {
        tx.execute_batch(
            "CREATE TABLE accesses_new (
               note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
               session_id TEXT NOT NULL,
               at TEXT NOT NULL,
               PRIMARY KEY (note_id, session_id)
             );
             INSERT OR IGNORE INTO accesses_new (note_id, session_id, at)
               SELECT fact_id, session_id, at FROM accesses;
             DROP TABLE accesses;
             ALTER TABLE accesses_new RENAME TO accesses;",
        )?;
    }

    tx.execute_batch(
        "DROP TABLE IF EXISTS fact_sources;
         DROP TABLE IF EXISTS facts;
         CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
           note, content='notes', content_rowid='id', tokenize='porter unicode61'
         );
         INSERT INTO notes_fts (notes_fts) VALUES ('rebuild');",
    )?;
    Ok(())
}

fn add_missing_columns(conn: &Connection) -> Result<()> {
    let session_cols = table_columns(conn, "sessions")?;
    if !session_cols.iter().any(|c| c == "title") {
        conn.execute_batch("ALTER TABLE sessions ADD COLUMN title TEXT")?;
    }
    if !session_cols.iter().any(|c| c == "role") {
        conn.execute_batch("ALTER TABLE sessions ADD COLUMN role TEXT")?;
    }
    if !session_cols.iter().any(|c| c == "parent_session_id") {
        conn.execute_batch("ALTER TABLE sessions ADD COLUMN parent_session_id TEXT")?;
    }
    if !session_cols.iter().any(|c| c == "started_at") {
        conn.execute_batch("ALTER TABLE sessions ADD COLUMN started_at TEXT")?;
    }
    if !session_cols.iter().any(|c| c == "ended_at") {
        conn.execute_batch("ALTER TABLE sessions ADD COLUMN ended_at TEXT")?;
    }
    let note_cols = table_columns(conn, "notes")?;
    if !note_cols.iter().any(|c| c == "superseded_by") {
        conn.execute_batch("ALTER TABLE notes ADD COLUMN superseded_by INTEGER REFERENCES notes(id)")?;
    }
    Ok(())
}

pub(crate) fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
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

/// Returns the `YYYY-MM-DD` date prefix of an ISO-8601 timestamp.
#[must_use]
pub fn short_date(iso: &str) -> &str {
    iso.get(..10).unwrap_or(iso)
}

/// Loads a note by ID along with its cited source event IDs.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn note_of(conn: &Connection, id: i64) -> Result<Option<Note>> {
    let row = conn
        .query_row("SELECT id, project, note, written_at, superseded_by FROM notes WHERE id = ?1", [id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })
        .optional()?;

    let Some((note_id, project, note, written_at, superseded_by)) = row else {
        return Ok(None);
    };
    let sources = sources_of(conn, note_id)?;
    Ok(Some(Note { id: note_id, project, note, written_at, superseded_by, sources }))
}

/// Lists event IDs cited by `note_id` in ascending order.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn sources_of(conn: &Connection, note_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT event_id FROM note_sources WHERE note_id = ?1 ORDER BY event_id")?;
    let rows = stmt.query_map([note_id], |r| r.get::<_, i64>(0))?;
    let mut out = Vec::new();
    for id in rows {
        out.push(id?);
    }
    Ok(out)
}

/// Inserts an append-only note citing existing events, optionally superseding an older note.
///
/// # Errors
///
/// Returns [`Error::Validation`], [`Error::Mask`], or [`Error::Sqlite`] when validation or writes fail.
pub fn write_note(conn: &mut Connection, masker: &dyn Masker, input: &WriteNoteInput<'_>) -> Result<WrittenNote> {
    let text = input.note.trim();
    if text.is_empty() {
        return Err(Error::Validation("note text cannot be empty".to_owned()));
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
            .query_row("SELECT project, superseded_by FROM notes WHERE id = ?1", [target_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((proj, replaced_by)) = target else {
            return Err(Error::Validation(format!("no note {target_id}")));
        };
        if let Some(next_id) = replaced_by {
            return Err(Error::Validation(format!("note {target_id} is already superseded by note {next_id}")));
        }
        superseded_project = Some(proj);
    }

    let masked = masker.mask_secrets(&[text.to_owned()])?;
    let masked_note = masked.into_iter().next().unwrap_or_default();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let note_id: i64 = tx.query_row(
        "INSERT INTO notes (project, note) VALUES (?1, ?2) RETURNING id",
        params![input.project, &masked_note],
        |r| r.get(0),
    )?;

    {
        let mut insert_source = tx.prepare("INSERT INTO note_sources (note_id, event_id) VALUES (?1, ?2)")?;
        for &event_id in &unique_sources {
            insert_source.execute(params![note_id, event_id])?;
        }
    }

    if let Some(target_id) = input.supersedes_id {
        tx.execute("UPDATE notes SET superseded_by = ?1 WHERE id = ?2", params![note_id, target_id])?;
    }

    tx.execute(
        "INSERT OR IGNORE INTO accesses (note_id, session_id, at)
         SELECT ?1, session_id, MAX(at)
         FROM event_reads
         WHERE event_id IN (SELECT value FROM json_each(?2))
         GROUP BY session_id",
        params![note_id, &sources_json],
    )?;

    if let Some(sid) = input.session_id {
        tx.execute(
            "INSERT INTO accesses (note_id, session_id, at) VALUES (?1, ?2, ?3)
             ON CONFLICT (note_id, session_id) DO UPDATE SET at = excluded.at",
            params![note_id, sid, input.at],
        )?;
    }

    tx.commit()?;
    Ok(WrittenNote {
        id: note_id,
        project: input.project.to_owned(),
        note: masked_note,
        sources: unique_sources,
        superseded_project,
    })
}

/// Pins an active note in SQLite with an optional expiration timestamp.
///
/// # Errors
///
/// Returns [`Error::Validation`] if the note is missing or superseded, or [`Error::Sqlite`] on DB error.
pub fn pin_note(
    conn: &Connection,
    note_id: i64,
    pinned_at: &str,
    expires_at: Option<&str>,
    now_iso: &str,
) -> Result<Note> {
    let Some(note) = note_of(conn, note_id)? else {
        return Err(Error::Validation(format!("no note {note_id}")));
    };
    if let Some(next_id) = note.superseded_by {
        return Err(Error::Validation(format!("note {note_id} is superseded by note {next_id}; pin that one")));
    }
    prune_expired_pins(conn, now_iso)?;
    conn.execute(
        "INSERT INTO pins (note_id, pinned_at, expires_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (note_id) DO UPDATE SET pinned_at = excluded.pinned_at, expires_at = excluded.expires_at",
        params![note_id, pinned_at, expires_at],
    )?;
    Ok(note)
}

/// Removes a pin on `note_id` and returns whether a pin row existed.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if deletion fails.
pub fn forget_note(conn: &Connection, note_id: i64) -> Result<bool> {
    let changed = conn.execute("DELETE FROM pins WHERE note_id = ?1", [note_id])?;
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
pub fn pinned_in(conn: &Connection, scope: &str, now_iso: &str, limit: usize) -> Result<Vec<PinnedNote>> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT n.id, n.project, n.note, n.written_at, p.pinned_at, p.expires_at
         FROM pins p
         JOIN notes n ON n.id = p.note_id
         WHERE n.project = ?1
           AND n.superseded_by IS NULL
           AND (p.expires_at IS NULL OR p.expires_at > ?2)
         ORDER BY p.pinned_at DESC, n.id DESC
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![scope, now_iso, limit_i], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (id, project, note, written_at, pinned_at, expires_at) = row?;
        let sources = sources_of(conn, id)?;
        out.push(PinnedNote { id, project, note, written_at, sources, pinned_at, expires_at });
    }
    Ok(out)
}
