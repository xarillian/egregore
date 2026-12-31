use std::fs;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;

use crate::environment::AgentsConfig;
use crate::error::{Error, Result};
use crate::issue_status::IssueStatus;
use crate::labels::{LINEAR_PRIORITIES, LabelNames, Priority};
use crate::migration::{ConfigFile, reject_removed};
use crate::queue::{QueueFilter, RawQueueConfig, names};
use egregore_contracts::RepoId;
use egregore_contracts::git::{ORIGIN_HEAD, git_in};

use super::adversarial_review::{RawAdversarialReview, parse_adversarial_review};
use super::defaults::ManifestDefaults;

use super::*;

/// The manifest's schema, generated from the type that parses it.
pub(crate) fn manifest_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    generator.root_schema_for::<RawProjectConfig>()
}

/// Returns the schema of the machine config's `[defaults]`: the manifest's, without what belongs to one project.
pub(crate) fn defaults_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let mut schema = RawProjectConfig::json_schema(generator);
    if let Some(properties) = schema.get_mut("properties").and_then(serde_json::Value::as_object_mut) {
        properties.retain(|name, _| super::defaults::refusal(name).is_none());
        for (table, key) in super::defaults::PROJECT_TABLE_KEYS {
            let keys = properties.get_mut(table).and_then(|table| table.get_mut("properties"));
            if let Some(keys) = keys.and_then(serde_json::Value::as_object_mut) {
                keys.remove(key);
            }
        }
    }
    schema
}

/// A repository's project manifest, `.agents/egregore.toml`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawProjectConfig {
    /// Branch that pull requests target and agents branch from. Defaults to the default branch that the repository has on its forge.
    default_branch: Option<String>,
    /// Command an agent runs to verify its change before it stops.
    #[schemars(extend("default" = []))]
    verify_cmd: Option<Vec<String>>,
    /// Command that review triage runs from the default branch to find diff rules that hold a pull request. It prints one JSON object per line: `{"reason": "...", "findings": ["..."]}`.
    review_rules_cmd: Option<Vec<String>>,
    /// Fast check the `guard` hook runs before each agent edit.
    guard_cmd: Option<Vec<String>>,
    /// Where the repository and its pull requests live.
    forge: Option<RawForgeConfig>,
    /// Where the repository's issues live, and the Linear states.
    tracker: Option<RawTrackerConfig>,
    /// The classifier that triages issues and pull requests.
    classifier: Option<RawClassifierConfig>,
    /// Review triage, merging, and the self-review of implementing agents.
    review: Option<RawReviewConfig>,
    /// The review of each change by another agent before its pull request opens.
    adversarial_review: Option<RawAdversarialReview>,
    /// How the decision model judges `.agents/lints/`.
    lint: Option<RawLintConfig>,
    /// How agent worktrees share build output, and what the daemon runs before it removes one.
    worktree: Option<RawWorktreeConfig>,
    /// The triage workflow and what a failed issue verdict does.
    triage: Option<RawTriageConfig>,
    /// The project's priorities, and the name of its duplicate label.
    labels: Option<RawLabelNames>,
    /// Where `egregore snag` files snags about this project, and at which priorities.
    snags: Option<RawSnagsConfig>,
    /// The spec stage that runs before an implementing agent starts.
    spec: Option<RawSpecConfig>,
    /// When and how often the daemon hands a pull request to an agent for repair.
    ci: Option<RawCiConfig>,
    /// What the dependency graph from `egregore graph` shows.
    graph: Option<RawGraphConfig>,
    /// What each agent role receives on top of the baseline. Paths are relative to the repository root.
    #[serde(default)]
    agents: AgentsConfig,
    /// Which issues the daemon may pick up. `egregore daemon run` refuses a project without it.
    queue: Option<RawQueueConfig>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawForgeConfig {
    /// The forge.
    #[schemars(extend("default" = "github"))]
    kind: Option<ForgeKind>,
    /// GitLab or Forgejo host URL. For GitLab, defaults to `https://gitlab.com`. Forgejo requires one here or in `[tracker]`.
    host: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawLabelNames {
    /// Label marking an issue the default branch already solves. Defaults to `duplicate`.
    duplicate: Option<String>,
    /// The project's priorities, highest first, each the name of a label. Defaults to `p0`, `p1`, `p2`, and `p3`. A project on Linear uses Linear's `Urgent`, `High`, `Medium`, and `Low`, and may not set the key.
    priority: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawTrackerConfig {
    /// The tracker.
    #[schemars(extend("default" = "github"))]
    kind: Option<TrackerKind>,
    /// Forgejo host URL. Defaults to the `[forge]` host when unset.
    host: Option<String>,
    /// Linear team key, such as `ENG`.
    team_key: Option<String>,
    /// Linear state offered for issue triage. For Linear, defaults to `Queued`.
    triage_state: Option<String>,
    /// Linear state of issues that passed triage, where the daemon picks issues up. For Linear, defaults to `Agent Queue`.
    ready_state: Option<String>,
    /// Linear state of an issue an agent works on. For Linear, defaults to `In Progress`.
    claimed_state: Option<String>,
    /// Where an issue that is not ready for an agent waits: a GitHub status, a GitLab label, or a Linear state. Defaults to `Backlog` on GitHub, `egregore:under-specified` on GitLab, and `Todo` on Linear. Forgejo does not read it.
    not_ready_state: Option<String>,
    /// Linear state of a completed or closed issue. For Linear, defaults to `Done`.
    closed_state: Option<String>,
    /// The five Linear states as one table, in place of the `*_state` keys.
    states: Option<RawLinearStates>,
    /// The maintainer's login, Linear email, or Linear name. Only the maintainer's moves to ready stand. Linear requires it, and elsewhere it defaults to the repository owner.
    maintainer: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawLinearStates {
    /// Linear state offered for issue triage. For Linear, defaults to `Queued`.
    triage: Option<String>,
    /// Linear state of issues that passed triage. For Linear, defaults to `Agent Queue`.
    ready: Option<String>,
    /// Linear state of an issue an agent works on. For Linear, defaults to `In Progress`.
    claimed: Option<String>,
    /// Linear state of an issue that failed triage. For Linear, defaults to `Todo`.
    not_ready: Option<String>,
    /// Linear state of a completed or closed issue. For Linear, defaults to `Done`.
    closed: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawClassifierConfig {
    /// Which classifier runs. Naming one beats the machine's `[decision] default`.
    backend: Option<ClassifierBackendKind>,
    /// Model the backend runs, such as a Jev version.
    model: Option<String>,
    /// Harness command the `harness` backend runs.
    command: Option<Vec<String>>,
    /// Votes the `harness` backend takes per question.
    #[schemars(extend("default" = DEFAULT_HARNESS_SAMPLES))]
    samples: Option<usize>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawReviewConfig {
    /// Where review triage runs: in the `daemon` on this machine, or in a `ci` workflow of the repository. A project that has the review workflow and does not set this key uses `ci`, whatever the machine's default is.
    #[schemars(extend("default" = "daemon"))]
    runs: Option<ReviewRuns>,
    // Wider than `usize` so a negative or oversized value reaches `parse_max_diff_lines`, which names the key.
    /// Code lines a change may add or remove before review triage holds it. Zero turns the size hold off.
    #[schemars(extend("default" = DEFAULT_MAX_DIFF_LINES))]
    max_diff_lines: Option<i128>,
    /// Path patterns, in `.agents/guardrails` syntax, whose lines `max_diff_lines` does not count. A list replaces the default.
    #[schemars(extend("default" = DEFAULT_SIZE_EXCLUDE))]
    size_exclude: Option<Vec<String>>,
    /// What a review rule does with a change at each confidence, from the highest `at_least` down to 0. A rule file's `thresholds` replaces them, and the strictest result of all rules applies.
    #[schemars(extend("default" = ReviewThresholds::default()))]
    thresholds: Option<ReviewThresholds>,
    /// How the daemon merges passing pull requests.
    #[schemars(extend("default" = "off"))]
    auto_merge: Option<AutoMergeMode>,
    /// Whether an implementing agent reviews its own change before it opens a pull request.
    #[serde(rename = "self")]
    #[schemars(extend("default" = true))]
    self_review: Option<bool>,
    /// Self-review steps of each harness, in order. A step is a slash command or an instruction in words, and an empty list turns self-review off for that harness.
    passes: Option<RawReviewPasses>,
    /// Priorities and labels whose issues get `/code-review xhigh` in Claude Code, in place of the level that `passes.claude` names. Defaults to the project's highest priority.
    thorough_priorities: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawReviewPasses {
    /// Self-review steps of an agent on Claude Code.
    #[schemars(extend("default" = super::review_passes::default_commands()))]
    claude: Option<Vec<String>>,
    /// Self-review steps of an agent on Antigravity.
    #[schemars(extend("default" = super::review_passes::default_instructions()))]
    antigravity: Option<Vec<String>>,
    /// Self-review steps of an agent on pi.
    #[schemars(extend("default" = super::review_passes::default_instructions()))]
    pi: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawCiConfig {
    /// Minutes a workflow must keep failing on a pull request, counted from its first failure in a row, before the daemon
    /// hands it to an agent to repair.
    #[schemars(extend("default" = DEFAULT_CI_REPAIR_DELAY_MINUTES))]
    repair_delay_minutes: Option<u64>,
    /// CI repairs a pull request's head gets, and separately conflict hand-overs, before the maintainer takes over.
    /// Also limits how often review triage sends one pull request back, over all its heads.
    #[schemars(extend("default" = DEFAULT_MAX_CI_REPAIR_ATTEMPTS))]
    max_repair_attempts: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawLintConfig {
    /// What a lint does at each confidence, from the highest `at_least` down to 0. A lint file's `thresholds` replaces them.
    #[schemars(extend("default" = LintThresholds::default()))]
    thresholds: Option<LintThresholds>,
    /// Path patterns, in `.agents/guardrails` syntax, that no lint judges.
    #[schemars(extend("default" = []))]
    exclude: Option<Vec<String>>,
    /// Where lints run: `before` a pull request opens, in `ci`, or `both`.
    #[schemars(extend("default" = "both"))]
    run: Option<LintRun>,
    /// Which classifier judges the lints. Without it, `[classifier]` judges them.
    backend: Option<ClassifierBackendKind>,
    /// Model the lints' backend runs.
    model: Option<String>,
    /// Harness command the lints' `harness` backend runs.
    command: Option<Vec<String>>,
    /// Votes the lints' `harness` backend takes per question.
    samples: Option<usize>,
    /// Model that judges the lints when their judge cannot be built or fails a call.
    #[schemars(extend("default" = "none"))]
    fallback: Option<LintFallback>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawWorktreeConfig {
    /// Shares compiled dependencies between agent worktrees. Each worktree keeps the workspace's own crates to itself.
    #[schemars(extend("default" = true))]
    shared_target_dir: Option<bool>,
    /// Command the daemon runs in an agent worktree before it removes the worktree, such as one that stops the
    /// worktree's Docker Compose stack. A failure is logged and the worktree is still removed.
    teardown_cmd: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawGraphConfig {
    /// Lists every finished issue of the tracker project, not only those that block an open issue. Suits a project with an end, such as a Linear project, where finished issues show how far it has come.
    #[schemars(extend("default" = false))]
    finished: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawTriageConfig {
    /// GitHub Actions environment that holds `TYPESAFE_API_KEY`. `egregore sync` writes it into the caller workflow.
    #[schemars(extend("default" = DEFAULT_TRIAGE_ENVIRONMENT))]
    environment: Option<String>,
    /// What a failing issue verdict does to the issue.
    #[schemars(extend("default" = "move_and_comment"))]
    on_fail: Option<TriageOnFail>,
    /// What an issue rule does with an issue at each confidence, from the highest `at_least` down to 0. A rule file's `thresholds` replaces them, and the strictest result of all rules applies.
    #[schemars(extend("default" = IssueThresholds::default()))]
    thresholds: Option<IssueThresholds>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawSnagsConfig {
    /// Files each snag that an agent reports as an issue. While it is off, egregore records snags on this computer only.
    #[schemars(extend("default" = false))]
    file_issues: Option<bool>,
    /// Where snags go while `file_issues` is on.
    #[schemars(extend("default" = "tracker"))]
    target: Option<RawSnagTargetKind>,
    /// GitHub repository, as `owner/repo`, that snags go to when `target` is `github`.
    repo: Option<String>,
    /// Linear team that snags go to when `target` is `linear`.
    team_key: Option<String>,
    /// Linear project, by name, that snags go to when `target` is `linear`.
    project: Option<String>,
    /// Priority of a `repair` snag, by its name in the list of the place it goes to. Defaults to the second priority, or to the last one of a shorter list.
    repair_priority: Option<String>,
    /// Priority of an `improvement` snag, by its name in the list of the place it goes to. Defaults to the third priority, or to the last one of a shorter list.
    improvement_priority: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawSpecConfig {
    /// Runs a spec agent for each issue before an implementing agent starts.
    #[schemars(extend("default" = false))]
    enabled: Option<bool>,
    /// Relative directory in the issue's worktree that holds the spec file. Git ignores it.
    #[schemars(extend("default" = DEFAULT_SPEC_DIR))]
    dir: Option<String>,
    /// Who approves each spec before an implementing agent starts. Without an `[aeon]` table in the machine config, the operator approves every spec.
    #[schemars(extend("default" = "aeon"))]
    approval: Option<SpecApproval>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum RawSnagTargetKind {
    Tracker,
    Ledger,
    GitHub,
    Linear,
}

impl ProjectConfig {
    /// Returns where the manifest of the repository at `repo_path` lives.
    #[must_use]
    pub fn manifest_path(repo_path: &Path) -> PathBuf {
        repo_path.join(".agents").join("egregore.toml")
    }

    /// Loads and validates `.agents/egregore.toml` from `repo_path`, reading nothing outside the repository. Review
    /// triage depends on that, so it reaches the verdict CI reaches.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if the file cannot be read or fails validation.
    pub fn load_from_repo(repo_path: &Path) -> Result<Self> {
        Self::layered_in(repo_path, &read_manifest(repo_path)?, &ManifestDefaults::default())
    }

    /// Loads `.agents/egregore.toml` from `repo_path` over `defaults`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if the file cannot be read or fails validation on its own.
    pub fn load_layered(repo_path: &Path, defaults: &ManifestDefaults) -> Result<Self> {
        Self::layered_in(repo_path, &read_manifest(repo_path)?, defaults)
    }

    /// Loads as [`Self::load_layered`] does, treating an absent manifest as an empty one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if an existing manifest cannot be read or fails validation on its own.
    pub fn load_layered_or_default(repo_path: &Path, defaults: &ManifestDefaults) -> Result<Self> {
        if Self::manifest_path(repo_path).is_file() {
            Self::load_layered(repo_path, defaults)
        } else {
            Self::layered_in(repo_path, "", defaults)
        }
    }

    /// Loads only `[forge]` of `.agents/egregore.toml` in `repo_path`, over `defaults`. Passes over every other key, so a
    /// checkout whose manifest was written for another version of egregore still names its forge.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if the file cannot be read, is not TOML, or holds an invalid `[forge]`.
    pub fn load_forge(repo_path: &Path, defaults: &ManifestDefaults) -> Result<ForgeConfig> {
        #[derive(Deserialize)]
        struct ForgeTable {
            forge: Option<RawForgeConfig>,
        }

        let manifest: toml::Table = toml::from_str(&read_manifest(repo_path)?).map_err(|err| invalid_manifest(&err))?;
        let ForgeTable { forge } = reparsed(&defaults.under(manifest))?;
        parse_forge(forge)
    }

    /// Parses as [`Self::layered`] does. Takes a branch that the manifest does not name from what the checkout at
    /// `repo_path` recorded of its forge, and leaves review triage in CI when the checkout holds a review workflow and its
    /// manifest does not say where triage runs.
    fn layered_in(repo_path: &Path, toml_str: &str, defaults: &ManifestDefaults) -> Result<Self> {
        let mut config = Self::layered(toml_str, defaults)?;
        let own: RawProjectConfig = toml::from_str(toml_str).map_err(|err| invalid_manifest(&err))?;
        let own_runs = own.review.and_then(|review| review.runs);
        if own_runs.is_none() && config.forge.kind.has_review_workflow(repo_path)? {
            config.review.runs = ReviewRuns::Ci;
        }
        if config.branch_source == BranchSource::Forge
            && let Some(recorded) = recorded_default_branch(repo_path)?
        {
            config.default_branch = recorded;
        }
        Ok(config)
    }

    /// Parses the manifest `toml_str`, taking each key it leaves out from `defaults`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the manifest fails to parse on its own. Defaults never repair an invalid manifest,
    /// since CI reads it without them.
    pub fn layered(toml_str: &str, defaults: &ManifestDefaults) -> Result<Self> {
        Self::parse(toml_str)?;
        let manifest: toml::Table = toml::from_str(toml_str).map_err(|err| invalid_manifest(&err))?;
        Self::from_raw(reparsed(&defaults.under(manifest))?)
    }

    /// Checks `tables`, those of `[defaults]`, by the manifest's own rules.
    pub(super) fn check_defaults(tables: &toml::Table) -> Result<()> {
        Self::from_raw(reparsed(tables)?).map(drop)
    }

    /// Loads `.agents/egregore.toml` from `repo_path`, or returns default configuration when the manifest is absent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if an existing manifest cannot be read or fails validation.
    pub fn load_or_default(repo_path: &Path) -> Result<Self> {
        Self::load_layered_or_default(repo_path, &ManifestDefaults::default())
    }

    /// Parses and validates TOML contents of `.agents/egregore.toml`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when TOML syntax or any domain constraint fails.
    pub fn parse(toml_str: &str) -> Result<Self> {
        // A file that does not parse as a plain table gets the typed parse's error below, which names the key.
        if let Ok(table) = toml::from_str::<toml::Table>(toml_str) {
            reject_removed(ConfigFile::Manifest, &table)?;
        }
        Self::from_raw(toml::from_str(toml_str).map_err(|err| invalid_manifest(&err))?)
    }

    fn from_raw(raw: RawProjectConfig) -> Result<Self> {
        for role in raw.agents.keys() {
            if let crate::roles::Role::Archon(name) = role {
                return Err(Error::Config(format!(
                    "[agents.{name}] is not allowed in .agents/egregore.toml: archon (persistent agent) tables belong in \
                     ~/.config/egregore/config.toml"
                )));
            }
        }

        let (default_branch, branch_source) = match raw.default_branch {
            Some(branch) => (branch, BranchSource::Manifest),
            None => (DEFAULT_BRANCH.to_owned(), BranchSource::Forge),
        };
        if default_branch.trim().is_empty() {
            return Err(Error::Config("default_branch must not be empty".to_owned()));
        }

        let verify_cmd = raw.verify_cmd.unwrap_or_default();
        validate_optional_cmd("review_rules_cmd", raw.review_rules_cmd.as_deref())?;
        validate_optional_cmd("guard_cmd", raw.guard_cmd.as_deref())?;

        let forge = parse_forge(raw.forge)?;
        let tracker = parse_tracker(raw.tracker)?;
        let labels = parse_labels(raw.labels, tracker.kind)?;
        if (matches!(forge.kind, ForgeKind::Forgejo) || matches!(tracker.kind, TrackerKind::Forgejo))
            && forge.host.is_none()
            && tracker.host.is_none()
        {
            return Err(Error::Config(
                "host is required when kind = \"forgejo\": set [forge] host or [tracker] host".to_owned(),
            ));
        }
        let classifier = parse_classifier(raw.classifier, CLASSIFIER_TABLE)?;
        let review = parse_review(raw.review, &labels)?;
        let adversarial_review = parse_adversarial_review(raw.adversarial_review)?;
        let lint = parse_lint(raw.lint)?;
        let worktree = parse_worktree(raw.worktree)?;
        let triage = parse_triage(raw.triage)?;
        let snags = parse_snags(raw.snags, tracker.kind, &labels)?;
        let spec = parse_spec(raw.spec)?;
        let ci = raw.ci.map_or_else(CiConfig::default, |ci| CiConfig {
            repair_delay_minutes: ci.repair_delay_minutes.unwrap_or(DEFAULT_CI_REPAIR_DELAY_MINUTES),
            max_repair_attempts: ci.max_repair_attempts.unwrap_or(DEFAULT_MAX_CI_REPAIR_ATTEMPTS),
        });
        let graph = GraphConfig {
            finished: if raw.graph.and_then(|graph| graph.finished) == Some(true) {
                FinishedIssues::All
            } else {
                FinishedIssues::Blocking
            },
        };
        let queue = raw.queue.map(|p| QueueFilter::parse(p, tracker.kind, &labels)).transpose()?;

        Ok(Self {
            default_branch,
            branch_source,
            verify_cmd,
            review_rules_cmd: raw.review_rules_cmd,
            guard_cmd: raw.guard_cmd,
            forge,
            tracker,
            classifier,
            review,
            adversarial_review,
            lint,
            worktree,
            triage,
            snags,
            spec,
            ci,
            graph,
            agents: raw.agents,
            labels,
            queue,
        })
    }

    /// Returns the `[queue]` filter, or the default (the credentials' user, the maintainer, or nobody) when the
    /// manifest has none, so commands other than `run` still leave other people's issues alone.
    #[must_use]
    pub fn queue_filter(&self) -> QueueFilter {
        self.queue.clone().unwrap_or_default()
    }

    /// Returns this config with `queue` in place of its `[queue]` table, checked as the manifest's own is.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `queue` is no `[queue]` table, or one that the manifest could not hold.
    pub fn with_queue(self, queue: serde_json::Value) -> Result<Self> {
        let raw: RawQueueConfig =
            serde_json::from_value(queue).map_err(|err| Error::Config(format!("invalid [queue]: {err}")))?;
        let filter = QueueFilter::parse(raw, self.tracker.kind, &self.labels)?;
        Ok(Self { queue: Some(filter), ..self })
    }
}

fn read_manifest(repo_path: &Path) -> Result<String> {
    let path = ProjectConfig::manifest_path(repo_path);
    fs::read_to_string(&path).map_err(|err| Error::Config(format!("failed to read {}: {err}", path.display())))
}

fn invalid_manifest(err: &toml::de::Error) -> Error {
    Error::Config(format!("invalid egregore.toml: {err}"))
}

/// Parses `table` from its own text, since a `toml::Table` cannot deserialize the `i128` of `review.max_diff_lines`.
fn reparsed<T: serde::de::DeserializeOwned>(table: &toml::Table) -> Result<T> {
    let text = toml::to_string(table).map_err(|err| Error::Config(format!("cannot serialize the tables: {err}")))?;
    toml::from_str(&text).map_err(|err| invalid_manifest(&err))
}

fn parse_spec(raw: Option<RawSpecConfig>) -> Result<SpecConfig> {
    let Some(raw) = raw else {
        return Ok(SpecConfig::default());
    };
    let enabled = raw.enabled.unwrap_or(false);
    let dir = match raw.dir {
        Some(raw_dir) => parse_spec_dir(&raw_dir)?,
        None => PathBuf::from(DEFAULT_SPEC_DIR),
    };
    Ok(SpecConfig { enabled, dir, approval: raw.approval.unwrap_or_default() })
}

/// Checks that `raw_dir` names a relative subdirectory inside the issue's worktree.
fn parse_spec_dir(raw_dir: &str) -> Result<PathBuf> {
    let trimmed = raw_dir.trim();
    if trimmed.is_empty() {
        return Err(Error::Config("spec.dir must not be empty".to_owned()));
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() || path.components().any(|part| matches!(part, Component::ParentDir)) {
        return Err(Error::Config(format!(
            "spec.dir must be relative to the worktree and stay inside it, got \"{trimmed}\""
        )));
    }
    let normalized: PathBuf = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(segment) => Some(segment),
            Component::Prefix(_) | Component::RootDir | Component::CurDir | Component::ParentDir => None,
        })
        .collect();
    if normalized.as_os_str().is_empty() {
        return Err(Error::Config(format!("spec.dir must name a subdirectory inside the worktree, got \"{trimmed}\"")));
    }
    Ok(normalized)
}

fn parse_forge(raw: Option<RawForgeConfig>) -> Result<ForgeConfig> {
    let Some(f) = raw else {
        return Ok(ForgeConfig::default());
    };
    let host = trimmed_name(f.host, "forge.host")?;
    Ok(ForgeConfig { kind: f.kind.unwrap_or(ForgeKind::GitHub), host })
}

fn parse_labels(raw: Option<RawLabelNames>, tracker: TrackerKind) -> Result<LabelNames> {
    let raw = raw.unwrap_or_default();
    let defaults = LabelNames::default();
    let duplicate = trimmed_name(raw.duplicate, "labels.duplicate")?.unwrap_or_else(|| defaults.duplicate().to_owned());
    if tracker == TrackerKind::Linear {
        if raw.priority.is_some() {
            return Err(Error::Config(format!(
                "labels.priority is not allowed when tracker.kind = \"linear\": the project uses Linear's own \
                 priorities, {}",
                LINEAR_PRIORITIES.join(", ")
            )));
        }
        return Ok(LabelNames::on_linear(duplicate));
    }
    let priorities =
        raw.priority.map_or_else(|| Ok(defaults.priorities().to_vec()), |list| names(&list, "labels.priority"))?;
    let mut seen = vec![&duplicate];
    for name in &priorities {
        if seen.contains(&name) {
            return Err(Error::Config(format!(
                "labels.priority and labels.duplicate must name different labels; `{name}` is named twice"
            )));
        }
        seen.push(name);
    }
    Ok(LabelNames::new(duplicate, priorities))
}

fn parse_tracker(raw: Option<RawTrackerConfig>) -> Result<TrackerConfig> {
    let Some(t) = raw else {
        return Ok(TrackerConfig::default());
    };
    let kind = t.kind.unwrap_or(TrackerKind::GitHub);
    let host = trimmed_name(t.host, "tracker.host")?;
    let team_key = t.team_key.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    if kind == TrackerKind::Linear && team_key.is_none() {
        return Err(Error::Config("tracker.team_key is required when tracker.kind = \"linear\"".to_owned()));
    }
    let maintainer = trimmed_name(t.maintainer, "tracker.maintainer")?;
    let nested = t.states.unwrap_or_default();
    let (linear_not_ready, not_ready_state) = match kind {
        TrackerKind::Linear => (t.not_ready_state, None),
        TrackerKind::GitHub | TrackerKind::GitLab | TrackerKind::Forgejo => {
            (None, parse_not_ready_state(kind, t.not_ready_state)?)
        }
    };
    let states = LinearStates {
        triage: merge_linear_state(t.triage_state, nested.triage, DEFAULT_LINEAR_TRIAGE_STATE, "triage")?,
        ready: merge_linear_state(t.ready_state, nested.ready, DEFAULT_LINEAR_READY_STATE, "ready")?,
        claimed: merge_linear_state(t.claimed_state, nested.claimed, DEFAULT_LINEAR_CLAIMED_STATE, "claimed")?,
        not_ready: merge_linear_state(linear_not_ready, nested.not_ready, DEFAULT_LINEAR_NOT_READY_STATE, "not_ready")?,
        closed: merge_linear_state(t.closed_state, nested.closed, DEFAULT_LINEAR_CLOSED_STATE, "closed")?,
    };
    let names = [&states.triage, &states.ready, &states.claimed, &states.not_ready, &states.closed];
    // Each state marks a different step, so two steps sharing a state would let an issue skip one.
    if names.iter().enumerate().any(|(i, name)| names.iter().skip(i + 1).any(|other| other == name)) {
        return Err(Error::Config(
            "tracker Linear states (triage, ready, claimed, not_ready, closed) must all differ".to_owned(),
        ));
    }

    Ok(TrackerConfig { kind, host, team_key, maintainer, states, not_ready_state })
}

/// Refuses the name of another step, because an issue sent back would then stay in the queue or count as claimed.
fn parse_not_ready_state(kind: TrackerKind, name: Option<String>) -> Result<Option<String>> {
    let Some(name) = trimmed_name(name, "tracker.not_ready_state")? else {
        return Ok(None);
    };
    let holds_another_step = match kind {
        TrackerKind::GitHub => IssueStatus::from_name(&name).is_some_and(|status| status != IssueStatus::Backlog),
        TrackerKind::GitLab => Stage::from_labels([name.as_str()]).is_some_and(|stage| stage != Stage::UnderSpecified),
        TrackerKind::Linear | TrackerKind::Forgejo => false,
    };
    if holds_another_step {
        return Err(Error::Config(format!("tracker.not_ready_state `{name}` already holds another step of an issue")));
    }
    Ok(Some(name))
}

fn merge_linear_state(flat: Option<String>, nested: Option<String>, default: &str, name: &str) -> Result<String> {
    let (state, field) = match (flat, nested) {
        (Some(_), Some(_)) => {
            return Err(Error::Config(format!("set either tracker.{name}_state or tracker.states.{name}, not both")));
        }
        (Some(state), None) => (state, format!("tracker.{name}_state")),
        (None, Some(state)) => (state, format!("tracker.states.{name}")),
        (None, None) => return Ok(default.to_owned()),
    };
    if state.trim().is_empty() {
        return Err(Error::Config(format!("{field} must not be empty")));
    }
    Ok(state)
}

fn parse_classifier(raw: Option<RawClassifierConfig>, table: &'static str) -> Result<ClassifierConfig> {
    let Some(c) = raw else {
        return Ok(ClassifierConfig::default());
    };
    let explicit_backend = c.backend.is_some();
    let backend = c.backend.unwrap_or(ClassifierBackendKind::Jev);
    validate_optional_cmd(&format!("{table}.command"), c.command.as_deref())?;
    let model = match c.model {
        Some(m) if m.trim().is_empty() => {
            return Err(Error::Config(format!("{table}.model must not be empty")));
        }
        Some(m) => m,
        None => match backend {
            ClassifierBackendKind::Jev => DEFAULT_JEV_MODEL.to_owned(),
            ClassifierBackendKind::Harness => "claude".to_owned(),
            ClassifierBackendKind::Local => "local".to_owned(),
            ClassifierBackendKind::None => "none".to_owned(),
        },
    };
    let raw_samples = c.samples.unwrap_or(DEFAULT_HARNESS_SAMPLES);
    let samples = NonZeroUsize::new(raw_samples)
        .ok_or_else(|| Error::Config(format!("{table}.samples must be greater than zero")))?;

    Ok(ClassifierConfig { backend, model, command: c.command, samples, explicit_backend, table })
}

fn parse_review(raw: Option<RawReviewConfig>, labels: &LabelNames) -> Result<ReviewConfig> {
    let r = raw.unwrap_or_default();
    let max_diff_lines = parse_max_diff_lines(r.max_diff_lines)?;
    Ok(ReviewConfig {
        runs: r.runs.unwrap_or_default(),
        max_diff_lines,
        size_exclude: r.size_exclude.unwrap_or_else(default_size_exclude),
        thresholds: r.thresholds.unwrap_or_default(),
        auto_merge: r.auto_merge.unwrap_or(AutoMergeMode::Off),
        self_review: r.self_review.unwrap_or(true),
        passes: parse_review_passes(r.passes.unwrap_or_default()),
        thorough_priorities: r
            .thorough_priorities
            .unwrap_or_else(|| super::review_passes::default_thorough_priorities(labels)),
    })
}

fn parse_review_passes(raw: RawReviewPasses) -> ReviewPasses {
    let defaults = ReviewPasses::default();
    ReviewPasses {
        claude: raw.claude.unwrap_or(defaults.claude),
        antigravity: raw.antigravity.unwrap_or(defaults.antigravity),
        pi: raw.pi.unwrap_or(defaults.pi),
    }
}

/// Reads `review.max_diff_lines`, where a missing key means the default and `0` turns the size hold off.
fn parse_max_diff_lines(raw: Option<i128>) -> Result<Option<NonZeroUsize>> {
    let Some(raw) = raw else {
        return Ok(NonZeroUsize::new(DEFAULT_MAX_DIFF_LINES));
    };
    let lines = usize::try_from(raw).map_err(|err| {
        Error::Config(format!(
            "review.max_diff_lines must be 0 (no size limit) or a positive number of lines, not {raw} ({err})"
        ))
    })?;
    Ok(NonZeroUsize::new(lines))
}

pub(super) fn default_size_exclude() -> Vec<String> {
    DEFAULT_SIZE_EXCLUDE.map(str::to_owned).to_vec()
}

fn parse_lint(raw: Option<RawLintConfig>) -> Result<LintConfig> {
    let Some(l) = raw else {
        return Ok(LintConfig::default());
    };
    let judge = match l.backend {
        Some(_) => {
            let judge =
                RawClassifierConfig { backend: l.backend, model: l.model, command: l.command, samples: l.samples };
            Some(parse_classifier(Some(judge), "lint")?)
        }
        None if l.model.is_some() || l.command.is_some() || l.samples.is_some() => {
            return Err(Error::Config("lint.model, lint.command, and lint.samples need lint.backend".to_owned()));
        }
        None => None,
    };
    Ok(LintConfig {
        thresholds: l.thresholds.unwrap_or_default(),
        exclude: l.exclude.unwrap_or_default(),
        run: l.run.unwrap_or_default(),
        judge,
        fallback: l.fallback.unwrap_or_default(),
    })
}

fn parse_triage(raw: Option<RawTriageConfig>) -> Result<TriageConfig> {
    let Some(raw) = raw else {
        return Ok(TriageConfig::default());
    };
    let environment = raw.environment.unwrap_or_else(|| DEFAULT_TRIAGE_ENVIRONMENT.to_owned());
    // Sync writes the name into a double-quoted YAML string, so quotes, backslashes and newlines must not pass.
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.');
    if environment.trim().is_empty() || environment.trim() != environment || !environment.chars().all(plain) {
        return Err(Error::Config(
            "triage.environment must be trimmed, non-empty, and use only letters, digits, spaces, '_', '-' or '.'"
                .to_owned(),
        ));
    }
    Ok(TriageConfig {
        environment,
        on_fail: raw.on_fail.unwrap_or_default(),
        thresholds: raw.thresholds.unwrap_or_default(),
    })
}

/// Returns the default branch that git recorded for the `origin` of the checkout at `repo_path`, or `None` when it
/// recorded none, as in a folder that is no checkout.
fn recorded_default_branch(repo_path: &Path) -> Result<Option<String>> {
    let read = git_in(repo_path)
        .args(["symbolic-ref", "--quiet", ORIGIN_HEAD])
        .output()
        .map_err(|err| Error::Git(format!("cannot run git: {err}")))?;
    let target = String::from_utf8_lossy(&read.stdout);
    Ok(target.trim().strip_prefix("refs/remotes/origin/").map(str::to_owned))
}

fn parse_snags(raw: Option<RawSnagsConfig>, tracker: TrackerKind, labels: &LabelNames) -> Result<SnagsConfig> {
    let RawSnagsConfig { file_issues, target, repo, team_key, project, repair_priority, improvement_priority } =
        raw.unwrap_or_default();
    let target = parse_snag_target(target, repo, team_key, project)?;
    let on_linear = match &target {
        SnagTarget::Linear { .. } => true,
        SnagTarget::Tracker => tracker == TrackerKind::Linear,
        SnagTarget::Ledger | SnagTarget::GitHub(_) => false,
    };
    let destination = if on_linear { LabelNames::on_linear(labels.duplicate().to_owned()) } else { labels.clone() };
    let defaults = match &target {
        // Count in the default list, because the manifest cannot see the other repository's.
        SnagTarget::GitHub(_) => SnagPriorities::default(),
        SnagTarget::Tracker | SnagTarget::Ledger | SnagTarget::Linear { .. } => {
            SnagPriorities::defaults_in(&destination)
        }
    };
    let named = |name, field| snag_priority(name, field, &destination, labels);
    let priorities = SnagPriorities {
        repair: named(repair_priority, "snags.repair_priority")?.unwrap_or(defaults.repair),
        improvement: named(improvement_priority, "snags.improvement_priority")?.unwrap_or(defaults.improvement),
    };
    // Check the destination of a project that files nothing too, so that turning snags on cannot break its manifest.
    let target = if file_issues.unwrap_or(false) { target } else { SnagTarget::Ledger };
    Ok(SnagsConfig { target, priorities })
}

/// Looks `name` up in the list of the place the snag goes to, and then in the project's `own`. The second lookup lets
/// `[defaults.snags]` send the snags of a manifest that names its own priorities to Linear.
fn snag_priority(
    name: Option<String>,
    field: &str,
    destination: &LabelNames,
    own: &LabelNames,
) -> Result<Option<Priority>> {
    let Some(name) = trimmed_name(name, field)? else {
        return Ok(None);
    };
    destination.from_name(&name).or_else(|| own.from_name(&name)).map(Some).ok_or_else(|| {
        let only_own = own.priorities().iter().filter(|priority| destination.from_name(priority).is_none());
        let accepted: Vec<&str> = destination.priorities().iter().chain(only_own).map(String::as_str).collect();
        Error::Config(format!("{field} `{name}` is not one of {}", accepted.join(", ")))
    })
}

fn parse_snag_target(
    target: Option<RawSnagTargetKind>,
    repo: Option<String>,
    team_key: Option<String>,
    project: Option<String>,
) -> Result<SnagTarget> {
    let target = target.unwrap_or(RawSnagTargetKind::Tracker);
    let github_only = || Error::Config("snags.repo applies only when snags.target = \"github\"".to_owned());
    let linear_only =
        || Error::Config("snags.team_key and snags.project apply only when snags.target = \"linear\"".to_owned());
    if repo.is_some() && !matches!(target, RawSnagTargetKind::GitHub) {
        return Err(github_only());
    }
    if (team_key.is_some() || project.is_some()) && !matches!(target, RawSnagTargetKind::Linear) {
        return Err(linear_only());
    }
    match target {
        RawSnagTargetKind::Tracker => Ok(SnagTarget::Tracker),
        RawSnagTargetKind::Ledger => Ok(SnagTarget::Ledger),
        RawSnagTargetKind::GitHub => {
            let repo =
                repo.ok_or_else(|| Error::Config("snags.repo is required when snags.target = \"github\"".to_owned()))?;
            RepoId::parse(&repo)
                .map(SnagTarget::GitHub)
                .map_err(|err| Error::Config(format!("snags.repo is not a repository: {err}")))
        }
        RawSnagTargetKind::Linear => {
            let team_key = team_key
                .map(|key| key.trim().to_owned())
                .filter(|key| !key.is_empty())
                .ok_or_else(|| Error::Config("snags.team_key is required when snags.target = \"linear\"".to_owned()))?;
            let project = trimmed_name(project, "snags.project")?;
            Ok(SnagTarget::Linear { team_key, project })
        }
    }
}

/// Trims an optional name, refusing one that is present but blank.
pub(super) fn trimmed_name(value: Option<String>, field: &str) -> Result<Option<String>> {
    match value {
        Some(raw) if raw.trim().is_empty() => Err(Error::Config(format!("{field} must not be empty"))),
        Some(raw) => Ok(Some(raw.trim().to_owned())),
        None => Ok(None),
    }
}

fn parse_worktree(raw: Option<RawWorktreeConfig>) -> Result<WorktreeConfig> {
    let Some(raw) = raw else {
        return Ok(WorktreeConfig::default());
    };
    validate_optional_cmd("worktree.teardown_cmd", raw.teardown_cmd.as_deref())?;
    Ok(WorktreeConfig { shared_target_dir: raw.shared_target_dir.unwrap_or(true), teardown_cmd: raw.teardown_cmd })
}

fn validate_optional_cmd(field: &str, cmd: Option<&[String]>) -> Result<()> {
    if let Some(parts) = cmd
        && (parts.is_empty() || parts.iter().any(|part| part.trim().is_empty()))
    {
        return Err(Error::Config(format!("{field} must be a non-empty command array")));
    }
    Ok(())
}
