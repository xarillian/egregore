//! `egregore spec submit` hands a spec agent's spec, or the reason it cannot write one, back to the factory.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand};

use serde::Serialize;

use egregore_adapters::git::{commit_of, main_checkout_root, origin_url};
use egregore_adapters::herdr::HerdrAdapter;
use egregore_domain::config::{ProjectConfig, TrackerKind};
use egregore_domain::daemon::stall::{LabelledAgent, Work};
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{AgentStage, HarnessLauncher as _, IssueId, RepoId, SpecReviewOutcome};
use egregore_engine::digest::epoch_secs_to_iso;
use egregore_engine::spec::{PendingSpecReview, SpecDesk, pending_spec_reviews};
use egregore_engine::spec_folder::SpecFolder;

use crate::decisions::issue_link;
use crate::issue_command::IssueCommand;
use crate::{OutputFormat, load_optional_daemon_config, now_epoch_secs, open_ledger, resolve_ledger_path};

#[derive(Subcommand)]
pub(crate) enum SpecAction {
    /// Write the spec where the project's `[spec]` destination says (the issue description, a file, or both), or send the issue back.
    Submit(SubmitArgs),
    /// Approve or revise a submitted spec before hand-over to an implementing agent.
    Review(ReviewArgs),
    /// List the specs waiting for the demiurge's review, with the time left in each review window.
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
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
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
    /// Replace the issue's spec, in the description or the file, with this Markdown file and approve it.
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
        SpecAction::Pending(args) => pending(&args),
    }
}

/// Lists specs waiting for review. Each card's links come from its project's checkout, as its `[spec]` destination
/// allows, and its agent from the live spec agent labelled with the issue.
fn pending(args: &PendingArgs) -> Result<ExitCode> {
    let ledger_path = resolve_ledger_path(args.ledger.as_deref())?;
    let config = load_optional_daemon_config(args.config.as_deref())?;
    let Some((config, window)) =
        config.as_ref().and_then(|config| Some((config, config.demiurge.as_ref()?.spec_review_minutes)))
    else {
        return print_pending(args.format, &ledger_path, &[]);
    };
    let projects: Vec<ProjectLinks> = config.projects.iter().filter_map(|p| readable_project(&p.path)).collect();
    let trackers: Vec<(RepoId, TrackerKind)> =
        projects.iter().map(|p| (p.repo.clone(), p.config.tracker.kind)).collect();
    let ledger = open_ledger(Some(&ledger_path))?;
    let now = now_epoch_secs();
    let reviews = pending_spec_reviews(&ledger, &trackers, window, now)?;
    let agents = if reviews.is_empty() { Vec::new() } else { live_agents()? };
    let views = reviews
        .iter()
        .map(|review| {
            let project = projects.iter().find(|p| p.repo == review.repo);
            SpecReviewView {
                repo: review.repo.to_string(),
                issue: review.issue.to_string(),
                issue_url: project.and_then(|p| p.issue_url(&review.issue)),
                spec_file: project.and_then(|p| p.spec_file(&review.issue)),
                episode: review.episode,
                agent: spec_agent(&agents, review),
                requested_at: epoch_secs_to_iso(review.requested_at_epoch_secs),
                closes_at: epoch_secs_to_iso(review.closes_at_epoch_secs),
                seconds_left: review.closes_at_epoch_secs.saturating_sub(now),
            }
        })
        .collect::<Vec<_>>();
    print_pending(args.format, &ledger_path, &views)
}

/// Reads a configured project's links, or warns that its spec reviews cannot be listed, so a moved checkout or a broken
/// manifest never hides a running review window without a word.
fn readable_project(path: &Path) -> Option<ProjectLinks> {
    match ProjectLinks::read(path) {
        Ok(project) => Some(project),
        Err(err) => {
            drop(writeln!(io::stderr().lock(), "warning: spec reviews of {} are not listed: {err}", path.display()));
            None
        }
    }
}

/// Lists the labelled agents Herdr runs. With Herdr unreachable it warns and lists none, so the spec reviews still
/// show, only without their agent links.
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

/// A configured project's slug, manifest, and remote, read from its checkout to link its specs.
struct ProjectLinks {
    path: PathBuf,
    repo: RepoId,
    config: ProjectConfig,
    origin: String,
}

impl ProjectLinks {
    fn read(path: &Path) -> Result<Self> {
        let origin = origin_url(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            repo: RepoId::from_remote_url(&origin)?,
            config: ProjectConfig::load_from_repo(path)?,
            origin,
        })
    }

    /// Links the issue unless the `[spec]` destination keeps the spec out of it.
    fn issue_url(&self, issue: &IssueId) -> Option<String> {
        if self.config.spec.destination.writes_issue() {
            issue_link(&self.config, &self.origin, &self.repo, issue)
        } else {
            None
        }
    }

    /// Returns the path of the issue's spec file when the `[spec]` destination writes one and it exists. The file
    /// sits in the main checkout, on no remote branch, so a path is the only link that resolves while the review
    /// is pending. An unreadable folder warns and leaves the card without this link only.
    fn spec_file(&self, issue: &IssueId) -> Option<String> {
        let dir = self.config.spec.destination.dir()?;
        match self.find_spec_file(dir, issue) {
            Ok(file) => file,
            Err(err) => {
                drop(writeln!(io::stderr().lock(), "warning: no link to the spec file of {issue}: {err}"));
                None
            }
        }
    }

    fn find_spec_file(&self, dir: &Path, issue: &IssueId) -> Result<Option<String>> {
        let folder = SpecFolder::new(&main_checkout_root(&self.path)?, dir);
        Ok(folder.read(issue)?.map(|file| file.path.display().to_string()))
    }
}

/// One spec waiting for review as the spec review pane reads it.
#[derive(Serialize)]
struct SpecReviewView {
    repo: String,
    issue: String,
    issue_url: Option<String>,
    /// Path of the spec file, for a `[spec]` destination of `file` or `both`.
    spec_file: Option<String>,
    episode: u64,
    /// Live spec agent terminal working on the issue, if any.
    agent: Option<String>,
    requested_at: String,
    closes_at: String,
    seconds_left: u64,
}

fn submit(args: SubmitArgs) -> Result<ExitCode> {
    let SubmitArgs { issue, file, blocked, repo_path, ledger } = args;
    let IssueCommand { root, repo, config, issue, tracker, ledger, log } =
        IssueCommand::open(&repo_path, &issue, ledger.as_deref())?;
    let checkout = main_checkout_root(&root)?;
    let desk = SpecDesk {
        tracker: tracker.as_ref(),
        ledger: &ledger,
        log: &log,
        destination: &config.spec.destination,
        checkout: &checkout,
    };

    match (file, blocked) {
        (_, Some(reason)) => {
            desk.block(&repo, &issue, &reason)?;
            writeln!(io::stdout().lock(), "Stop here: {issue} waits for the maintainer.")?;
        }
        (Some(path), None) => {
            let spec = fs::read_to_string(&path)?;
            let commit = commit_of(&root, &format!("origin/{}", config.default_branch))?;
            desk.submit(&repo, &issue, &spec, &commit, now_epoch_secs())?;
            writeln!(io::stdout().lock(), "Stop here: the daemon hands {issue} to an implementing agent.")?;
        }
        (None, None) => return Err(Error::Validation("pass --file <path> or --blocked <reason>".to_owned())),
    }
    Ok(ExitCode::SUCCESS)
}

fn review(args: ReviewArgs) -> Result<ExitCode> {
    let ReviewArgs { issue, approve, revise, repo_path, ledger } = args;
    let IssueCommand { root, repo, config, issue, tracker, ledger, log } =
        IssueCommand::open(&repo_path, &issue, ledger.as_deref())?;
    let checkout = main_checkout_root(&root)?;
    let desk = SpecDesk {
        tracker: tracker.as_ref(),
        ledger: &ledger,
        log: &log,
        destination: &config.spec.destination,
        checkout: &checkout,
    };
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
