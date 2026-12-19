//! Windowed event reads, session listing, candidate surfacing, hot-note ranking, and schema description.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::error::Result;
use crate::log::sources_of;

/// Event row rendered by `read <event id> [--around n]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowEvent {
    pub id: i64,
    pub session_id: String,
    pub seq: i64,
    pub at: String,
    pub kind: String,
    pub tool: Option<String>,
    pub content: String,
    pub harness: String,
    pub project: String,
}

/// Session summary rendered by `list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub harness: String,
    pub project: String,
    pub title: Option<String>,
    pub parent_session_id: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub events: i64,
    pub first_prompt: Option<String>,
}

/// Uncited event read across multiple sessions, returned by `candidates`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateEvent {
    pub id: i64,
    pub session_id: String,
    pub seq: i64,
    pub at: String,
    pub kind: String,
    pub tool: Option<String>,
    pub content: String,
    pub project: String,
    pub sessions: i64,
}

/// Frequently read active note returned by [`hot_notes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotNote {
    pub id: i64,
    pub note: String,
    pub written_at: String,
    pub sessions: i64,
    pub sources: Vec<i64>,
}

/// Event-kind distribution row returned inside [`DescribeStats`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindCount {
    pub kind: String,
    pub events: i64,
}

/// Project-harness summary row returned inside [`DescribeStats`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSessionStat {
    pub project: String,
    pub harness: String,
    pub sessions: i64,
    pub first: String,
    pub last: String,
}

/// Note-count summary row returned inside [`DescribeStats`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectNoteStat {
    pub project: String,
    pub notes: i64,
    pub superseded: i64,
}

/// Complete schema DDL and summary metrics returned by [`describe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescribeStats {
    pub tables: Vec<String>,
    pub kinds: Vec<KindCount>,
    pub projects: Vec<ProjectSessionStat>,
    pub notes: Vec<ProjectNoteStat>,
    pub attention_events: i64,
    pub dream_runs: i64,
}

/// Aggregated token usage row queried from the `usage_by_role` view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleUsage {
    pub project: String,
    pub role: String,
    pub harness: String,
    pub model: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub output_tokens: i64,
}

/// Per-session context size summary queried from the `session_context` view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContext {
    pub session_id: String,
    pub project: String,
    pub role: String,
    pub harness: String,
    pub requests: i64,
    pub first_context: Option<i64>,
    pub max_context: i64,
}

/// Loads `event_id` together with `around` neighboring events in the same session.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if querying fails.
pub fn event_window(conn: &Connection, event_id: i64, around: i64) -> Result<Vec<WindowEvent>> {
    let focus: Option<(String, i64)> = conn
        .query_row("SELECT session_id, seq FROM events WHERE id = ?1", [event_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((session_id, seq)) = focus else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(
        "SELECT e.id, e.session_id, e.seq, e.at, e.kind, e.tool, e.content, s.harness, s.project
         FROM events e JOIN sessions s ON s.id = e.session_id
         WHERE e.session_id = ?1 AND e.seq BETWEEN ?2 AND ?3
         ORDER BY e.seq",
    )?;
    let rows = stmt.query_map(params![session_id, seq.saturating_sub(around), seq.saturating_add(around)], |r| {
        Ok(WindowEvent {
            id: r.get(0)?,
            session_id: r.get(1)?,
            seq: r.get(2)?,
            at: r.get(3)?,
            kind: r.get(4)?,
            tool: r.get(5)?,
            content: r.get(6)?,
            harness: r.get(7)?,
            project: r.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Returns active (non-superseded) note IDs citing `event_id`.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if querying fails.
pub fn active_notes_citing(conn: &Connection, event_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT ns.note_id
         FROM note_sources ns
         JOIN notes n ON n.id = ns.note_id
         WHERE ns.event_id = ?1 AND n.superseded_by IS NULL
         ORDER BY ns.note_id",
    )?;
    let rows = stmt.query_map([event_id], |r| r.get::<_, i64>(0))?;
    let mut out = Vec::new();
    for id in rows {
        out.push(id?);
    }
    Ok(out)
}

/// Returns IDs of notes superseded by `note_id`.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if querying fails.
pub fn supersedes(conn: &Connection, note_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT id FROM notes WHERE superseded_by = ?1 ORDER BY id")?;
    let rows = stmt.query_map([note_id], |r| r.get::<_, i64>(0))?;
    let mut out = Vec::new();
    for id in rows {
        out.push(id?);
    }
    Ok(out)
}

/// Lists recent sessions optionally filtered by `project` and `since` date/timestamp.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if querying fails.
pub fn list_sessions(
    conn: &Connection,
    project: Option<&str>,
    since: Option<&str>,
    limit: usize,
) -> Result<Vec<SessionSummary>> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT s.id, s.harness, s.project, s.title, s.parent_session_id, s.started_at, s.ended_at, COUNT(e.id),
                (SELECT content FROM events WHERE session_id = s.id AND kind = 'user' ORDER BY seq LIMIT 1)
         FROM sessions s LEFT JOIN events e ON e.session_id = s.id
         WHERE (?1 IS NULL OR s.project = ?1) AND (?2 IS NULL OR s.started_at >= ?2)
         GROUP BY s.id
         ORDER BY COALESCE(s.started_at, MIN(e.at)) DESC
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![project, since, limit_i], |r| {
        Ok(SessionSummary {
            id: r.get(0)?,
            harness: r.get(1)?,
            project: r.get(2)?,
            title: r.get(3)?,
            parent_session_id: r.get(4)?,
            started_at: r.get(5)?,
            ended_at: r.get(6)?,
            events: r.get(7)?,
            first_prompt: r.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Returns DDL statements and high-level counts describing the database.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if querying fails.
pub fn describe(conn: &Connection) -> Result<DescribeStats> {
    let mut tables = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT sql FROM sqlite_master
             WHERE (type = 'table' AND name IN (
                 'sessions', 'events', 'requests', 'event_reads', 'notes', 'note_sources',
                 'accesses', 'pins', 'attention_events', 'attention_threads', 'salience_signals', 'dream_runs'
             ))
                OR type = 'view'
             ORDER BY type, name",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for sql in rows {
            tables.push(sql?);
        }
    }

    let mut kinds = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT kind, COUNT(*) FROM events GROUP BY kind ORDER BY COUNT(*) DESC")?;
        let rows = stmt.query_map([], |r| Ok(KindCount { kind: r.get(0)?, events: r.get(1)? }))?;
        for row in rows {
            kinds.push(row?);
        }
    }

    let mut projects = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT s.project, s.harness, COUNT(DISTINCT s.id), MIN(e.at), MAX(e.at)
             FROM sessions s JOIN events e ON e.session_id = s.id
             GROUP BY s.project, s.harness ORDER BY MAX(e.at) DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ProjectSessionStat {
                project: r.get(0)?,
                harness: r.get(1)?,
                sessions: r.get(2)?,
                first: r.get(3)?,
                last: r.get(4)?,
            })
        })?;
        for row in rows {
            projects.push(row?);
        }
    }

    let mut notes = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT project, COUNT(*), COALESCE(SUM(superseded_by IS NOT NULL), 0) FROM notes GROUP BY project",
        )?;
        let rows = stmt
            .query_map([], |r| Ok(ProjectNoteStat { project: r.get(0)?, notes: r.get(1)?, superseded: r.get(2)? }))?;
        for row in rows {
            notes.push(row?);
        }
    }

    let attention_events: i64 = conn.query_row("SELECT COUNT(*) FROM attention_events", [], |r| r.get(0))?;
    let dream_runs: i64 = conn.query_row("SELECT COUNT(*) FROM dream_runs", [], |r| r.get(0))?;

    Ok(DescribeStats { tables, kinds, projects, notes, attention_events, dream_runs })
}

/// Queries aggregated token usage by role, harness, and model, optionally filtered by `project`.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if querying fails.
pub fn usage_by_role(conn: &Connection, project: Option<&str>) -> Result<Vec<RoleUsage>> {
    let mut stmt = conn.prepare(
        "SELECT project, role, harness, model, requests, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens
         FROM usage_by_role
         WHERE (?1 IS NULL OR project = ?1)
         ORDER BY project, role, harness, model",
    )?;
    let rows = stmt.query_map([project], |r| {
        Ok(RoleUsage {
            project: r.get(0)?,
            role: r.get(1)?,
            harness: r.get(2)?,
            model: r.get(3)?,
            requests: r.get(4)?,
            input_tokens: r.get(5)?,
            cache_read_tokens: r.get(6)?,
            cache_write_tokens: r.get(7)?,
            output_tokens: r.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Queries per-session context summaries, optionally filtered by `project`.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if querying fails.
pub fn session_contexts(conn: &Connection, project: Option<&str>, limit: usize) -> Result<Vec<SessionContext>> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT session_id, project, role, harness, requests, first_context, max_context
         FROM session_context
         WHERE (?1 IS NULL OR project = ?1)
         ORDER BY max_context DESC, session_id ASC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![project, limit_i], |r| {
        Ok(SessionContext {
            session_id: r.get(0)?,
            project: r.get(1)?,
            role: r.get(2)?,
            harness: r.get(3)?,
            requests: r.get(4)?,
            first_context: r.get(5)?,
            max_context: r.get(6)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Records at most one access per `(note_id, session_id)`.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if the upsert fails.
pub fn record_access(conn: &Connection, note_ids: &[i64], session_id: &str, at: &str) -> Result<()> {
    let mut stmt = conn.prepare(
        "INSERT INTO accesses (note_id, session_id, at) VALUES (?1, ?2, ?3)
         ON CONFLICT (note_id, session_id) DO UPDATE SET at = excluded.at",
    )?;
    let unique: HashSet<i64> = note_ids.iter().copied().collect();
    for id in unique {
        stmt.execute(params![id, session_id, at])?;
    }
    Ok(())
}

/// Records that `session_id` read `event_id` at `at`.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if insertion fails.
pub fn record_event_read(conn: &Connection, event_id: i64, session_id: &str, at: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO event_reads (event_id, session_id, at) VALUES (?1, ?2, ?3)
         ON CONFLICT (event_id, session_id) DO UPDATE SET at = excluded.at",
        params![event_id, session_id, at],
    )?;
    Ok(())
}

/// Returns how many distinct sessions read `event_id` at or after `since`.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if querying fails.
pub fn event_read_sessions(conn: &Connection, event_id: i64, since: &str) -> Result<i64> {
    let count = conn.query_row(
        "SELECT COUNT(*) FROM event_reads WHERE event_id = ?1 AND at >= ?2",
        params![event_id, since],
        |r| r.get(0),
    )?;
    Ok(count)
}

/// Lists frequently read events not yet cited by any active note.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if querying fails.
pub fn hot_uncited_events(
    conn: &Connection,
    project: Option<&str>,
    since: &str,
    min_sessions: i64,
    limit: usize,
) -> Result<Vec<CandidateEvent>> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT e.id, e.session_id, e.seq, e.at, e.kind, e.tool, e.content, s.project, COUNT(er.session_id) AS sessions
         FROM events e
         JOIN sessions s ON s.id = e.session_id
         JOIN event_reads er ON er.event_id = e.id
         WHERE (?1 IS NULL OR s.project = ?1)
           AND er.at >= ?2
           AND NOT EXISTS (
             SELECT 1 FROM note_sources ns
             JOIN notes n ON n.id = ns.note_id
             WHERE ns.event_id = e.id AND n.superseded_by IS NULL
           )
         GROUP BY e.id
         HAVING sessions >= ?3
         ORDER BY sessions DESC, MAX(er.at) DESC
         LIMIT ?4",
    )?;
    let rows = stmt.query_map(params![project, since, min_sessions, limit_i], |r| {
        Ok(CandidateEvent {
            id: r.get(0)?,
            session_id: r.get(1)?,
            seq: r.get(2)?,
            at: r.get(3)?,
            kind: r.get(4)?,
            tool: r.get(5)?,
            content: r.get(6)?,
            project: r.get(7)?,
            sessions: r.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Queries the most-accessed non-superseded notes for `scope` since `since`, excluding active pins.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if querying fails.
pub fn hot_notes(conn: &Connection, scope: &str, since: &str, now_iso: &str, limit: usize) -> Result<Vec<HotNote>> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT n.id, n.note, n.written_at, COUNT(a.session_id) AS sessions
         FROM notes n
         JOIN accesses a ON a.note_id = n.id
         WHERE n.project = ?1
           AND n.superseded_by IS NULL
           AND a.at >= ?2
           AND n.id NOT IN (
             SELECT note_id FROM pins WHERE expires_at IS NULL OR expires_at > ?3
           )
         GROUP BY n.id
         ORDER BY sessions DESC, MAX(a.at) DESC
         LIMIT ?4",
    )?;
    let rows = stmt.query_map(params![scope, since, now_iso, limit_i], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, note, written_at, sessions) = row?;
        let sources = sources_of(conn, id)?;
        out.push(HotNote { id, note, written_at, sessions, sources });
    }
    Ok(out)
}
