//! Command-line interface for `oneironautics`.

use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use rusqlite::Connection;

use crate::context::{HOT_DAYS, PINNED_PER_SCOPE, hot_line, pinned_line, session_context, shown_by_scope};
use crate::embeddings::{ChorusEmbedder, embed_new_text};
use crate::error::{Error, Result};
use crate::harnesses::{ActiveEnvSession, HarnessKind, current_session_from_env};
use crate::ingest::{ingest, start_session};
use crate::log::{
    EVERYWHERE, RecordFactInput, default_db_path, fact_of, forget_fact, migrate_redis_pins, open_log, pin_fact,
    prune_expired_pins, record_fact, scope_title,
};
use crate::mask::BetterleaksMasker;
use crate::project::project_of;
use crate::query::run_query;
use crate::recall::{
    SearchMode, SearchResults, active_facts_citing, describe, event_read_sessions, event_window, facts_citing,
    hot_uncited_events, list_sessions, record_access, record_event_read, search_fts, search_words, supersedes,
};
use crate::time::{format_date, iso_days_ago, iso_offset_days, now_epoch_secs, now_iso};

const FOCUS_CHARS: usize = 20_000;
const NEIGHBOUR_CHARS: usize = 400;
const QUERY_CHARS: usize = 40_000;
const PREVIEW_CHARS: usize = 120;
const CANDIDATE_CHARS: usize = 140;

#[derive(Debug, Parser)]
#[command(name = "oneironautics", version, about = "Session log, FTS5/vector recall, and durable facts")]
struct Cli {
    /// Path to SQLite memory database (defaults to `$ONEIRONAUTICS_DB` or `~/.agents/insights/memory.db`).
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Search past facts and session events by keyword and meaning.
    Search {
        words: String,
        /// Use raw SQLite FTS5 match syntax.
        #[arg(long, conflicts_with = "meaning")]
        fts: bool,
        /// Rank by semantic similarity alone (omit keyword matches).
        #[arg(long)]
        meaning: bool,
        /// Search across all projects.
        #[arg(long)]
        everywhere: bool,
        /// Maximum number of matches to return.
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Read a stored event window or a single fact (`--fact`).
    Read {
        id: i64,
        /// Number of neighboring events to include before and after `<id>`.
        #[arg(long, default_value_t = 0)]
        around: i64,
        /// Treat `<id>` as a fact ID instead of an event ID.
        #[arg(long)]
        fact: bool,
    },
    /// List recent recorded sessions.
    List {
        /// List sessions across all projects.
        #[arg(long)]
        everywhere: bool,
        /// Only include sessions starting at or after this ISO date/timestamp.
        #[arg(long)]
        since: Option<String>,
        /// Maximum number of sessions to show.
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Surface frequently read events not yet distilled into active facts.
    Candidates {
        /// Check events across all projects.
        #[arg(long)]
        everywhere: bool,
        /// Minimum distinct sessions that read the event.
        #[arg(long, default_value_t = 2)]
        min: i64,
        /// Maximum number of candidate events to return.
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Record an append-only fact citing one or more source event IDs.
    Record {
        fact: String,
        /// Comma-separated source event IDs.
        #[arg(long, value_delimiter = ',')]
        from: Vec<i64>,
        /// Store under `everywhere` instead of the current project.
        #[arg(long)]
        everywhere: bool,
        /// Mark an outdated fact as superseded by this new fact.
        #[arg(long)]
        supersedes: Option<i64>,
        /// Pin the newly recorded fact so it is injected into new sessions.
        #[arg(long)]
        pin: bool,
        /// Pin expiration in days (implies `--pin`).
        #[arg(long)]
        expires: Option<f64>,
    },
    /// Show SQLite schema and summary statistics.
    Describe,
    /// Run a single authorizer-guarded SQL query over `memory.db`.
    Query { sql: String },
    /// Pin an existing fact into SQLite so it is always injected at session start.
    Pin {
        id: i64,
        /// Optional expiration in days.
        #[arg(long)]
        expires: Option<f64>,
    },
    /// Unpin a fact.
    Forget {
        id: i64,
        /// Accepted for CLI parity; SQLite pins are keyed globally by fact ID.
        #[arg(long)]
        everywhere: bool,
    },
    /// List active pinned and hot facts that would be injected at session start.
    Pinned,
    /// Hook entrypoint: ingest unread JSONL transcript lines from stdin.
    Ingest {
        #[arg(long, value_enum)]
        harness: CliHarness,
    },
    /// Hook entrypoint: register session start and print injected fact context.
    Context {
        #[arg(long, value_enum)]
        harness: CliHarness,
    },
    /// Import existing `memory:pinned:*` entries from a running local Redis into SQLite `pins`.
    MigrateRedis,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliHarness {
    Claude,
    Pi,
    Antigravity,
}

impl From<CliHarness> for HarnessKind {
    fn from(value: CliHarness) -> Self {
        match value {
            CliHarness::Claude => Self::Claude,
            CliHarness::Pi => Self::Pi,
            CliHarness::Antigravity => Self::Antigravity,
        }
    }
}

/// Runs the `oneironautics` CLI from process arguments and returns an exit code.
#[must_use]
pub fn run() -> ExitCode {
    let cli = Cli::parse();
    let db_override = cli.db;
    match execute(db_override.as_deref(), cli.command) {
        Ok(code) => code,
        Err(err) => {
            let _res = writeln!(io::stderr().lock(), "memory: {err}");
            ExitCode::FAILURE
        }
    }
}

fn resolve_db(db_override: Option<&Path>) -> Result<PathBuf> {
    match db_override {
        Some(path) => Ok(path.to_path_buf()),
        None => default_db_path(),
    }
}

fn current_project() -> Result<String> {
    let cwd = std::env::current_dir()?;
    Ok(project_of(&cwd).to_string_lossy().into_owned())
}

fn open_current_log(db_path: &Path) -> Result<(Connection, Option<ActiveEnvSession>)> {
    let mut conn = open_log(db_path)?;
    let session = current_session_from_env();
    if let Some(active) = &session
        && let Ok(cwd) = std::env::current_dir()
    {
        let masker = BetterleaksMasker::new();
        ingest(&mut conn, &masker, active.harness, &active.transcript, &active.session_id, &cwd)?;
    }
    Ok((conn, session))
}

fn execute(db_override: Option<&Path>, command: Commands) -> Result<ExitCode> {
    let db_path = resolve_db(db_override)?;
    let mut out = io::stdout().lock();

    match command {
        Commands::Ingest { harness } => {
            handle_hook(harness.into(), &db_path, HookAction::Ingest, &mut out)?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Context { harness } => {
            handle_hook(harness.into(), &db_path, HookAction::Context, &mut out)?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::MigrateRedis => {
            let mut conn = open_log(&db_path)?;
            let iso = now_iso()?;
            let count = migrate_redis_pins(&mut conn, &iso)?;
            writeln!(out, "Imported {count} pinned fact(s) from Redis into {}.", db_path.display())?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Search { words, fts, meaning, everywhere, limit } => {
            let (mut conn, _) = open_current_log(&db_path)?;
            let proj = if everywhere { None } else { Some(current_project()?) };
            let results = if fts {
                search_fts(&conn, &words, proj.as_deref(), limit).map_err(|err| {
                    Error::Validation(format!(
                        "FTS5 could not parse the query ({err}). Quote words with punctuation: '\"feature-flag\"'."
                    ))
                })?
            } else {
                let mode = if meaning { SearchMode::MeaningOnly } else { SearchMode::Hybrid };
                search_by_meaning(&mut conn, &words, proj.as_deref(), limit, mode, &mut out)?
            };

            if results.facts.is_empty() && results.events.is_empty() {
                match proj.as_deref() {
                    Some(p) => {
                        writeln!(out, "No matches in {}. Add --everywhere to search every project.", scope_title(p))?
                    }
                    None => writeln!(out, "No matches.")?,
                }
                return Ok(ExitCode::SUCCESS);
            }
            for fact in &results.facts {
                let replaced = fact.superseded_by.map_or_else(String::new, |id| format!(", superseded by fact {id}"));
                writeln!(
                    out,
                    "fact {}  {}{}\n    {}",
                    fact.id,
                    scope_title(&fact.project),
                    replaced,
                    single_line(&fact.snippet)
                )?;
            }
            for ev in &results.events {
                let heading = format_event_heading(
                    ev.id,
                    &ev.at,
                    &ev.session_id,
                    ev.seq,
                    &ev.project,
                    &ev.kind,
                    ev.tool.as_deref(),
                );
                writeln!(out, "{heading}\n    {}", single_line(&ev.snippet))?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Read { id, around, fact } => {
            let (conn, session) = open_current_log(&db_path)?;
            let session_id = session.as_ref().map(|s| s.session_id.as_str());
            if fact {
                let Some(record) = fact_of(&conn, id)? else {
                    return Err(Error::Validation(format!("no fact {id}")));
                };
                let replaced = supersedes(&conn, id)?;
                writeln!(
                    out,
                    "fact {}  {}  written {}",
                    record.id,
                    scope_title(&record.project),
                    format_date(Some(&record.written_at))
                )?;
                writeln!(out, "{}", record.fact)?;
                let cited = if record.sources.is_empty() {
                    "none".to_owned()
                } else {
                    record.sources.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
                };
                writeln!(out, "cites events {cited}")?;
                if let Some(next_id) = record.superseded_by {
                    writeln!(out, "superseded by fact {next_id}")?;
                }
                if !replaced.is_empty() {
                    let list = replaced.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
                    writeln!(out, "supersedes fact {list}")?;
                }
                if let Some(sid) = session_id {
                    let iso = now_iso()?;
                    record_access(&conn, &[id], sid, &iso)?;
                }
            } else {
                let window = event_window(&conn, id, around)?;
                if window.is_empty() {
                    return Err(Error::Validation(format!("no event {id}")));
                }
                for ev in &window {
                    let heading = format_event_heading(
                        ev.id,
                        &ev.at,
                        &ev.session_id,
                        ev.seq,
                        &ev.project,
                        &ev.kind,
                        ev.tool.as_deref(),
                    );
                    let limit = if ev.id == id { FOCUS_CHARS } else { NEIGHBOUR_CHARS };
                    writeln!(out, "{heading}\n{}\n", truncate_output(&ev.content, limit))?;
                }
                if let Some(sid) = session_id {
                    let epoch = now_epoch_secs()?;
                    let iso = now_iso()?;
                    record_event_read(&conn, id, sid, &iso)?;
                    if active_facts_citing(&conn, id)?.is_empty() {
                        let since = iso_days_ago(epoch, HOT_DAYS)?;
                        let read_count = event_read_sessions(&conn, id, &since)?;
                        if read_count >= 2 {
                            writeln!(
                                out,
                                "[read in {read_count} sessions with no fact; distill with: memory record \"<fact>\" --from {id}]"
                            )?;
                        }
                    }
                    let citing = facts_citing(&conn, &[id])?;
                    if !citing.is_empty() {
                        record_access(&conn, &citing, sid, &iso)?;
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::List { everywhere, since, limit } => {
            let (conn, _) = open_current_log(&db_path)?;
            let proj = if everywhere { None } else { Some(current_project()?) };
            for s in list_sessions(&conn, proj.as_deref(), since.as_deref(), limit)? {
                let parent =
                    s.parent_session_id.as_deref().map_or_else(String::new, |p| format!("  (subagent of {p})"));
                let title = s.title.as_deref().map_or_else(String::new, |t| format!("  \"{}\"", single_line(t)));
                writeln!(
                    out,
                    "{}  {}  {}  {}  {} events{}{}",
                    s.id,
                    format_date(s.started_at.as_deref()),
                    s.harness,
                    scope_title(&s.project),
                    s.events,
                    parent,
                    title
                )?;
                if let Some(first) = s.first_prompt.as_deref() {
                    let preview = preview_text(first, PREVIEW_CHARS);
                    if !preview.is_empty() {
                        writeln!(out, "    {preview}")?;
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Candidates { everywhere, min, limit } => {
            if min <= 0 {
                return Err(Error::Validation("--min must be a positive integer".to_owned()));
            }
            let (conn, _) = open_current_log(&db_path)?;
            let proj = if everywhere { None } else { Some(current_project()?) };
            let since = iso_days_ago(now_epoch_secs()?, HOT_DAYS)?;
            let events = hot_uncited_events(&conn, proj.as_deref(), &since, min, limit)?;
            if events.is_empty() {
                match proj.as_deref() {
                    Some(p) => writeln!(
                        out,
                        "No uncited events in {} read in at least {min} sessions. Add --everywhere to check every project.",
                        scope_title(p)
                    )?,
                    None => writeln!(out, "No uncited events read in at least {min} sessions.")?,
                }
                return Ok(ExitCode::SUCCESS);
            }
            for ev in &events {
                let heading = format_event_heading(
                    ev.id,
                    &ev.at,
                    &ev.session_id,
                    ev.seq,
                    &ev.project,
                    &ev.kind,
                    ev.tool.as_deref(),
                );
                let noun = if ev.sessions == 1 { "session" } else { "sessions" };
                writeln!(out, "{heading}  ({} {noun})", ev.sessions)?;
                writeln!(out, "    {}", preview_text(&ev.content, CANDIDATE_CHARS))?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Record { fact, from, everywhere, supersedes: supersedes_id, pin, expires } => {
            let (mut conn, session) = open_current_log(&db_path)?;
            let project = if everywhere { EVERYWHERE.to_owned() } else { current_project()? };
            let epoch = now_epoch_secs()?;
            let iso = crate::time::format_epoch_secs(epoch)?;
            let expires_at = match expires {
                Some(days) => Some(iso_offset_days(epoch, days)?),
                None => None,
            };

            let masker = BetterleaksMasker::new();
            let recorded = record_fact(
                &mut conn,
                &masker,
                &RecordFactInput {
                    project: &project,
                    fact: &fact,
                    sources: &from,
                    supersedes_id,
                    session_id: session.as_ref().map(|s| s.session_id.as_str()),
                    at: &iso,
                },
            )?;

            let will_pin = pin || expires_at.is_some();
            if will_pin {
                pin_fact(&conn, recorded.id, &iso, expires_at.as_deref(), &iso)?;
            }

            let mut notes = Vec::new();
            if let Some(target_id) = supersedes_id {
                notes.push(format!("supersedes fact {target_id}"));
            }
            if will_pin {
                notes.push("pinned".to_owned());
            }
            let suffix = if notes.is_empty() { String::new() } else { format!(" [{}]", notes.join(", ")) };
            let sources_str = recorded.sources.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
            writeln!(
                out,
                "Recorded fact {} for {} (cites events {sources_str}){suffix}.",
                recorded.id,
                scope_title(&project)
            )?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Describe => {
            let (conn, _) = open_current_log(&db_path)?;
            let stats = describe(&conn)?;
            writeln!(out, "{};", stats.tables.join(";\n\n"))?;
            writeln!(
                out,
                "\nevents_fts and facts_fts are FTS5 indexes over events.content and facts.fact: WHERE events_fts MATCH '<query>', joined ON events.id = events_fts.rowid."
            )?;
            writeln!(
                out,
                "event_vectors and fact_vectors hold unit-length float32 embeddings of user, assistant and thinking events (in 2,000-character chunks) and of facts."
            )?;
            writeln!(
                out,
                "usage_by_role sums requests and tokens by project, role, harness, and model; session_context gives each session's first and largest context."
            )?;
            let kinds_str = if stats.kinds.is_empty() {
                "none yet".to_owned()
            } else {
                stats.kinds.iter().map(|k| format!("{} {}", k.kind, k.events)).collect::<Vec<_>>().join(", ")
            };
            writeln!(out, "\nEvents by kind: {kinds_str}")?;
            for p in &stats.projects {
                writeln!(
                    out,
                    "{} ({}): {} sessions, {} to {}",
                    p.project,
                    p.harness,
                    p.sessions,
                    format_date(Some(&p.first)),
                    format_date(Some(&p.last))
                )?;
            }
            for f in &stats.facts {
                writeln!(out, "{}: {} facts, {} superseded", scope_title(&f.project), f.facts, f.superseded)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Query { sql } => {
            let (mut conn, _) = open_current_log(&db_path)?;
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
        Commands::Pin { id, expires } => {
            let conn = open_log(&db_path)?;
            let epoch = now_epoch_secs()?;
            let iso = crate::time::format_epoch_secs(epoch)?;
            let expires_at = match expires {
                Some(days) => Some(iso_offset_days(epoch, days)?),
                None => None,
            };
            let fact = pin_fact(&conn, id, &iso, expires_at.as_deref(), &iso)?;
            writeln!(out, "Pinned fact {id} for {}.", scope_title(&fact.project))?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Forget { id, .. } => {
            let conn = open_log(&db_path)?;
            let scope = fact_of(&conn, id)?.map_or_else(current_project, |f| Ok(f.project))?;
            let forgot = forget_fact(&conn, id)?;
            if forgot {
                writeln!(out, "Forgot fact {id} for {}.", scope_title(&scope))?;
            } else {
                writeln!(out, "No fact {id} pinned for {}.", scope_title(&scope))?;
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

fn search_by_meaning(
    conn: &mut Connection,
    words: &str,
    project: Option<&str>,
    limit: usize,
    mode: SearchMode,
    out: &mut io::StdoutLock<'_>,
) -> Result<SearchResults> {
    let embedder = ChorusEmbedder::discover();
    match embed_new_text(conn, &embedder) {
        Ok(()) => search_words(conn, words, project, limit, Some(&embedder), mode),
        Err(Error::EmbedderUnavailable(msg)) if mode == SearchMode::Hybrid => {
            writeln!(out, "[keyword matches only: {msg}]")?;
            search_words(conn, words, project, limit, None, SearchMode::Hybrid)
        }
        Err(err) => Err(err),
    }
}

fn handle_hook(harness: HarnessKind, db_path: &Path, action: HookAction, out: &mut io::StdoutLock<'_>) -> Result<()> {
    let mut raw = String::new();
    io::stdin().read_to_string(&mut raw)?;
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({}));

    let result: Result<String> = (|| {
        let session = harness.from_hook(&payload);
        let mut conn = open_log(db_path)?;
        if action == HookAction::Context {
            start_session(&conn, harness, &session.session_id, &session.cwd, None)?;
            let proj = project_of(&session.cwd);
            let epoch = now_epoch_secs()?;
            let iso = crate::time::format_epoch_secs(epoch)?;
            prune_expired_pins(&conn, &iso)?;
            let ctx = session_context(&conn, proj.to_string_lossy().as_ref(), epoch, &iso)?;
            Ok(harness.session_start_reply(&ctx))
        } else {
            let masker = BetterleaksMasker::new();
            ingest(&mut conn, &masker, harness, &session.transcript, &session.session_id, &session.cwd)?;
            Ok(harness.quiet_reply(&payload))
        }
    })();

    let reply = match result {
        Ok(reply) => reply,
        Err(err) => {
            let cmd = if action == HookAction::Context { "context" } else { "ingest" };
            let _res = writeln!(io::stderr().lock(), "memory {cmd}: {err}");
            harness.quiet_reply(&payload)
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
    let body = extract_user_request(text).unwrap_or(text);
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

fn extract_user_request(text: &str) -> Option<&str> {
    let (_, after_open) = text.split_once("<USER_REQUEST>")?;
    let (inner, _) = after_open.split_once("</USER_REQUEST>")?;
    Some(inner)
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
