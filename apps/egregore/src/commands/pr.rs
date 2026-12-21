//! `egregore pr open`: runs preflight body and advisory lint checks, then opens a pull/merge request.

use std::fs;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{PullRequestDraft, RepoId, WorktreeManager as _};
use egregore_factory_workflows::authoring::create_pr;
use egregore_factory_workflows::lint::LintDeps;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

use crate::wiring::{build_forge, build_local_git, decision_model, lint_fallback};

#[derive(Subcommand)]
pub(crate) enum PrAction {
    /// Run the `preflight` body and advisory lint checks, then open a pull request (a merge request on GitLab).
    Open(OpenArgs),
}

#[derive(Args)]
pub(crate) struct OpenArgs {
    /// Repository slug (`owner/repo`).
    repo: String,
    /// Pull request title.
    #[arg(long)]
    title: String,
    /// File containing the pull request body Markdown.
    #[arg(long)]
    body_file: PathBuf,
    /// Head branch name.
    #[arg(long)]
    head: String,
    /// Base branch name (defaults to `default_branch` in `.agents/egregore.toml`).
    #[arg(long)]
    base: Option<String>,
    /// Target repository checkout path.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
}

pub(crate) fn handle_pr(action: PrAction) -> Result<ExitCode> {
    match action {
        PrAction::Open(args) => handle_open(args),
    }
}

fn handle_open(args: OpenArgs) -> Result<ExitCode> {
    let repo_id = RepoId::parse(&args.repo)?;
    let config = ProjectConfig::load_from_repo(&args.repo_path)?;
    let forge = build_forge(&repo_id, &config)?;
    let body = fs::read_to_string(&args.body_file)?;
    let base_branch = args.base.unwrap_or_else(|| config.default_branch.clone());
    let git = build_local_git(config.forge.kind, None);
    let connect = decision_model(None, None);
    let fallback = lint_fallback(None, None);
    let fingerprint = LocalWorktreeManager.read_fingerprint(&args.repo_path)?;
    let opened = create_pr(
        forge.as_ref(),
        &args.repo_path,
        &PullRequestDraft { title: args.title, body, head_branch: args.head, base_branch },
        &LintDeps { git: &git, connect: &connect, fallback: &fallback },
        fingerprint.as_ref(),
    )?;
    let mut out = io::stdout().lock();
    if let Some(notice) = opened.notice {
        writeln!(out, "{notice}")?;
    }
    writeln!(out, "Opened PR #{}: {}", opened.pull_request.number, opened.pull_request.url)?;
    Ok(ExitCode::SUCCESS)
}
