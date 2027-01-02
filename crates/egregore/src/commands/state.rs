//! `egregore state`: reads the factory's state from its database.

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;

use egregore_contracts::time::rfc3339_utc;
use egregore_contracts::xdg::BOARD_SOCKET_ENV;
use egregore_factory_ledger::{SqliteLedger, StateReader};
use egregore_factory_rules::daemon_log::ChangeLine;
use egregore_factory_rules::error::Result;

use crate::wiring::resolve_ledger_path;

/// Reads the factory's state with one read-only SQL statement, or lists what changed since you last asked.
///
/// Tables, with times as UTC text:
///
///   runs           repo, issue, `pull_request`, stage, agent, terminal, harness, model, effort, worktree, branch, state,
///                  `state_since`, `status_message`, `started_at`, `ended_at`, outcome, fingerprint,
///                  `session_id`, transcript
///   stalls         run, at, reason, `next_step`, report, `last_message`, `head_sha`, `resume_timeouts`,
///                  `resume_failure`, thread, outcome, `ended_at`
///   pull_requests  repo, number, issue, title, url, `head_sha`, ci, review, state, `opened_at`, `merged_at`,
///                  `updated_at`
///   issues         repo, issue, title, state, `opened_at`, `closed_at`, `updated_at`
///   waits          repo, work, condition, reason, `waits_on`, until, since
///   faults         repo, call, error, `first_seen`, `last_seen`, count, `cleared_at`
///   changes        id, at, repo, subject, field, old, new, reason
///   issue_steps    repo, issue, step, `waits_on`, since
///   step_changes   id, at, repo, issue, old, new, `waited_on`
///   usage_limits   id, at, harness, `resets_at`
///
/// The `run` of a stall is the `id` of a row in `runs`. A stall without an `ended_at` is open. An `unknown` run is from
/// before runs recorded how they ended. If it was still open, its `ended_at` is when the database was upgraded. An
/// `issue_steps` row stays when the issue closes, with its last step. A `step_changes` row without `old` is when
/// egregore first saw the issue. A `resets_at` is empty when the harness did not say when the limit resets.
///
/// The questions servitors asked and the approvals they wait on, with times as epoch seconds:
///
///   questions       id, at, agent, repo, issue, question, why, `thread_id`, answer, `answered_by`, `answered_at`
///   open_approvals  `thread_id`, at, agent, title, files
#[derive(Args)]
#[command(verbatim_doc_comment)]
pub(crate) struct StateArgs {
    /// SQL statement, such as `SELECT agent, issue, state FROM runs WHERE ended_at IS NULL`.
    #[arg(required_unless_present = "new", conflicts_with = "new")]
    sql: Option<String>,
    /// List the changes since your last `--new`, one line each. The aeon and the operator each have their own place.
    #[arg(long)]
    new: bool,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

pub(crate) fn handle_state(args: &StateArgs) -> Result<ExitCode> {
    let path = resolve_ledger_path(args.ledger.as_deref())?;
    match &args.sql {
        Some(sql) => print_table(&path, sql)?,
        None => print_new_changes(&path)?,
    }
    Ok(ExitCode::SUCCESS)
}

/// Prints the column names and then each row, separated by tabs.
fn print_table(path: &Path, sql: &str) -> Result<()> {
    let table = StateReader::open(path)?.query(sql)?;
    let mut out = io::stdout().lock();
    for row in std::iter::once(&table.columns).chain(&table.rows) {
        let cells: Vec<String> = row.iter().map(|cell| cell.replace(['\t', '\n'], " ")).collect();
        writeln!(out, "{}", cells.join("\t"))?;
    }
    Ok(())
}

fn print_new_changes(path: &Path) -> Result<()> {
    let changes = SqliteLedger::open(path)?.take_new_changes(&reader())?;
    let mut out = io::stdout().lock();
    if changes.is_empty() {
        writeln!(out, "Nothing changed since the last read.")?;
    }
    for change in changes {
        writeln!(out, "{} {}", rfc3339_utc(change.at)?, ChangeLine(&change.entry))?;
    }
    Ok(())
}

/// Returns the agent whose socket this process holds, or `operator` outside an agent.
fn reader() -> String {
    env::var_os(BOARD_SOCKET_ENV)
        .and_then(|socket| Path::new(&socket).file_stem().map(|name| name.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "operator".to_owned())
}
