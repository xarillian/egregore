//! Command-line interface for `oneironautics`.

use std::env;
use std::fs::OpenOptions;
use std::io::{self, Read as _, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use egregore_harness_adapters::transcript;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::transcript::HookSession;

use crate::context::session_context;
use crate::dreams::{end_dream, start_dream, write_note};
use crate::error::{Error, Result};
use crate::ingest::{SessionEnvironment, SessionStart, ingest, start_session};
use crate::log::{default_db_path, open_log, open_log_read_only};
use crate::mask::BetterleaksMasker;
use crate::project::project_of;
use crate::query::run_query;
use crate::time::now_iso;

/// How many characters of a query's result are printed.
const QUERY_CHARS: usize = 40_000;
/// The file beside `memory.db` that lists what the hooks could not do.
const HOOK_ERRORS: &str = "memory-errors.log";
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("EGREGORE_COMMIT"), ")");

#[derive(Debug, Parser)]
#[command(name = "oneironautics", version = VERSION, about = "The log of every past agent session, queried with SQL")]
struct Cli {
    /// Path to SQLite memory database (defaults to `$ONEIRONAUTICS_DB` or `~/.local/state/oneironautics/memory.db`).
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run one read-only SQL statement over the log. Without a `LIMIT`, it returns 10 rows.
    Query { sql: String },
    /// Write notes about past sessions. Only a dream writes notes.
    #[command(subcommand)]
    Dream(DreamCommand),
    /// Hook handler: log what is new in the session's transcript.
    Ingest {
        #[arg(value_enum)]
        harness: CliHarness,
    },
    /// Hook handler: print the memory instructions for a starting session.
    Context {
        #[arg(value_enum)]
        harness: CliHarness,
    },
}

#[derive(Debug, Subcommand)]
enum DreamCommand {
    /// Open a dream and list the sessions that no dream has covered.
    Start,
    /// Save a note in the open dream.
    Note {
        text: String,
        /// IDs of the events that the note rests on (comma- or space-separated).
        #[arg(long, required = true, num_args = 1.., value_delimiter = ',')]
        from: Vec<i64>,
    },
    /// Close the dream and record the sessions that it covered.
    End,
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
    match dispatch(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _res = writeln!(io::stderr().lock(), "oneironautics: {err}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(cli: Cli) -> Result<()> {
    let db = match cli.db {
        Some(path) => path,
        None => default_db_path()?,
    };
    let mut out = io::stdout().lock();
    match cli.command {
        Commands::Query { sql } => query(&db, &sql, &mut out),
        Commands::Dream(command) => dream(&db, command, &mut out),
        Commands::Ingest { harness } => ingest_hook(harness.into(), &db, &mut out),
        Commands::Context { harness } => context_hook(harness.into(), &db, &mut out),
    }
}

fn query(db: &Path, sql: &str, out: &mut impl Write) -> Result<()> {
    let result = run_query(&mut open_log_read_only(db)?, sql)?;
    if result.rows.is_empty() {
        writeln!(out, "[no rows]")?;
        return Ok(());
    }
    let lines = result.rows.iter().map(serde_json::to_string).collect::<serde_json::Result<Vec<_>>>()?;
    writeln!(out, "{}", cut_to(&lines.join("\n"), QUERY_CHARS))?;
    if result.cut_short {
        writeln!(out, "[only the first {} rows; add a LIMIT to choose how many]", result.rows.len())?;
    }
    Ok(())
}

fn dream(db: &Path, command: DreamCommand, out: &mut impl Write) -> Result<()> {
    let mut conn = open_log(db)?;
    match command {
        DreamCommand::Start => {
            let dreamer = transcript::current_session_from_env().map(|session| session.session_id);
            let dream = start_dream(&mut conn, dreamer.as_deref())?;
            writeln!(out, "Dream {} is open. No dream has covered these {} sessions:", dream.id, dream.sessions.len())?;
            for session in dream.sessions {
                let started = session.started_at.as_deref().and_then(|at| at.get(..10)).unwrap_or("unknown");
                let title = session.title.as_deref().unwrap_or("(untitled)");
                writeln!(out, "{started}  {}  {}  {title}", session.id, session.project)?;
            }
        }
        DreamCommand::Note { text, from } => {
            let note = write_note(&mut conn, &BetterleaksMasker::new(), &text, &from)?;
            writeln!(out, "Saved note {note}.")?;
        }
        DreamCommand::End => {
            let ended = end_dream(&mut conn)?;
            writeln!(out, "Dream {} ended. It covered {} sessions.", ended.id, ended.sessions)?;
        }
    }
    Ok(())
}

/// Prints the memory instructions, and registers the session with the project it started in.
fn context_hook(harness: HarnessKind, db: &Path, out: &mut impl Write) -> Result<()> {
    let session = transcript::from_hook(harness, &read_payload()?);
    let environment = SessionEnvironment::read(|name| env::var_os(name));
    let registered = open_log(db).and_then(|conn| {
        let started_at = now_iso()?;
        let start = SessionStart {
            cwd: &session.cwd,
            parent_session_id: None,
            started_at: Some(&started_at),
            environment: &environment,
        };
        start_session(&conn, harness, &session.session_id, start)
    });
    if let Err(err) = registered {
        record_hook_error(db, "context", harness, &session, &err);
    }
    let context = session_context(&project_of(&session.cwd));
    writeln!(out, "{}", transcript::session_start_reply(harness, &context))?;
    Ok(())
}

/// Logs the session's new transcript lines. A failure is recorded and never reaches the agent.
fn ingest_hook(harness: HarnessKind, db: &Path, out: &mut impl Write) -> Result<()> {
    let payload = read_payload()?;
    let session = transcript::from_hook(harness, &payload);
    let environment = SessionEnvironment::read(|name| env::var_os(name));
    let logged = open_log(db).and_then(|mut conn| {
        let masker = BetterleaksMasker::new();
        let (transcript, session_id, cwd) = (&session.transcript, &session.session_id, &session.cwd);
        ingest(&mut conn, &masker, harness, transcript, session_id, cwd, &environment)
    });
    if let Err(err) = logged {
        record_hook_error(db, "ingest", harness, &session, &err);
    }
    let reply = transcript::quiet_reply(harness, &payload);
    if !reply.is_empty() {
        writeln!(out, "{reply}")?;
    }
    Ok(())
}

fn read_payload() -> Result<serde_json::Value> {
    let mut raw = String::new();
    io::stdin().read_to_string(&mut raw)?;
    Ok(serde_json::from_str(&raw)?)
}

/// Reports what a hook could not do in [`HOOK_ERRORS`], because harnesses hide the output of a hook that succeeds.
fn record_hook_error(db: &Path, hook: &str, harness: HarnessKind, session: &HookSession, err: &Error) {
    let errors = db.with_file_name(HOOK_ERRORS);
    let report = format!("{hook} {} {}: {err}", harness.as_str(), session.session_id);
    if let Err(unwritten) = append_line(&errors, &report) {
        let _res =
            writeln!(io::stderr().lock(), "oneironautics: {report}\noneironautics: {}: {unwritten}", errors.display());
    }
}

fn append_line(path: &Path, line: &str) -> Result<()> {
    let line = format!("{} {line}\n", now_iso()?);
    OpenOptions::new().create(true).append(true).open(path)?.write_all(line.as_bytes())?;
    Ok(())
}

fn cut_to(text: &str, limit: usize) -> String {
    let total = text.chars().count();
    if total <= limit {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{head}\n[{} more characters; select substr(content, start, length) to read less]", total - limit)
}
