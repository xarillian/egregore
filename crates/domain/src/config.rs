//! Per-project `.agents/egregore.toml` configuration parsing and validation.

use std::fmt;
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::environment::AgentsConfig;
use crate::error::{Error, Result};
use crate::pickup::{PickupFilter, RawPickupConfig};
use crate::ports::{RepoId, Stage};

const DEFAULT_BRANCH: &str = "main";
const DEFAULT_MAX_DIFF_LINES: usize = 500;

/// Names the test and documentation files review triage leaves out of a change's size when `[review]` sets no
/// `size_exclude`.
pub const DEFAULT_SIZE_EXCLUDE: [&str; 5] =
    ["**/tests/", "crates/integration/", "**/*_test.rs", "**/tests.rs", "**/*.md"];
const DEFAULT_MIN_PROBABILITY: f64 = 0.8;
const DEFAULT_HARNESS_SAMPLES: usize = 3;
const DEFAULT_LINEAR_TRIAGE_STATE: &str = "Queued";
const DEFAULT_LINEAR_READY_STATE: &str = "Agent Queue";
const DEFAULT_LINEAR_CLAIMED_STATE: &str = "In Progress";
const DEFAULT_LINEAR_NOT_READY_STATE: &str = "Todo";
const DEFAULT_LINEAR_CLOSED_STATE: &str = "Done";
const DEFAULT_TRIAGE_ENVIRONMENT: &str = "Triage";

/// Names the Jev model triage asks for when the manifest names none.
pub const DEFAULT_JEV_MODEL: &str = "jev-1.14.0";

/// Validated probability floor in the half-open interval `(0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct ProbabilityFloor(f64);

impl ProbabilityFloor {
    /// Constructs a validated probability floor in `(0.0, 1.0]`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `value` is non-finite, `<= 0.0`, or `> 1.0`.
    pub fn new(value: f64) -> Result<Self> {
        if !value.is_finite() || value <= 0.0 || value > 1.0 {
            return Err(Error::Config(format!("min_probability must be finite and in (0.0, 1.0], got {value}")));
        }
        Ok(Self(value))
    }

    /// Returns the underlying probability threshold.
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for ProbabilityFloor {
    type Error = Error;

    fn try_from(value: f64) -> Result<Self> {
        Self::new(value)
    }
}

impl From<ProbabilityFloor> for f64 {
    fn from(floor: ProbabilityFloor) -> Self {
        floor.0
    }
}

impl Default for ProbabilityFloor {
    fn default() -> Self {
        Self(DEFAULT_MIN_PROBABILITY)
    }
}

/// `[review].auto_merge`: how the daemon merges a project's passing pull requests, or `Off` to leave merging to the
/// maintainer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoMergeMode {
    #[default]
    Off,
    Merge,
    Squash,
    Rebase,
}

impl AutoMergeMode {
    /// Returns the method the daemon merges with, or `None` when the daemon does not merge this project.
    #[must_use]
    pub const fn merge_method(self) -> Option<MergeMethod> {
        match self {
            Self::Off => None,
            Self::Merge => Some(MergeMethod::Merge),
            Self::Squash => Some(MergeMethod::Squash),
            Self::Rebase => Some(MergeMethod::Rebase),
        }
    }
}

/// How the daemon merges a pull request into the default branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    /// Returns the method's name as the manifest spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }
}

/// Code forge backend configured for a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForgeKind {
    #[default]
    GitHub,
    GitLab,
}

impl ForgeKind {
    /// Returns the canonical lowercase forge kind string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
        }
    }

    /// Parses a stored forge kind string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "github" => Some(Self::GitHub),
            "gitlab" => Some(Self::GitLab),
            _ => None,
        }
    }

    /// Returns the repository path of the CI file that runs Egregore on this forge.
    #[must_use]
    pub const fn ci_entry_point(self) -> &'static str {
        match self {
            Self::GitHub => ".github/workflows/egregore.yml",
            Self::GitLab => ".gitlab-ci.yml",
        }
    }
}

/// Code forge configuration from `[forge]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ForgeConfig {
    pub kind: ForgeKind,
    pub host: Option<String>,
}

impl ForgeConfig {
    /// Returns the GitLab v4 REST API base URL (`https://gitlab.com/api/v4` when `host` is unset).
    #[must_use]
    pub fn effective_gitlab_api_base(&self) -> String {
        match &self.host {
            None => "https://gitlab.com/api/v4".to_owned(),
            Some(host) => {
                let trimmed = host.trim_end_matches('/');
                if trimmed.ends_with("/api/v4") { trimmed.to_owned() } else { format!("{trimmed}/api/v4") }
            }
        }
    }
}

/// Issue tracker backend configured for a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackerKind {
    #[default]
    GitHub,
    GitLab,
    Linear,
}

impl TrackerKind {
    /// Returns the canonical lowercase tracker kind string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Linear => "linear",
        }
    }

    /// Returns whether the tracker can hold an issue at `stage`. GitHub's statuses hold no ready stage, and only GitHub
    /// has a review status.
    #[must_use]
    pub const fn holds(self, stage: Stage) -> bool {
        match self {
            Self::GitHub => !matches!(stage, Stage::Ready),
            Self::GitLab | Self::Linear => !matches!(stage, Stage::InReview),
        }
    }

    /// Returns whether the daemon triages the tracker's offered issues itself when it picks them up, which it must where
    /// no ready stage exists between triage and claim.
    #[must_use]
    pub const fn triages_at_pickup(self) -> bool {
        !self.holds(Stage::Ready)
    }

    /// Returns the stage at which the daemon picks an issue up: `Triage` where it triages at pickup, `Ready` elsewhere.
    #[must_use]
    pub const fn pickup_stage(self) -> Stage {
        if self.triages_at_pickup() { Stage::Triage } else { Stage::Ready }
    }

    /// Parses a tracker kind string (`github`, `gitlab`, `linear`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "github" => Some(Self::GitHub),
            "gitlab" => Some(Self::GitLab),
            "linear" => Some(Self::Linear),
            _ => None,
        }
    }
}

/// Linear workflow states that carry an issue from triage to completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinearStates {
    /// Holds issues offered for readiness triage.
    pub triage: String,
    /// Holds issues that passed triage and wait for an agent.
    pub ready: String,
    /// Holds issues an agent has claimed.
    pub claimed: String,
    /// Holds issues that failed triage.
    pub not_ready: String,
    /// Holds issues that are completed or closed.
    pub closed: String,
}

impl Default for LinearStates {
    fn default() -> Self {
        Self {
            triage: DEFAULT_LINEAR_TRIAGE_STATE.to_owned(),
            ready: DEFAULT_LINEAR_READY_STATE.to_owned(),
            claimed: DEFAULT_LINEAR_CLAIMED_STATE.to_owned(),
            not_ready: DEFAULT_LINEAR_NOT_READY_STATE.to_owned(),
            closed: DEFAULT_LINEAR_CLOSED_STATE.to_owned(),
        }
    }
}

/// Explains why a Linear tracker without `[tracker] maintainer` is refused.
pub const MISSING_LINEAR_MAINTAINER: &str = "tracker.maintainer is required when tracker.kind = \"linear\": set it to \
                                             the maintainer's Linear email or name, since only the maintainer's moves \
                                             to ready stand";

/// Issue tracker configuration from `[tracker]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackerConfig {
    pub kind: TrackerKind,
    pub team_key: Option<String>,
    /// Maintainer account name, email, or login on trackers where `repo.owner` does not identify the maintainer
    /// (such as Linear workspaces or GitLab groups). Required on Linear; defaults to `repo.owner` elsewhere.
    pub maintainer: Option<String>,
    pub states: LinearStates,
}

impl TrackerConfig {
    /// Returns the configured maintainer identifier, falling back to `repo.owner`.
    ///
    /// Linear projects must set `maintainer`: the daemon refuses to run them otherwise (see [`Self::missing_required_maintainer`]).
    #[must_use]
    pub fn effective_maintainer<'a>(&'a self, repo: &'a RepoId) -> &'a str {
        self.maintainer.as_deref().unwrap_or(&repo.owner)
    }

    /// Returns whether this is a Linear tracker without `maintainer`, which the daemon refuses to run, since only the
    /// maintainer's moves to ready stand.
    #[must_use]
    pub fn missing_required_maintainer(&self) -> bool {
        self.kind == TrackerKind::Linear && self.maintainer.is_none()
    }
}

/// Model classifier backend configured for issue and review triage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClassifierBackendKind {
    #[default]
    Jev,
    Harness,
    /// Runs only decision models declared on the machine, so the project's code never reaches Jev.
    Local,
    None,
}

impl ClassifierBackendKind {
    /// Returns the secret names the triage workflows need for this backend.
    #[must_use]
    pub const fn required_triage_secrets(self) -> &'static [&'static str] {
        match self {
            Self::Jev => &["TYPESAFE_API_KEY"],
            Self::Harness | Self::Local | Self::None => &[],
        }
    }
}

/// Classifier evaluation configuration from `[classifier]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifierConfig {
    pub backend: ClassifierBackendKind,
    pub model: String,
    pub command: Option<Vec<String>>,
    pub samples: NonZeroUsize,
    /// Records whether the manifest named `backend`, since a manifest that does not lets the machine's default decide.
    pub(crate) explicit_backend: bool,
}

impl Default for ClassifierConfig {
    fn default() -> Self {
        Self {
            backend: ClassifierBackendKind::Jev,
            model: DEFAULT_JEV_MODEL.to_owned(),
            command: None,
            samples: NonZeroUsize::MIN.saturating_add(DEFAULT_HARNESS_SAMPLES - 1),
            explicit_backend: false,
        }
    }
}

impl ClassifierConfig {
    /// Returns this configuration switched to Jev, keeping the manifest's model only when it already names a Jev model.
    pub(crate) fn as_jev(&self) -> Self {
        let model =
            if self.backend == ClassifierBackendKind::Jev { self.model.clone() } else { DEFAULT_JEV_MODEL.to_owned() };
        Self { backend: ClassifierBackendKind::Jev, model, ..self.clone() }
    }

    /// Returns the configured CLI command for [`ClassifierBackendKind::Harness`], defaulting to `["claude", "-p"]`.
    #[must_use]
    pub fn effective_harness_command(&self) -> Vec<String> {
        self.command.clone().unwrap_or_else(|| vec!["claude".to_owned(), "-p".to_owned()])
    }
}

/// Review triage configuration from `[review]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewConfig {
    /// Caps the code lines a change may add or remove before review triage holds it. `None`, from
    /// `max_diff_lines = 0`, turns the size hold off.
    pub max_diff_lines: Option<NonZeroUsize>,
    /// Path patterns, in `.agents/guardrails` syntax, whose lines `max_diff_lines` does not count. They apply only
    /// while there is a limit.
    pub size_exclude: Vec<String>,
    pub min_probability: ProbabilityFloor,
    pub auto_merge: AutoMergeMode,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            max_diff_lines: NonZeroUsize::new(DEFAULT_MAX_DIFF_LINES),
            size_exclude: default_size_exclude(),
            min_probability: ProbabilityFloor::default(),
            auto_merge: AutoMergeMode::Off,
        }
    }
}

/// Decision-model lint configuration from `[lint]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LintConfig {
    pub min_probability: ProbabilityFloor,
    pub fallback: LintFallback,
}

/// Model that judges a project's lints when its own decision model cannot be built or fails a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LintFallback {
    /// Leaves the lints unable to run.
    #[default]
    None,
    /// Falls back to the machine's `[decision].default` local model, when the machine names one.
    Local,
}

/// Worktree configuration from `[worktree]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorktreeConfig {
    pub shared_target_dir: bool,
}

impl Default for WorktreeConfig {
    fn default() -> Self {
        Self { shared_target_dir: true }
    }
}

/// Triage workflow configuration from `[triage]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageConfig {
    /// Names the GitHub Actions environment whose secrets the triage jobs read.
    pub environment: String,
    /// What a failing issue verdict does to the issue.
    pub on_fail: TriageOnFail,
}

impl Default for TriageConfig {
    fn default() -> Self {
        Self { environment: DEFAULT_TRIAGE_ENVIRONMENT.to_owned(), on_fail: TriageOnFail::default() }
    }
}

/// What issue triage does to an issue it fails, from `[triage] on_fail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageOnFail {
    /// Moves the issue back to the maintainer and comments the reasons.
    #[default]
    MoveAndComment,
    /// Moves the issue back to the maintainer and writes the reasons to the daemon log alone.
    Move,
    /// Comments the reasons and leaves the issue's status where it is.
    Comment,
    /// Changes nothing on the issue: no move, no label, no comment. The verdict reaches the maintainer through the
    /// daemon log and the command's output alone.
    #[serde(rename = "none")]
    Nothing,
}

impl TriageOnFail {
    /// Returns whether a failed issue leaves its current stage.
    #[must_use]
    pub const fn moves(self) -> bool {
        matches!(self, Self::MoveAndComment | Self::Move)
    }

    /// Returns whether a failed issue is left untouched on the tracker.
    #[must_use]
    pub const fn is_silent(self) -> bool {
        matches!(self, Self::Nothing)
    }

    /// Returns whether a failed issue gets a feedback comment.
    #[must_use]
    pub const fn comments(self) -> bool {
        matches!(self, Self::MoveAndComment | Self::Comment)
    }

    /// Returns the value as the manifest spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MoveAndComment => "move_and_comment",
            Self::Move => "move",
            Self::Comment => "comment",
            Self::Nothing => "none",
        }
    }
}

/// Spec stage configuration from `[spec]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SpecConfig {
    /// Whether a spec agent writes the pathway for each ready issue before an implementing agent starts.
    pub enabled: bool,
    /// Where the spec agent's spec lands.
    pub destination: SpecDestination,
}

/// Where `egregore spec submit` puts a spec.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SpecDestination {
    /// A collapsed Spec section at the bottom of the issue description.
    #[default]
    Issue,
    /// A Markdown file under `dir` in the project's main checkout, and nothing in the issue.
    File { dir: PathBuf },
    /// Both the file and the issue section.
    Both { dir: PathBuf },
}

impl SpecDestination {
    /// Returns the directory, relative to the main checkout, that holds the spec files, if the destination has one.
    #[must_use]
    pub fn dir(&self) -> Option<&Path> {
        match self {
            Self::Issue => None,
            Self::File { dir } | Self::Both { dir } => Some(dir),
        }
    }

    /// Returns whether the spec goes into the issue description.
    #[must_use]
    pub const fn writes_issue(&self) -> bool {
        !matches!(self, Self::File { .. })
    }
}

impl fmt::Display for SpecDestination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Issue => f.write_str("issue"),
            Self::File { dir } => write!(f, "file in {}", dir.display()),
            Self::Both { dir } => write!(f, "issue and file in {}", dir.display()),
        }
    }
}

/// Destination for issues filed by `egregore report`, from `[snags]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SnagTarget {
    /// Files snags in the project's own `[tracker]`, so a snag never leaves the place the project's issues live.
    #[default]
    Tracker,
    /// Keeps snags in the local ledger without filing anything.
    Ledger,
    /// Files snags in the named GitHub repository.
    GitHub(RepoId),
    /// Files snags in a Linear team, inside one of its projects when `project` names one.
    Linear { team_key: String, project: Option<String> },
}

/// Parsed and validated `.agents/egregore.toml` manifest for a repository.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectConfig {
    pub default_branch: String,
    pub verify_cmd: Vec<String>,
    pub review_rules_cmd: Option<Vec<String>>,
    pub guard_cmd: Option<Vec<String>>,
    pub forge: ForgeConfig,
    pub tracker: TrackerConfig,
    pub classifier: ClassifierConfig,
    pub review: ReviewConfig,
    pub lint: LintConfig,
    pub worktree: WorktreeConfig,
    pub triage: TriageConfig,
    pub snags: SnagTarget,
    pub spec: SpecConfig,
    /// What each agent role receives on top of the baseline.
    pub agents: AgentsConfig,
    /// The `[pickup]` section, or `None` when the manifest has none and the daemon will not run the project.
    pub pickup: Option<PickupFilter>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProjectConfig {
    default_branch: Option<String>,
    verify_cmd: Option<Vec<String>>,
    review_rules_cmd: Option<Vec<String>>,
    guard_cmd: Option<Vec<String>>,
    forge: Option<RawForgeConfig>,
    tracker: Option<RawTrackerConfig>,
    classifier: Option<RawClassifierConfig>,
    review: Option<RawReviewConfig>,
    lint: Option<RawLintConfig>,
    worktree: Option<RawWorktreeConfig>,
    triage: Option<RawTriageConfig>,
    snags: Option<RawSnagsConfig>,
    spec: Option<RawSpecConfig>,
    #[serde(default)]
    agents: AgentsConfig,
    pickup: Option<RawPickupConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawForgeConfig {
    kind: Option<ForgeKind>,
    host: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTrackerConfig {
    kind: Option<TrackerKind>,
    team_key: Option<String>,
    triage_state: Option<String>,
    ready_state: Option<String>,
    claimed_state: Option<String>,
    not_ready_state: Option<String>,
    closed_state: Option<String>,
    states: Option<RawLinearStates>,
    /// Read only so that the removed key fails naming `[pickup] project`, its replacement.
    project: Option<toml::Value>,
    /// Read only so that the removed key fails naming `[pickup] assignee`, its replacement.
    assignee: Option<toml::Value>,
    maintainer: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLinearStates {
    triage: Option<String>,
    ready: Option<String>,
    claimed: Option<String>,
    not_ready: Option<String>,
    closed: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawClassifierConfig {
    backend: Option<ClassifierBackendKind>,
    model: Option<String>,
    command: Option<Vec<String>>,
    samples: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReviewConfig {
    /// Wider than `usize` so a negative or oversized value reaches `parse_max_diff_lines`, which names the key.
    max_diff_lines: Option<i128>,
    size_exclude: Option<Vec<String>>,
    min_probability: Option<f64>,
    auto_merge: Option<AutoMergeMode>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLintConfig {
    min_probability: Option<f64>,
    fallback: Option<LintFallback>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorktreeConfig {
    shared_target_dir: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTriageConfig {
    environment: Option<String>,
    on_fail: Option<TriageOnFail>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSnagsConfig {
    target: Option<RawSnagTargetKind>,
    repo: Option<String>,
    team_key: Option<String>,
    project: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSpecConfig {
    enabled: Option<bool>,
    destination: Option<String>,
    dir: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawSnagTargetKind {
    Tracker,
    Ledger,
    GitHub,
    Linear,
}

impl ProjectConfig {
    /// Loads and validates `.agents/egregore.toml` from `repo_path`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if the file cannot be read or fails validation.
    pub fn load_from_repo(repo_path: &Path) -> Result<Self> {
        let path = repo_path.join(".agents").join("egregore.toml");
        let raw = fs::read_to_string(&path)
            .map_err(|err| Error::Config(format!("failed to read {}: {err}", path.display())))?;
        Self::parse(&raw)
    }

    /// Loads `.agents/egregore.toml` from `repo_path`, or returns default configuration when the manifest is absent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if an existing manifest cannot be read or fails validation.
    pub fn load_or_default(repo_path: &Path) -> Result<Self> {
        if repo_path.join(".agents").join("egregore.toml").is_file() {
            Self::load_from_repo(repo_path)
        } else {
            Self::parse("")
        }
    }

    /// Parses and validates TOML contents of `.agents/egregore.toml`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when TOML syntax or any domain constraint fails.
    pub fn parse(toml_str: &str) -> Result<Self> {
        let raw: RawProjectConfig =
            toml::from_str(toml_str).map_err(|err| Error::Config(format!("invalid egregore.toml: {err}")))?;

        let default_branch = raw.default_branch.unwrap_or_else(|| DEFAULT_BRANCH.to_owned());
        if default_branch.trim().is_empty() {
            return Err(Error::Config("default_branch must not be empty".to_owned()));
        }

        let verify_cmd = raw.verify_cmd.unwrap_or_default();
        validate_optional_cmd("review_rules_cmd", raw.review_rules_cmd.as_deref())?;
        validate_optional_cmd("guard_cmd", raw.guard_cmd.as_deref())?;

        let forge = parse_forge(raw.forge)?;
        let tracker = parse_tracker(raw.tracker)?;
        let classifier = parse_classifier(raw.classifier)?;
        let review = parse_review(raw.review)?;
        let lint = parse_lint(raw.lint)?;
        let worktree = match raw.worktree {
            Some(w) => WorktreeConfig { shared_target_dir: w.shared_target_dir.unwrap_or(true) },
            None => WorktreeConfig::default(),
        };
        let triage = parse_triage(raw.triage)?;
        let snags = parse_snags(raw.snags)?;
        let spec = parse_spec(raw.spec)?;
        let pickup = raw.pickup.map(|p| PickupFilter::parse(p, tracker.kind)).transpose()?;

        Ok(Self {
            default_branch,
            verify_cmd,
            review_rules_cmd: raw.review_rules_cmd,
            guard_cmd: raw.guard_cmd,
            forge,
            tracker,
            classifier,
            review,
            lint,
            worktree,
            triage,
            snags,
            spec,
            agents: raw.agents,
            pickup,
        })
    }

    /// Returns the `[pickup]` filter, or the default (the credentials' user, the maintainer, or nobody) when the
    /// manifest has none, so commands other than `run` still leave other people's issues alone.
    #[must_use]
    pub fn pickup_filter(&self) -> PickupFilter {
        self.pickup.clone().unwrap_or_default()
    }
}

fn parse_spec(raw: Option<RawSpecConfig>) -> Result<SpecConfig> {
    let Some(raw) = raw else {
        return Ok(SpecConfig::default());
    };
    let enabled = raw.enabled.unwrap_or(false);
    let destination = match raw.destination.as_deref().unwrap_or("issue") {
        "issue" => SpecDestination::Issue,
        "file" => SpecDestination::File { dir: spec_dir(raw.dir.as_deref(), "file")? },
        "both" => SpecDestination::Both { dir: spec_dir(raw.dir.as_deref(), "both")? },
        other => {
            return Err(Error::Config(format!(
                "spec.destination must be \"issue\", \"file\", or \"both\", got \"{other}\""
            )));
        }
    };
    Ok(SpecConfig { enabled, destination })
}

/// Checks that `dir` stays inside the main checkout, so a spec file never lands outside the project.
fn spec_dir(dir: Option<&str>, destination: &str) -> Result<PathBuf> {
    let dir = dir
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .ok_or_else(|| Error::Config(format!("spec.dir is required when spec.destination is \"{destination}\"")))?;
    let path = PathBuf::from(dir);
    if path.is_absolute() || path.components().any(|part| matches!(part, Component::ParentDir)) {
        return Err(Error::Config(format!(
            "spec.dir must be relative to the main checkout and stay inside it, got \"{dir}\""
        )));
    }
    Ok(path)
}

fn parse_forge(raw: Option<RawForgeConfig>) -> Result<ForgeConfig> {
    let Some(f) = raw else {
        return Ok(ForgeConfig::default());
    };
    let host = match f.host {
        Some(h) if h.trim().is_empty() => {
            return Err(Error::Config("forge.host must not be empty".to_owned()));
        }
        Some(h) => Some(h.trim().to_owned()),
        None => None,
    };
    Ok(ForgeConfig { kind: f.kind.unwrap_or(ForgeKind::GitHub), host })
}

fn parse_tracker(raw: Option<RawTrackerConfig>) -> Result<TrackerConfig> {
    let Some(t) = raw else {
        return Ok(TrackerConfig::default());
    };
    let kind = t.kind.unwrap_or(TrackerKind::GitHub);
    let team_key = t.team_key.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    if kind == TrackerKind::Linear && team_key.is_none() {
        return Err(Error::Config("tracker.team_key is required when tracker.kind = \"linear\"".to_owned()));
    }
    if t.project.is_some() {
        return Err(Error::Config(
            "tracker.project was removed: set [pickup] project instead, or on GitLab [pickup] labels or raw".to_owned(),
        ));
    }
    if t.assignee.is_some() {
        return Err(Error::Config(
            "tracker.assignee was removed: set [pickup] assignee (\"@daemon\", \"@none\", or a user) instead"
                .to_owned(),
        ));
    }
    let maintainer = trimmed_name(t.maintainer, "tracker.maintainer")?;
    let nested = t.states.unwrap_or_default();
    let states = LinearStates {
        triage: merge_linear_state(t.triage_state, nested.triage, DEFAULT_LINEAR_TRIAGE_STATE, "triage")?,
        ready: merge_linear_state(t.ready_state, nested.ready, DEFAULT_LINEAR_READY_STATE, "ready")?,
        claimed: merge_linear_state(t.claimed_state, nested.claimed, DEFAULT_LINEAR_CLAIMED_STATE, "claimed")?,
        not_ready: merge_linear_state(
            t.not_ready_state,
            nested.not_ready,
            DEFAULT_LINEAR_NOT_READY_STATE,
            "not_ready",
        )?,
        closed: merge_linear_state(t.closed_state, nested.closed, DEFAULT_LINEAR_CLOSED_STATE, "closed")?,
    };
    let names = [&states.triage, &states.ready, &states.claimed, &states.not_ready, &states.closed];
    // Each state marks a different step, so two steps sharing a state would let an issue skip one.
    if names.iter().enumerate().any(|(i, name)| names.iter().skip(i + 1).any(|other| other == name)) {
        return Err(Error::Config(
            "tracker Linear states (triage, ready, claimed, not_ready, closed) must all differ".to_owned(),
        ));
    }

    Ok(TrackerConfig { kind, team_key, maintainer, states })
}

fn merge_linear_state(flat: Option<String>, nested: Option<String>, default: &str, name: &str) -> Result<String> {
    match (flat, nested) {
        (Some(_), Some(_)) => {
            Err(Error::Config(format!("set either tracker.{name}_state or tracker.states.{name}, not both")))
        }
        (Some(v), None) => non_empty_or(Some(v), default, &format!("tracker.{name}_state")),
        (None, Some(v)) => non_empty_or(Some(v), default, &format!("tracker.states.{name}")),
        (None, None) => Ok(default.to_owned()),
    }
}

fn parse_classifier(raw: Option<RawClassifierConfig>) -> Result<ClassifierConfig> {
    let Some(c) = raw else {
        return Ok(ClassifierConfig::default());
    };
    let explicit_backend = c.backend.is_some();
    let backend = c.backend.unwrap_or(ClassifierBackendKind::Jev);
    validate_optional_cmd("classifier.command", c.command.as_deref())?;
    let model = match c.model {
        Some(m) if m.trim().is_empty() => {
            return Err(Error::Config("classifier.model must not be empty".to_owned()));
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
        .ok_or_else(|| Error::Config("classifier.samples must be greater than zero".to_owned()))?;

    Ok(ClassifierConfig { backend, model, command: c.command, samples, explicit_backend })
}

fn parse_review(raw: Option<RawReviewConfig>) -> Result<ReviewConfig> {
    let Some(r) = raw else {
        return Ok(ReviewConfig::default());
    };
    let max_diff_lines = parse_max_diff_lines(r.max_diff_lines)?;
    let min_probability = match r.min_probability {
        Some(v) => ProbabilityFloor::new(v)?,
        None => ProbabilityFloor::default(),
    };
    Ok(ReviewConfig {
        max_diff_lines,
        size_exclude: r.size_exclude.unwrap_or_else(default_size_exclude),
        min_probability,
        auto_merge: r.auto_merge.unwrap_or(AutoMergeMode::Off),
    })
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

fn default_size_exclude() -> Vec<String> {
    DEFAULT_SIZE_EXCLUDE.map(str::to_owned).to_vec()
}

fn parse_lint(raw: Option<RawLintConfig>) -> Result<LintConfig> {
    let Some(l) = raw else {
        return Ok(LintConfig::default());
    };
    let min_probability = match l.min_probability {
        Some(value) => ProbabilityFloor::new(value)?,
        None => ProbabilityFloor::default(),
    };
    Ok(LintConfig { min_probability, fallback: l.fallback.unwrap_or_default() })
}

fn parse_triage(raw: Option<RawTriageConfig>) -> Result<TriageConfig> {
    let Some(raw) = raw else {
        return Ok(TriageConfig::default());
    };
    let on_fail = raw.on_fail.unwrap_or_default();
    let Some(environment) = raw.environment else {
        return Ok(TriageConfig { on_fail, ..TriageConfig::default() });
    };
    // Sync writes the name into a double-quoted YAML string, so quotes, backslashes and newlines must not pass.
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.');
    if environment.trim().is_empty() || environment.trim() != environment || !environment.chars().all(plain) {
        return Err(Error::Config(
            "triage.environment must be trimmed, non-empty, and use only letters, digits, spaces, '_', '-' or '.'"
                .to_owned(),
        ));
    }
    Ok(TriageConfig { environment, on_fail })
}

fn parse_snags(raw: Option<RawSnagsConfig>) -> Result<SnagTarget> {
    let Some(RawSnagsConfig { target, repo, team_key, project }) = raw else {
        return Ok(SnagTarget::default());
    };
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
fn trimmed_name(value: Option<String>, field: &str) -> Result<Option<String>> {
    match value {
        Some(raw) if raw.trim().is_empty() => Err(Error::Config(format!("{field} must not be empty"))),
        Some(raw) => Ok(Some(raw.trim().to_owned())),
        None => Ok(None),
    }
}

fn non_empty_or(value: Option<String>, default: &str, field: &str) -> Result<String> {
    match value {
        Some(v) if v.trim().is_empty() => Err(Error::Config(format!("{field} must not be empty"))),
        Some(v) => Ok(v),
        None => Ok(default.to_owned()),
    }
}

fn validate_optional_cmd(field: &str, cmd: Option<&[String]>) -> Result<()> {
    if let Some(parts) = cmd
        && (parts.is_empty() || parts.iter().any(|part| part.trim().is_empty()))
    {
        return Err(Error::Config(format!("{field} must be a non-empty command array")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::path::PathBuf;

    use super::{
        AutoMergeMode, ClassifierBackendKind, DEFAULT_SIZE_EXCLUDE, ForgeKind, LintFallback, MergeMethod,
        ProbabilityFloor, ProjectConfig, SnagTarget, SpecConfig, SpecDestination, TrackerKind,
    };
    use crate::error::Error;
    use crate::pickup::PickupFilter;
    use crate::ports::{RepoId, Stage};

    #[test]
    fn github_holds_a_review_stage_but_no_ready_stage_so_it_triages_at_pickup() {
        assert!(TrackerKind::GitHub.holds(Stage::InReview));
        assert!(!TrackerKind::GitHub.holds(Stage::Ready));
        assert_eq!(TrackerKind::GitHub.pickup_stage(), Stage::Triage);
        for tracker in [TrackerKind::GitLab, TrackerKind::Linear] {
            assert!(!tracker.holds(Stage::InReview));
            assert_eq!(tracker.pickup_stage(), Stage::Ready);
        }
    }

    #[test]
    fn parses_gitlab_forge_and_tracker_configuration() {
        let toml = r#"
[forge]
kind = "gitlab"
host = "https://gitlab.example.com/"

[tracker]
kind = "gitlab"
"#;
        let config = ProjectConfig::parse(toml).expect("valid gitlab config");
        assert_eq!(config.forge.kind, ForgeKind::GitLab);
        assert_eq!(config.forge.effective_gitlab_api_base(), "https://gitlab.example.com/api/v4");
        assert_eq!(config.tracker.kind, TrackerKind::GitLab);
        assert!(ProjectConfig::parse("[forge]\nhost = \"  \"").is_err());
    }

    #[test]
    fn parses_linear_and_harness_configuration() {
        let toml = r#"
default_branch = "master"
verify_cmd = ["cargo", "xtask"]
review_rules_cmd = ["cargo", "xtask", "review-rules"]

[tracker]
kind = "linear"
team_key = "ENG"
triage_state = "Triage"
ready_state = "Ready for Agent"

[classifier]
backend = "harness"
model = "claude-sonnet"
command = ["claude", "-p", "--output-format", "json"]
samples = 5

[review]
max_diff_lines = 400
min_probability = 0.85
auto_merge = "squash"

[worktree]
shared_target_dir = false
"#;

        let config = ProjectConfig::parse(toml).expect("valid config parses");
        assert_eq!(config.default_branch, "master");
        assert_eq!(config.tracker.kind, TrackerKind::Linear);
        assert_eq!(config.tracker.team_key.as_deref(), Some("ENG"));
        assert_eq!(config.tracker.states.triage, "Triage");
        assert_eq!(config.tracker.states.ready, "Ready for Agent");
        assert_eq!(config.tracker.states.claimed, "In Progress");
        assert_eq!(config.classifier.backend, ClassifierBackendKind::Harness);
        assert_eq!(config.classifier.samples.get(), 5);
        assert_eq!(config.review.max_diff_lines, NonZeroUsize::new(400));
        assert_eq!(config.review.min_probability.get(), 0.85);
        assert_eq!(config.review.auto_merge, AutoMergeMode::Squash);
        assert!(!config.worktree.shared_target_dir);
    }

    #[test]
    fn defaults_populate_github_and_jev() {
        let config = ProjectConfig::parse("").expect("empty config uses defaults");
        assert_eq!(config.default_branch, "main");
        assert_eq!(config.tracker.kind, TrackerKind::GitHub);
        assert_eq!(config.classifier.backend, ClassifierBackendKind::Jev);
        assert_eq!(config.classifier.model, "jev-1.14.0");
        assert_eq!(config.review.max_diff_lines, NonZeroUsize::new(500));
        assert_eq!(config.review.min_probability.get(), 0.8);
        assert_eq!(config.review.auto_merge, AutoMergeMode::Off);
        assert!(config.worktree.shared_target_dir);
    }

    #[test]
    fn zero_max_diff_lines_turns_the_size_limit_off() {
        let config = ProjectConfig::parse("[review]\nmax_diff_lines = 0").expect("zero loads");

        assert_eq!(config.review.max_diff_lines, None);
    }

    #[test]
    fn review_table_without_max_diff_lines_keeps_the_default_limit() {
        let config = ProjectConfig::parse("[review]\nmin_probability = 0.9").expect("no max_diff_lines");

        assert_eq!(config.review.max_diff_lines, NonZeroUsize::new(500));
    }

    #[test]
    fn max_diff_lines_outside_usize_fails_naming_the_key() {
        for value in ["-1", "99999999999999999999"] {
            let err = ProjectConfig::parse(&format!("[review]\nmax_diff_lines = {value}")).expect_err(value);

            assert!(err.to_string().contains("review.max_diff_lines"), "{value}: {err}");
        }
    }

    #[test]
    fn size_exclude_defaults_to_tests_and_docs_and_a_listed_value_replaces_it() {
        let silent = ProjectConfig::parse("[review]\nmax_diff_lines = 1500").expect("no size_exclude");
        let custom = ProjectConfig::parse("[review]\nsize_exclude = [\"vendor/\"]").expect("custom size_exclude");
        let empty = ProjectConfig::parse("[review]\nsize_exclude = []").expect("empty size_exclude");

        assert_eq!(silent.review.size_exclude, DEFAULT_SIZE_EXCLUDE);
        assert_eq!(ProjectConfig::parse("").expect("empty manifest").review.size_exclude, DEFAULT_SIZE_EXCLUDE);
        assert_eq!(custom.review.size_exclude, ["vendor/"]);
        assert!(empty.review.size_exclude.is_empty());
    }

    #[test]
    fn auto_merge_off_merges_nothing_and_each_other_mode_merges_by_its_own_method() {
        let methods = [AutoMergeMode::Off, AutoMergeMode::Merge, AutoMergeMode::Squash, AutoMergeMode::Rebase]
            .map(|mode| mode.merge_method().map(MergeMethod::as_str));

        assert_eq!(methods, [None, Some("merge"), Some("squash"), Some("rebase")]);
    }

    #[test]
    fn classifier_records_whether_the_manifest_named_a_backend() {
        let named = ProjectConfig::parse("[classifier]\nbackend = \"jev\"").expect("named backend");
        let model_only = ProjectConfig::parse("[classifier]\nmodel = \"jev-2.0.0\"").expect("model only");
        let silent = ProjectConfig::parse("").expect("empty manifest");

        assert!(named.classifier.explicit_backend);
        assert!(!model_only.classifier.explicit_backend);
        assert!(!silent.classifier.explicit_backend);
    }

    #[test]
    fn rejects_invalid_probabilities_missing_linear_team_and_zero_bounds() {
        assert!(ProbabilityFloor::new(0.0).is_err());
        assert!(ProbabilityFloor::new(1.01).is_err());
        assert!(ProbabilityFloor::new(f64::NAN).is_err());
        assert!(ProbabilityFloor::new(1.0).is_ok());

        assert!(ProjectConfig::parse("default_branch = \"  \"").is_err());
        assert!(ProjectConfig::parse("[tracker]\nkind = \"linear\"").is_err());
        assert!(ProjectConfig::parse("[classifier]\nsamples = 0").is_err());
        assert!(ProjectConfig::parse("[review]\nmin_probability = 0.0").is_err());
        assert!(ProjectConfig::parse("review_rules_cmd = []").is_err());
    }

    #[test]
    fn lint_floor_defaults_to_review_default_and_reads_its_own_table() {
        let silent = ProjectConfig::parse("[review]\nmin_probability = 0.6").expect("review only");
        let named = ProjectConfig::parse("[lint]\nmin_probability = 0.95").expect("lint table");

        assert_eq!(silent.lint.min_probability.get(), 0.8);
        assert_eq!(named.lint.min_probability.get(), 0.95);
    }

    #[test]
    fn lint_floor_is_validated_like_the_review_floor() {
        assert!(ProjectConfig::parse("[lint]\nmin_probability = 0.0").is_err());
        assert!(ProjectConfig::parse("[lint]\nmin_probability = 1.5").is_err());
        assert!(ProjectConfig::parse("[lint]\nmin_probability = 1.0").is_ok());
        assert!(ProjectConfig::parse("[lint]\nfloor = 0.9").is_err());
    }

    #[test]
    fn lint_fallback_defaults_to_none_and_reads_local() {
        let silent = ProjectConfig::parse("[lint]\nmin_probability = 0.9").expect("lint table");
        let local = ProjectConfig::parse("[lint]\nfallback = \"local\"").expect("local fallback");

        assert_eq!(ProjectConfig::parse("").expect("empty").lint.fallback, LintFallback::None);
        assert_eq!(silent.lint.fallback, LintFallback::None);
        assert_eq!(local.lint.fallback, LintFallback::Local);
        assert_eq!(local.lint.min_probability.get(), 0.8);
    }

    #[test]
    fn unknown_lint_fallback_is_a_config_error() {
        let result = ProjectConfig::parse("[lint]\nfallback = \"jev\"");

        let Err(Error::Config(message)) = result else { panic!("expected a config error, got {result:?}") };
        assert!(message.contains("unknown variant `jev`"), "{message}");
    }

    #[test]
    fn triage_environment_defaults_to_triage_and_accepts_a_named_environment() {
        assert_eq!(ProjectConfig::parse("").expect("empty manifest").triage.environment, "Triage");
        let named = ProjectConfig::parse("[triage]\nenvironment = \"Classifier Keys\"").expect("named environment");
        assert_eq!(named.triage.environment, "Classifier Keys");
    }

    #[test]
    fn a_failing_issue_verdict_moves_and_comments_unless_the_manifest_says_otherwise() {
        use super::TriageOnFail;
        let on_fail = |manifest: &str| ProjectConfig::parse(manifest).expect("manifest").triage.on_fail;

        assert_eq!(on_fail(""), TriageOnFail::MoveAndComment);
        assert_eq!(on_fail("[triage]\nenvironment = \"Keys\""), TriageOnFail::MoveAndComment);
        assert_eq!(on_fail("[triage]\non_fail = \"move_and_comment\""), TriageOnFail::MoveAndComment);
        assert_eq!(on_fail("[triage]\non_fail = \"move\""), TriageOnFail::Move);
        assert_eq!(on_fail("[triage]\non_fail = \"comment\""), TriageOnFail::Comment);
        assert_eq!(on_fail("[triage]\non_fail = \"none\""), TriageOnFail::Nothing);
    }

    #[test]
    fn an_unknown_on_fail_value_is_refused_naming_the_accepted_ones() {
        let err = ProjectConfig::parse("[triage]\non_fail = \"send_back\"").expect_err("unknown value");

        let message = err.to_string();
        assert!(["move_and_comment", "comment", "none"].iter().all(|name| message.contains(name)), "{message}");
    }

    #[test]
    fn triage_environment_rejects_empty_names_and_yaml_syntax() {
        assert!(ProjectConfig::parse("[triage]\nenvironment = \" \"").is_err());
        assert!(ProjectConfig::parse("[triage]\nenvironment = \"Triage\\n  injected: true\"").is_err());
        assert!(ProjectConfig::parse("[triage]\nenvironment = \"a: b\"").is_err());
    }

    #[test]
    fn the_spec_stage_stays_off_unless_the_manifest_enables_it() {
        assert_eq!(ProjectConfig::parse("").expect("no table").spec, SpecConfig::default());
        assert_eq!(ProjectConfig::parse("[spec]").expect("empty table").spec, SpecConfig::default());
        let enabled = ProjectConfig::parse("[spec]\nenabled = true").expect("enabled").spec;
        assert_eq!(enabled, SpecConfig { enabled: true, destination: SpecDestination::Issue });
        assert!(ProjectConfig::parse("[spec]\nmodel = \"opus\"").is_err(), "[spec] carries no model settings");
    }

    #[test]
    fn the_spec_destination_names_where_the_spec_goes_and_the_files_dir_for_file_and_both() {
        let spec = |toml: &str| ProjectConfig::parse(&format!("[spec]\nenabled = true\n{toml}")).map(|c| c.spec);
        let dir = PathBuf::from("docs/specs");

        let file = spec("destination = \"file\"\ndir = \"docs/specs\"").expect("file");
        let both = spec("destination = \"both\"\ndir = \"docs/specs\"").expect("both");
        let issue = spec("destination = \"issue\"").expect("issue");

        assert_eq!(file.destination, SpecDestination::File { dir: dir.clone() });
        assert_eq!(both.destination, SpecDestination::Both { dir });
        assert_eq!(issue.destination, SpecDestination::Issue);
        assert!(
            !file.destination.writes_issue() && both.destination.writes_issue() && issue.destination.writes_issue()
        );
    }

    #[test]
    fn a_bad_spec_destination_is_a_config_error() {
        let bad = |toml: &str| ProjectConfig::parse(&format!("[spec]\n{toml}")).expect_err(toml).to_string();

        assert!(bad("destination = \"wiki\"").contains("must be \"issue\", \"file\", or \"both\""));
        for destination in ["file", "both"] {
            let head = format!("destination = \"{destination}\"\n");
            assert!(bad(&head).contains("spec.dir is required"), "missing dir");
            assert!(bad(&format!("{head}dir = \"  \"")).contains("spec.dir is required"), "blank dir");
            assert!(bad(&format!("{head}dir = \"/etc\"")).contains("relative to the main checkout"), "absolute dir");
            assert!(bad(&format!("{head}dir = \"../elsewhere\"")).contains("stay inside it"), "escaping dir");
        }
    }

    #[test]
    fn snags_go_to_the_project_tracker_unless_the_manifest_says_otherwise() {
        assert_eq!(ProjectConfig::parse("").expect("empty manifest").snags, SnagTarget::Tracker);
        assert_eq!(ProjectConfig::parse("[snags]\ntarget = \"ledger\"").expect("ledger").snags, SnagTarget::Ledger);
        let github = ProjectConfig::parse("[snags]\ntarget = \"github\"\nrepo = \"acme/factory\"").expect("github");
        assert_eq!(github.snags, SnagTarget::GitHub(RepoId::parse("acme/factory").expect("slug")));
        let linear = ProjectConfig::parse("[snags]\ntarget = \"linear\"\nteam_key = \"OPS\"\nproject = \"Tech Debt\"")
            .expect("linear");
        assert_eq!(
            linear.snags,
            SnagTarget::Linear { team_key: "OPS".to_owned(), project: Some("Tech Debt".to_owned()) }
        );
    }

    #[test]
    fn snags_repo_must_accompany_a_github_target_and_nothing_else() {
        assert!(ProjectConfig::parse("[snags]\ntarget = \"github\"").is_err());
        assert!(ProjectConfig::parse("[snags]\ntarget = \"github\"\nrepo = \"not-a-repo\"").is_err());
        assert!(ProjectConfig::parse("[snags]\nrepo = \"acme/factory\"").is_err());
        assert!(ProjectConfig::parse("[snags]\ntarget = \"ledger\"\nrepo = \"acme/factory\"").is_err());
        assert!(ProjectConfig::parse("[snags]\ntarget = \"slack\"").is_err());
        assert!(
            ProjectConfig::parse("[snags]\ntarget = \"github\"\nrepo = \"acme/factory\"\nproject = \"Debt\"").is_err()
        );
    }

    #[test]
    fn snags_linear_target_needs_a_team_and_takes_only_linear_fields() {
        assert!(ProjectConfig::parse("[snags]\ntarget = \"linear\"").is_err());
        assert!(ProjectConfig::parse("[snags]\ntarget = \"linear\"\nteam_key = \" \"").is_err());
        assert!(ProjectConfig::parse("[snags]\ntarget = \"linear\"\nteam_key = \"OPS\"\nproject = \"\"").is_err());
        assert!(ProjectConfig::parse("[snags]\ntarget = \"linear\"\nteam_key = \"OPS\"\nproject = \"  \"").is_err());
        assert!(
            ProjectConfig::parse("[snags]\ntarget = \"linear\"\nteam_key = \"OPS\"\nrepo = \"acme/factory\"").is_err()
        );
        assert!(ProjectConfig::parse("[snags]\ntarget = \"tracker\"\nteam_key = \"OPS\"").is_err());
        let team_only = ProjectConfig::parse("[snags]\ntarget = \"linear\"\nteam_key = \"OPS\"").expect("team only");
        assert_eq!(team_only.snags, SnagTarget::Linear { team_key: "OPS".to_owned(), project: None });
        let trimmed_project =
            ProjectConfig::parse("[snags]\ntarget = \"linear\"\nteam_key = \" OPS \"\nproject = \" Tech Debt \"")
                .expect("trimmed linear snag target");
        assert_eq!(
            trimmed_project.snags,
            SnagTarget::Linear { team_key: "OPS".to_owned(), project: Some("Tech Debt".to_owned()) }
        );
    }

    #[test]
    fn load_or_default_reads_present_manifest_returns_defaults_when_absent_and_errors_when_invalid() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let root = std::env::temp_dir().join(format!("egregore-config-load-{nanos}-{}", std::process::id()));
        fs::create_dir_all(&root).expect("temp root");

        let absent = ProjectConfig::load_or_default(&root).expect("absent manifest uses defaults");
        assert_eq!(absent, ProjectConfig::parse("").expect("default config"));

        fs::create_dir_all(root.join(".agents")).expect("agents dir");
        fs::write(root.join(".agents/egregore.toml"), "default_branch = \"trunk\"\n").expect("valid manifest");
        let loaded = ProjectConfig::load_or_default(&root).expect("valid manifest loads");
        assert_eq!(loaded.default_branch, "trunk");

        fs::write(root.join(".agents/egregore.toml"), "default_branch = \"  \"\n").expect("invalid manifest");
        assert!(ProjectConfig::load_or_default(&root).is_err());

        let _cleanup = fs::remove_dir_all(&root);
    }

    #[test]
    fn linear_states_default_to_separate_triage_ready_claimed_and_not_ready_steps() {
        let states =
            ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"").expect("linear").tracker.states;
        assert_eq!(
            [states.triage.as_str(), states.ready.as_str(), states.claimed.as_str(), states.not_ready.as_str()],
            ["Queued", "Agent Queue", "In Progress", "Todo"]
        );
    }

    #[test]
    fn a_removed_tracker_project_or_assignee_fails_naming_its_pickup_replacement() {
        for kind in ["github", "linear"] {
            let tracker = format!("[tracker]\nkind = \"{kind}\"\nteam_key = \"OPS\"\n");

            let project = ProjectConfig::parse(&format!("{tracker}project = \"X\"")).expect_err("project");
            let assignee = ProjectConfig::parse(&format!("{tracker}assignee = \"viewer\"")).expect_err("assignee");

            assert!(project.to_string().contains("[pickup] project"), "{kind}: {project}");
            assert!(assignee.to_string().contains("[pickup] assignee"), "{kind}: {assignee}");
        }
    }

    #[test]
    fn a_manifest_without_pickup_parses_and_lists_by_the_default_filter() {
        let config = ProjectConfig::parse("[tracker]\nkind = \"github\"").expect("no pickup");

        assert_eq!(config.pickup, None);
        assert_eq!(config.pickup_filter(), PickupFilter::default());
    }

    #[test]
    fn a_pickup_section_is_the_filter_the_trackers_list_by() {
        let config = ProjectConfig::parse("[pickup]\nlabels = [\"agent\"]").expect("pickup");

        assert_eq!(config.pickup_filter().labels(), ["agent"]);
    }

    #[test]
    fn pickup_is_checked_against_the_tracker_kind() {
        let gitlab = "[tracker]\nkind = \"gitlab\"\n[pickup]\n";

        let err = ProjectConfig::parse(&format!("{gitlab}status = [\"Doing\"]")).expect_err("gitlab status");

        assert!(err.to_string().contains("pickup.status is not available on GitLab"), "{err}");
    }

    #[test]
    fn a_linear_tracker_without_a_maintainer_misses_its_required_maintainer() {
        let tracker = ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"").expect("linear").tracker;

        assert!(tracker.missing_required_maintainer());
    }

    #[test]
    fn a_named_linear_maintainer_or_another_tracker_kind_misses_nothing() {
        let named = "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nmaintainer = \"austin@example.com\"";
        let manifests = [named, "[tracker]\nkind = \"github\"", "[tracker]\nkind = \"gitlab\""];

        for manifest in manifests {
            let tracker = ProjectConfig::parse(manifest).expect("manifest").tracker;
            assert!(!tracker.missing_required_maintainer(), "{manifest}");
        }
    }

    #[test]
    fn linear_states_must_all_differ() {
        let shared = "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nready_state = \"In Progress\"";
        assert!(ProjectConfig::parse(shared).is_err());
        assert!(
            ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nqueue_state = \"Queued\"").is_err()
        );
        assert!(
            ProjectConfig::parse(
                "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n[tracker.states]\nclosed = \"Todo\""
            )
            .is_err()
        );
    }

    #[test]
    fn linear_states_accept_nested_table_and_reject_duplicate_flat_and_nested_keys() {
        let cfg = ProjectConfig::parse(
            "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nmaintainer = \"austin@example.com\"\n\
             [tracker.states]\ntriage = \"Inbox\"\nnot_ready = \"Backlog\"\nready = \"Ready\"\n\
             claimed = \"Working\"\nclosed = \"Completed\"\n",
        )
        .expect("nested states");
        assert_eq!(cfg.tracker.states.triage, "Inbox");
        assert_eq!(cfg.tracker.states.not_ready, "Backlog");
        assert_eq!(cfg.tracker.states.ready, "Ready");
        assert_eq!(cfg.tracker.states.claimed, "Working");
        assert_eq!(cfg.tracker.states.closed, "Completed");
        let repo = RepoId::parse("acme/app").expect("repo");
        assert_eq!(cfg.tracker.effective_maintainer(&repo), "austin@example.com");

        let conflict = ProjectConfig::parse(
            "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nready_state = \"A\"\n[tracker.states]\nready = \"B\"\n",
        );
        assert!(conflict.is_err());
    }
}
