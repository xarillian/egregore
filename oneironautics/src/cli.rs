//! Command-line interface for `oneironautics`.

use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

use crate::context::{HOT_DAYS, PINNED_PER_SCOPE, hot_line, pinned_line, session_context, shown_by_scope};
use crate::dream::{DreamMode, DreamOptions, run_dream_over_uds};
use crate::error::Result;
use crate::ingest::{ingest, start_session};
use crate::log::{
    EVERYWHERE, WriteNoteInput, default_db_path, forget_note, note_of, open_log, pin_note, prune_expired_pins,
    scope_title, short_date, write_note,
};
use crate::mask::BetterleaksMasker;
use crate::project::project_of;
use crate::query::run_query;
use crate::recall::{
    active_notes_citing, describe, event_read_sessions, event_window, hot_uncited_events, list_sessions, record_access,
    record_event_read, supersedes,
};
use crate::time::{format_date, iso_days_ago, iso_offset_days, now_epoch_secs, now_iso};
use egregore_harness_adapters::transcript::{self, antigravity};
use egregore_harness_core::HarnessKind;
use egregore_harness_core::transcript::ActiveEnvSession;

const FOCUS_CHARS: usize = 20_000;
const NEIGHBOUR_CHARS: usize = 400;
const QUERY_CHARS: usize = 40_000;
const PREVIEW_CHARS: usize = 120;
const CANDIDATE_CHARS: usize = 140;

#[derive(Debug, Parser)]
#[command(name = "oneironautics", version, about = "Session log, FTS5 SQL query recall, and dated notes")]
struct Cli {
    /// Path to SQLite memory database (defaults to `$ONEIRONAUTICS_DB` or `~/.agents/insights/memory.db`).
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run a single authorizer-guarded SQL query over `memory.db`.
    Query { sql: String },
    /// Read a stored event window or a single note (`--note`).
    Read {
        id: i64,
        /// Number of neighboring events to include before and after `<id>`.
        #[arg(long, default_value_t = 0)]
        around: i64,
        /// Treat `<id>` as a note ID instead of an event ID.
        #[arg(long)]
        note: bool,
    },
    /// List recent recorded sessions in the current project.
    List {
        /// Only include sessions starting at or after this ISO date/timestamp.
        #[arg(long)]
        since: Option<String>,
        /// Maximum number of sessions to show.
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Surface frequently read events not yet cited by an active note.
    Candidates {
        /// Minimum distinct sessions that read the event.
        #[arg(long, default_value_t = 2)]
        min: i64,
        /// Maximum number of candidate events to return.
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Save an append-only note citing one or more source event IDs.
    Note {
        text: String,
        /// Source event IDs (comma- or space-separated).
        #[arg(long, num_args = 1.., value_delimiter = ',')]
        from: Vec<i64>,
        /// Store under `everywhere` instead of the current project.
        #[arg(long)]
        everywhere: bool,
        /// Mark an outdated note as superseded by this new note.
        #[arg(long)]
        supersedes: Option<i64>,
        /// Pin the newly saved note so it is shown at session start.
        #[arg(long)]
        pin: bool,
        /// Pin expiration in days (implies `--pin`).
        #[arg(long)]
        expires: Option<f64>,
    },
    /// Show SQLite schema and summary statistics.
    Describe,
    /// Pull board attention events over Cap'n Proto RPC, refresh salience signals, and propose rank weights.
    Dream {
        /// Path to a live `divining` Unix socket (defaults to `$XDG_RUNTIME_DIR/egregore/divining.sock`).
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Minimum actionable events required before proposing rank weight changes.
        #[arg(long, default_value_t = 5)]
        min_events: usize,
        /// Compute salience and preview any proposal without writing `memory.db` or calling RPC mutations.
        #[arg(long)]
        dry_run: bool,
        /// Output format.
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
    },
    /// Pin an existing note in SQLite so it is shown at session start.
    Pin {
        id: i64,
        /// Optional pin expiration in days.
        #[arg(long)]
        expires: Option<f64>,
    },
    /// Remove a pin from a note in SQLite.
    Forget { id: i64 },
    /// List currently pinned and frequently read notes for the current project.
    Pinned,
    /// Hook handler: ingest new transcript lines for `harness`.
    Ingest {
        #[arg(value_enum)]
        harness: CliHarness,
    },
    /// Hook handler: emit session-start memory context for `harness`.
    Context {
        #[arg(value_enum)]
        harness: CliHarness,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OutputFormat {
    Text,
    Json,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliHarness {
    Claude,
    Antigravity,
    Pi,
}

impl From<CliHarness> for HarnessKind {
    fn from(value: CliHarness) -> Self {
        match value {
            CliHarness::Claude => Self::Claude,
            CliHarness::Antigravity => Self::Antigravity,
            CliHarness::Pi => Self::Pi,
        }
    }
}

/// Runs the `oneironautics` CLI entrypoint and returns its process exit code.
#[must_use]
pub fn run() -> ExitCode {
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(code) => code,
        Err(err) => {
            let _res = writeln!(io::stderr().lock(), "memory: {err}");
            ExitCode::FAILURE
        }
    }
}

fn current_project() -> Result<String> {
    let cwd = std::env::current_dir()?;
    Ok(project_of(&cwd).to_string_lossy().into_owned())
}

fn active_session() -> Option<ActiveEnvSession> {
    transcript::current_session_from_env()
}

fn dispatch(cli: Cli) -> Result<ExitCode> {
    let db_path = match cli.db {
        Some(path) => path,
        None => default_db_path()?,
    };
    let mut out = io::stdout().lock();

    match cli.command {
        Commands::Ingest { harness } => {
            handle_hook(harness.into(), &db_path, HookAction::Ingest, &mut out)?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Context { harness } => {
            handle_hook(harness.into(), &db_path, HookAction::Context, &mut out)?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Query { sql } => {
            let mut conn = open_log(&db_path)?;
            let masker = BetterleaksMasker::new();
            let result = run_query(&mut conn, &sql, &masker)?;
            if let Some(rows) = result.rows {
                let mut lines = Vec::with_capacity(rows.len());
                for row in rows {
                    lines.push(serde_json::to_string(&row)?);
                }
                writeln!(out, "{}", truncate_output(&lines.join("\n"), QUERY_CHARS))?;
            } else {
                let noun = if result.changes == 1 { "row" } else { "rows" };
                writeln!(out, "{} {noun} changed", result.changes)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Read { id, around, note } => {
            let conn = open_log(&db_path)?;
            let session = active_session();
            let iso = now_iso()?;
            if note {
                let Some(entry) = note_of(&conn, id)? else {
                    writeln!(out, "No note {id}.")?;
                    return Ok(ExitCode::SUCCESS);
                };
                if let Some(s) = &session {
                    record_access(&conn, &[id], &s.session_id, &iso)?;
                }
                let date = short_date(&entry.written_at);
                writeln!(out, "note {}  {date}  {}", entry.id, scope_title(&entry.project))?;
                writeln!(out, "{}", entry.note)?;
                if !entry.sources.is_empty() {
                    let cited: Vec<String> = entry.sources.iter().map(i64::to_string).collect();
                    writeln!(out, "sources: events {}", cited.join(", "))?;
                }
                if let Some(next_id) = entry.superseded_by {
                    writeln!(out, "superseded by note {next_id}")?;
                }
                let replaced = supersedes(&conn, id)?;
                if !replaced.is_empty() {
                    let list: Vec<String> = replaced.iter().map(i64::to_string).collect();
                    writeln!(out, "supersedes: notes {}", list.join(", "))?;
                }
                return Ok(ExitCode::SUCCESS);
            }

            let window = event_window(&conn, id, around.max(0))?;
            if window.is_empty() {
                writeln!(out, "No event {id}.")?;
                return Ok(ExitCode::SUCCESS);
            }
            let epoch = now_epoch_secs()?;
            let since = iso_days_ago(epoch, HOT_DAYS)?;
            if let Some(s) = &session {
                record_event_read(&conn, id, &s.session_id, &iso)?;
                let cited = active_notes_citing(&conn, id)?;
                if !cited.is_empty() {
                    record_access(&conn, &cited, &s.session_id, &iso)?;
                }
            }
            let readers = event_read_sessions(&conn, id, &since)?;
            for ev in window {
                let heading = format_event_heading(
                    ev.id,
                    &ev.at,
                    &ev.session_id,
                    ev.seq,
                    &ev.project,
                    &ev.kind,
                    ev.tool.as_deref(),
                );
                let marker = if ev.id == id { " (focus)" } else { "" };
                writeln!(out, "{heading}{marker}")?;
                let limit = if ev.id == id { FOCUS_CHARS } else { NEIGHBOUR_CHARS };
                writeln!(out, "{}", truncate_output(&ev.content, limit))?;
            }
            if readers > 0 {
                let noun = if readers == 1 { "session" } else { "sessions" };
                writeln!(out, "[read in {readers} {noun} over the last {HOT_DAYS} days]")?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::List { since, limit } => {
            let conn = open_log(&db_path)?;
            let proj = current_project()?;
            let sessions = list_sessions(&conn, Some(&proj), since.as_deref(), limit)?;
            if sessions.is_empty() {
                writeln!(out, "No sessions recorded for {}.", scope_title(&proj))?;
                return Ok(ExitCode::SUCCESS);
            }
            for s in sessions {
                let title = s.title.as_deref().unwrap_or("(untitled)");
                let start = format_date(s.started_at.as_deref());
                writeln!(out, "{}  {start}  {}  {} events  {title}", s.id, s.harness, s.events)?;
                if let Some(prompt) = &s.first_prompt {
                    writeln!(out, "  {}", preview_text(prompt, PREVIEW_CHARS))?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Candidates { min, limit } => {
            let conn = open_log(&db_path)?;
            let proj = current_project()?;
            let epoch = now_epoch_secs()?;
            let since = iso_days_ago(epoch, HOT_DAYS)?;
            let candidates = hot_uncited_events(&conn, Some(&proj), &since, min.max(1), limit)?;
            if candidates.is_empty() {
                writeln!(out, "No uncited events read in at least {min} sessions for {}.", scope_title(&proj))?;
                return Ok(ExitCode::SUCCESS);
            }
            for c in candidates {
                let date = format_date(Some(&c.at));
                let preview = preview_text(&c.content, CANDIDATE_CHARS);
                writeln!(out, "event {}  {date}  {} sessions  {}  {preview}", c.id, c.sessions, c.kind)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Note { text, from, everywhere, supersedes: supersedes_id, pin, expires } => {
            let mut conn = open_log(&db_path)?;
            let masker = BetterleaksMasker::new();
            let scope = if everywhere { EVERYWHERE.to_owned() } else { current_project()? };
            let epoch = now_epoch_secs()?;
            let iso = crate::time::format_epoch_secs(epoch)?;
            let session = active_session();
            let written = write_note(
                &mut conn,
                &masker,
                &WriteNoteInput {
                    project: &scope,
                    note: &text,
                    sources: &from,
                    supersedes_id,
                    session_id: session.as_ref().map(|s| s.session_id.as_str()),
                    at: &iso,
                },
            )?;
            let cited: Vec<String> = written.sources.iter().map(i64::to_string).collect();
            writeln!(
                out,
                "Saved note {} for {} [events {}].",
                written.id,
                scope_title(&written.project),
                cited.join(", ")
            )?;
            if let Some(target_id) = supersedes_id {
                writeln!(out, "Superseded note {target_id}.")?;
            }
            if pin || expires.is_some() {
                let expires_at = match expires {
                    Some(days) => Some(iso_offset_days(epoch, days)?),
                    None => None,
                };
                pin_note(&conn, written.id, &iso, expires_at.as_deref(), &iso)?;
                writeln!(out, "Pinned note {} for {}.", written.id, scope_title(&written.project))?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Describe => {
            let conn = open_log(&db_path)?;
            let stats = describe(&conn)?;
            writeln!(out, "Schema")?;
            for ddl in &stats.tables {
                writeln!(out, "{ddl};")?;
            }
            writeln!(out, "\nFTS5 indexes: events_fts(content) rowid=events.id; notes_fts(note) rowid=notes.id.")?;
            writeln!(
                out,
                "websearch('<words>') returns a MATCH expression for web-search syntax: \"phrase\", or, -word, word*."
            )?;
            writeln!(out, "\nEvent kinds")?;
            for k in &stats.kinds {
                writeln!(out, "  {}: {}", k.kind, k.events)?;
            }
            writeln!(out, "\nSessions")?;
            for p in &stats.projects {
                writeln!(
                    out,
                    "  {} ({}): {} sessions ({} .. {})",
                    scope_title(&p.project),
                    p.harness,
                    p.sessions,
                    format_date(Some(&p.first)),
                    format_date(Some(&p.last))
                )?;
            }
            writeln!(out, "\nNotes")?;
            for n in &stats.notes {
                writeln!(out, "  {}: {} ({} superseded)", scope_title(&n.project), n.notes, n.superseded)?;
            }
            writeln!(out, "\nAttention & Dreaming")?;
            writeln!(out, "  attention_events: {}", stats.attention_events)?;
            writeln!(out, "  dream_runs: {}", stats.dream_runs)?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Dream { socket, min_events, dry_run, format } => {
            let sock = match socket {
                Some(path) => path,
                None => egregore_contracts::xdg::runtime_socket_path("divining")?,
            };
            let epoch = u64::try_from(now_epoch_secs()?).unwrap_or(0);
            let mut options = DreamOptions::for_epoch(epoch);
            options.salience.min_actionable_events = min_events;
            options.mode = if dry_run { DreamMode::DryRun } else { DreamMode::Apply };

            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            let local = tokio::task::LocalSet::new();
            let report = rt.block_on(local.run_until(run_dream_over_uds(&db_path, &sock, &options)))?;
            match format {
                OutputFormat::Json => {
                    writeln!(out, "{}", serde_json::to_string(&report)?)?;
                }
                OutputFormat::Text => {
                    let prefix = if report.dry_run { "Dream preview" } else { "Dreamed" };
                    writeln!(
                        out,
                        "{prefix} seq {}..{} ({} events, {} threads, {} salience signals).",
                        report.from_seq,
                        report.to_seq,
                        report.events_ingested,
                        report.threads_updated,
                        report.signals_updated,
                    )?;
                    if let Some(pid) = &report.proposal_id {
                        let rat = report.rationale.as_deref().unwrap_or("");
                        writeln!(out, "Proposed weights {pid}: {rat}")?;
                    } else if let Some(rat) = &report.rationale {
                        writeln!(out, "Proposed weights (not submitted): {rat}")?;
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Pin { id, expires } => {
            let conn = open_log(&db_path)?;
            let epoch = now_epoch_secs()?;
            let iso = crate::time::format_epoch_secs(epoch)?;
            let expires_at = match expires {
                Some(days) => Some(iso_offset_days(epoch, days)?),
                None => None,
            };
            let entry = pin_note(&conn, id, &iso, expires_at.as_deref(), &iso)?;
            writeln!(out, "Pinned note {id} for {}.", scope_title(&entry.project))?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Forget { id } => {
            let conn = open_log(&db_path)?;
            let scope = note_of(&conn, id)?.map_or_else(current_project, |n| Ok(n.project))?;
            let forgot = forget_note(&conn, id)?;
            if forgot {
                writeln!(out, "Forgot note {id} for {}.", scope_title(&scope))?;
            } else {
                writeln!(out, "No note {id} pinned for {}.", scope_title(&scope))?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Pinned => {
            let conn = open_log(&db_path)?;
            let epoch = now_epoch_secs()?;
            let iso = crate::time::format_epoch_secs(epoch)?;
            prune_expired_pins(&conn, &iso)?;
            let proj = current_project()?;
            for scope in shown_by_scope(&conn, &proj, epoch, &iso)? {
                writeln!(out, "{}", scope_title(&scope.scope))?;
                for p in scope.pinned.iter().take(PINNED_PER_SCOPE) {
                    let exp = p
                        .expires_at
                        .as_deref()
                        .map_or_else(String::new, |ts| format!(" (expires {})", format_date(Some(ts))));
                    writeln!(out, "{}{exp}", pinned_line(p))?;
                }
                for h in &scope.hot {
                    writeln!(out, "{}", hot_line(h))?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HookAction {
    Context,
    Ingest,
}

fn handle_hook(harness: HarnessKind, db_path: &Path, action: HookAction, out: &mut io::StdoutLock<'_>) -> Result<()> {
    let mut raw = String::new();
    io::stdin().read_to_string(&mut raw)?;
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({}));

    let result: Result<String> = (|| {
        let session = transcript::from_hook(harness, &payload);
        let mut conn = open_log(db_path)?;
        if action == HookAction::Context {
            start_session(&conn, harness, &session.session_id, &session.cwd, None)?;
            let proj = project_of(&session.cwd);
            let epoch = now_epoch_secs()?;
            let iso = crate::time::format_epoch_secs(epoch)?;
            prune_expired_pins(&conn, &iso)?;
            let ctx = session_context(&conn, proj.to_string_lossy().as_ref(), epoch, &iso)?;
            Ok(transcript::session_start_reply(harness, &ctx))
        } else {
            let masker = BetterleaksMasker::new();
            ingest(&mut conn, &masker, harness, &session.transcript, &session.session_id, &session.cwd)?;
            Ok(transcript::quiet_reply(harness, &payload))
        }
    })();

    let reply = match result {
        Ok(reply) => reply,
        Err(err) => {
            let cmd = if action == HookAction::Context { "context" } else { "ingest" };
            let _res = writeln!(io::stderr().lock(), "memory {cmd}: {err}");
            transcript::quiet_reply(harness, &payload)
        }
    };
    if !reply.is_empty() {
        writeln!(out, "{reply}")?;
    }
    Ok(())
}

fn format_event_heading(
    id: i64,
    at: &str,
    session_id: &str,
    seq: i64,
    project: &str,
    kind: &str,
    tool: Option<&str>,
) -> String {
    let date_time = at.chars().take(16).collect::<String>().replace('T', " ");
    let kind_col = tool.map_or_else(|| kind.to_owned(), |t| format!("{kind}:{t}"));
    format!("event {id}  {date_time}  {}  session {session_id} seq {seq}  {kind_col}", scope_title(project))
}

fn single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\n' | '\r' | '\t') {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn preview_text(text: &str, limit: usize) -> String {
    if text.is_empty() {
        return String::new();
    }
    let body = antigravity::user_request(text).unwrap_or(text);
    let cleaned = single_line(body).replace("<USER_REQUEST>", " ").replace("</USER_REQUEST>", " ");
    let trimmed = cleaned.trim();
    let count = trimmed.chars().count();
    if count <= limit {
        trimmed.to_owned()
    } else {
        let prefix: String = trimmed.chars().take(limit.saturating_sub(1)).collect();
        format!("{prefix}…")
    }
}

fn truncate_output(text: &str, limit: usize) -> String {
    let total = text.chars().count();
    if total <= limit {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit).collect();
    let remaining = total.saturating_sub(limit);
    let offset = limit + 1;
    format!("{head}\n[{remaining} more characters; select substr(content, {offset}) with memory query to read on]")
}
