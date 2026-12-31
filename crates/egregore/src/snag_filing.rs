//! Decides where the snags about a project go, and records and files one. The CLI uses it on this machine's own config,
//! and the daemon uses it for an agent through `snag_desk`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use egregore_factory_rules::config::{
    LinearStates, ManifestDefaults, ProjectConfig, SnagPriorities, SnagTarget, TrackerConfig, TrackerKind,
};
use egregore_factory_rules::daemon::{DaemonConfig, ProjectEntry};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::labels::LabelNames;
use egregore_factory_rules::ports::{IssueTracker, RepoId, SnagInput};
use egregore_factory_rules::template::name_placeholders;
use egregore_factory_rules::templates::{FoundTemplate, SNAG};
use egregore_factory_workflows::snags::{SnagDestination, SnagReportOutcome, report_snag};
use egregore_swarm_runtime::git::{checkout_root, main_checkout_root, origin_url};

use crate::wiring::{
    build_linear_tracker, build_tracker_with_machine, github_adapter, linear_adapter, open_ledger, template_scope,
};

/// The project a snag is about.
pub(crate) struct SnagProject {
    /// The name the ledger records.
    name: String,
    /// How a note to the reporter refers to the checkout.
    checkout: String,
    /// Root of the main checkout. A worktree of a project whose `.agents/` is untracked has no manifest of its own.
    root: Option<PathBuf>,
    repo: Option<RepoId>,
}

impl SnagProject {
    /// Returns the project of the checkout that contains `path`, as far as git can tell. Its name is its `origin`
    /// repository, which every worktree shares, or else its directory.
    pub(crate) fn at(path: &Path) -> Self {
        let checkout = checkout_root(path).ok();
        let repo = checkout
            .as_deref()
            .and_then(|checkout| origin_url(checkout).ok())
            .and_then(|url| RepoId::from_remote_url(&url).ok());
        let name =
            repo.as_ref().map_or_else(|| directory_name(checkout.as_deref().unwrap_or(path)), ToString::to_string);
        let root = checkout.as_deref().and_then(|checkout| main_checkout_root(checkout).ok());
        Self { name, checkout: root.as_deref().unwrap_or(path).display().to_string(), root, repo }
    }

    /// Returns the project that the machine config lists as `entry`.
    ///
    /// # Errors
    ///
    /// Returns an error if the name of `entry` is not a repository.
    pub(crate) fn named(entry: &ProjectEntry) -> Result<Self> {
        Ok(Self::launched(RepoId::parse(&entry.repo)?, &entry.path))
    }

    /// Returns the project `repo` that the daemon launched a servitor for in `worktree`.
    pub(crate) fn launched(repo: RepoId, worktree: &Path) -> Self {
        Self {
            name: repo.to_string(),
            checkout: format!("the checkout of {repo}"),
            root: main_checkout_root(worktree).ok(),
            repo: Some(repo),
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) const fn repo(&self) -> Option<&RepoId> {
        self.repo.as_ref()
    }

    /// Returns where the project's `[snags]` table sends a snag. The manifest runs over `defaults`, and the tracker acts
    /// as the identity of `machine`. A Forgejo tracker keeps the issue's stage in the ledger at `db_path`.
    ///
    /// # Errors
    ///
    /// Returns an error if the project's manifest does not load.
    pub(crate) fn filing(
        &self,
        defaults: &ManifestDefaults,
        machine: Option<&DaemonConfig>,
        db_path: Option<&Path>,
    ) -> Result<SnagFiling> {
        let Some(root) = &self.root else {
            return Ok(SnagFiling::LedgerOnly(format!("{} is not inside a git checkout", self.checkout)));
        };
        if !ProjectConfig::manifest_path(root).is_file() {
            return Ok(SnagFiling::LedgerOnly(format!("{} has no .agents/egregore.toml", self.checkout)));
        }
        let config = ProjectConfig::load_layered(root, defaults)?;
        Ok(match &config.snags.target {
            SnagTarget::Ledger => SnagFiling::LedgerOnly(format!(
                "egregore files no snags as issues for {}. To file them, set file_issues = true and a target other than \
                 \"ledger\" under [snags] in its .agents/egregore.toml, or under [defaults.snags] in the machine config",
                self.checkout
            )),
            SnagTarget::GitHub(repo) => {
                let labels = self.labels_at(repo, &config);
                let github = github_adapter(repo, machine)
                    .map(|github| -> Box<dyn IssueTracker> { Box::new(github.with_labels(labels)) });
                SnagFiling::reach(repo.to_string(), root, &config, github)
            }
            SnagTarget::Linear { team_key, project } => {
                linear_filing(team_key, project.as_deref(), root, &config, machine)
            }
            SnagTarget::Tracker => self.tracker_filing(root, &config, machine, db_path),
        })
    }

    /// Returns the label names of the GitHub repository `repo`: the project's own when its issues live there, and else
    /// the defaults, because this manifest does not hold another repository's names.
    fn labels_at(&self, repo: &RepoId, config: &ProjectConfig) -> LabelNames {
        // GitHub ignores case in a repository's name.
        let is_origin =
            self.repo.as_ref().is_some_and(|origin| origin.to_string().eq_ignore_ascii_case(&repo.to_string()));
        if is_origin && config.tracker.kind == TrackerKind::GitHub {
            config.labels.clone()
        } else {
            LabelNames::default()
        }
    }

    fn tracker_filing(
        &self,
        root: &Path,
        config: &ProjectConfig,
        machine: Option<&DaemonConfig>,
        db_path: Option<&Path>,
    ) -> SnagFiling {
        if config.tracker.kind == TrackerKind::Linear {
            let destination = config.tracker.team_key.as_deref().map_or_else(
                || "Linear".to_owned(),
                |team| {
                    linear_destination(
                        team,
                        config.queue.as_ref().and_then(egregore_factory_rules::queue::QueueFilter::project),
                    )
                },
            );
            return SnagFiling::reach(destination, root, config, build_linear_tracker(config, machine));
        }
        match &self.repo {
            Some(repo) => SnagFiling::reach(
                repo.to_string(),
                root,
                config,
                build_tracker_with_machine(repo, config, machine, db_path),
            ),
            None => SnagFiling::Unavailable {
                destination: "the project's tracker".to_owned(),
                reason: "the checkout has no origin remote that names its repository".to_owned(),
            },
        }
    }
}

/// Returns the name of the directory `path`, or `unknown` if it has none.
fn directory_name(path: &Path) -> String {
    fs::canonicalize(path)
        .ok()
        .and_then(|dir| dir.file_name().and_then(|name| name.to_str()).map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

fn linear_filing(
    team_key: &str,
    project: Option<&str>,
    root: &Path,
    config: &ProjectConfig,
    machine: Option<&DaemonConfig>,
) -> SnagFiling {
    let destination = linear_destination(team_key, project);
    let tracker = snag_team_tracker(team_key);
    let adapter = linear_adapter(&tracker, machine)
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

/// Where a snag goes beside the ledger.
pub(crate) enum SnagFiling {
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

    /// Records `input` in the ledger at `db_path`, files its issue, and writes the result to `out`. A `None` `db_path` is
    /// the default ledger. Returns whether the snag has an issue, from this report or an earlier one.
    pub(crate) fn report(&self, db_path: Option<&Path>, input: &SnagInput, out: &mut dyn io::Write) -> Result<bool> {
        let outcome = report_snag(&open_ledger(db_path)?, self.destination(), input)?;
        write_outcome(out, &outcome, self)?;
        Ok(outcome.record.github_issue_number.is_some())
    }

    /// Returns whether a new snag gets an issue.
    pub(crate) const fn files_an_issue(&self) -> bool {
        matches!(self, Self::File { .. })
    }

    fn destination(&self) -> Option<SnagDestination<'_>> {
        match self {
            Self::File { tracker, priorities, template, .. } => {
                Some(SnagDestination { tracker: tracker.as_ref(), priorities: *priorities, template })
            }
            Self::NotRequested | Self::LedgerOnly(_) | Self::Unavailable { .. } => None,
        }
    }

    /// Returns why the snag has no issue, unless it was filed or none was asked for.
    pub(crate) fn unfiled_note(&self) -> Option<String> {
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

/// Writes to `out` what the ledger holds of the snag, and where its issue is or why it has none.
fn write_outcome(out: &mut dyn io::Write, outcome: &SnagReportOutcome, filing: &SnagFiling) -> Result<()> {
    let record = &outcome.record;
    write!(out, "Recorded snag {} (occurrences: {})", record.fingerprint, record.occurrences)?;
    if let (Some(id), SnagFiling::File { destination, .. }) = (&outcome.created_issue, filing) {
        write!(out, " and filed {destination} {id}")?;
    }
    writeln!(out, ".")?;
    if let (Some(_), SnagFiling::File { template, .. }) = (&outcome.created_issue, filing) {
        warn_of_unfilled_placeholders(out, template)?;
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
    use egregore_factory_rules::daemon::ProjectEntry;
    use egregore_factory_rules::ports::RepoId;

    use super::{SnagProject, snag_team_tracker};

    #[test]
    fn a_snag_takes_the_projects_priority_names_only_in_the_repository_that_tracks_the_project() {
        // Setup
        let [own, other] = ["acme/app", "acme/factory"].map(|slug| RepoId::parse(slug).expect("repo"));
        let entry = ProjectEntry {
            repo: own.to_string(),
            path: PathBuf::from("/none"),
            max_concurrent: None,
            archons: Vec::new(),
            agents: egregore_config::environment::AgentsConfig::new(),
        };
        let project = SnagProject::named(&entry).expect("project");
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
