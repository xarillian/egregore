//! `egregore report` records a snag in the ledger and files it where the reporting project sends snags.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, ValueEnum};

use egregore_adapters::git::{checkout_root, main_checkout_root, origin_url};
use egregore_domain::config::{ProjectConfig, SnagTarget, TrackerConfig, TrackerKind};
use egregore_domain::error::Result;
use egregore_domain::ports::{IssueTracker, RepoId, SnagInput, SnagKind};
use egregore_engine::snags::{SnagReportOutcome, report_snag};

use crate::github_adapter;
use crate::{build_linear_tracker, build_tracker, linear_adapter, load_optional_daemon_config, open_ledger};

#[derive(Args)]
pub(crate) struct ReportArgs {
    #[arg(long, value_enum)]
    kind: CliSnagKind,
    #[arg(long, default_value = "unknown")]
    model: String,
    /// Your suspected cause, which the issue prints as the reporter's unverified inference. A fix is the maintainer's choice, so the hypothesis proposes none.
    #[arg(long)]
    hypothesis: Option<String>,
    /// Source repository recorded with the snag (defaults to the project's `origin` repository).
    #[arg(long)]
    repo: Option<String>,
    /// Checkout whose `.agents/egregore.toml` decides where the issue is filed.
    #[arg(long, default_value = ".")]
    project: PathBuf,
    /// Record locally without filing an issue.
    #[arg(long)]
    no_issue: bool,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db` or `~/.local/share/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
    /// What you observed: the command, its output, or the stale doc line. Holds facts, not causes or fixes.
    summary: String,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum CliSnagKind {
    Repair,
    Improvement,
}

impl From<CliSnagKind> for SnagKind {
    fn from(value: CliSnagKind) -> Self {
        match value {
            CliSnagKind::Repair => Self::Repair,
            CliSnagKind::Improvement => Self::Improvement,
        }
    }
}

pub(crate) fn handle_report(args: ReportArgs) -> Result<ExitCode> {
    let ReportArgs { kind, model, hypothesis, repo, project, no_issue, ledger, summary } = args;
    let project = SnagProject::locate(&project);
    let filing = if no_issue { SnagFiling::NotRequested } else { project.filing()? };
    let ledger = open_ledger(ledger.as_deref())?;
    let input =
        SnagInput { kind: kind.into(), repo: repo.unwrap_or_else(|| project.name()), model, summary, hypothesis };
    let outcome = report_snag(&ledger, filing.tracker(), &input)?;
    write_outcome(&outcome, &filing)?;
    Ok(ExitCode::SUCCESS)
}

/// The checkout a snag was reported from, as far as git can tell.
struct SnagProject {
    path: PathBuf,
    root: Option<PathBuf>,
    origin: Option<RepoId>,
}

impl SnagProject {
    fn locate(path: &Path) -> Self {
        let root = checkout_root(path).ok();
        let origin =
            root.as_deref().and_then(|root| origin_url(root).ok()).and_then(|url| RepoId::from_remote_url(&url).ok());
        Self { path: path.to_path_buf(), root, origin }
    }

    /// Names the project by its `origin` repository, which every worktree shares, or else by its directory.
    fn name(&self) -> String {
        if let Some(origin) = &self.origin {
            return origin.to_string();
        }
        fs::canonicalize(self.root.as_deref().unwrap_or(&self.path))
            .ok()
            .and_then(|dir| dir.file_name().and_then(|name| name.to_str()).map(str::to_owned))
            .unwrap_or_else(|| "unknown".to_owned())
    }

    fn filing(&self) -> Result<SnagFiling> {
        let Some(checkout) = &self.root else {
            return Ok(SnagFiling::LedgerOnly(format!("{} is not inside a git checkout", self.path.display())));
        };
        // A worktree of a project whose `.agents/` is untracked has no manifest of its own.
        let root = &main_checkout_root(checkout)?;
        if !root.join(".agents").join("egregore.toml").is_file() {
            return Ok(SnagFiling::LedgerOnly(format!("{} has no .agents/egregore.toml", root.display())));
        }
        let config = ProjectConfig::load_from_repo(root)?;
        Ok(match &config.snags {
            SnagTarget::Ledger => SnagFiling::LedgerOnly(format!(
                "{} sets snags.target = \"ledger\" in .agents/egregore.toml",
                root.display()
            )),
            SnagTarget::GitHub(repo) => {
                let machine = load_optional_daemon_config(None).ok().flatten();
                SnagFiling::reach(
                    repo.to_string(),
                    github_adapter(repo, machine.as_ref()).map(|github| -> Box<dyn IssueTracker> { Box::new(github) }),
                )
            }
            SnagTarget::Linear { team_key, project } => linear_filing(team_key, project.as_deref()),
            SnagTarget::Tracker => self.tracker_filing(&config),
        })
    }

    fn tracker_filing(&self, config: &ProjectConfig) -> SnagFiling {
        if config.tracker.kind == TrackerKind::Linear {
            let destination = config.tracker.team_key.as_deref().map_or_else(
                || "Linear".to_owned(),
                |team| {
                    linear_destination(
                        team,
                        config.pickup.as_ref().and_then(egregore_domain::pickup::PickupFilter::project),
                    )
                },
            );
            return SnagFiling::reach(destination, build_linear_tracker(config));
        }
        match &self.origin {
            Some(repo) => SnagFiling::reach(repo.to_string(), build_tracker(repo, config)),
            None => SnagFiling::Unavailable {
                destination: "the project's tracker".to_owned(),
                reason: "the checkout has no origin remote that names its repository".to_owned(),
            },
        }
    }
}

fn linear_filing(team_key: &str, project: Option<&str>) -> SnagFiling {
    let destination = linear_destination(team_key, project);
    let tracker =
        TrackerConfig { kind: TrackerKind::Linear, team_key: Some(team_key.to_owned()), ..TrackerConfig::default() };
    let adapter = linear_adapter(&tracker)
        .map(|adapter| -> Box<dyn IssueTracker> { Box::new(adapter.with_project(project.map(str::to_owned))) });
    SnagFiling::reach(destination, adapter)
}

fn linear_destination(team_key: &str, project: Option<&str>) -> String {
    match project {
        Some(name) => format!("Linear project \"{name}\" in team {team_key}"),
        None => format!("Linear team {team_key}"),
    }
}

/// Where a snag's issue goes, or why it goes nowhere.
enum SnagFiling {
    /// The reporter passed `--no-issue`.
    NotRequested,
    /// The project keeps snags in the local ledger, for the stated reason.
    LedgerOnly(String),
    /// The project names a destination this machine cannot reach, for the stated reason.
    Unavailable { destination: String, reason: String },
    /// The project names a destination and this machine holds what it takes to file there.
    File { destination: String, tracker: Box<dyn IssueTracker> },
}

impl SnagFiling {
    /// Treats a tracker that cannot be built, such as one missing credentials, as unreachable so the snag is still recorded.
    fn reach(destination: String, tracker: Result<Box<dyn IssueTracker>>) -> Self {
        match tracker {
            Ok(tracker) => Self::File { destination, tracker },
            Err(err) => Self::Unavailable { destination, reason: err.to_string() },
        }
    }

    fn tracker(&self) -> Option<&dyn IssueTracker> {
        match self {
            Self::File { tracker, .. } => Some(tracker.as_ref()),
            Self::NotRequested | Self::LedgerOnly(_) | Self::Unavailable { .. } => None,
        }
    }

    fn unfiled_note(&self) -> Option<String> {
        match self {
            Self::LedgerOnly(reason) => {
                Some(format!("No issue filed: {reason}, so the snag stays in the local ledger."))
            }
            Self::Unavailable { destination, reason } => Some(format!(
                "No issue filed on {destination}: {reason}. \
                 Fix that and report the snag again to file it, or pass --no-issue to record it locally only."
            )),
            Self::NotRequested | Self::File { .. } => None,
        }
    }
}

fn write_outcome(outcome: &SnagReportOutcome, filing: &SnagFiling) -> Result<()> {
    let record = &outcome.record;
    let mut out = io::stdout().lock();
    write!(out, "Recorded snag {} (occurrences: {})", record.fingerprint, record.occurrences)?;
    if let (Some(id), SnagFiling::File { destination, .. }) = (&outcome.created_issue, filing) {
        write!(out, " and filed {destination} {id}")?;
    }
    writeln!(out, ".")?;
    if record.github_issue_number.is_none()
        && let Some(note) = filing.unfiled_note()
    {
        writeln!(out, "{note}")?;
    }
    Ok(())
}
