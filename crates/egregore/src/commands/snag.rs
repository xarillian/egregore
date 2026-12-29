//! `egregore snag` records a snag in the ledger and files it where the reporting project sends snags.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, ValueEnum};

use egregore_factory_rules::config::{
    LinearStates, ProjectConfig, SnagPriorities, SnagTarget, TrackerConfig, TrackerKind,
};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::labels::LabelNames;
use egregore_factory_rules::ports::{IssueTracker, RepoId, SnagInput, SnagKind};
use egregore_factory_rules::template::name_placeholders;
use egregore_factory_rules::templates::{FoundTemplate, SNAG};
use egregore_factory_workflows::snags::{SnagDestination, SnagReportOutcome, report_snag};
use egregore_swarm_runtime::git::{checkout_root, main_checkout_root, origin_url};

use crate::wiring::{
    build_linear_tracker, build_tracker, github_adapter, linear_adapter, manifest_defaults, open_ledger,
    readable_machine_config, template_scope,
};

#[derive(Args)]
pub(crate) struct SnagArgs {
    #[arg(long, value_enum)]
    kind: CliSnagKind,
    #[arg(long, default_value = "unknown")]
    model: String,
    /// Your suspected cause, which the issue prints as the reporter's unverified inference. A fix is the maintainer's
    /// choice, so the hypothesis proposes none.
    #[arg(long)]
    hypothesis: Option<String>,
    /// Source repository recorded with the snag (defaults to the project's `origin` repository).
    #[arg(long)]
    repo: Option<String>,
    /// Checkout whose `.agents/egregore.toml` decides where the issue is filed.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
    /// Record locally without filing an issue.
    #[arg(long)]
    no_issue: bool,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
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

pub(crate) fn handle_snag(args: SnagArgs) -> Result<ExitCode> {
    let SnagArgs { kind, model, hypothesis, repo, repo_path, no_issue, ledger, summary } = args;
    let project = SnagProject::locate(&repo_path);
    let filing = if no_issue { SnagFiling::NotRequested } else { project.filing(ledger.as_deref())? };
    let ledger = open_ledger(ledger.as_deref())?;
    let input =
        SnagInput { kind: kind.into(), repo: repo.unwrap_or_else(|| project.name()), model, summary, hypothesis };
    let outcome = report_snag(&ledger, filing.destination(), &input)?;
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

    fn filing(&self, ledger: Option<&Path>) -> Result<SnagFiling> {
        let Some(checkout) = &self.root else {
            return Ok(SnagFiling::LedgerOnly(format!("{} is not inside a git checkout", self.path.display())));
        };
        // A worktree of a project whose `.agents/` is untracked has no manifest of its own.
        let root = &main_checkout_root(checkout)?;
        if !ProjectConfig::manifest_path(root).is_file() {
            return Ok(SnagFiling::LedgerOnly(format!("{} has no .agents/egregore.toml", root.display())));
        }
        let config = ProjectConfig::load_layered(root, &manifest_defaults(None)?)?;
        Ok(match &config.snags.target {
            SnagTarget::Ledger => SnagFiling::LedgerOnly(format!(
                "snags.target = \"ledger\" for {}, set in its .agents/egregore.toml or in the machine config's \
                 [defaults.snags]",
                root.display()
            )),
            SnagTarget::GitHub(repo) => {
                let machine = readable_machine_config();
                let labels = self.labels_at(repo, &config);
                SnagFiling::reach(
                    repo.to_string(),
                    root,
                    &config,
                    github_adapter(repo, machine.as_ref())
                        .map(|github| -> Box<dyn IssueTracker> { Box::new(github.with_labels(labels)) }),
                )
            }
            SnagTarget::Linear { team_key, project } => linear_filing(team_key, project.as_deref(), root, &config),
            SnagTarget::Tracker => self.tracker_filing(root, &config, ledger),
        })
    }

    /// Returns the label names of the GitHub repository `repo`: the project's own when its issues live there, and else
    /// the defaults, because this manifest does not hold another repository's names.
    fn labels_at(&self, repo: &RepoId, config: &ProjectConfig) -> LabelNames {
        // GitHub ignores case in a repository's name.
        let is_origin =
            self.origin.as_ref().is_some_and(|origin| origin.to_string().eq_ignore_ascii_case(&repo.to_string()));
        if is_origin && config.tracker.kind == TrackerKind::GitHub {
            config.labels.clone()
        } else {
            LabelNames::default()
        }
    }

    fn tracker_filing(&self, root: &Path, config: &ProjectConfig, ledger: Option<&Path>) -> SnagFiling {
        if config.tracker.kind == TrackerKind::Linear {
            let destination = config.tracker.team_key.as_deref().map_or_else(
                || "Linear".to_owned(),
                |team| {
                    linear_destination(
                        team,
                        config.pickup.as_ref().and_then(egregore_factory_rules::pickup::PickupFilter::project),
                    )
                },
            );
            return SnagFiling::reach(destination, root, config, build_linear_tracker(config));
        }
        match &self.origin {
            Some(repo) => SnagFiling::reach(repo.to_string(), root, config, build_tracker(repo, config, ledger)),
            None => SnagFiling::Unavailable {
                destination: "the project's tracker".to_owned(),
                reason: "the checkout has no origin remote that names its repository".to_owned(),
            },
        }
    }
}

fn linear_filing(team_key: &str, project: Option<&str>, root: &Path, config: &ProjectConfig) -> SnagFiling {
    let destination = linear_destination(team_key, project);
    let tracker = snag_team_tracker(team_key);
    let machine = readable_machine_config();
    let adapter = linear_adapter(&tracker, machine.as_ref())
        .map(|adapter| -> Box<dyn IssueTracker> { Box::new(adapter.with_project(project.map(str::to_owned))) });
    SnagFiling::reach(destination, root, config, adapter)
}

/// Describes the team a `[snags]` table names, whose own stage names this project does not know.
///
/// The default `not_ready` state, `Todo`, may be the state that team triages from, so a snag goes to its backlog.
fn snag_team_tracker(team_key: &str) -> TrackerConfig {
    TrackerConfig {
        kind: TrackerKind::Linear,
        team_key: Some(team_key.to_owned()),
        states: LinearStates { not_ready: "Backlog".to_owned(), ..LinearStates::default() },
        ..TrackerConfig::default()
    }
}

fn linear_destination(team_key: &str, project: Option<&str>) -> String {
    match project {
        Some(name) => format!("Linear project \"{name}\" in team {team_key}"),
        None => format!("Linear team {team_key}"),
    }
}

enum SnagFiling {
    NotRequested,
    LedgerOnly(String),
    Unavailable { destination: String, reason: String },
    File { destination: String, tracker: Box<dyn IssueTracker>, priorities: SnagPriorities, template: FoundTemplate },
}

impl SnagFiling {
    /// Files at `destination` through `tracker`, with the priorities and the template of the project whose main checkout
    /// is `root`. A tracker or a template that cannot be used leaves the snag in the ledger.
    fn reach(destination: String, root: &Path, config: &ProjectConfig, tracker: Result<Box<dyn IssueTracker>>) -> Self {
        let find_template = || SNAG.find(&template_scope(root, config.forge.kind)?);
        match tracker.and_then(|tracker| Ok((tracker, find_template()?))) {
            Ok((tracker, template)) => {
                Self::File { destination, tracker, priorities: config.snags.priorities, template }
            }
            Err(err) => Self::Unavailable { destination, reason: err.to_string() },
        }
    }

    fn destination(&self) -> Option<SnagDestination<'_>> {
        match self {
            Self::File { tracker, priorities, template, .. } => {
                Some(SnagDestination { tracker: tracker.as_ref(), priorities: *priorities, template })
            }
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
                 Fix that and run `egregore snag` again to file it, or pass --no-issue to record it locally only."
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
    if let (Some(_), SnagFiling::File { template, .. }) = (&outcome.created_issue, filing) {
        warn_of_unfilled_placeholders(&mut out, template)?;
    }
    if record.github_issue_number.is_none()
        && let Some(note) = filing.unfiled_note()
    {
        writeln!(out, "{note}")?;
    }
    Ok(())
}

fn warn_of_unfilled_placeholders(out: &mut dyn io::Write, template: &FoundTemplate) -> Result<()> {
    let unfilled = template.unfilled_placeholders();
    if !unfilled.is_empty() {
        writeln!(
            out,
            "Warning: the issue shows {} as written, because egregore does not fill it in. Edit {}.",
            name_placeholders(&unfilled),
            template.source()
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egregore_factory_rules::config::{ProjectConfig, TrackerKind};
    use egregore_factory_rules::ports::RepoId;

    use super::{SnagProject, snag_team_tracker};

    #[test]
    fn a_snag_takes_the_projects_priority_names_only_in_the_repository_that_tracks_the_project() {
        // Setup
        let [own, other] = ["acme/app", "acme/factory"].map(|slug| RepoId::parse(slug).expect("repo"));
        let project = SnagProject { path: PathBuf::from("."), root: None, origin: Some(own.clone()) };
        let config = |labels: &str| {
            let snags = "[snags]\ntarget = \"github\"\nrepo = \"acme/app\"\n";
            ProjectConfig::parse(&format!("[labels]\npriority = {labels}\n{snags}")).expect("manifest")
        };
        let (long, short) = (config("[\"urgent\", \"soon\", \"later\"]"), config("[\"todo\"]"));

        // Execute
        let labels = [(&own, &long), (&own, &short), (&other, &short)].map(|(repo, config)| {
            let priorities = config.snags.priorities;
            let names = project.labels_at(repo, config);
            [priorities.repair, priorities.improvement].map(|priority| names.priority(priority).map(str::to_owned))
        });

        // Assert
        let expected = [["soon", "later"], ["todo", "todo"], ["p1", "p2"]];
        assert_eq!(labels, expected.map(|names| names.map(|name| Some(name.to_owned()))));
    }

    #[test]
    fn a_snag_for_a_named_linear_team_waits_in_its_backlog() {
        // Setup
        let team_key = "OPS";

        // Execute
        let tracker = snag_team_tracker(team_key);

        // Assert
        assert_eq!(tracker.kind, TrackerKind::Linear);
        assert_eq!(tracker.team_key.as_deref(), Some("OPS"));
        assert_eq!(tracker.states.not_ready, "Backlog");
    }
}
