//! The settings of archons (long-lived persistent agents), as `[archons.<name>]` in the machine config or a file of the
//! archon's own holds them.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use egregore_contracts::ids::RepoId;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::environment::is_machine_path;
use crate::error::{Error, Result};
use crate::keyed::Keyed;
use crate::share::{CpuShare, MemoryShare};

/// Longest name of an archon that the machine config or a file on the machine defines, and longest stem of any archon
/// file.
const MAX_ARCHON_NAME: usize = 32;

/// Longest name of a project's archon. `$XDG_RUNTIME_DIR/egregore/agents/<name>/board.sock` takes 42 more bytes under
/// `/run/user/1000`, and Linux ends a Unix socket path at 107.
pub(crate) const MAX_PROJECT_ARCHON_NAME: usize = 64;

const RESERVED_ARCHON_NAMES: [&str; 7] = ["spec", "implementation", "daemon", "operator", "swarm", "factory", "aeon"];

/// Execution lifecycle for an archon (a long-lived persistent agent).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArchonLifecycleConfig {
    /// Long-lived interactive pane kept alive in Herdr.
    Resident,
    /// Daemon-owned stdio worker started on demand, held warm for `idle_ttl_secs`, and hibernated when idle.
    #[default]
    OnDemand,
}

/// Network namespace policy for sandboxed persistent agents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicyConfig {
    /// Isolates the sandbox from network access with `--unshare-net` (blocks remote model APIs and host localhost).
    None,
    /// Shares the host network namespace so harnesses can reach model APIs and local Strata servers.
    #[default]
    Host,
}

/// Individual RPC capability granted on a persistent agent's attenuated `swarm` socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SwarmCapabilityConfig {
    /// Read live snapshots and archon status summaries.
    Observe,
    /// Read recent and live daemon log records.
    Logs,
    /// Pause, resume, and request shutdown of the daemon.
    DaemonControl,
    /// Send messages to terminals, manage briefings and muted peers, trigger wakes, and attach.
    SwarmControl,
    /// Enqueue items into archon mailboxes.
    MailboxIngress,
}

impl SwarmCapabilityConfig {
    /// Returns the capability as `swarm_grants` spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::Logs => "logs",
            Self::DaemonControl => "daemon_control",
            Self::SwarmControl => "swarm_control",
            Self::MailboxIngress => "mailbox_ingress",
        }
    }
}

/// Factory state transitions an archon can subscribe to via `[archons.<name>.watch.factory]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FactoryWatchEventConfig {
    /// A factory pull request merged into the default branch.
    PrMerged,
    /// A factory pull request closed without merging.
    PrClosed,
    /// A new factory pull request opened.
    PrOpened,
    /// A factory servitor run ended.
    RunEnded,
}

/// Mailbox priority used for factory notifications delivered to an archon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FactoryWatchPriorityConfig {
    /// Wakes the archon under its normal settle policy.
    #[default]
    Waking,
    /// Piggybacks onto the archon's next scheduled, alarm, or waking turn.
    Passive,
}

/// Subscription settings under `[archons.<name>.watch.factory]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FactoryWatchConfig {
    /// Repositories (`owner/repo`) to watch; an empty list watches every repository managed by the daemon.
    #[serde(default)]
    pub repos: Vec<String>,
    /// Factory state changes to deliver. Defaults to `["pr_merged", "pr_closed"]`.
    #[serde(default = "default_factory_watch_events")]
    pub events: Vec<FactoryWatchEventConfig>,
    /// Mailbox priority for delivered factory notifications. Defaults to `waking`.
    #[serde(default)]
    pub priority: FactoryWatchPriorityConfig,
}

impl Default for FactoryWatchConfig {
    fn default() -> Self {
        Self {
            repos: Vec::new(),
            events: default_factory_watch_events(),
            priority: FactoryWatchPriorityConfig::default(),
        }
    }
}

/// Event-source subscriptions under `[archons.<name>.watch]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchonWatchConfig {
    /// Optional subscription to factory state transitions (`pr_merged`, `pr_closed`, `pr_opened`, `run_ended`).
    pub factory: Option<FactoryWatchConfig>,
}

/// Typed wake schedule under `[archons.<name>.schedule]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchonScheduleConfig {
    /// Fixed interval in minutes between scheduled practice wakes.
    pub every_minutes: Option<u32>,
    /// Local wall-clock hours (0 to 23) when a scheduled wake fires each day.
    #[serde(default)]
    pub daily_hours: Vec<u8>,
}

/// Coalescing, pairwise pacing, retry, and silent-run reoffer settings under `[archons.<name>.wake]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchonWakeConfig {
    /// Seconds to coalesce incoming non-operator bursts before waking the agent.
    #[serde(default = "default_settle_secs")]
    pub settle_secs: u64,
    /// Maximum seconds a pending non-operator item waits before forcing a wake.
    #[serde(default = "default_max_wait_secs")]
    pub max_wait_secs: u64,
    /// Base backoff in seconds after replying to the same peer on the same thread.
    #[serde(default = "default_pairwise_base_secs")]
    pub pairwise_base_secs: u64,
    /// Quiet period in seconds after which pairwise reply backoff resets.
    #[serde(default = "default_pairwise_reset_secs")]
    pub pairwise_reset_secs: u64,
    /// Maximum retry attempts for a failed or rate-limited wake batch.
    #[serde(default = "default_max_retry_attempts")]
    pub max_retry_attempts: u32,
    /// Seconds after a silent untouched batch before reoffering it once.
    #[serde(default = "default_reoffer_after_secs")]
    pub reoffer_after_secs: u64,
    /// Maximum age in seconds after which a silent batch is no longer eligible for reoffer.
    #[serde(default = "default_reoffer_window_secs")]
    pub reoffer_window_secs: u64,
    /// Maximum silent-batch reoffers allowed per UTC day.
    #[serde(default = "default_max_reoffers_per_day")]
    pub max_reoffers_per_day: u32,
}

impl Default for ArchonWakeConfig {
    fn default() -> Self {
        Self {
            settle_secs: default_settle_secs(),
            max_wait_secs: default_max_wait_secs(),
            pairwise_base_secs: default_pairwise_base_secs(),
            pairwise_reset_secs: default_pairwise_reset_secs(),
            max_retry_attempts: default_max_retry_attempts(),
            reoffer_after_secs: default_reoffer_after_secs(),
            reoffer_window_secs: default_reoffer_window_secs(),
            max_reoffers_per_day: default_max_reoffers_per_day(),
        }
    }
}

/// Settings of one archon: a `[archons.<name>]` table of the machine config, or a file `<name>.toml` in the machine's
/// `archons/` folder or a project's `.agents/archons/`.
///
/// An archon is a long-lived persistent agent that tends a domain (such as a repository, inbox, or schedule).
/// `aeon` is the built-in resident archon configured under `[aeon]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchonFields {
    /// Execution lifecycle: `on_demand` (warm daemon-owned stdio worker). `resident` is reserved for `[aeon]`.
    #[serde(default)]
    lifecycle: ArchonLifecycleConfig,
    /// Network namespace policy for sandboxed runs. Defaults to `host` so harnesses can reach model APIs.
    #[serde(default)]
    network: NetworkPolicyConfig,
    /// Harness the archon runs on. It needs a `[harnesses.<name>]` table. The archon's `[[role_slots]]` entries override
    /// it. Without either, the archon runs on every harness in turn.
    harness: Option<String>,
    /// Model the archon runs on its `harness`, which it needs. The archon's `[[role_slots]]` entries override it. Without
    /// it, the harness's `default_model`.
    model: Option<String>,
    /// Reasoning effort passed to the harness when no `[[role_slots]]` entry overrides it.
    #[serde(default)]
    effort: String,
    /// Optional path to a markdown file supplying the archon's standing system prompt. In an archon's own file, a
    /// relative path starts at the folder of that file.
    prompt_file: Option<PathBuf>,
    /// Additional host files or directories (such as local repository checkouts) mounted read-only inside the sandbox.
    /// In a project's archon file, a relative path starts at the checkout, and without any entry the archon reads the
    /// checkout.
    #[serde(default)]
    read_only_paths: Vec<PathBuf>,
    /// Projects (`owner/repo`, each with a `[projects]` table) that the archon may change: it creates worktrees there
    /// with `egregore worktree create`, commits, and opens pull requests.
    #[serde(default)]
    implement_in: Vec<String>,
    /// Pull requests the archon may have open at once, over all its projects. At the limit, `egregore pr open` refuses.
    #[serde(default = "default_open_pull_requests")]
    open_pull_requests: u32,
    /// Optional event-source subscriptions (for example `[archons.<name>.watch.factory]`).
    #[serde(default)]
    watch: ArchonWatchConfig,
    /// Seconds an `on_demand` worker stays warm after a turn before hibernating (0 means cold single-turn).
    #[serde(default = "default_idle_ttl_secs")]
    idle_ttl_secs: u64,
    /// Context tokens at which egregore asks the archon for a handoff note and starts a new session, on any harness.
    /// A `[[role_slots]]` entry overrides it. Without it, the harness's `context_limit`, then 400,000. A model with a
    /// smaller context window hands off at 80% of it.
    context_limit: Option<u64>,
    /// Swarm RPC capabilities granted on this archon's attenuated `EGREGORE_SWARM_SOCKET`.
    #[serde(default)]
    swarm_grants: Vec<SwarmCapabilityConfig>,
    /// Part of all cores of the whole machine that this archon and everything it starts may use. Without it, only the
    /// shared `cpu_share` limits the archon, and a value above the shared one has no effect.
    cpu_share: Option<CpuShare>,
    /// Part of the physical memory of the whole machine that this archon and everything it starts may use. Without it,
    /// only the shared `memory_share` limits the archon, and a value above the shared one has no effect.
    memory_share: Option<MemoryShare>,
    /// Optional typed wake schedule (`every_minutes`, `daily_hours`, or both).
    schedule: Option<ArchonScheduleConfig>,
    /// Coalescing, pairwise pacing, retry, and silent-run reoffer rules.
    #[serde(default)]
    wake: ArchonWakeConfig,
    /// Maximum wakes by other agents (servitors, the aeon, or other archons) in one day in the system time zone
    /// (`0` means no limit). At the limit, their messages wait until the next local midnight. The operator, events,
    /// the schedule, alarms, retries, and reoffers still wake the archon.
    #[serde(default = "default_agent_wakes_per_day")]
    agent_wakes_per_day: u32,
}

impl Default for ArchonFields {
    fn default() -> Self {
        Self {
            lifecycle: ArchonLifecycleConfig::default(),
            network: NetworkPolicyConfig::default(),
            harness: None,
            model: None,
            effort: String::new(),
            prompt_file: None,
            read_only_paths: Vec::new(),
            implement_in: Vec::new(),
            open_pull_requests: default_open_pull_requests(),
            watch: ArchonWatchConfig::default(),
            idle_ttl_secs: default_idle_ttl_secs(),
            context_limit: None,
            swarm_grants: Vec::new(),
            cpu_share: None,
            memory_share: None,
            schedule: None,
            wake: ArchonWakeConfig::default(),
            agent_wakes_per_day: default_agent_wakes_per_day(),
        }
    }
}

impl ArchonFields {
    /// Checks that `text` has the form of an archon's own file.
    pub(crate) fn check(text: &str) -> Result<()> {
        toml::from_str(text)
            .map(|_: Self| ())
            .map_err(|err| Error::Config(format!("not the settings of an archon: {err}")))
    }
}

/// Where an archon is defined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchonSource {
    /// `[archons.<name>]` in the machine config.
    Table,
    /// A file in the `archons/` folder beside the machine config.
    MachineFile(PathBuf),
    /// A file in `.agents/archons/` of the project `repo`, an `owner/repo` slug.
    ProjectFile { repo: String, path: PathBuf },
}

/// A configured archon (long-lived persistent agent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonConfig {
    pub name: String,
    pub source: ArchonSource,
    pub lifecycle: ArchonLifecycleConfig,
    pub network: NetworkPolicyConfig,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub effort: String,
    pub prompt_file: Option<PathBuf>,
    pub read_only_paths: Vec<PathBuf>,
    pub implement_in: Vec<String>,
    pub open_pull_requests: u32,
    pub watch: ArchonWatchConfig,
    pub idle_ttl_secs: u64,
    pub context_limit: Option<u64>,
    pub swarm_grants: Vec<SwarmCapabilityConfig>,
    pub cpu_share: Option<CpuShare>,
    pub memory_share: Option<MemoryShare>,
    pub schedule: Option<ArchonScheduleConfig>,
    pub wake: ArchonWakeConfig,
    pub agent_wakes_per_day: u32,
}

impl Keyed for ArchonConfig {
    type Fields = ArchonFields;

    fn from_keyed(name: String, fields: ArchonFields) -> Self {
        Self {
            name,
            source: ArchonSource::Table,
            lifecycle: fields.lifecycle,
            network: fields.network,
            harness: fields.harness,
            model: fields.model,
            effort: fields.effort,
            prompt_file: fields.prompt_file,
            read_only_paths: fields.read_only_paths,
            implement_in: fields.implement_in,
            open_pull_requests: fields.open_pull_requests,
            watch: fields.watch,
            idle_ttl_secs: fields.idle_ttl_secs,
            context_limit: fields.context_limit,
            swarm_grants: fields.swarm_grants,
            cpu_share: fields.cpu_share,
            memory_share: fields.memory_share,
            schedule: fields.schedule,
            wake: fields.wake,
            agent_wakes_per_day: fields.agent_wakes_per_day,
        }
    }
}

impl ArchonConfig {
    /// Returns the archon `name` with the default of every setting.
    pub(crate) fn without_settings(name: String, source: ArchonSource) -> Self {
        Self { source, ..Self::from_keyed(name, ArchonFields::default()) }
    }

    /// Returns where the archon's settings are, as an error names it: `[archons.docs.wake]` for the `wake` table of a
    /// machine config entry, and `/path/docs.toml [wake]` for the one of a file. An empty `table` stands for the
    /// archon's top-level keys.
    #[must_use]
    pub fn place(&self, table: &str) -> String {
        match (self.path(), table) {
            (None, "") => format!("[archons.{}]", self.name),
            (None, table) => format!("[archons.{}.{table}]", self.name),
            (Some(path), "") => path.display().to_string(),
            (Some(path), table) => format!("{} [{table}]", path.display()),
        }
    }

    /// Returns the archon's own file, or `None` for a `[archons.<name>]` table.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match &self.source {
            ArchonSource::Table => None,
            ArchonSource::MachineFile(path) | ArchonSource::ProjectFile { path, .. } => Some(path),
        }
    }

    /// Validates archon naming, the harness choice, schedules, and wake windows.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if any invariant fails.
    pub fn validate(&self) -> Result<()> {
        self.validate_name()?;
        if self.lifecycle == ArchonLifecycleConfig::Resident {
            return Err(self.refusal(
                "",
                "lifecycle = \"resident\" is reserved for the built-in [aeon]; configured archons must use lifecycle = \
                 \"on_demand\"",
            ));
        }
        if self.model.is_some() && self.harness.is_none() {
            return Err(self.refusal("", "sets model without harness. Add the harness that runs the model"));
        }
        self.validate_wake()?;
        self.validate_schedule()?;
        self.validate_read_only_paths()?;
        self.validate_projects()?;
        self.validate_watch()
    }

    pub(crate) fn refusal(&self, table: &str, reason: &str) -> Error {
        Error::Config(format!("{} {reason}", self.place(table)))
    }

    fn validate_name(&self) -> Result<()> {
        let checked = match &self.source {
            ArchonSource::Table | ArchonSource::MachineFile(_) => validate_custom_archon_name(&self.name),
            ArchonSource::ProjectFile { .. } => validate_project_archon_name(&self.name),
        };
        match self.path() {
            Some(path) => checked.map_err(|err| Error::Config(format!("{}: {}", path.display(), err.into_reason()))),
            None => checked,
        }
    }

    fn validate_wake(&self) -> Result<()> {
        let ArchonWakeConfig { settle_secs, max_wait_secs, reoffer_after_secs, reoffer_window_secs, .. } = &self.wake;
        if settle_secs > max_wait_secs {
            let reason = format!("settle_secs ({settle_secs}) must not exceed max_wait_secs ({max_wait_secs})");
            return Err(self.refusal("wake", &reason));
        }
        if reoffer_after_secs > reoffer_window_secs {
            let reason = format!(
                "reoffer_after_secs ({reoffer_after_secs}) must not exceed reoffer_window_secs ({reoffer_window_secs})"
            );
            return Err(self.refusal("wake", &reason));
        }
        Ok(())
    }

    fn validate_schedule(&self) -> Result<()> {
        let Some(schedule) = &self.schedule else {
            return Ok(());
        };
        if schedule.every_minutes.is_none() && schedule.daily_hours.is_empty() {
            return Err(self.refusal("schedule", "must set every_minutes or daily_hours"));
        }
        if schedule.every_minutes == Some(0) {
            return Err(self.refusal("schedule", "every_minutes must be greater than zero"));
        }
        match schedule.daily_hours.iter().find(|&&hour| hour > 23) {
            Some(bad_hour) => Err(self.refusal("schedule", &format!("daily_hours entry {bad_hour} must be in 0..=23"))),
            None => Ok(()),
        }
    }

    fn validate_read_only_paths(&self) -> Result<()> {
        for path in &self.read_only_paths {
            let raw = path.to_string_lossy();
            if raw.trim().is_empty() {
                return Err(self.refusal("", "read_only_paths entries must not be empty"));
            }
            if !is_host_path(path) {
                let reason = format!("read_only_paths entry `{raw}` must be absolute or start with `~/`");
                return Err(self.refusal("", &reason));
            }
        }
        Ok(())
    }

    fn validate_watch(&self) -> Result<()> {
        let Some(watch) = &self.watch.factory else {
            return Ok(());
        };
        if watch.events.is_empty() {
            return Err(self.refusal("watch.factory", "events must not be empty"));
        }
        for repo in &watch.repos {
            if RepoId::parse(repo).is_err() {
                return Err(self.refusal("watch.factory", &format!("repo `{repo}` must be in `owner/repo` form")));
            }
        }
        Ok(())
    }

    /// Returns whether the archon may change `repo`, an `owner/repo` slug.
    #[must_use]
    pub fn may_change(&self, repo: &str) -> bool {
        self.implement_in.iter().any(|allowed| allowed == repo)
    }

    fn validate_projects(&self) -> Result<()> {
        if self.open_pull_requests == 0 {
            return Err(self.refusal(
                "",
                "open_pull_requests must be at least 1. Leave implement_in empty for an archon that opens none",
            ));
        }
        let mut named = BTreeSet::new();
        if let Some(twice) = self.implement_in.iter().find(|repo| !named.insert(repo.as_str())) {
            return Err(self.refusal("", &format!("implement_in names `{twice}` twice")));
        }
        if !self.implement_in.is_empty() && self.network == NetworkPolicyConfig::None {
            return Err(self.refusal(
                "",
                "implement_in needs network = \"host\", because an archon without a network cannot push",
            ));
        }
        Ok(())
    }
}

/// Returns whether `path` names a place on the host by itself: it is absolute or starts with `~/`.
pub(crate) fn is_host_path(path: &Path) -> bool {
    is_machine_path(&path.to_string_lossy())
}

/// Refuses the `sandbox` key that chose a profile before every archon had the same sandbox, and says what replaces it.
///
/// # Errors
///
/// Returns [`Error::Config`] naming the first archon table of `machine` that has the key.
pub(crate) fn reject_sandbox_profiles(machine: &toml::Table) -> Result<()> {
    let archons = machine.get("archons").and_then(toml::Value::as_table).into_iter().flatten();
    let named = archons.filter_map(|(name, fields)| Some((name, fields.as_table()?.get("sandbox")?))).next();
    named.map_or(Ok(()), |(name, profile)| {
        Err(Error::Config(format!(
            "`archons.{name}.sandbox = {profile}` is no longer a setting, because every archon runs in the same \
             sandbox. Remove the key. List the projects the archon may change in `implement_in`, and the paths it may \
             read in `read_only_paths`"
        )))
    })
}

/// Checks that `name` is a valid non-reserved custom archon name (`[a-z0-9][a-z0-9_-]{0,31}`).
///
/// # Errors
///
/// Returns [`Error::Config`] if the name is malformed or collides with a reserved role.
pub fn validate_custom_archon_name(name: &str) -> Result<()> {
    validate_archon_name(name, MAX_ARCHON_NAME)
}

/// Checks that `name` can be the name of a project's archon: the characters of a custom archon name, and 64 at most.
///
/// # Errors
///
/// Returns [`Error::Config`] if the name is malformed or collides with a reserved role.
pub(crate) fn validate_project_archon_name(name: &str) -> Result<()> {
    validate_archon_name(name, MAX_PROJECT_ARCHON_NAME)
}

fn validate_archon_name(name: &str, max_characters: usize) -> Result<()> {
    if name.is_empty() || name.len() > max_characters {
        return Err(Error::Config(format!("archon name `{name}` must be 1 to {max_characters} characters long")));
    }
    if !name.starts_with(|first: char| first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(Error::Config(format!("archon name `{name}` must start with an ASCII lowercase letter or digit")));
    }
    if !name.chars().all(is_archon_name_character) {
        return Err(Error::Config(format!(
            "archon name `{name}` may contain only lowercase ASCII letters, digits, `_`, and `-`"
        )));
    }
    if RESERVED_ARCHON_NAMES.contains(&name) {
        return Err(Error::Config(format!(
            "archon name `{name}` is reserved (configure the built-in aeon under `[aeon]`)"
        )));
    }
    Ok(())
}

pub(crate) const fn is_archon_name_character(character: char) -> bool {
    character.is_ascii_lowercase() || character.is_ascii_digit() || matches!(character, '_' | '-')
}

fn default_factory_watch_events() -> Vec<FactoryWatchEventConfig> {
    vec![FactoryWatchEventConfig::PrMerged, FactoryWatchEventConfig::PrClosed]
}

const fn default_open_pull_requests() -> u32 {
    3
}

const fn default_idle_ttl_secs() -> u64 {
    3_000
}

const fn default_settle_secs() -> u64 {
    600
}

const fn default_max_wait_secs() -> u64 {
    2_700
}

const fn default_pairwise_base_secs() -> u64 {
    1_200
}

const fn default_pairwise_reset_secs() -> u64 {
    21_600
}

const fn default_max_retry_attempts() -> u32 {
    3
}

const fn default_reoffer_after_secs() -> u64 {
    2_700
}

const fn default_reoffer_window_secs() -> u64 {
    7_200
}

const fn default_max_reoffers_per_day() -> u32 {
    12
}

const fn default_agent_wakes_per_day() -> u32 {
    20
}

#[cfg(test)]
mod tests {
    use crate::machine::DaemonConfig;

    use super::{
        ArchonLifecycleConfig, FactoryWatchEventConfig, FactoryWatchPriorityConfig, NetworkPolicyConfig,
        SwarmCapabilityConfig,
    };

    #[test]
    fn archon_table_parses_defaults_and_nested_sections() {
        // Setup
        let toml = r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1

[archons.herald]
lifecycle = "on_demand"
network = "host"
effort = "medium"
read_only_paths = ["~/dev/projects/egregore"]
swarm_grants = ["observe", "mailbox_ingress"]
agent_wakes_per_day = 24

[archons.herald.watch.factory]
repos = ["xarillian/egregore"]

[archons.herald.schedule]
every_minutes = 60
daily_hours = [8, 20]

[archons.herald.wake]
settle_secs = 120
max_wait_secs = 600

[[role_slots]]
role = "herald"
harness = "claude"
model = "sonnet"
daytime_slots = 1
nighttime_slots = 1

[agents.herald]
no_context = true
"#;

        // Execute
        let cfg = DaemonConfig::parse(toml).expect("valid archon config");

        // Assert
        assert_eq!(cfg.archons.len(), 1);
        let herald = &cfg.archons[0];
        assert_eq!(herald.name, "herald");
        assert_eq!(herald.lifecycle, ArchonLifecycleConfig::OnDemand);
        assert_eq!(herald.network, NetworkPolicyConfig::Host);
        assert_eq!(herald.swarm_grants, [SwarmCapabilityConfig::Observe, SwarmCapabilityConfig::MailboxIngress]);
        assert_eq!(herald.read_only_paths.len(), 1);
        let watch = herald.watch.factory.as_ref().expect("watch.factory");
        assert_eq!(watch.repos, ["xarillian/egregore"]);
        assert_eq!(watch.events, [FactoryWatchEventConfig::PrMerged, FactoryWatchEventConfig::PrClosed]);
        assert_eq!(watch.priority, FactoryWatchPriorityConfig::Waking);
        assert_eq!(herald.agent_wakes_per_day, 24);
    }

    #[test]
    fn archon_validation_rejects_reserved_names_resident_archons_and_aeon_grants() {
        // Setup
        let reserved = "[archons.aeon]\n";
        let resident = "[archons.herald]\nlifecycle = \"resident\"\n";
        let aeon_grants = "[aeon]\nswarm_grants = [\"observe\"]\n";

        // Execute / Assert
        assert!(DaemonConfig::parse(reserved).expect_err("reserved").to_string().contains("reserved"));
        assert!(DaemonConfig::parse(resident).expect_err("resident").to_string().contains("on_demand"));
        assert!(DaemonConfig::parse(aeon_grants).expect_err("aeon grants").to_string().contains("fixed in code"));
        let default_net = DaemonConfig::parse("[archons.herald]\n").expect("default net");
        assert_eq!(default_net.archons[0].network, NetworkPolicyConfig::Host);
        assert_eq!(default_net.archons[0].agent_wakes_per_day, 20);
    }

    #[test]
    fn an_archon_changes_only_the_projects_it_names_that_the_machine_has() {
        // Setup
        let with = |fields: &str| {
            format!(
                "[projects.\"acme/app\"]\npath = \"/src/app\"\n[projects.\"acme/lib\"]\npath = \"/src/lib\"\n[archons.herald]\n{fields}\n"
            )
        };

        // Execute
        let none = DaemonConfig::parse(&with("")).expect("no projects");
        let both = DaemonConfig::parse(&with("implement_in = [\"acme/lib\", \"acme/app\"]\nopen_pull_requests = 1"))
            .expect("two projects");
        let refused = [
            "implement_in = [\"acme/other\"]",
            "implement_in = [\"acme/app\", \"acme/app\"]",
            "implement_in = [\"acme/app\"]\nnetwork = \"none\"",
            "open_pull_requests = 0",
        ]
        .map(|fields| DaemonConfig::parse(&with(fields)).expect_err(fields).to_string());

        // Assert
        let allowed = |config: &DaemonConfig| -> Vec<String> {
            config.projects_changed_by(&config.archons[0]).map(|project| project.repo.clone()).collect()
        };
        assert_eq!((allowed(&none), none.archons[0].open_pull_requests), (Vec::new(), 3));
        assert_eq!((allowed(&both).len(), both.archons[0].open_pull_requests), (2, 1));
        assert!(both.archons[0].may_change("acme/lib") && !both.archons[0].may_change("acme/other"));
        for (error, reason) in refused.iter().zip(["acme/other", "twice", "network", "open_pull_requests"]) {
            assert!(error.contains("archons.herald") && error.contains(reason), "{error}");
        }
    }

    #[test]
    fn a_config_that_names_an_old_sandbox_profile_says_what_to_write_instead() {
        for profile in ["read_only", "workspace", "unsandboxed"] {
            // Execute
            let error = DaemonConfig::parse(&format!("[archons.herald]\nsandbox = \"{profile}\"\n"))
                .expect_err(profile)
                .to_string();

            // Assert
            for named in ["archons.herald.sandbox", "implement_in", "read_only_paths"] {
                assert!(error.contains(named), "{error}");
            }
            assert!(!error.contains("config migrate"), "{error}");
        }
    }

    #[test]
    fn archon_validation_checks_boundary_values_and_candidates() {
        // Setup
        let equal_windows = r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1

[archons.herald]
[archons.herald.wake]
settle_secs = 600
max_wait_secs = 600
reoffer_after_secs = 3600
reoffer_window_secs = 3600

[[role_slots]]
role = "herald"
harness = "claude"
model = "sonnet"
daytime_slots = 1
nighttime_slots = 0

[[role_slots]]
role = "herald"
harness = "claude"
model = "opus"
daytime_slots = 0
nighttime_slots = 1
"#;
        let bad_settle = "[archons.h]\n[archons.h.wake]\nsettle_secs = 700\nmax_wait_secs = 600\n";
        let bad_reoffer = "[archons.h]\n[archons.h.wake]\nreoffer_after_secs = 7201\nreoffer_window_secs = 7200\n";
        let bad_sched_empty = "[archons.h]\n[archons.h.schedule]\n";
        let bad_sched_zero = "[archons.h]\n[archons.h.schedule]\nevery_minutes = 0\n";
        let bad_sched_hour = "[archons.h]\n[archons.h.schedule]\ndaily_hours = [24]\n";
        let bad_ro_rel = "[archons.h]\nread_only_paths = [\"relative/path\"]\n";
        let bad_watch_events = "[archons.h]\n[archons.h.watch.factory]\nevents = []\n";
        let bad_watch_repo = "[archons.h]\n[archons.h.watch.factory]\nrepos = [\"no-slash\"]\n";
        let bad_watch_empty_owner = "[archons.h]\n[archons.h.watch.factory]\nrepos = [\" /repo\"]\n";
        let bad_watch_empty_name = "[archons.h]\n[archons.h.watch.factory]\nrepos = [\"owner/ \"]\n";
        let valid_hour_23_and_chars = "[archons.my_archon-2]\n[archons.my_archon-2.schedule]\ndaily_hours = [23]\n[archons.my_archon-2.watch.factory]\nrepos = [\"owner/repo\"]\n";
        let bad_name_char = "[archons.\"a$b\"]\n";
        let exact_32 = format!("[archons.{}]\n", "a".repeat(32));
        let over_32 = format!("[archons.{}]\n", "a".repeat(33));

        // Execute
        let cfg = DaemonConfig::parse(equal_windows).expect("equal bounds valid");
        let day = cfg.archon_candidates("herald", 12);
        let night = cfg.archon_candidates("herald", 2);
        let other = cfg.archon_candidates("other", 12);

        // Assert
        assert_eq!(day.len(), 1);
        assert_eq!(day[0].model, "sonnet");
        assert_eq!(night.len(), 1);
        assert_eq!(night[0].model, "opus");
        assert!(other.is_empty());
        assert!(DaemonConfig::parse(valid_hour_23_and_chars).is_ok());
        assert!(DaemonConfig::parse(&exact_32).is_ok());
        assert!(DaemonConfig::parse(&over_32).is_err());
        for bad in [
            bad_settle,
            bad_reoffer,
            bad_sched_empty,
            bad_sched_zero,
            bad_sched_hour,
            bad_ro_rel,
            bad_watch_events,
            bad_watch_repo,
            bad_watch_empty_owner,
            bad_watch_empty_name,
            bad_name_char,
        ] {
            assert!(DaemonConfig::parse(bad).is_err(), "expected invalid config:\n{bad}");
        }
    }
}
