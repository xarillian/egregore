//! `egregore resolve` closes an issue the default branch already solves, in place of implementing it.

use std::fs;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_adapters::git::current_branch;
use egregore_domain::error::Result;
use egregore_engine::resolve::ResolveDesk;

use crate::issue_command::IssueCommand;

#[derive(Args)]
pub(crate) struct ResolveArgs {
    /// Issue number, or a Linear identifier like `ENG-123`.
    issue: String,
    /// Markdown file holding the comment that shows where each acceptance criterion is met.
    #[arg(long)]
    file: PathBuf,
    /// Checkout of the project the issue belongs to.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

pub(crate) fn handle_resolve(args: ResolveArgs) -> Result<ExitCode> {
    let ResolveArgs { issue, file, repo_path, ledger } = args;
    let comment = fs::read_to_string(&file)?;
    let IssueCommand { root, repo, issue, tracker, ledger, log, .. } =
        IssueCommand::open(&repo_path, &issue, ledger.as_deref())?;
    let branch = current_branch(&root)?;
    let desk = ResolveDesk { tracker: tracker.as_ref(), ledger: &ledger, log: &log };

    desk.resolve(&repo, &issue, &branch, &comment)?;
    writeln!(io::stdout().lock(), "Stop here: {issue} is closed as already solved.")?;
    Ok(ExitCode::SUCCESS)
}
