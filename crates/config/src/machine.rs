//! Multi-project daemon machine configuration parsed from `~/.config/egregore/config.toml`.

use std::collections::BTreeMap;
use std::fs;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;

use egregore_contracts::KeepAwake;
use egregore_contracts::ids::RepoId;
use egregore_contracts::xdg::xdg_path;

use crate::aeon::{AeonConfig, InterfaceConfig};
use crate::archon_files::ArchonFiles;
use crate::config::ManifestDefaults;
use crate::context_limit::validate_context_limits;
use crate::decision::DecisionConfig;
use crate::environment::{AgentsConfig, machine_tables, require_machine_paths};
use crate::error::{Error, Result};
use crate::keyed::{Keyed, keyed};
use crate::migration::{ConfigFile, reject_removed};
use crate::notify::NotifyConfig;
use crate::persistent::{
    ArchonConfig, SwarmCapabilityConfig, is_host_path, reject_sandbox_profiles, validate_custom_archon_name,
};
use crate::project_archons::ProjectArchons;
use crate::roles::{Role, RoleSlotEntry, require_known_role, validate_role_slots};
use crate::share::{CpuShare, MemoryShare};
use crate::strata::{StrataModel, validate_entries};
use crate::undo::UndoSecs;

/// Stall window for a harness whose `[harnesses.<name>]` table sets no `stall_minutes`.
pub const DEFAULT_STALL_MINUTES: u64 = 30;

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
        Self { daytime_start_hour: default_daytime_start(), daytime_end_hour: default_daytime_end() }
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
    pub archons: Vec<ArchonApproval>,
    pub agents: AgentsConfig,
}

/// Fields under a `[projects."<owner>/<repo>"]` table.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectFields {
    /// Path to the repository's main checkout on this machine.
    path: PathBuf,
    /// Most agents the daemon runs on the repository at once. Without it, only the harness slots limit them.
    max_concurrent: Option<NonZeroUsize>,
    /// What the repository's archon files may ask for beyond the project, keyed by the name of the file without
    /// `.toml`.
    #[serde(default, deserialize_with = "keyed")]
    #[schemars(with = "BTreeMap<String, ArchonApprovalFields>")]
    archons: Vec<ArchonApproval>,
    /// What each agent role gets from this machine in this repository alone, on top of `[agents.<role>]`. Every path is on
    /// the machine.
    #[serde(default)]
    agents: AgentsConfig,
}

impl Keyed for ProjectEntry {
    type Fields = ProjectFields;

    fn from_keyed(repo: String, fields: ProjectFields) -> Self {
        Self {
            repo,
            path: fields.path,
            max_concurrent: fields.max_concurrent,
            archons: fields.archons,
            agents: fields.agents,
        }
    }
}

/// The most that one archon file of a project may ask for beyond the project. It grants nothing by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonApproval {
    /// The name of the file without `.toml`.
    pub name: String,
    pub swarm_grants: Vec<SwarmCapabilityConfig>,
    pub read_only_paths: Vec<PathBuf>,
}

/// Fields under a `[projects."<owner>/<repo>".archons.<name>]` table.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchonApprovalFields {
    /// Swarm RPC capabilities that the archon's file may list in its `swarm_grants`.
    #[serde(default)]
    swarm_grants: Vec<SwarmCapabilityConfig>,
    /// Host paths outside the checkout, absolute or starting with `~/`, that the archon's file may name in its
    /// `read_only_paths`. Each covers everything under it.
    #[serde(default)]
    read_only_paths: Vec<PathBuf>,
}

impl Keyed for ArchonApproval {
    type Fields = ArchonApprovalFields;

    fn from_keyed(name: String, fields: ArchonApprovalFields) -> Self {
        Self { name, swarm_grants: fields.swarm_grants, read_only_paths: fields.read_only_paths }
    }
}

impl ArchonApproval {
    /// Returns the table that approves what the archon `name` of the project `repo` asks for.
    pub(crate) fn table(repo: &str, name: &str) -> String {
        format!("[projects.\"{repo}\".archons.{name}]")
    }

    fn validate(&self, repo: &str) -> Result<()> {
        let table = Self::table(repo, &self.name);
        validate_custom_archon_name(&self.name)
            .map_err(|err| Error::Config(format!("{table}: {}", err.into_reason())))?;
        match self.read_only_paths.iter().find(|path| !is_host_path(path)) {
            Some(relative) => Err(Error::Config(format!(
                "{table} read_only_paths entry `{}` must be absolute or start with `~/`",
                relative.display()
            ))),
            None => Ok(()),
        }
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
    /// Context tokens every agent on this harness is limited to, unless its role entry or archon sets its own.
    pub context_limit: Option<u64>,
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
    /// Context tokens at which an agent on this harness compacts.
    /// Without it, 400,000. `claude` takes 100,000 or more and the other harnesses 50,000 or more, up to 1,000,000
    /// and the model's context window.
    context_limit: Option<u64>,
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
            context_limit: fields.context_limit,
            stall_minutes: fields.stall_minutes,
        }
    }
}

impl HarnessPoolEntry {
    /// Returns whether the harness has a slot by day or by night. One without any is turned off.
    #[must_use]
    pub(crate) const fn has_slots(&self) -> bool {
        crate::roles::has_slots(self.daytime_slots, self.nighttime_slots)
    }

    /// Returns the slot capacity allowed at `hour`.
    #[must_use]
    pub fn slot_limit(&self, schedule: ScheduleConfig, hour: u8) -> usize {
        schedule.slots_at(hour, self.daytime_slots, self.nighttime_slots)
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
        expand_home(&self.private_key_path, "github_app.private_key_path")
    }
}

/// Expands a leading `~/` of `path` against `$HOME`, and leaves any other path as given. An error names the setting
/// `key`.
pub(crate) fn expand_home(path: &Path, key: &str) -> Result<PathBuf> {
    let raw = path.to_string_lossy();
    let Some(rest) = raw.strip_prefix("~/") else {
        return Ok(path.to_path_buf());
    };
    let home =
        std::env::var("HOME").map_err(|err| Error::Config(format!("HOME must be set to expand {key}: {err}")))?;
    Ok(PathBuf::from(home).join(rest))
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
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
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
    /// CPU rate limit: the part of all cores that every agent and everything it starts may use together. It applies on
    /// Linux, where agents run in the systemd slice `egregore-agents.slice`.
    #[serde(default)]
    pub cpu_share: CpuShare,
    /// Memory rate limit: the part of the physical memory that every agent and everything it starts may use together.
    /// At the limit, the kernel stops a process, and no agent starts until memory is free. It applies on Linux.
    #[serde(default)]
    pub memory_share: MemoryShare,
    /// Seconds between daemon passes.
    #[serde(default = "default_poll_interval_secs")]
    pub poll_interval_secs: u64,
    /// Seconds in which the operator can undo a change from the window. The daemon holds a reply, an answer, Play, a start
    /// or a resume of an issue, and a wake of an archon or a message to it until the time ends. Every other change
    /// applies at once, such as Pause, Stop, and a new key.
    #[serde(default)]
    pub undo_secs: UndoSecs,
    /// Minutes the daemon avoids a harness after a rate limit that names no reset time.
    #[serde(default = "default_cooldown_minutes")]
    pub default_cooldown_minutes: u64,
    /// Times one agent session may stall. The daemon resumes the session after each stall before the last, and asks the
    /// operator after the last. At `1`, it asks after the first.
    #[serde(default = "default_max_session_stalls")]
    pub max_session_stalls: NonZeroU32,
    /// What egregore keeps awake while an agent works: nothing, the computer, or the computer and its screen.
    #[serde(default)]
    pub keep_awake: KeepAwake,
    /// Local decision models for triage.
    pub decision: Option<DecisionConfig>,
    /// Turns the aeon on and sets its effort and watch interval.
    pub aeon: Option<AeonConfig>,
    /// Terminal interface presentation settings (`show` and `interface_mode`).
    #[serde(default)]
    pub interface: InterfaceConfig,
    /// User-defined archons (long-lived persistent agents tending a domain) managed by the swarm daemon, keyed by
    /// archon name. `aeon` is the built-in resident archon.
    #[serde(default, deserialize_with = "keyed")]
    #[schemars(with = "BTreeMap<String, crate::persistent::ArchonFields>")]
    pub archons: Vec<ArchonConfig>,
    /// Where the maintainer hears about pending decisions.
    pub notify: Option<NotifyConfig>,
    /// The GitHub App that agents act as when the machine runs as the servitor.
    pub github_app: Option<GitHubAppConfig>,
    /// Who agents and the daemon act as on forges and trackers. Without it, a machine with `[github_app]` acts as
    /// `servitor` and any other machine as `operator`.
    #[serde(rename = "identity")]
    pub identity_setting: Option<Identity>,
    /// Local Strata servers that egregore starts before a pi agent runs on their model.
    #[serde(default, deserialize_with = "keyed")]
    #[schemars(with = "BTreeMap<String, crate::strata::StrataFields>")]
    pub strata: Vec<StrataModel>,
    /// Paths and servers on this machine that each role receives in every project, under the manifest's tables.
    #[serde(default)]
    pub agents: AgentsConfig,
    /// Values each project's manifest inherits for the keys it leaves out, one table per manifest table. Review
    /// triage in CI never reads them.
    #[serde(default)]
    #[schemars(schema_with = "crate::config::defaults_schema")]
    pub defaults: ManifestDefaults,
    /// What the sandbox every servitor runs in keeps read-only in every repository.
    #[serde(default)]
    pub sandbox: crate::sandbox::SandboxConfig,
}

impl DaemonConfig {
    /// Returns what each role gets from this machine in `repo`.
    #[must_use]
    pub fn agents_in(&self, repo: &RepoId) -> AgentsConfig {
        self.project(&repo.to_string())
            .map_or_else(|| self.agents.clone(), |entry| machine_tables(&self.agents, &entry.agents))
    }

    /// Returns when a harness cooldown that starts at `now` (Unix epoch seconds) ends, when no reset time is known.
    #[must_use]
    pub const fn default_cooldown_end(&self, now: u64) -> u64 {
        now.saturating_add(self.default_cooldown_minutes.saturating_mul(60))
    }

    /// Returns the projects that `archon` may change.
    pub fn projects_changed_by<'a>(&'a self, archon: &'a ArchonConfig) -> impl Iterator<Item = &'a ProjectEntry> {
        self.projects.iter().filter(|project| archon.may_change(&project.repo))
    }

    /// Loads and validates daemon configuration from `path`, with the machine's archon files beside it. It has no
    /// archon of a project, whose files [`Self::load_with_projects`] adds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if a file cannot be read or fails validation.
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .map_err(|err| Error::Config(format!("failed to read {}: {err}", path.display())))?;
        Self::parse_beside(&raw, &ArchonFiles::beside(path)?)
    }

    /// Loads `path` as [`Self::load`] does, and adds the archons that each project in `[projects]` defines in its main
    /// checkout.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] as [`Self::load`] does, and when a project's archon file does not load or asks for more
    /// than the machine config approves.
    pub fn load_with_projects(path: &Path) -> Result<Self> {
        let machine = Self::load(path)?;
        machine.projects.iter().try_fold(machine.clone(), |merged, project| {
            merged.with_project_archons(ProjectArchons::read(project)?.settle(project)?, path)
        })
    }

    /// Returns this config with the settled `archons` of a project added. `path` is the machine config, which errors
    /// name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when an archon has the name of another one, or does not fit the harnesses, projects,
    /// and context limits of this config.
    pub fn with_project_archons(&self, archons: Vec<ArchonConfig>, path: &Path) -> Result<Self> {
        if archons.is_empty() {
            return Ok(self.clone());
        }
        let mut merged = self.clone();
        merged.archons.extend(archons);
        merged.require_valid_archons(path)?;
        validate_role_slots(&merged)?;
        validate_context_limits(&merged)?;
        Ok(merged)
    }

    fn require_valid_archons(&self, path: &Path) -> Result<()> {
        require_unique_names(&self.archons, path)?;
        for archon in &self.archons {
            archon.validate()?;
            require_projects(self, archon)?;
        }
        Ok(())
    }

    /// Loads `path` as [`Self::load`] does, or returns `None` when no file is there.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if a file is there and cannot be read or fails validation.
    pub fn load_if_present(path: &Path) -> Result<Option<Self>> {
        path.is_file().then(|| Self::load(path)).transpose()
    }

    /// Parses and validates TOML daemon configuration that no archon file goes with.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if TOML syntax or validation checks fail.
    pub fn parse(toml_str: &str) -> Result<Self> {
        Self::parse_beside(toml_str, &ArchonFiles::default())
    }

    /// Parses and validates TOML daemon configuration together with the archons of `files`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if TOML syntax or validation checks fail, or if a file and a table, or two files,
    /// define the same archon.
    pub fn parse_beside(toml_str: &str, files: &ArchonFiles) -> Result<Self> {
        let invalid = |err: toml::de::Error| Error::Config(format!("invalid daemon config: {err}"));
        let table: toml::Table = toml::from_str(toml_str).map_err(invalid)?;
        reject_removed(ConfigFile::Machine, &table)?;
        reject_sandbox_profiles(&table)?;
        if table.get("aeon").and_then(toml::Value::as_table).is_some_and(|aeon| aeon.contains_key("swarm_grants")) {
            return Err(Error::Config(
                "[aeon] does not accept swarm_grants: the aeon's swarm capability grants are fixed in code".to_owned(),
            ));
        }
        let mut config: Self = toml::from_str(toml_str).map_err(invalid)?;
        config.archons.extend_from_slice(files.archons());
        require_machine_paths("", &config.agents)?;
        config.require_valid_archons(files.config())?;
        for role in config.agents.keys() {
            require_known_role(&config, role)?;
        }
        for project in &config.projects {
            let _repo = RepoId::parse(&project.repo)?;
            for approval in &project.archons {
                approval.validate(&project.repo)?;
            }
            require_machine_paths(&format!("projects.\"{}\".", project.repo), &project.agents)?;
            if let Some(archon) = project.agents.keys().find(|role| matches!(role, Role::Archon(_))) {
                return Err(Error::Config(format!(
                    "[projects.\"{}\".agents.{archon}] names no agent role: an archon gets [agents.{archon}]",
                    project.repo
                )));
            }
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
        if let Some(decision) = &config.decision {
            decision.validate()?;
        }
        if let Some(aeon) = &config.aeon {
            aeon.validate_bounds()?;
        }
        if let Some(github_app) = &config.github_app {
            github_app.validate()?;
        }
        validate_entries(&config.strata)?;
        validate_role_slots(&config)?;
        validate_context_limits(&config)?;
        config.sandbox.validate()?;
        config.defaults.validate()?;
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

    /// Returns the project whose `owner/repo` is `name`, in any ASCII case.
    #[must_use]
    pub fn project(&self, name: &str) -> Option<&ProjectEntry> {
        self.projects.iter().find(|project| project.repo.eq_ignore_ascii_case(name))
    }

    /// Returns the project that [`Self::project`] finds, or an error that lists the known projects.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if no project has this name.
    pub fn known_project(&self, name: &str) -> Result<&ProjectEntry> {
        self.project(name).ok_or_else(|| {
            if self.projects.is_empty() {
                return Error::Config(format!("unknown project `{name}`; the machine config lists no projects"));
            }
            let known: Vec<&str> = self.projects.iter().map(|project| project.repo.as_str()).collect();
            Error::Config(format!("unknown project `{name}`; known projects: {}", known.join(", ")))
        })
    }

    /// Returns the default XDG config path (`~/.config/egregore/config.toml`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `XDG_CONFIG_HOME` and `HOME` are both unset.
    pub fn default_path() -> Result<PathBuf> {
        xdg_path("XDG_CONFIG_HOME", &[".config"], "config.toml", "the daemon config")
    }
}

/// Refuses two archons of one name, and names the place of each. `path` is the machine config.
fn require_unique_names(archons: &[ArchonConfig], path: &Path) -> Result<()> {
    let place = |archon: &ArchonConfig| match archon.path() {
        Some(file) => file.display().to_string(),
        None => format!("{} of {}", archon.place(""), path.display()),
    };
    let mut named: BTreeMap<&str, &ArchonConfig> = BTreeMap::new();
    for archon in archons {
        if let Some(first) = named.insert(&archon.name, archon) {
            return Err(Error::Config(format!(
                "archon `{}` is defined twice: in {} and in {}. Remove one of them",
                archon.name,
                place(first),
                place(archon)
            )));
        }
    }
    Ok(())
}

/// Checks that `[projects]` has every project `archon` may change.
fn require_projects(config: &DaemonConfig, archon: &ArchonConfig) -> Result<()> {
    let is_configured = |repo: &String| config.projects.iter().any(|project| &project.repo == repo);
    match archon.implement_in.iter().find(|repo| !is_configured(repo)) {
        None => Ok(()),
        Some(missing) => {
            Err(archon
                .refusal("", &format!("implement_in names `{missing}`, which has no [projects.\"{missing}\"] table")))
        }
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

const fn default_max_session_stalls() -> NonZeroU32 {
    NonZeroU32::MIN.saturating_add(1)
}

const fn default_stall_minutes() -> u64 {
    DEFAULT_STALL_MINUTES
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::ScheduleConfig;

    proptest! {
        #[test]
        fn daytime_holds_the_hours_from_its_start_to_its_end_across_midnight(start in 0_u8..24, length in 0_u8..24) {
            // Setup
            let schedule = ScheduleConfig { daytime_start_hour: start, daytime_end_hour: (start + length) % 24 };
            let mut expected: Vec<u8> = (0..length).map(|offset| (start + offset) % 24).collect();
            expected.sort_unstable();

            // Execute
            let daytime: Vec<u8> = (0..24).filter(|hour| schedule.is_daytime(*hour)).collect();

            // Assert
            prop_assert_eq!(daytime, expected);
        }
    }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::KeepAwake;

    use super::DaemonConfig;

    #[test]
    fn keep_awake_reads_each_value_defaults_to_computer_and_refuses_others() {
        // Setup
        let configs =
            ["", "keep_awake = \"off\"", "keep_awake = \"computer\"", "keep_awake = \"screen\"", "keep_awake = \"on\""];

        // Execute
        let read = configs.map(|config| DaemonConfig::parse(config).map(|parsed| parsed.keep_awake).ok());

        // Assert
        let expected =
            [Some(KeepAwake::Computer), Some(KeepAwake::Off), Some(KeepAwake::Computer), Some(KeepAwake::Screen), None];
        assert_eq!(read, expected);
    }

    #[test]
    fn max_session_stalls_defaults_to_two_and_refuses_zero() {
        // Setup
        let configs = ["", "max_session_stalls = 1", "max_session_stalls = 0"];

        // Execute
        let read = configs.map(|config| DaemonConfig::parse(config).map(|parsed| parsed.max_session_stalls.get()).ok());

        // Assert
        assert_eq!(read, [Some(2), Some(1), None]);
    }

    #[test]
    fn a_project_is_found_by_its_name_in_any_case() {
        // Setup
        let config = DaemonConfig::parse("[projects.\"acme/app\"]\npath = \"/app\"\n").expect("config");

        // Execute
        let found = ["acme/app", "Acme/APP", "acme/ap"].map(|name| config.project(name).map(|entry| &*entry.repo));

        // Assert
        assert_eq!(found, [Some("acme/app"), Some("acme/app"), None]);
    }

    #[test]
    fn an_unknown_project_fails_and_lists_every_known_one() {
        // Setup
        let two = "[projects.\"acme/app\"]\npath = \"/app\"\n[projects.\"acme/site\"]\npath = \"/site\"\n";
        let configs = [two, ""].map(|toml| DaemonConfig::parse(toml).expect("config"));

        // Execute
        let refused = configs.each_ref().map(|config| config.known_project("app").expect_err("unknown").to_string());

        // Assert
        assert!(refused[0].ends_with("unknown project `app`; known projects: acme/app, acme/site"), "{}", refused[0]);
        assert!(refused[1].ends_with("unknown project `app`; the machine config lists no projects"), "{}", refused[1]);
    }
}
