//! `egregore resolve` closes an issue the default branch already solves, in place of implementing it.

use std::fs;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use egregore_adapters::daemon_log::{self, DaemonLogWriter};
use egregore_adapters::git::{checkout_root, current_branch, origin_url};
use egregore_domain::config::ProjectConfig;
use egregore_domain::error::Result;
use egregore_domain::ports::{IssueId, RepoId};
use egregore_engine::resolve::ResolveDesk;

use crate::{build_tracker, open_ledger};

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
    let root = checkout_root(&repo_path)?;
    let repo = RepoId::from_remote_url(&origin_url(&root)?)?;
    let config = ProjectConfig::load_from_repo(&root)?;
    let issue = IssueId::parse_for_tracker(&issue, config.tracker.kind)?;
    let branch = current_branch(&root)?;
    let tracker = build_tracker(&repo, &config)?;
    let ledger = open_ledger(ledger.as_deref())?;
    let log = DaemonLogWriter::stdout(daemon_log::default_path()?)?;
    let desk = ResolveDesk { tracker: tracker.as_ref(), ledger: &ledger, log: &log };

    desk.resolve(&repo, &issue, &branch, &comment)?;
    writeln!(io::stdout().lock(), "Stop here: {issue} is closed as already solved.")?;
    Ok(ExitCode::SUCCESS)
}
