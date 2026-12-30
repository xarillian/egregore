//! Incremental watermarked transcript ingestion with tool-call attribution and fail-closed masking.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::Path;

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};

use crate::error::{Error, Result};
use crate::mask::Masker;
use crate::project::{issue_of_worktree, project_of};
use crate::role::{AEON, OTHER, archon_role, role_of};
use egregore_contracts::{ARCHON_ENV, ISSUE_ENV, SessionOrigin};
use egregore_harness_adapters::transcript;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::transcript::{NormalizedEvent, RequestUsage, ToolOutcome, TranscriptSource};

/// What a hook's environment says of the session that runs it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionEnvironment {
    /// The issue the agent was launched for.
    pub issue: Option<String>,
    /// The archon the session belongs to.
    pub archon: Option<String>,
    pub origin: Option<SessionOrigin>,
}

impl SessionEnvironment {
    /// Reads the environment `lookup` gives. An empty variable counts as unset.
    #[must_use]
    pub fn read(lookup: impl Fn(&str) -> Option<OsString>) -> Self {
        let text = |name| lookup(name).and_then(|value| value.into_string().ok()).filter(|value| !value.is_empty());
        Self { issue: text(ISSUE_ENV), archon: text(ARCHON_ENV), origin: SessionOrigin::of(&lookup) }
    }
}

/// What the session log records of a session when it first sees it.
#[derive(Debug, Clone, Copy)]
pub struct SessionStart<'a> {
    pub cwd: &'a Path,
    pub parent_session_id: Option<&'a str>,
    /// `None` leaves the time of the session's first event.
    pub started_at: Option<&'a str>,
    pub environment: &'a SessionEnvironment,
}

/// Ingests all unread complete JSONL lines for `session_id` and its harness sub-sources.
///
/// # Errors
///
/// Returns [`crate::error::Error`] if file reading, secret masking, or SQLite writes fail.
pub fn ingest(
    conn: &mut Connection,
    masker: &dyn Masker,
    harness: HarnessKind,
    transcript: &Path,
    session_id: &str,
    cwd: &Path,
    environment: &SessionEnvironment,
) -> Result<()> {
    let sources = transcript::sources(harness, transcript, session_id, &|path| watermark(conn, path).unwrap_or(0) > 0);
    for source in sources {
        let parent_session_id = source.parent_session_id.as_deref();
        let start = SessionStart { cwd, parent_session_id, started_at: None, environment };
        ingest_source(conn, masker, harness, &source, start)?;
    }
    Ok(())
}

/// Ensures the parent/child session row exists, preserving the project, issue, and origin recorded at start. The issue
/// is the one the environment names, else the one of the worktree the session runs in.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] if querying or inserting fails.
pub fn start_session(conn: &Connection, harness: HarnessKind, session_id: &str, start: SessionStart<'_>) -> Result<()> {
    let SessionStart { cwd, parent_session_id, started_at, environment } = start;
    let exists: Option<i64> =
        conn.query_row("SELECT 1 FROM sessions WHERE id = ?1", [session_id], |r| r.get(0)).optional()?;
    if exists.is_some() {
        return Ok(());
    }
    let project = project_of(cwd);
    let issue = environment.issue.clone().or_else(|| issue_of_worktree(cwd));
    conn.execute(
        "INSERT OR IGNORE INTO sessions (id, harness, project, cwd, parent_session_id, started_at, issue, origin)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            session_id,
            harness.as_str(),
            project.to_string_lossy().as_ref(),
            cwd.to_string_lossy().as_ref(),
            parent_session_id,
            started_at,
            issue,
            environment.origin.map(SessionOrigin::as_str)
        ],
    )?;
    Ok(())
}

fn ingest_source(
    conn: &mut Connection,
    masker: &dyn Masker,
    harness: HarnessKind,
    source: &TranscriptSource,
    start: SessionStart<'_>,
) -> Result<()> {
    let from = watermark(conn, &source.file)?;
    let (records, end) = records_since(&source.file, from)?;
    let raw_title = transcript::title(harness, &records, source);
    if end == from && raw_title.is_none() {
        return Ok(());
    }

    // Usage holds no free text, so it skips masking.
    let (events, usages) = if end > from {
        let extracted = events_in(conn, harness, &source.session_id, &records)?;
        (mask_events(masker, extracted)?, usage_in(harness, &records))
    } else {
        (Vec::new(), Vec::new())
    };

    let masked_title = match raw_title {
        Some(t) => masker.mask_secrets(&[t])?.into_iter().next(),
        None => None,
    };

    let environment = start.environment;
    start_session(conn, harness, &source.session_id, start)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(title) = masked_title {
        tx.execute("UPDATE sessions SET title = ?1 WHERE id = ?2", params![title, &source.session_id])?;
    }
    if end > from {
        // Re-check watermark inside the transaction in case a concurrent ingest finished while masking ran.
        if watermark(&tx, &source.file)? == from {
            append_events(&tx, &source.session_id, &events)?;
            append_requests(&tx, &source.session_id, &usages)?;
            if transcript::names_aeon(harness, &records) {
                mark_role(&tx, &source.session_id, AEON)?;
            }
            if let Some(archon) = &environment.archon {
                mark_role(&tx, &source.session_id, &archon_role(archon))?;
            }
            assign_role(&tx, &source.session_id)?;
            set_watermark(&tx, &source.file, end)?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn events_in(
    conn: &Connection,
    harness: HarnessKind,
    session_id: &str,
    records: &[serde_json::Value],
) -> Result<Vec<NormalizedEvent>> {
    let mut called: HashMap<String, String> = HashMap::new();
    let mut find_earlier =
        conn.prepare("SELECT tool FROM events WHERE session_id = ?1 AND call_id = ?2 AND kind = 'tool_call'")?;

    let mut out = Vec::new();
    for record in records {
        for mut ev in transcript::events(harness, record) {
            if ev.kind == "tool_call"
                && let (Some(call_id), Some(tool)) = (&ev.call_id, &ev.tool)
            {
                called.insert(call_id.clone(), tool.clone());
            } else if ev.kind == "tool_result"
                && ev.tool.is_none()
                && let Some(call_id) = &ev.call_id
            {
                if let Some(tool) = called.get(call_id) {
                    ev.tool = Some(tool.clone());
                } else {
                    let earlier: Option<String> =
                        find_earlier.query_row(params![session_id, call_id], |r| r.get(0)).optional()?;
                    ev.tool = earlier;
                }
            }
            out.push(ev);
        }
    }
    Ok(out)
}

fn mask_events(masker: &dyn Masker, mut events: Vec<NormalizedEvent>) -> Result<Vec<NormalizedEvent>> {
    if events.is_empty() {
        return Ok(events);
    }
    let raw_contents: Vec<String> = events.iter().map(|e| e.content.clone()).collect();
    let masked_contents = masker.mask_secrets(&raw_contents)?;
    for (ev, masked) in events.iter_mut().zip(masked_contents) {
        ev.content = masked;
    }
    Ok(events)
}

fn append_events(conn: &Connection, session_id: &str, events: &[NormalizedEvent]) -> Result<()> {
    let (Some(first), Some(last)) = (events.first(), events.last()) else {
        return Ok(());
    };

    let mut seq: i64 =
        conn.query_row("SELECT COALESCE(MAX(seq), -1) + 1 FROM events WHERE session_id = ?1", [session_id], |r| {
            r.get(0)
        })?;

    {
        let mut insert = conn.prepare(
            "INSERT INTO events (session_id, seq, at, kind, tool, call_id, content, outcome)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for ev in events {
            let outcome = ev.outcome.map(ToolOutcome::as_str);
            insert.execute(params![session_id, seq, &ev.at, &ev.kind, &ev.tool, &ev.call_id, &ev.content, outcome])?;
            seq += 1;
        }
    }

    // The start hook can stamp a session it first sees after the session's first events.
    conn.execute(
        "UPDATE sessions SET started_at = COALESCE(MIN(started_at, NULLIF(?1, '')), started_at, ?1), ended_at = ?2
         WHERE id = ?3",
        params![&first.at, &last.at, session_id],
    )?;
    Ok(())
}

fn usage_in(harness: HarnessKind, records: &[serde_json::Value]) -> Vec<RequestUsage> {
    records.iter().filter_map(|r| transcript::usage(harness, r)).collect()
}

/// Stores each request once per key, so lines that repeat a request, even in a later batch, add nothing.
fn append_requests(conn: &Connection, session_id: &str, usages: &[RequestUsage]) -> Result<()> {
    if usages.is_empty() {
        return Ok(());
    }
    let mut insert = conn.prepare(
        "INSERT OR IGNORE INTO requests
           (session_id, request_key, at, model, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    for u in usages {
        insert.execute(params![
            session_id,
            &u.key,
            &u.at,
            &u.model,
            sql_count(u.input_tokens)?,
            sql_count(u.cache_read_tokens)?,
            sql_count(u.cache_write_tokens)?,
            sql_count(u.output_tokens)?,
        ])?;
    }
    Ok(())
}

fn sql_count(tokens: u64) -> Result<i64> {
    i64::try_from(tokens)
        .map_err(|err| Error::Validation(format!("token count {tokens} does not fit in SQLite: {err}")))
}

/// Sets the role from the session's first user message, once.
fn assign_role(conn: &Connection, session_id: &str) -> Result<()> {
    let first_user: Option<String> = conn
        .query_row(
            "SELECT e.content FROM events e JOIN sessions s ON s.id = e.session_id
             WHERE s.id = ?1 AND s.role IS NULL AND e.kind = 'user'
             ORDER BY e.seq LIMIT 1",
            [session_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(text) = first_user else {
        return Ok(());
    };
    conn.execute("UPDATE sessions SET role = ?1 WHERE id = ?2", params![role_of(&text), session_id])?;
    Ok(())
}

/// Gives a session of the aeon or an archon its `role`, replacing `other`, because its first user message names no
/// launch.
fn mark_role(conn: &Connection, session_id: &str, role: &str) -> Result<()> {
    conn.execute(
        "UPDATE sessions SET role = ?1 WHERE id = ?2 AND (role IS NULL OR role = ?3)",
        params![role, session_id, OTHER],
    )?;
    Ok(())
}

fn records_since(file: &Path, from: u64) -> Result<(Vec<serde_json::Value>, u64)> {
    let mut handle = match File::open(file) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), from)),
        Err(err) => return Err(err.into()),
    };

    let len = handle.metadata()?.len();
    if len <= from {
        return Ok((Vec::new(), from));
    }

    handle.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    handle.read_to_end(&mut bytes)?;

    let Some(last_nl) = bytes.iter().rposition(|&b| b == b'\n') else {
        return Ok((Vec::new(), from));
    };
    let complete_len = last_nl + 1;
    let complete = bytes.get(..complete_len).unwrap_or(&[]);
    let complete_u64 = u64::try_from(complete_len).unwrap_or(0);

    let text = String::from_utf8_lossy(complete);
    let mut records = Vec::new();
    for line in text.lines() {
        if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(line) {
            records.push(serde_json::Value::Object(map));
        }
    }

    Ok((records, from.saturating_add(complete_u64)))
}

fn watermark(conn: &Connection, file: &Path) -> Result<u64> {
    let key = file.to_string_lossy();
    let offset: Option<i64> =
        conn.query_row("SELECT offset FROM watermarks WHERE source = ?1", [key.as_ref()], |r| r.get(0)).optional()?;
    Ok(offset.and_then(|v| u64::try_from(v).ok()).unwrap_or(0))
}

fn set_watermark(conn: &Connection, file: &Path, offset: u64) -> Result<()> {
    let key = file.to_string_lossy();
    let offset_i = i64::try_from(offset).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT INTO watermarks (source, offset) VALUES (?1, ?2)
         ON CONFLICT (source) DO UPDATE SET offset = excluded.offset",
        params![key.as_ref(), offset_i],
    )?;
    Ok(())
}
