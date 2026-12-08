//! `egregore spec submit` hands a spec agent's spec, or the reason it cannot write one, back to the factory.

use std::fs;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};

use egregore_adapters::daemon_log::{self, DaemonLogWriter};
use egregore_adapters::git::{checkout_root, commit_of, origin_url};
use egregore_domain::config::ProjectConfig;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{IssueId, RepoId};
use egregore_engine::spec::SpecDesk;

use crate::{build_tracker, open_ledger};

#[derive(Subcommand)]
pub(crate) enum SpecAction {
    /// Write the spec into a collapsed section at the bottom of the issue description, or send the issue back.
    Submit(SubmitArgs),
}

#[derive(Args)]
#[command(group = clap::ArgGroup::new("outcome").required(true).args(["file", "blocked"]))]
pub(crate) struct SubmitArgs {
    /// Issue number, or a Linear identifier like `ENG-123`.
    issue: String,
    /// Markdown file holding the spec.
    #[arg(long)]
    file: Option<PathBuf>,
    /// Write no spec: send the issue back to under-specified with this reason as the comment.
    #[arg(long)]
    blocked: Option<String>,
    /// Checkout of the project the issue belongs to.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

pub(crate) fn handle_spec(action: SpecAction) -> Result<ExitCode> {
    match action {
        SpecAction::Submit(args) => submit(args),
    }
}

fn submit(args: SubmitArgs) -> Result<ExitCode> {
    let SubmitArgs { issue, file, blocked, repo_path, ledger } = args;
    let root = checkout_root(&repo_path)?;
    let repo = RepoId::from_remote_url(&origin_url(&root)?)?;
    let config = ProjectConfig::load_from_repo(&root)?;
    let issue = IssueId::parse_for_tracker(&issue, config.tracker.kind)?;
    let tracker = build_tracker(&repo, &config)?;
    let ledger = open_ledger(ledger.as_deref())?;
    let log = DaemonLogWriter::stdout(daemon_log::default_path()?)?;
    let desk = SpecDesk { tracker: tracker.as_ref(), ledger: &ledger, log: &log };

    match (file, blocked) {
        (_, Some(reason)) => {
            desk.block(&repo, &issue, &reason)?;
            writeln!(io::stdout().lock(), "Stop here: {issue} waits for the maintainer.")?;
        }
        (Some(path), None) => {
            let spec = fs::read_to_string(&path)?;
            let commit = commit_of(&root, &format!("origin/{}", config.default_branch))?;
            desk.submit(&repo, &issue, &spec, &commit)?;
            writeln!(io::stdout().lock(), "Stop here: the daemon hands {issue} to an implementing agent.")?;
        }
        (None, None) => return Err(Error::Validation("pass --file <path> or --blocked <reason>".to_owned())),
    }
    Ok(ExitCode::SUCCESS)
}
