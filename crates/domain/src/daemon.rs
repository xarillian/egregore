//! Multi-project daemon configuration and quota-aware dispatch scheduling.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;

use crate::daemon::keyed::{Keyed, keyed};
use crate::daemon::roles::{PoolEntry, Role, RoleSlotEntry, validate_role_slots};
use crate::daemon::slots::{HoldReason, SkippedEntry, Slots};
use crate::decision::DecisionConfig;
use crate::demiurge::DemiurgeConfig;
use crate::environment::{AgentsConfig, require_machine_paths};
use crate::error::{Error, Result};
use crate::fingerprint::Fingerprint;
use crate::labels::Priority;
use crate::migration::{ConfigFile, reject_removed};
use crate::notify::NotifyConfig;
pub use crate::ports::Stage;
use crate::ports::{IssueId, LabelActor, OpenPrCiStatus, RepoId};
use crate::strata::{StrataModel, validate_entries};
use crate::triage::issue_rules::IssueType;
use crate::triage::label_gate::may_mark_ready;

pub mod comment_handover;
pub mod conflict_handover;
pub mod effect;
pub mod issue_triage;
pub(crate) mod keyed;
pub mod merge_queue;
pub mod reconciler;
pub mod roles;
pub mod slots;
pub mod stall;
pub mod triage_runs;
pub mod world;

pub mod implementing_agent;

/// Daytime vs. nighttime concurrency schedule window (local hours `0..24`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleConfig {
    /// Local hour (0 to 23) when the daytime window opens and harnesses switch to their daytime slots.
    #[serde(default = "default_daytime_start")]
    pub daytime_start_hour: u8,
    /// Local hour (0 to 23) when the daytime window closes. An end before the start wraps past midnight.
    #[serde(default = "default_daytime_end")]
    pub daytime_end_hour: u8,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self { daytime_start_hour: 8, daytime_end_hour: 22 }
    }
}

impl ScheduleConfig {
    /// Returns whether `hour` (`0..24`) falls within daytime interactive hours.
    #[must_use]
    pub fn is_daytime(self, hour: u8) -> bool {
        if self.daytime_start_hour <= self.daytime_end_hour {
            hour >= self.daytime_start_hour && hour < self.daytime_end_hour
        } else {
            hour >= self.daytime_start_hour || hour < self.daytime_end_hour
        }
    }

    /// Returns `daytime` when `hour` is in daytime hours, otherwise `nighttime`.
    #[must_use]
    pub fn slots_at(self, hour: u8, daytime: usize, nighttime: usize) -> usize {
        if self.is_daytime(hour) { daytime } else { nighttime }
    }
}

/// Registered repository managed by `egregore run`, from `[projects."<owner>/<repo>"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectEntry {
    pub repo: String,
    pub path: PathBuf,
    pub max_concurrent: Option<NonZeroUsize>,
}

/// Fields under a `[projects."<owner>/<repo>"]` table.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectFields {
    /// Path to the repository's main checkout on this machine.
    path: PathBuf,
    /// Most agents the daemon runs on the repository at once. Without it, only the harness slots limit them.
    max_concurrent: Option<NonZeroUsize>,
}

impl Keyed for ProjectEntry {
    type Fields = ProjectFields;

    fn from_keyed(repo: String, fields: ProjectFields) -> Self {
        Self { repo, path: fields.path, max_concurrent: fields.max_concurrent }
    }
}

/// Harness pool configuration with daytime and nighttime slot caps, from `[harnesses.<name>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessPoolEntry {
    pub name: String,
    pub daytime_slots: usize,
    pub nighttime_slots: usize,
    pub default_model: String,
    pub default_effort: String,
    /// Minutes an agent of this harness may go without the step its stage expects before the stall watch nudges it.
    pub stall_minutes: u64,
}

/// Fields under a `[harnesses.<name>]` table.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct HarnessFields {
    /// Agents of this harness that may run at once during the daytime window.
    daytime_slots: usize,
    /// Agents of this harness that may run at once outside the daytime window.
    nighttime_slots: usize,
    /// Model a role pool entry on this harness runs when it names none.
    #[serde(default)]
    default_model: String,
    /// Reasoning effort a role pool entry on this harness runs at when it names none.
    #[serde(default)]
    default_effort: String,
    /// Minutes an agent of this harness may go without the step its stage expects before the stall watch nudges it.
    #[serde(default = "default_stall_minutes")]
    stall_minutes: u64,
}

impl Keyed for HarnessPoolEntry {
    type Fields = HarnessFields;

    fn from_keyed(name: String, fields: HarnessFields) -> Self {
        Self {
            name,
            daytime_slots: fields.daytime_slots,
            nighttime_slots: fields.nighttime_slots,
            default_model: fields.default_model,
            default_effort: fields.default_effort,
            stall_minutes: fields.stall_minutes,
        }
    }
}

impl HarnessPoolEntry {
    /// Returns the slot capacity allowed at `hour`.
    #[must_use]
    pub fn slot_limit(&self, schedule: ScheduleConfig, hour: u8) -> usize {
        schedule.slots_at(hour, self.daytime_slots, self.nighttime_slots)
    }
}

/// Morning digest delivery settings configured under `[digest]` in `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DigestConfig {
    /// Sends the morning digest email.
    #[serde(default = "default_digest_enabled")]
    pub enabled: bool,
    /// Local hour (0 to 23) the digest goes out.
    pub hour: Option<u8>,
    /// Address the digest goes to.
    pub to: Option<String>,
    /// Address the digest comes from.
    pub from: Option<String>,
}

impl Default for DigestConfig {
    fn default() -> Self {
        Self { enabled: true, hour: None, to: None, from: None }
    }
}

/// GitHub App authentication settings configured under `[github_app]` in `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitHubAppConfig {
    /// ID of the GitHub App that agents act as when the machine runs as the servitor.
    pub app_id: u64,
    /// ID of the App's installation on the repositories egregore manages.
    pub installation_id: u64,
    /// Path to the App's private key file. A leading `~/` expands to the home directory.
    pub private_key_path: PathBuf,
}

impl GitHubAppConfig {
    /// Validates that IDs are non-zero and `private_key_path` is non-empty.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if any field is invalid.
    pub fn validate(&self) -> Result<()> {
        if self.app_id == 0 {
            return Err(Error::Config("github_app.app_id must be greater than zero".to_owned()));
        }
        if self.installation_id == 0 {
            return Err(Error::Config("github_app.installation_id must be greater than zero".to_owned()));
        }
        let raw = self.private_key_path.to_string_lossy();
        if raw.trim().is_empty() {
            return Err(Error::Config("github_app.private_key_path must not be empty".to_owned()));
        }
        Ok(())
    }

    /// Expands a leading `~/` against `$HOME`, leaving absolute and relative paths as given.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if the path starts with `~/` and `HOME` is unset.
    pub fn resolved_private_key_path(&self) -> Result<PathBuf> {
        let raw = self.private_key_path.to_string_lossy();
        if let Some(rest) = raw.strip_prefix("~/") {
            let home = std::env::var("HOME").map_err(|err| {
                Error::Config(format!("HOME must be set to expand github_app.private_key_path: {err}"))
            })?;
            return Ok(PathBuf::from(home).join(rest));
        }
        Ok(self.private_key_path.clone())
    }
}

/// Who agents and the daemon act as on forges and trackers, set by `identity` in the machine configuration.
///
/// One machine may run agents as the operator (at work, say) while another runs them as Egregore's own accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Identity {
    /// The operator's own logins: `gh`'s token or `GH_TOKEN`, a personal `LINEAR_API_KEY`, and `GITLAB_TOKEN`.
    Operator,
    /// Egregore's accounts: the `[github_app]` App, the Linear OAuth app, and a GitLab bot's `GITLAB_TOKEN`.
    Servitor,
}

/// Daemon configuration parsed from `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DaemonConfig {
    /// Repositories that `egregore run` manages, one table per `owner/repo`.
    #[serde(default, deserialize_with = "keyed")]
    #[schemars(with = "BTreeMap<String, ProjectFields>")]
    pub projects: Vec<ProjectEntry>,
    /// Harnesses on this machine, one table per harness name. Their order is the order of a role pool that has no
    /// `[[role_slots]]` entries.
    #[serde(default, deserialize_with = "keyed")]
    #[schemars(with = "BTreeMap<String, HarnessFields>")]
    pub harnesses: Vec<HarnessPoolEntry>,
    /// Ordered pools of harness, model, and effort for each role. A role without entries draws from the harnesses.
    #[serde(default)]
    pub role_slots: Vec<RoleSlotEntry>,
    /// The daytime window, in which harnesses use their daytime slots.
    #[serde(default)]
    pub schedule: ScheduleConfig,
    /// Seconds between daemon passes.
    #[serde(default = "default_poll_interval_secs")]
    pub poll_interval_secs: u64,
    /// Minutes the daemon avoids a harness after a rate limit that names no reset time.
    #[serde(default = "default_cooldown_minutes")]
    pub default_cooldown_minutes: u64,
    /// The morning digest email.
    #[serde(default)]
    pub digest: DigestConfig,
    /// Local decision models for triage.
    pub decision: Option<DecisionConfig>,
    /// Turns the demiurge on and sets its effort and watch interval.
    pub demiurge: Option<DemiurgeConfig>,
    /// Where the maintainer hears about pending decisions.
    pub notify: Option<NotifyConfig>,
    /// The GitHub App that agents act as when the machine runs as the servitor.
    pub github_app: Option<GitHubAppConfig>,
    /// Who agents and the daemon act as on forges and trackers. Without it, a machine with `[github_app]` acts as
    /// `servitor` and any other machine as `operator`.
    // Read it through [`DaemonConfig::identity`], which supplies the default.
    #[serde(rename = "identity")]
    pub identity_setting: Option<Identity>,
    /// Local Strata servers that egregore starts before a pi agent runs on their model.
    #[serde(default, deserialize_with = "keyed")]
    #[schemars(with = "BTreeMap<String, crate::strata::StrataFields>")]
    pub strata: Vec<StrataModel>,
    /// Paths and servers on this machine that each role receives in every project, under the manifest's tables.
    #[serde(default)]
    pub agents: AgentsConfig,
}

impl DaemonConfig {
    /// Returns when a harness cooldown that starts at `now` (Unix epoch seconds) ends, when no reset time is known.
    #[must_use]
    pub const fn default_cooldown_end(&self, now: u64) -> u64 {
        now.saturating_add(self.default_cooldown_minutes.saturating_mul(60))
    }

    /// Loads and validates daemon configuration from `path`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if the file cannot be read or fails validation.
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .map_err(|err| Error::Config(format!("failed to read {}: {err}", path.display())))?;
        Self::parse(&raw)
    }

    /// Parses and validates TOML daemon configuration.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if TOML syntax or validation checks fail.
    pub fn parse(toml_str: &str) -> Result<Self> {
        let invalid = |err: toml::de::Error| Error::Config(format!("invalid daemon config: {err}"));
        let table: toml::Table = toml::from_str(toml_str).map_err(invalid)?;
        reject_removed(ConfigFile::Machine, &table)?;
        // Deserialize from the text, not the table, so errors keep their line and column.
        let config: Self = toml::from_str(toml_str).map_err(invalid)?;
        require_machine_paths(&config.agents)?;
        for project in &config.projects {
            let _repo = RepoId::parse(&project.repo)?;
        }
        for harness in &config.harnesses {
            if harness.name.trim().is_empty() {
                return Err(Error::Config("harness name must not be empty".to_owned()));
            }
            if harness.stall_minutes == 0 {
                return Err(Error::Config(format!(
                    "harness {} must have stall_minutes greater than zero",
                    harness.name
                )));
            }
        }
        if config.poll_interval_secs == 0 {
            return Err(Error::Config("poll_interval_secs must be greater than zero".to_owned()));
        }
        if let Some(hour) = config.digest.hour
            && hour >= 24
        {
            return Err(Error::Config(format!("digest.hour must be in 0..24, got {hour}")));
        }
        if let Some(decision) = &config.decision {
            decision.validate()?;
        }
        if let Some(demiurge) = &config.demiurge {
            demiurge.validate_bounds()?;
        }
        if let Some(notify) = &config.notify {
            notify.validate()?;
        }
        if let Some(github_app) = &config.github_app {
            github_app.validate()?;
        }
        validate_entries(&config.strata)?;
        validate_role_slots(&config)?;
        Ok(config)
    }

    /// Returns who agents act as: `identity` when set, otherwise the servitor when `[github_app]` is configured, as it
    /// was before `identity` existed, and the operator when it is not.
    #[must_use]
    pub const fn identity(&self) -> Identity {
        match (self.identity_setting, &self.github_app) {
            (Some(identity), _) => identity,
            (None, Some(_)) => Identity::Servitor,
            (None, None) => Identity::Operator,
        }
    }

    /// Returns the stall window of `harness` in minutes, or the default for a harness no longer configured.
    #[must_use]
    pub fn stall_minutes(&self, harness: &str) -> u64 {
        self.harnesses.iter().find(|pool| pool.name == harness).map_or(DEFAULT_STALL_MINUTES, |pool| pool.stall_minutes)
    }

    /// Returns the default XDG config path (`~/.config/egregore/config.toml`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `XDG_CONFIG_HOME` and `HOME` are both unset.
    pub fn default_path() -> Result<PathBuf> {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Ok(PathBuf::from(xdg).join("egregore").join("config.toml"));
        }
        let home = std::env::var("HOME").map_err(|err| {
            Error::Config(format!("neither XDG_CONFIG_HOME nor HOME is set for daemon config: {err}"))
        })?;
        Ok(PathBuf::from(home).join(".config").join("egregore").join("config.toml"))
    }
}

/// Issue candidate at an egregore stage collected from a project's tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedIssue {
    pub repo: RepoId,
    pub issue_id: IssueId,
    pub stage: Stage,
    pub title: String,
    pub priority: Priority,
    pub issue_type: Option<IssueType>,
    pub labels: Vec<String>,
    pub created_at: String,
    pub branch_hint: Option<String>,
    pub open_blockers: Vec<String>,
    /// Actor who last set `stage`, as the tracker names it. `None` when unreported, as on GitHub, whose statuses keep
    /// no history.
    pub stage_actor: Option<String>,
    /// Stage the issue held before `stage`, used to revert unauthorized moves to `Ready`.
    pub previous_stage: Option<Stage>,
    pub label_actors: Vec<LabelActor>,
}

impl QueuedIssue {
    /// Returns the branch the daemon opens for the issue: the tracker's suggestion, else `egregore/<slug>`.
    #[must_use]
    pub fn branch(&self) -> String {
        self.branch_hint.clone().unwrap_or_else(|| comment_handover::issue_branch(&self.issue_id))
    }

    /// Returns who moved the issue to `Ready` when that actor was not `maintainer`.
    #[must_use]
    pub fn untrusted_ready_marker(&self, maintainer: &str) -> Option<&str> {
        if self.stage != Stage::Ready {
            return None;
        }
        self.stage_actor.as_deref().filter(|actor| !may_mark_ready(actor, maintainer))
    }
}

/// Live slot usage and cooldown state for one harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveHarnessState {
    pub name: String,
    pub busy_slots: usize,
    pub cooldown_active: bool,
}

/// Chosen dispatch assignment produced by [`select_next_dispatch`]: the issue, the role pool entry it runs on, and the
/// fingerprint its agent carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPlan {
    pub issue: QueuedIssue,
    pub entry: PoolEntry,
    pub fingerprint: Fingerprint,
}

/// Reason a ready issue waits instead of being dispatched in a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitReason {
    DefaultBranchRed,
    OpenBlockers(Vec<String>),
    ProjectFull {
        limit: usize,
    },
    /// Every entry in the role's pool was skipped, each for the reason given, in pool order.
    NoFreeSlot {
        role: Role,
        skipped: Vec<SkippedEntry>,
    },
    /// A live agent in this terminal already carries the work's fingerprint.
    FingerprintLive {
        terminal: String,
    },
    /// The agent carrying the work's fingerprint, in this terminal, stopped on an error and still holds it.
    AgentErrored {
        terminal: String,
    },
    /// The issue was claimed before fingerprints existed, so no agent may take it over.
    NoFingerprint,
    /// The work's branch is checked out in this checkout, which does not carry the work's fingerprint.
    CheckedOutElsewhere {
        branch: String,
        path: PathBuf,
    },
    /// The issue's worktree carries the fingerprint of other work.
    WorktreeCarriesOther {
        path: PathBuf,
        fingerprint: Fingerprint,
    },
}

impl fmt::Display for WaitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DefaultBranchRed => f.write_str("default branch CI is red"),
            Self::OpenBlockers(blockers) => write!(f, "blocked by {}", blockers.join(", ")),
            Self::ProjectFull { limit } => write!(f, "project already runs its max_concurrent of {limit}"),
            Self::NoFreeSlot { role, skipped } => {
                if skipped.is_empty() {
                    return write!(f, "no free {role} slot: its pool has no entries");
                }
                let skipped: Vec<String> = skipped.iter().map(ToString::to_string).collect();
                write!(f, "no free {role} slot: {}", skipped.join("; "))
            }
            Self::FingerprintLive { terminal } => write!(f, "agent {terminal} already carries its fingerprint"),
            Self::AgentErrored { terminal } => {
                write!(f, "agent {terminal} carries its fingerprint and stopped on an error; close it to free the work")
            }
            Self::NoFingerprint => {
                f.write_str("it has no fingerprint, since it was claimed before fingerprints existed")
            }
            Self::CheckedOutElsewhere { branch, path } => {
                write!(
                    f,
                    "its branch {branch} is checked out in {}, which does not carry its fingerprint",
                    path.display()
                )
            }
            Self::WorktreeCarriesOther { path, fingerprint } => {
                write!(f, "its worktree {} carries fingerprint {fingerprint} of other work", path.display())
            }
        }
    }
}

/// Ready issue left undispatched and why it waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingIssue {
    pub issue: QueuedIssue,
    pub reason: WaitReason,
}

/// Ready-queue forecast split into launches planned now and remaining issues with wait reasons.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DispatchForecast {
    pub dispatched: Vec<DispatchPlan>,
    pub waiting: Vec<WaitingIssue>,
}

/// Stale failed PR eligible for closed-loop CI repair dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiRepairCandidate {
    pub repo: RepoId,
    pub pr_number: u64,
    pub title: String,
    pub head_sha: String,
    pub head_ref: String,
    pub workflow_name: String,
    pub run_url: String,
    /// Forge ID for the failed run, or `None` on forges whose logs the daemon does not read.
    pub run_id: Option<u64>,
    pub failed_at_epoch_secs: u64,
    pub attempt: u32,
    pub fingerprint: Fingerprint,
}

/// Filters failed open PRs that stayed red past `delay_minutes` without newer CI runs or active workers.
#[must_use]
pub fn select_ci_repairs(
    candidates: &[(RepoId, OpenPrCiStatus, u32)],
    busy_branches: &BTreeSet<(RepoId, String)>,
    delay_minutes: u64,
    max_attempts: u32,
    now_epoch_secs: u64,
) -> Vec<CiRepairCandidate> {
    let min_age_secs = delay_minutes.saturating_mul(60);
    let mut selected = Vec::new();
    for (repo, status, attempts) in candidates {
        if status.workflow_name.eq_ignore_ascii_case("review triage")
            || status.has_newer_run
            || *attempts >= max_attempts
            || busy_branches.contains(&(repo.clone(), status.head_ref.clone()))
        {
            continue;
        }
        let ready_at = status.failed_at_epoch_secs.saturating_add(min_age_secs);
        if now_epoch_secs < ready_at {
            continue;
        }
        selected.push(CiRepairCandidate {
            repo: repo.clone(),
            pr_number: status.pr_number,
            title: status.title.clone(),
            head_sha: status.head_sha.clone(),
            head_ref: status.head_ref.clone(),
            workflow_name: status.workflow_name.clone(),
            run_url: status.run_url.clone(),
            run_id: status.run_id,
            failed_at_epoch_secs: status.failed_at_epoch_secs,
            attempt: attempts.saturating_add(1),
            fingerprint: status.fingerprint.clone(),
        });
    }
    selected
}

/// Returns the role a newly claimed issue in `repo` launches for: `spec` when its project runs the spec stage.
#[must_use]
pub fn launch_role(spec_repos: &BTreeSet<RepoId>, repo: &RepoId) -> Role {
    if spec_repos.contains(repo) { Role::Spec } else { Role::Implementation }
}

/// Selects the highest-priority eligible issue and the first free entry in its role's pool, fingerprinting the plan
/// with `fingerprint`.
#[must_use]
pub fn select_next_dispatch(
    config: &DaemonConfig,
    slots: &Slots,
    green_repos: &BTreeSet<RepoId>,
    spec_repos: &BTreeSet<RepoId>,
    queued_issues: &[QueuedIssue],
    current_hour: u8,
    fingerprint: impl Fn(&QueuedIssue) -> Fingerprint,
) -> Option<DispatchPlan> {
    let mut eligible: Vec<&QueuedIssue> = queued_issues
        .iter()
        .filter(|issue| green_repos.contains(&issue.repo) && issue.open_blockers.is_empty())
        .filter(|issue| project_full(config, &slots.repo_counts, &issue.repo).is_none())
        .collect();

    eligible.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.created_at.cmp(&b.created_at)));

    eligible.into_iter().find_map(|issue| {
        let entry = slots.pick(config, launch_role(spec_repos, &issue.repo), current_hour).ok()?;
        Some(DispatchPlan { issue: issue.clone(), entry, fingerprint: fingerprint(issue) })
    })
}

/// Explains why each remaining ready issue in `queued_issues` is not dispatched right now.
#[must_use]
pub fn waiting_issues(
    config: &DaemonConfig,
    slots: &Slots,
    green_repos: &BTreeSet<RepoId>,
    spec_repos: &BTreeSet<RepoId>,
    queued_issues: &[QueuedIssue],
    current_hour: u8,
) -> Vec<WaitingIssue> {
    queued_issues
        .iter()
        .filter_map(|issue| {
            let reason = project_hold(config, &slots.repo_counts, green_repos, issue)
                .or_else(|| slots.pick(config, launch_role(spec_repos, &issue.repo), current_hour).err())?;
            Some(WaitingIssue { issue: issue.clone(), reason })
        })
        .collect()
}

fn project_hold(
    config: &DaemonConfig,
    active_repo_counts: &BTreeMap<RepoId, usize>,
    green_repos: &BTreeSet<RepoId>,
    issue: &QueuedIssue,
) -> Option<WaitReason> {
    if !green_repos.contains(&issue.repo) {
        return Some(WaitReason::DefaultBranchRed);
    }
    if !issue.open_blockers.is_empty() {
        return Some(WaitReason::OpenBlockers(issue.open_blockers.clone()));
    }
    project_full(config, active_repo_counts, &issue.repo)
}

pub(crate) fn project_full(
    config: &DaemonConfig,
    active_repo_counts: &BTreeMap<RepoId, usize>,
    repo: &RepoId,
) -> Option<WaitReason> {
    full_project_limit(config, active_repo_counts, repo).map(|limit| WaitReason::ProjectFull { limit })
}

/// Returns `repo`'s `max_concurrent` when its runs in `active_repo_counts` have reached it.
pub(crate) fn full_project_limit(
    config: &DaemonConfig,
    active_repo_counts: &BTreeMap<RepoId, usize>,
    repo: &RepoId,
) -> Option<usize> {
    let limit = config.projects.iter().find(|p| p.repo == repo.to_string()).and_then(|p| p.max_concurrent)?;
    (active_repo_counts.get(repo).copied().unwrap_or(0) >= limit.get()).then_some(limit.get())
}

/// Returns why `pool` has no slot to give at `current_hour`, or `None` when it has one.
pub(crate) fn harness_hold(
    config: &DaemonConfig,
    active_harnesses: &[ActiveHarnessState],
    pool: &HarnessPoolEntry,
    current_hour: u8,
) -> Option<HoldReason> {
    let limit = pool.slot_limit(config.schedule, current_hour);
    let state = active_harnesses.iter().find(|s| s.name == pool.name);
    let (held, cooling) = state.map_or((0, false), |s| (s.busy_slots, s.cooldown_active));
    if cooling {
        Some(HoldReason::HarnessCooling { harness: pool.name.clone() })
    } else if held >= limit {
        Some(HoldReason::HarnessFull { harness: pool.name.clone(), held, limit })
    } else {
        None
    }
}

const fn default_daytime_start() -> u8 {
    8
}

const fn default_daytime_end() -> u8 {
    22
}

const fn default_poll_interval_secs() -> u64 {
    300
}

const fn default_cooldown_minutes() -> u64 {
    30
}

/// Stall window for a harness whose `[harnesses.<name>]` table sets no `stall_minutes`.
pub const DEFAULT_STALL_MINUTES: u64 = 30;

const fn default_stall_minutes() -> u64 {
    DEFAULT_STALL_MINUTES
}

const fn default_digest_enabled() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use crate::fingerprint::Fingerprint;
    use std::collections::BTreeSet;

    use super::{DaemonConfig, Identity, QueuedIssue, Stage, select_next_dispatch};
    use crate::daemon::slots::Slots;
    use crate::daemon::world::{LedgerSnapshot, PassOverlay, WorldDiff, WorldSnapshot, WorldView};
    use crate::labels::Priority;
    use crate::ports::{IssueId, OpenPrCiStatus, RepoId};
    use crate::triage::issue_rules::IssueType;

    fn marked_ready_by(applier: Option<&str>) -> QueuedIssue {
        QueuedIssue {
            repo: RepoId::parse("xarillian/green").expect("repo"),
            issue_id: IssueId::GitLab(12),
            stage: Stage::Ready,
            title: "Ready".into(),
            priority: Priority::Unset,
            issue_type: None,
            labels: vec![],
            created_at: "2026-12-01T00:00:00Z".into(),
            branch_hint: None,
            open_blockers: vec![],
            stage_actor: applier.map(str::to_owned),
            previous_stage: Some(Stage::Triage),
            label_actors: Vec::new(),
        }
    }

    #[test]
    fn anyone_besides_the_maintainer_is_an_untrusted_ready_marker() {
        assert_eq!(marked_ready_by(Some("mallory")).untrusted_ready_marker("xarillian"), Some("mallory"));
        assert_eq!(
            marked_ready_by(Some("egregore-servitor[bot]")).untrusted_ready_marker("xarillian"),
            Some("egregore-servitor[bot]")
        );
        assert_eq!(
            marked_ready_by(Some("github-actions[bot]")).untrusted_ready_marker("xarillian"),
            Some("github-actions[bot]")
        );
        assert_eq!(marked_ready_by(Some("xarillian")).untrusted_ready_marker("xarillian"), None);
        assert_eq!(marked_ready_by(None).untrusted_ready_marker("xarillian"), None);
    }

    #[test]
    fn identity_is_the_operator_unless_a_github_app_or_the_setting_says_servitor() {
        // Setup
        let app = "[github_app]\napp_id = 1\ninstallation_id = 2\nprivate_key_path = \"/k.pem\"\n";
        let bare = DaemonConfig::parse("").expect("bare");
        let with_app = DaemonConfig::parse(app).expect("app");
        let app_as_operator = DaemonConfig::parse(&format!("identity = \"operator\"\n{app}")).expect("explicit");
        let servitor = DaemonConfig::parse("identity = \"servitor\"").expect("servitor");

        // Execute
        let identities = [bare.identity(), with_app.identity(), app_as_operator.identity(), servitor.identity()];

        // Assert
        assert_eq!(identities, [Identity::Operator, Identity::Servitor, Identity::Operator, Identity::Servitor]);
    }

    #[test]
    fn an_unknown_identity_is_refused() {
        // Execute
        let err = DaemonConfig::parse("identity = \"demiurge\"").expect_err("unknown identity").to_string();

        // Assert
        assert!(err.contains("unknown variant `demiurge`"), "{err}");
    }

    #[test]
    fn a_misspelled_key_under_schedule_github_app_or_notify_fails_to_load() {
        // Setup
        let misspelled = [
            ("daytime_start", "[schedule]\ndaytime_start = 8\n"),
            (
                "private_key",
                "[github_app]\napp_id = 1\ninstallation_id = 2\nprivate_key_path = \"/k.pem\"\nprivate_key = \"/k.pem\"\n",
            ),
            ("slack", "[notify.slack]\nchannel = \"ops\"\n"),
            ("userid", "[notify.discord]\nuserid = \"149367034700890113\"\n"),
            ("acton", "[notify.herdr]\nacton = \"peek\"\n"),
        ];

        // Execute
        let errors: Vec<(&str, String)> = misspelled
            .iter()
            .map(|(key, text)| (*key, DaemonConfig::parse(text).expect_err(text).to_string()))
            .collect();

        // Assert
        for (key, error) in &errors {
            assert!(error.contains(&format!("unknown field `{key}`")), "{error}");
        }
    }

    #[test]
    fn parses_and_validates_github_app_config() {
        let parsed = DaemonConfig::parse(
            r#"
[github_app]
app_id = 6126230
installation_id = 190686069
private_key_path = "~/.config/egregore/egregore-servitor.pem"
"#,
        )
        .expect("valid github_app");
        let app = parsed.github_app.expect("github_app table");
        assert_eq!(app.app_id, 6_126_230);
        assert_eq!(app.installation_id, 190_686_069);

        assert!(
            DaemonConfig::parse("[github_app]\napp_id = 0\ninstallation_id = 1\nprivate_key_path = \"/k.pem\"\n")
                .is_err()
        );
        assert!(
            DaemonConfig::parse("[github_app]\napp_id = 1\ninstallation_id = 0\nprivate_key_path = \"/k.pem\"\n")
                .is_err()
        );
        assert!(
            DaemonConfig::parse("[github_app]\napp_id = 1\ninstallation_id = 2\nprivate_key_path = \"  \"\n").is_err()
        );
    }

    fn sample_config() -> DaemonConfig {
        DaemonConfig::parse(
            r#"
[projects."xarillian/chorus-rust"]
path = "/tmp/chorus-rust"
max_concurrent = 2

[harnesses.claude]
daytime_slots = 1
nighttime_slots = 2
default_model = "claude-sonnet"
default_effort = "high"

[harnesses.antigravity]
daytime_slots = 2
nighttime_slots = 2
default_model = "gemini-4-neon"
default_effort = "high"
"#,
        )
        .expect("valid daemon config")
    }

    #[test]
    fn scheduler_respects_priority_red_branch_blockers_schedule_and_cooldown_failover() {
        let cfg = sample_config();
        let chorus = RepoId::parse("xarillian/chorus-rust").expect("repo");
        let other = RepoId::parse("xarillian/other").expect("repo");

        let issues = vec![
            QueuedIssue {
                repo: other.clone(),
                issue_id: IssueId::GitHub(1),
                stage: Stage::Ready,
                title: "Red branch issue".into(),
                priority: Priority::P0,
                issue_type: Some(IssueType::Bug),
                labels: vec![],
                created_at: "2026-12-01T00:00:00Z".into(),
                branch_hint: None,
                open_blockers: vec![],
                stage_actor: None,
                previous_stage: None,
                label_actors: Vec::new(),
            },
            QueuedIssue {
                repo: chorus.clone(),
                issue_id: IssueId::GitHub(2),
                stage: Stage::Ready,
                title: "Blocked p0".into(),
                priority: Priority::P0,
                issue_type: Some(IssueType::Feature),
                labels: vec![],
                created_at: "2026-12-01T00:00:00Z".into(),
                branch_hint: None,
                open_blockers: vec!["#99".into()],
                stage_actor: None,
                previous_stage: None,
                label_actors: Vec::new(),
            },
            QueuedIssue {
                repo: chorus.clone(),
                issue_id: IssueId::GitHub(3),
                stage: Stage::Ready,
                title: "Docs task".into(),
                priority: Priority::P2,
                issue_type: Some(IssueType::Docs),
                labels: vec![],
                created_at: "2026-12-02T00:00:00Z".into(),
                branch_hint: None,
                open_blockers: vec![],
                stage_actor: None,
                previous_stage: None,
                label_actors: Vec::new(),
            },
            QueuedIssue {
                repo: chorus.clone(),
                issue_id: IssueId::GitHub(4),
                stage: Stage::Ready,
                title: "High priority feature".into(),
                priority: Priority::P1,
                issue_type: Some(IssueType::Feature),
                labels: vec![],
                created_at: "2026-12-03T00:00:00Z".into(),
                branch_hint: None,
                open_blockers: vec![],
                stage_actor: None,
                previous_stage: None,
                label_actors: Vec::new(),
            },
        ];

        let green = BTreeSet::from([chorus]);
        let no_spec = BTreeSet::new();

        // Daytime (hour 14): claude has 1 slot free, picks P1 issue #4.
        let minted = |issue: &QueuedIssue| Fingerprint::mint(&issue.repo, &issue.issue_id, &issue.title);
        let plan =
            select_next_dispatch(&cfg, &idle_slots(&cfg, &[]), &green, &no_spec, &issues, 14, minted).expect("plan");
        assert_eq!(plan.issue.issue_id, IssueId::GitHub(4));
        assert_eq!(plan.entry.harness, "claude");
        assert_eq!(plan.fingerprint, minted(&plan.issue));

        // Claude in cooldown -> fails over to antigravity.
        let cooling = idle_slots(&cfg, &["claude"]);
        let failover = select_next_dispatch(&cfg, &cooling, &green, &no_spec, &issues, 14, minted).expect("failover");
        assert_eq!(failover.entry.harness, "antigravity");
    }

    /// Slots of a pass with no live agents, where each harness in `cooling` cools down.
    fn idle_slots(config: &DaemonConfig, cooling: &[&str]) -> Slots {
        let snapshot =
            WorldSnapshot { projects: Vec::new(), terminals: Vec::new(), current_hour: 14, now_epoch_secs: 0 };
        let ledger = LedgerSnapshot {
            cooling_harnesses: cooling.iter().map(|harness| (*harness).to_owned()).collect(),
            ..LedgerSnapshot::default()
        };
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        Slots::from_world(&WorldView { config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay })
    }

    #[test]
    fn select_ci_repairs_filters_review_triage_newer_runs_busy_branches_and_delay() {
        use super::select_ci_repairs;

        // Setup
        let repo = RepoId::parse("xarillian/egregore").expect("repo");
        let now = 1_700_001_000;
        let busy = BTreeSet::from([(repo.clone(), "busy-branch".to_owned())]);

        let status = |pr: u64, wf: &str, branch: &str, failed_at: u64, newer: bool| OpenPrCiStatus {
            pr_number: pr,
            title: format!("Pull request {pr}"),
            head_sha: format!("sha-{pr}"),
            head_ref: branch.to_owned(),
            workflow_name: wf.to_owned(),
            run_url: format!("https://ci.example/runs/{pr}"),
            run_id: Some(pr * 100),
            failed_at_epoch_secs: failed_at,
            has_newer_run: newer,
            fingerprint: Fingerprint::parse("tst-abc123").expect("fingerprint"),
        };

        let candidates = vec![
            // Ignored: Review triage never triggers CI repair.
            (repo.clone(), status(1, "Review triage", "b1", now - 1200, false), 0),
            // Ignored: newer CI run started.
            (repo.clone(), status(2, "CI", "b2", now - 1200, true), 0),
            // Ignored: still within 10-minute grace period.
            (repo.clone(), status(3, "CI", "b3", now - 300, false), 0),
            // Ignored: attempts exhausted.
            (repo.clone(), status(4, "CI", "b4", now - 1200, false), 2),
            // Ignored: branch already has an active terminal.
            (repo.clone(), status(5, "CI", "busy-branch", now - 1200, false), 0),
            // Eligible!
            (repo.clone(), status(6, "CI", "fix-ci", now - 900, false), 1),
        ];

        // Execute
        let selected = select_ci_repairs(&candidates, &busy, 10, 2, now);

        // Assert
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].pr_number, 6);
        assert_eq!(selected[0].attempt, 2);
        assert_eq!(selected[0].run_id, Some(600));
    }

    #[test]
    fn a_gitlab_issue_stage_comes_from_its_lifecycle_label_and_the_latest_stage_wins() {
        assert_eq!(Stage::from_labels(["p1", "egregore:triage"]), Some(Stage::Triage));
        assert_eq!(Stage::from_labels(["egregore:under-specified"]), Some(Stage::UnderSpecified));
        assert_eq!(Stage::from_labels(["egregore:implementation", "egregore:in-progress"]), Some(Stage::InProgress));
        assert_eq!(Stage::from_labels(["egregore:implementation"]), Some(Stage::Ready));
        assert_eq!(Stage::from_labels(["egregore:bypass", "p0"]), None);
    }

    #[test]
    fn parses_the_digest_section_and_rejects_an_invalid_hour() {
        let configured = DaemonConfig::parse(
            r#"
[digest]
enabled = false
hour = 7
to = "dev@example.com"
from = "egregore@example.com"
"#,
        )
        .expect("digest config");
        assert!(!configured.digest.enabled);
        assert_eq!(configured.digest.hour, Some(7));
        assert_eq!(configured.digest.to.as_deref(), Some("dev@example.com"));
        assert_eq!(configured.digest.from.as_deref(), Some("egregore@example.com"));

        assert!(DaemonConfig::parse("[digest]\nhour = 24").is_err());
    }

    #[test]
    fn a_harness_stalls_after_its_own_stall_minutes_or_thirty_and_never_after_zero() {
        let pool = |extra: &str| format!("[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\n{extra}");

        let default = DaemonConfig::parse(&pool("")).expect("default stall window");
        let explicit = DaemonConfig::parse(&pool("stall_minutes = 90")).expect("explicit stall window");
        let zero = DaemonConfig::parse(&pool("stall_minutes = 0")).expect_err("zero stall window");

        assert_eq!(default.stall_minutes("pi"), 30);
        assert_eq!(explicit.stall_minutes("pi"), 90);
        assert_eq!(explicit.stall_minutes("removed-harness"), 30);
        assert!(zero.to_string().contains("harness pi must have stall_minutes greater than zero"), "{zero}");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::ScheduleConfig;

    fn window() -> impl Strategy<Value = (u8, u8)> {
        (0_u8..24, 0_u8..24).prop_filter("a window needs distinct ends", |(start, end)| start != end)
    }

    proptest! {
        #[test]
        fn an_inverted_window_is_daytime_exactly_when_the_window_is_not(
            (start, end) in window(),
            hour in 0_u8..24,
        ) {
            let window = ScheduleConfig { daytime_start_hour: start, daytime_end_hour: end };
            let inverted = ScheduleConfig { daytime_start_hour: end, daytime_end_hour: start };

            prop_assert_ne!(window.is_daytime(hour), inverted.is_daytime(hour));
        }

        #[test]
        fn a_window_holds_the_hours_from_its_start_to_its_end((start, end) in window()) {
            let window = ScheduleConfig { daytime_start_hour: start, daytime_end_hour: end };
            let expected = (u16::from(end) + 24 - u16::from(start)) % 24;

            let daytime = (0_u8..24).filter(|hour| window.is_daytime(*hour)).count();

            prop_assert_eq!(u16::try_from(daytime).ok(), Some(expected));
        }
    }
}
