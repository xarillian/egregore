//! `egregore spec`: `submit`, `review`, `show`, and `pending` backed by `divining` (`egregore.db`).

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand};
use serde::Serialize;

use egregore_contracts::time::rfc3339_utc;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::stall::{LabelledAgent, Work};
use egregore_factory_rules::daemon_log::StructuredDaemonLog;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    AgentStage, HarnessLauncher as _, IssueId, RepoId, SpecReviewOutcome, SpecStore as _,
};
use egregore_factory_workflows::spec::{PendingSpecReview, SpecDesk, SpecReviewProject, pending_spec_reviews};
use egregore_swarm_runtime::git::{commit_of, origin_url};
use egregore_swarm_runtime::herdr::HerdrAdapter;

use crate::OutputFormat;
use crate::divining_adapter::DiviningSpecStore;
use crate::issue_command::IssueCommand;
use crate::wiring::{load_optional_daemon_config, now_epoch_secs, open_ledger, resolve_ledger_path};

#[derive(Subcommand)]
pub(crate) enum SpecAction {
    /// Save the spec in `egregore.db` and post a `spec_draft` thread, or send the issue back.
    Submit(SubmitArgs),
    /// Approve or revise a submitted spec before hand-over to an implementing agent.
    Review(ReviewArgs),
    /// Print the latest stored spec for an issue from `egregore.db`.
    Show(ShowArgs),
    /// List the specs waiting for the aeon's review, with the time left in each review window.
    Pending(PendingArgs),
}

#[derive(Args)]
pub(crate) struct PendingArgs {
    /// Print the listing as text, or as JSON with links for the Herdr panes.
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Path to the SQLite database (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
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
    /// Path to the SQLite database (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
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
    /// Save this Markdown file as a new revision in `egregore.db` and approve it.
    #[arg(long)]
    revise: Option<PathBuf>,
    /// Checkout of the project the issue belongs to.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
    /// Path to the SQLite database (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct ShowArgs {
    /// Issue number, or a Linear identifier like `ENG-123`.
    issue: String,
    /// Optional claim episode to inspect (defaults to latest).
    #[arg(long)]
    episode: Option<u64>,
    /// Checkout of the project the issue belongs to.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
    /// Path to the SQLite database (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

pub(crate) fn handle_spec(action: SpecAction) -> Result<ExitCode> {
    match action {
        SpecAction::Submit(args) => submit(args),
        SpecAction::Review(args) => review(args),
        SpecAction::Show(args) => show(&args),
        SpecAction::Pending(args) => pending(&args),
    }
}

fn show(args: &ShowArgs) -> Result<ExitCode> {
    let ledger_path = resolve_ledger_path(args.ledger.as_deref())?;
    let origin = origin_url(&args.repo_path)?;
    let repo = RepoId::from_remote_url(&origin)?;
    let config = ProjectConfig::load_from_repo(&args.repo_path)?;
    let issue = IssueId::parse_for_tracker(&args.issue, config.tracker.kind)?;
    let specs = DiviningSpecStore::open(&ledger_path)?;
    let spec = specs
        .latest_spec(&repo, &issue, args.episode)?
        .ok_or_else(|| Error::Validation(format!("no stored spec found for {repo} {issue}")))?;
    writeln!(io::stdout().lock(), "{}", spec.body)?;
    Ok(ExitCode::SUCCESS)
}

fn pending(args: &PendingArgs) -> Result<ExitCode> {
    let ledger_path = resolve_ledger_path(args.ledger.as_deref())?;
    let config = load_optional_daemon_config(args.config.as_deref())?;
    // Only an aeon reviews specs, so without one nothing waits.
    let Some(config) = config.as_ref().filter(|config| config.aeon.is_some()) else {
        return print_pending(args.format, &ledger_path, &[]);
    };
    let projects: Vec<ProjectLinks> = config.projects.iter().filter_map(|p| readable_project(&p.path)).collect();
    let windows: Vec<SpecReviewProject> = projects
        .iter()
        .map(|p| SpecReviewProject {
            repo: p.repo.clone(),
            tracker: p.config.tracker.kind,
            window_minutes: p.config.spec.review_minutes,
        })
        .collect();
    let ledger = open_ledger(Some(&ledger_path))?;
    let specs = DiviningSpecStore::open(&ledger_path)?;
    let now = now_epoch_secs();
    let reviews = pending_spec_reviews(&ledger, &specs, &windows, now)?;
    let agents = if reviews.is_empty() { Vec::new() } else { live_agents()? };
    let views = reviews
        .iter()
        .map(|review| -> Result<SpecReviewView> {
            let stored = specs.latest_spec(&review.repo, &review.issue, Some(review.episode)).ok().flatten();
            Ok(SpecReviewView {
                repo: review.repo.to_string(),
                issue: review.issue.to_string(),
                issue_url: None,
                spec_id: stored.as_ref().map(|s| s.id.clone()),
                revision: stored.map(|s| s.revision),
                episode: review.episode,
                agent: spec_agent(&agents, review),
                requested_at: rfc3339_utc(review.requested_at_epoch_secs)?,
                closes_at: rfc3339_utc(review.closes_at_epoch_secs)?,
                seconds_left: review.closes_at_epoch_secs.saturating_sub(now),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    print_pending(args.format, &ledger_path, &views)
}

fn readable_project(path: &Path) -> Option<ProjectLinks> {
    match ProjectLinks::read(path) {
        Ok(project) => Some(project),
        Err(err) => {
            drop(writeln!(io::stderr().lock(), "warning: spec reviews of {} are not listed: {err}", path.display()));
            None
        }
    }
}

fn live_agents() -> Result<Vec<LabelledAgent>> {
    match HerdrAdapter::default().list_terminals() {
        Ok(terminals) => Ok(terminals.iter().filter_map(LabelledAgent::read).collect()),
        Err(err) => {
            writeln!(io::stderr().lock(), "warning: could not list agents for their links: {err}")?;
            Ok(Vec::new())
        }
    }
}

fn spec_agent(agents: &[LabelledAgent], review: &PendingSpecReview) -> Option<String> {
    let issue = review.issue.to_string();
    agents
        .iter()
        .find(|agent| {
            agent.stage == AgentStage::Spec && agent.repo == review.repo && agent.work == Work::Issue(issue.clone())
        })
        .map(|agent| agent.terminal.clone())
}

fn print_pending(format: OutputFormat, ledger: &Path, views: &[SpecReviewView]) -> Result<ExitCode> {
    let mut out = io::stdout().lock();
    if matches!(format, OutputFormat::Json) {
        let text =
            serde_json::to_string(&serde_json::json!({ "ledger": ledger.display().to_string(), "specs": views }))
                .map_err(|err| Error::Validation(err.to_string()))?;
        writeln!(out, "{text}")?;
    } else if views.is_empty() {
        writeln!(out, "No specs wait for review.")?;
    } else {
        for view in views {
            let minutes = view.seconds_left / 60;
            writeln!(
                out,
                "{} {} (episode {}): {minutes} min left before hand-over",
                view.repo, view.issue, view.episode
            )?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

struct ProjectLinks {
    repo: RepoId,
    config: ProjectConfig,
}

impl ProjectLinks {
    fn read(path: &Path) -> Result<Self> {
        let origin = origin_url(path)?;
        Ok(Self { repo: RepoId::from_remote_url(&origin)?, config: ProjectConfig::load_from_repo(path)? })
    }
}

#[derive(Serialize)]
struct SpecReviewView {
    repo: String,
    issue: String,
    issue_url: Option<String>,
    spec_id: Option<String>,
    revision: Option<u32>,
    episode: u64,
    agent: Option<String>,
    requested_at: String,
    closes_at: String,
    seconds_left: u64,
}

fn submit(args: SubmitArgs) -> Result<ExitCode> {
    let SubmitArgs { issue, file, blocked, repo_path, ledger } = args;
    at_desk(&repo_path, &issue, ledger.as_deref(), |desk, IssueCommand { root, repo, config, issue, .. }| {
        match (file, blocked) {
            (_, Some(reason)) => {
                desk.block(repo, issue, &reason)?;
                writeln!(io::stdout().lock(), "Stop here: {issue} waits for the operator.")?;
            }
            (Some(path), None) => {
                let spec = fs::read_to_string(&path)?;
                let commit = commit_of(root, &format!("origin/{}", config.default_branch))?;
                desk.submit(repo, issue, &spec, &commit, now_epoch_secs())?;
                writeln!(io::stdout().lock(), "Stop here: the daemon hands {issue} to an implementing agent.")?;
            }
            (None, None) => return Err(Error::Validation("pass --file <path> or --blocked <reason>".to_owned())),
        }
        Ok(ExitCode::SUCCESS)
    })
}

fn review(args: ReviewArgs) -> Result<ExitCode> {
    let ReviewArgs { issue, approve, revise, repo_path, ledger } = args;
    let now = now_epoch_secs();
    let (repo, issue, result) = at_desk(&repo_path, &issue, ledger.as_deref(), |desk, command| {
        let IssueCommand { repo, issue, .. } = command;
        let result = match (approve, revise) {
            (true, None) => desk.review_approve(repo, issue, now)?,
            (false, Some(path)) => {
                let revised = fs::read_to_string(&path)?;
                desk.review_revise(repo, issue, &revised, now)?
            }
            _ => return Err(Error::Validation("pass --approve or --revise <file>".to_owned())),
        };
        Ok((repo.clone(), issue.clone(), result))
    })?;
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

/// Opens `issue` in the checkout at `repo_path` and runs `work` at the spec desk over it, with the ledger at `ledger`
/// or its default path.
fn at_desk<T>(
    repo_path: &Path,
    issue: &str,
    ledger: Option<&Path>,
    work: impl FnOnce(&SpecDesk<'_>, &IssueCommand) -> Result<T>,
) -> Result<T> {
    let ledger_path = resolve_ledger_path(ledger)?;
    let command = IssueCommand::open(repo_path, issue, Some(&ledger_path))?;
    let specs = DiviningSpecStore::open(&ledger_path)?;
    let log = StructuredDaemonLog::new(&command.log);
    let desk = SpecDesk { tracker: command.tracker.as_ref(), ledger: &command.ledger, specs: &specs, log: &log };
    work(&desk, &command)
}
