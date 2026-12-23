//! `egregore issue create` and `egregore issue resolve`.

use std::fs;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon_log::{LedgerLog, StructuredDaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::Priority;
use egregore_factory_rules::ports::{IssueDraft, RepoId};
use egregore_factory_rules::triage::issue_rules::IssueType;
use egregore_factory_workflows::authoring::create_issue;
use egregore_factory_workflows::resolve::ResolveDesk;
use egregore_swarm_runtime::git::current_branch;

use crate::issue_command::IssueCommand;
use crate::wiring::{build_tracker, now_epoch_secs};

#[derive(Subcommand)]
pub(crate) enum IssueAction {
    /// File a structured issue in the configured tracker.
    Create(CreateArgs),
    /// Close an issue the default branch already solves: comment where each criterion is met, label it
    /// `duplicate`, and close it.
    Resolve(ResolveArgs),
}

#[derive(Args)]
pub(crate) struct CreateArgs {
    /// Repository slug (`owner/repo`).
    repo: String,
    /// Issue title.
    #[arg(long)]
    title: String,
    /// File containing the issue body Markdown.
    #[arg(long)]
    body_file: PathBuf,
    /// Priority label (`p0`..`p3`).
    #[arg(long)]
    priority: Option<String>,
    /// Issue type (`Feature`, `Enhancement`, `Bug`, `Decision`, `Docs`, `Research`).
    #[arg(long, rename_all = "kebab-case")]
    r#type: Option<String>,
    /// Extra label(s) to apply.
    #[arg(long = "label")]
    labels: Vec<String>,
    /// Offer the issue for triage at once: Todo on GitHub, `egregore:triage` elsewhere. Omit for agent-filed
    /// follow-ups.
    #[arg(long)]
    triage: bool,
    /// Target repository checkout path.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
}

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
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

pub(crate) fn handle_issue(action: IssueAction) -> Result<ExitCode> {
    match action {
        IssueAction::Create(args) => handle_create(args),
        IssueAction::Resolve(args) => handle_resolve(args),
    }
}

fn handle_create(args: CreateArgs) -> Result<ExitCode> {
    let repo_id = RepoId::parse(&args.repo)?;
    let config = ProjectConfig::load_from_repo(&args.repo_path)?;
    let tracker = build_tracker(&repo_id, &config, None)?;
    let body = fs::read_to_string(&args.body_file)?;
    let parsed_priority = match args.priority.as_deref() {
        Some(p) => config
            .labels
            .from_name(p)
            .ok_or_else(|| Error::Validation(format!("invalid priority `{p}`; expected p0..p3")))?,
        None => Priority::Unset,
    };
    let created_id = create_issue(
        tracker.as_ref(),
        &IssueDraft {
            title: args.title,
            body,
            priority: parsed_priority,
            issue_type: args.r#type.as_deref().map(IssueType::from_name),
            labels: args.labels,
            ready_for_triage: args.triage,
        },
    )?;
    writeln!(io::stdout().lock(), "Created {repo_id} {created_id}.")?;
    Ok(ExitCode::SUCCESS)
}

fn handle_resolve(args: ResolveArgs) -> Result<ExitCode> {
    let ResolveArgs { issue, file, repo_path, ledger } = args;
    let comment = fs::read_to_string(&file)?;
    let IssueCommand { root, repo, issue, tracker, ledger, log, .. } =
        IssueCommand::open(&repo_path, &issue, ledger.as_deref())?;
    let branch = current_branch(&root)?;
    let file_log = StructuredDaemonLog::new(&log);
    let ledger_log = LedgerLog::new(&ledger, &file_log, now_epoch_secs());
    let desk = ResolveDesk { tracker: tracker.as_ref(), ledger: &ledger, log: &ledger_log };

    desk.resolve(&repo, &issue, &branch, &comment)?;
    writeln!(io::stdout().lock(), "Stop here: {issue} is closed as already solved.")?;
    Ok(ExitCode::SUCCESS)
}
