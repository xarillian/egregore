//! `egregore spec submit` hands a spec agent's spec, or the reason it cannot write one, back to the factory.

use std::fs;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};

use egregore_adapters::git::commit_of;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::SpecReviewOutcome;
use egregore_engine::spec::SpecDesk;

use crate::issue_command::IssueCommand;
use crate::now_epoch_secs;

#[derive(Subcommand)]
pub(crate) enum SpecAction {
    /// Write the spec into a collapsed section at the bottom of the issue description, or send the issue back.
    Submit(SubmitArgs),
    /// Approve or revise a submitted spec before hand-over to an implementing agent.
    Review(ReviewArgs),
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

#[derive(Args)]
#[command(group = clap::ArgGroup::new("verdict").required(true).args(["approve", "revise"]))]
pub(crate) struct ReviewArgs {
    /// Issue number, or a Linear identifier like `ENG-123`.
    issue: String,
    /// Approve the submitted spec as written.
    #[arg(long)]
    approve: bool,
    /// Replace the issue's spec section with this Markdown file and approve it.
    #[arg(long)]
    revise: Option<PathBuf>,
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
        SpecAction::Review(args) => review(args),
    }
}

fn submit(args: SubmitArgs) -> Result<ExitCode> {
    let SubmitArgs { issue, file, blocked, repo_path, ledger } = args;
    let IssueCommand { root, repo, config, issue, tracker, ledger, log } =
        IssueCommand::open(&repo_path, &issue, ledger.as_deref())?;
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

fn review(args: ReviewArgs) -> Result<ExitCode> {
    let ReviewArgs { issue, approve, revise, repo_path, ledger } = args;
    let IssueCommand { root: _, repo, config: _, issue, tracker, ledger, log } =
        IssueCommand::open(&repo_path, &issue, ledger.as_deref())?;
    let desk = SpecDesk { tracker: tracker.as_ref(), ledger: &ledger, log: &log };
    let now = now_epoch_secs();
    let result = match (approve, revise) {
        (true, None) => desk.review_approve(&repo, &issue, now)?,
        (false, Some(path)) => {
            let revised = fs::read_to_string(&path)?;
            desk.review_revise(&repo, &issue, &revised, now)?
        }
        _ => return Err(Error::Validation("pass --approve or --revise <file>".to_owned())),
    };
    let mut out = io::stdout().lock();
    let verb = match result.outcome {
        SpecReviewOutcome::Approved => "Approved",
        SpecReviewOutcome::Revised => "Revised",
    };
    writeln!(out, "{verb} spec for {repo} {issue} (episode {}).", result.episode)?;
    if !result.check.acceptance_criteria.is_empty() {
        writeln!(
            out,
            "Checked {} acceptance criteria; {} decided item(s).",
            result.check.acceptance_criteria.len(),
            result.check.decided_items.len()
        )?;
    }
    if !result.check.missing_criteria.is_empty() {
        writeln!(out, "Warning: spec does not mention: {}", result.check.missing_criteria.join(", "))?;
    }
    Ok(ExitCode::SUCCESS)
}
