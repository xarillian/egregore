//! Project manifest (`.agents/egregore.toml`) configuration types and parsing.

mod adversarial_review;
mod defaults;
mod parse;

pub use adversarial_review::{AdversarialReviewConfig, Reviewer, ReviewerPair};

pub use defaults::ManifestDefaults;
pub(crate) use parse::{defaults_schema, manifest_schema};
mod review_passes;
pub use review_passes::{ReviewPasses, is_slash_command};

#[cfg(test)]
mod tests;

use crate::issue_status::IssueStatus;
use crate::labels::{EgregoreLabel, LabelNames, Priority};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::{fs, io};

use schemars::JsonSchema;
use serde::Deserialize;

use crate::aeon::AeonConfig;
use crate::environment::AgentsConfig;
use crate::error::{Error, Result};
use crate::queue::QueueFilter;
use crate::stage::{FinishedIssues, Stage};
use egregore_contracts::RepoId;

/// The command a pipeline runs to judge a change.
const REVIEW_TRIAGE_COMMAND: &str = "egregore triage review";
/// The branch of a project whose manifest names none and whose checkout recorded none.
pub(super) const DEFAULT_BRANCH: &str = "main";
pub(super) const DEFAULT_MAX_DIFF_LINES: usize = 500;
/// `[spec] dir`.
pub const DEFAULT_SPEC_DIR: &str = ".agents/specs";
/// `[ci] repair_delay_minutes`.
pub const DEFAULT_CI_REPAIR_DELAY_MINUTES: u64 = 10;
/// `[ci] max_repair_attempts`.
pub const DEFAULT_MAX_CI_REPAIR_ATTEMPTS: u32 = 2;

/// `size_exclude`.
pub const DEFAULT_SIZE_EXCLUDE: [&str; 5] =
    ["**/tests/", "crates/integration/", "**/*_test.rs", "**/tests.rs", "**/*.md"];
pub(super) const DEFAULT_PASSING_CONFIDENCE: f64 = 0.8;
pub(super) const DEFAULT_HARNESS_SAMPLES: usize = 3;
pub(super) const DEFAULT_LINEAR_TRIAGE_STATE: &str = "Queued";
pub(super) const DEFAULT_LINEAR_READY_STATE: &str = "Agent Queue";
pub(super) const DEFAULT_LINEAR_CLAIMED_STATE: &str = "In Progress";
pub(super) const DEFAULT_LINEAR_NOT_READY_STATE: &str = "Todo";
pub(super) const DEFAULT_LINEAR_CLOSED_STATE: &str = "Done";
pub(super) const DEFAULT_TRIAGE_ENVIRONMENT: &str = "Triage";

use parse::default_size_exclude;

mod lint;
pub use lint::{LintConfig, LintFallback, LintResult, LintRun, LintThresholds};

mod thresholds;
pub use thresholds::{Threshold, ThresholdResult, Thresholds};

mod triage_results;
pub use triage_results::{IssueResult, IssueThresholds, ReviewResult, ReviewThresholds};

/// Names the Jev model triage asks for when the manifest names none.
pub const DEFAULT_JEV_MODEL: &str = "jev-1.14.0";

/// `[review].auto_merge`: how the daemon merges a project's passing pull requests, or `Off` to leave merging to the
/// maintainer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ForgeKind {
    #[default]
    GitHub,
    GitLab,
    Forgejo,
}

impl ForgeKind {
    pub(crate) const ALL: [Self; 3] = [Self::GitHub, Self::GitLab, Self::Forgejo];

    /// Returns the canonical lowercase forge kind string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Forgejo => "forgejo",
        }
    }

    /// Returns whether the daemon must start review triage itself, because the forge cannot trigger a workflow on CI
    /// completion or on a review.
    #[must_use]
    pub const fn dispatches_triage(self) -> bool {
        matches!(self, Self::Forgejo)
    }

    /// Returns the repository path of the CI file that runs Egregore on this forge.
    #[must_use]
    pub const fn ci_entry_point(self) -> &'static str {
        match self {
            Self::GitHub => ".github/workflows/egregore.yml",
            Self::GitLab => ".gitlab-ci.yml",
            Self::Forgejo => ".forgejo/workflows/egregore.yml",
        }
    }

    /// Returns where this forge reads a repository's pull request template.
    pub(crate) const fn pull_request_template_places(self) -> TemplatePlaces {
        match self {
            // GitHub documents these directories and no order among them.
            Self::GitHub => TemplatePlaces {
                directories: &[".github", "", "docs"],
                names: &["pull_request_template.md", "pull_request_template.txt", "pull_request_template"],
                letter_case: LetterCase::Any,
            },
            Self::GitLab => TemplatePlaces {
                directories: &[".gitlab/merge_request_templates"],
                names: &["default.md"],
                letter_case: LetterCase::Any,
            },
            // Forgejo also reads YAML forms, which have no Markdown headings.
            Self::Forgejo => TemplatePlaces {
                directories: &["", ".forgejo", ".gitea", ".github", "docs"],
                names: &["PULL_REQUEST_TEMPLATE.md", "pull_request_template.md"],
                letter_case: LetterCase::Exact,
            },
        }
    }

    /// Returns the folders, from the repository root, where this forge reads issue templates. It offers the templates of
    /// all of them.
    pub(crate) const fn issue_template_dirs(self) -> &'static [&'static str] {
        match self {
            Self::GitHub => &[".github/ISSUE_TEMPLATE"],
            Self::GitLab => &[".gitlab/issue_templates"],
            Self::Forgejo => &[
                ".forgejo/ISSUE_TEMPLATE",
                ".gitea/ISSUE_TEMPLATE",
                ".github/ISSUE_TEMPLATE",
                ".gitlab/ISSUE_TEMPLATE",
                "ISSUE_TEMPLATE",
                "docs/ISSUE_TEMPLATE",
            ],
        }
    }

    /// Returns whether the checkout at `repo_path` holds a CI file that runs review triage. On GitLab every project
    /// shares the one pipeline file, so the file must run the triage command. A job that an `include:` brings in is not
    /// seen.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the CI file exists and cannot be read.
    pub fn has_review_workflow(self, repo_path: &Path) -> Result<bool> {
        let path = repo_path.join(self.ci_entry_point());
        match fs::read_to_string(&path) {
            Ok(pipeline) => Ok(self != Self::GitLab || pipeline.contains(REVIEW_TRIAGE_COMMAND)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(Error::Config(format!("cannot read {}: {err}", path.display()))),
        }
    }
}

/// Where a forge looks for a template in a repository. An earlier directory wins, and then an earlier name.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TemplatePlaces {
    /// Paths relative to the repository root, which is the empty path.
    pub(crate) directories: &'static [&'static str],
    pub(crate) names: &'static [&'static str],
    pub(crate) letter_case: LetterCase,
}

/// How a forge compares a file's name with the names it looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LetterCase {
    Exact,
    Any,
}

impl LetterCase {
    pub(crate) fn matches(self, name: &str, file_name: &str) -> bool {
        match self {
            Self::Exact => name == file_name,
            Self::Any => name.eq_ignore_ascii_case(file_name),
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
        self.host.as_deref().map_or_else(|| "https://gitlab.com/api/v4".to_owned(), |host| api_base(host, "/api/v4"))
    }

    /// Returns the Forgejo `/api/v1` REST API base URL for `host`, appending the suffix when it is missing.
    #[must_use]
    pub fn forgejo_api_base(host: &str) -> String {
        api_base(host, "/api/v1")
    }
}

/// Returns `host` without trailing slashes, ending in `api_path` once.
fn api_base(host: &str, api_path: &str) -> String {
    let trimmed = host.trim_end_matches('/');
    if trimmed.ends_with(api_path) { trimmed.to_owned() } else { format!("{trimmed}{api_path}") }
}

/// Issue tracker backend configured for a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TrackerKind {
    #[default]
    GitHub,
    GitLab,
    Linear,
    Forgejo,
}

impl TrackerKind {
    /// Returns the canonical lowercase tracker kind string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Linear => "linear",
            Self::Forgejo => "forgejo",
        }
    }

    /// Returns whether the tracker can hold an issue at `stage`. GitHub's statuses hold no ready stage, and only GitHub
    /// has a review status. Forgejo holds its stages in the ledger, so it holds `Ready` while triaging in the queue.
    #[must_use]
    pub const fn holds(self, stage: Stage) -> bool {
        match self {
            Self::GitHub => !matches!(stage, Stage::Ready),
            Self::GitLab | Self::Linear | Self::Forgejo => !matches!(stage, Stage::InReview),
        }
    }

    /// Returns whether the daemon triages the tracker's offered issues itself when it picks them up, which it must where
    /// no triage runs in CI. Forgejo runs review triage in CI but issue triage in the daemon.
    #[must_use]
    pub const fn triages_queued_issues(self) -> bool {
        matches!(self, Self::GitHub | Self::Forgejo)
    }

    /// Returns the stages the daemon picks an issue up at. A `Ready` issue is claimed without triage, which lets the
    /// maintainer move an issue straight into work.
    #[must_use]
    pub const fn queue_stages(self) -> &'static [Stage] {
        match self {
            Self::GitHub => &[Stage::Triage],
            Self::Forgejo => &[Stage::Triage, Stage::Ready],
            Self::GitLab | Self::Linear => &[Stage::Ready],
        }
    }

    /// Returns the stage at which the daemon picks an issue up: `Triage` where it triages in the queue, `Ready` elsewhere.
    #[must_use]
    pub const fn queue_stage(self) -> Stage {
        if self.triages_queued_issues() { Stage::Triage } else { Stage::Ready }
    }

    /// Parses a tracker kind string (`github`, `gitlab`, `linear`, `forgejo`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "github" => Some(Self::GitHub),
            "gitlab" => Some(Self::GitLab),
            "linear" => Some(Self::Linear),
            "forgejo" => Some(Self::Forgejo),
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

/// Explains why a project without `[tracker] maintainer` is refused.
pub const MISSING_MAINTAINER: &str = "tracker.maintainer is required: set it to your username on the tracker, or your \
                                      email or name on Linear, so that egregore can tell your issues from other people's";

/// Issue tracker configuration from `[tracker]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackerConfig {
    pub kind: TrackerKind,
    /// Forgejo host URL. Defaults to the `[forge]` host when unset.
    pub host: Option<String>,
    pub team_key: Option<String>,
    /// Maintainer account name, email, or login on trackers where `repo.owner` does not identify the maintainer
    /// (such as Linear workspaces or GitLab groups). The daemon requires it; other commands fall back to `repo.owner`.
    pub maintainer: Option<String>,
    pub states: LinearStates,
    /// The project's own name for the GitHub status or GitLab label of an issue that is not ready.
    pub not_ready_state: Option<String>,
}

impl TrackerConfig {
    /// Returns the name of the status, label, or state that holds an issue that is not ready for an agent.
    #[must_use]
    pub fn backlog(&self) -> &str {
        let default = match self.kind {
            TrackerKind::GitHub => IssueStatus::Backlog.name(),
            TrackerKind::GitLab => EgregoreLabel::UnderSpecified.name(),
            TrackerKind::Linear => return &self.states.not_ready,
            TrackerKind::Forgejo => Stage::UnderSpecified.as_str(),
        };
        self.not_ready_state.as_deref().unwrap_or(default)
    }

    /// Returns the configured maintainer identifier, falling back to `repo.owner`.
    ///
    /// The daemon refuses to run a project without `maintainer` (see [`Self::is_missing_maintainer`]).
    #[must_use]
    pub fn effective_maintainer<'a>(&'a self, repo: &'a RepoId) -> &'a str {
        self.maintainer.as_deref().unwrap_or(&repo.owner)
    }

    /// Returns whether `maintainer` is unset. The daemon refuses such a project, since the repository owner can be an
    /// organization, and then no issue is the operator's.
    #[must_use]
    pub const fn is_missing_maintainer(&self) -> bool {
        self.maintainer.is_none()
    }
}

const CLASSIFIER_TABLE: &str = "classifier";

/// Model classifier backend configured for issue and review triage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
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
    /// Manifest table that names the backend, as errors name it.
    pub(crate) table: &'static str,
}

impl Default for ClassifierConfig {
    fn default() -> Self {
        Self {
            backend: ClassifierBackendKind::Jev,
            model: DEFAULT_JEV_MODEL.to_owned(),
            command: None,
            samples: NonZeroUsize::MIN.saturating_add(DEFAULT_HARNESS_SAMPLES - 1),
            explicit_backend: false,
            table: CLASSIFIER_TABLE,
        }
    }
}

impl ClassifierConfig {
    /// Returns the manifest table that names the backend, such as `classifier` or `lint`.
    #[must_use]
    pub const fn table(&self) -> &'static str {
        self.table
    }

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

/// Where review triage runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReviewRuns {
    /// The daemon judges each head whose CI passed, and merges by the verdict it stored.
    #[default]
    Daemon,
    /// A workflow in the repository judges, and the daemon merges by the status that workflow posts.
    Ci,
}

impl ReviewRuns {
    /// Returns the setting's value as the manifest spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::Ci => "ci",
        }
    }
}

/// Review triage configuration from `[review]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewConfig {
    /// Where review triage runs, resolved against the checkout when the configuration was loaded from one.
    pub runs: ReviewRuns,
    /// Caps the code lines a change may add or remove before review triage holds it. `None`, from
    /// `max_diff_lines = 0`, turns the size hold off.
    pub max_diff_lines: Option<NonZeroUsize>,
    /// Path patterns, in `.agents/guardrails` syntax, whose lines `max_diff_lines` does not count. They apply only
    /// while there is a limit.
    pub size_exclude: Vec<String>,
    /// Thresholds of every review rule whose file sets none.
    pub thresholds: ReviewThresholds,
    pub auto_merge: AutoMergeMode,
    /// Whether an implementing agent reviews its own change before it opens a pull request, from `[review] self`.
    pub self_review: bool,
    /// The steps of that review, by harness.
    pub passes: ReviewPasses,
    /// Priorities and labels whose issues get `/code-review xhigh` in Claude Code, in place of the level its steps name.
    pub thorough_priorities: Vec<String>,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            runs: ReviewRuns::default(),
            max_diff_lines: NonZeroUsize::new(DEFAULT_MAX_DIFF_LINES),
            size_exclude: default_size_exclude(),
            thresholds: ReviewThresholds::default(),
            auto_merge: AutoMergeMode::Off,
            self_review: true,
            passes: ReviewPasses::default(),
            thorough_priorities: review_passes::default_thorough_priorities(&LabelNames::default()),
        }
    }
}

/// CI repair configuration from `[ci]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CiConfig {
    /// Minutes a workflow must keep failing on a pull request, counted from its first failure in a row, before the daemon
    /// hands it to an agent to repair.
    pub repair_delay_minutes: u64,
    /// CI repairs, and separately conflict hand-overs, a pull request's head gets before the maintainer takes over.
    /// Also limits how often review triage sends one pull request back, over all its heads.
    pub max_repair_attempts: u32,
}

impl Default for CiConfig {
    fn default() -> Self {
        Self {
            repair_delay_minutes: DEFAULT_CI_REPAIR_DELAY_MINUTES,
            max_repair_attempts: DEFAULT_MAX_CI_REPAIR_ATTEMPTS,
        }
    }
}

/// Dependency graph configuration from `[graph]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GraphConfig {
    pub finished: FinishedIssues,
}

/// Worktree configuration from `[worktree]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeConfig {
    pub shared_target_dir: bool,
    /// Runs in an agent worktree before the daemon removes it.
    pub teardown_cmd: Option<Vec<String>>,
}

impl Default for WorktreeConfig {
    fn default() -> Self {
        Self { shared_target_dir: true, teardown_cmd: None }
    }
}

/// Triage workflow configuration from `[triage]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq)]
pub struct TriageConfig {
    /// Names the GitHub Actions environment whose secrets the triage jobs read.
    pub environment: String,
    /// What a failing issue verdict does to the issue.
    pub on_fail: TriageOnFail,
    /// Thresholds of every issue rule whose file sets none.
    pub thresholds: IssueThresholds,
}

impl Default for TriageConfig {
    fn default() -> Self {
        Self {
            environment: DEFAULT_TRIAGE_ENVIRONMENT.to_owned(),
            on_fail: TriageOnFail::default(),
            thresholds: IssueThresholds::default(),
        }
    }
}

/// What issue triage does to an issue it fails, from `[triage] on_fail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecConfig {
    /// Whether a spec agent writes the pathway for each ready issue before an implementing agent starts.
    pub enabled: bool,
    /// Has no effect, since specs live in `egregore.db`. Kept so that older manifests load.
    pub dir: PathBuf,
    /// Who approves a spec before an implementing agent starts.
    pub approval: SpecApproval,
}

/// Who approves each spec before an implementing agent starts, from `[spec] approval`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SpecApproval {
    /// The aeon approves each spec, or sends it to the operator.
    #[default]
    Aeon,
    /// The operator approves each spec on the board, and the aeon is not asked.
    Operator,
    /// The aeon approves each spec first, and the operator then approves it on the board.
    Both,
}

impl SpecApproval {
    /// Returns who approves specs on a machine with this `aeon`. Without one, the operator approves every spec.
    #[must_use]
    pub const fn on_machine(self, aeon: Option<&AeonConfig>) -> Self {
        if aeon.is_none() { Self::Operator } else { self }
    }
}

impl Default for SpecConfig {
    fn default() -> Self {
        Self { enabled: false, dir: PathBuf::from(DEFAULT_SPEC_DIR), approval: SpecApproval::default() }
    }
}

/// Where and at which priorities `egregore snag` files issues, from `[snags]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnagsConfig {
    pub target: SnagTarget,
    pub priorities: SnagPriorities,
}

/// The priority of each kind of snag, as a position in the list of the place the snag goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnagPriorities {
    pub repair: Priority,
    pub improvement: Priority,
}

impl SnagPriorities {
    /// Returns the second and the third priority of `names`, or its last one where the list is shorter.
    #[must_use]
    pub fn defaults_in(names: &LabelNames) -> Self {
        Self { repair: names.priority_at(1), improvement: names.priority_at(2) }
    }
}

impl Default for SnagPriorities {
    fn default() -> Self {
        Self::defaults_in(&LabelNames::default())
    }
}

/// Destination for issues filed by `egregore snag`, from `[snags]` in `.agents/egregore.toml`.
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

/// Where a project's `default_branch` comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchSource {
    Manifest,
    /// The default branch of the repository on its forge, as the checkout last recorded it.
    Forge,
}

/// Parsed and validated `.agents/egregore.toml` manifest for a repository.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectConfig {
    pub default_branch: String,
    pub branch_source: BranchSource,
    pub verify_cmd: Vec<String>,
    pub review_rules_cmd: Option<Vec<String>>,
    pub guard_cmd: Option<Vec<String>>,
    pub forge: ForgeConfig,
    pub tracker: TrackerConfig,
    pub classifier: ClassifierConfig,
    pub review: ReviewConfig,
    pub adversarial_review: AdversarialReviewConfig,
    pub lint: LintConfig,
    pub worktree: WorktreeConfig,
    pub triage: TriageConfig,
    pub snags: SnagsConfig,
    pub spec: SpecConfig,
    pub ci: CiConfig,
    pub graph: GraphConfig,
    /// What each agent role receives on top of the baseline.
    pub agents: AgentsConfig,
    /// The project's priorities, highest first, and the name of its duplicate label.
    pub labels: LabelNames,
    /// The `[queue]` section, or `None` when the manifest has none and the daemon will not run the project.
    pub queue: Option<QueueFilter>,
}

impl ProjectConfig {
    /// Returns whether no pull request of the project can have the key of one of its issues.
    ///
    /// GitHub and Forgejo number both in one sequence. GitLab numbers each kind by itself, as do a tracker and a forge
    /// that are different systems. A Linear key such as `OPS-7` is never the number of a pull request.
    #[must_use]
    pub const fn has_unique_issue_keys(&self) -> bool {
        match (self.tracker.kind, self.forge.kind) {
            (TrackerKind::Linear, _)
            | (TrackerKind::GitHub, ForgeKind::GitHub)
            | (TrackerKind::Forgejo, ForgeKind::Forgejo) => true,
            (TrackerKind::GitHub, ForgeKind::GitLab | ForgeKind::Forgejo)
            | (TrackerKind::GitLab, ForgeKind::GitHub | ForgeKind::GitLab | ForgeKind::Forgejo)
            | (TrackerKind::Forgejo, ForgeKind::GitHub | ForgeKind::GitLab) => false,
        }
    }
}
