//! Machine-level configuration for `[archons.<name>]` (long-lived persistent agents) in `~/.config/egregore/config.toml`.

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::keyed::Keyed;
use crate::share::{CpuShare, MemoryShare};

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

/// Isolation profile applied when launching an archon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxProfileConfig {
    /// Gives the archon a dedicated writable workspace directory under `$XDG_STATE_HOME/egregore/archons/<name>/`.
    Workspace,
    /// Runs the archon with a read-only filesystem and ephemeral `/tmp`.
    #[default]
    ReadOnly,
    /// Runs the archon with normal user permissions outside `bwrap`.
    Unsandboxed,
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

/// Per-archon wake, write, turn duration, and spend limits under `[archons.<name>.budget]`.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchonBudgetConfig {
    /// Maximum wakes permitted per UTC day before holding further wakes.
    #[serde(default = "default_max_wakes_per_day")]
    pub max_wakes_per_day: u32,
    /// Maximum outbound writes permitted per hour (0 disables the write cap).
    #[serde(default = "default_max_writes_per_hour")]
    pub max_writes_per_hour: u32,
    /// Maximum duration in seconds allowed for a single turn.
    #[serde(default = "default_max_turn_secs")]
    pub max_turn_secs: u64,
    /// Optional per-turn spend cap in US dollars forwarded to harnesses that support it.
    pub max_budget_usd: Option<f64>,
}

impl Eq for ArchonBudgetConfig {}

impl Default for ArchonBudgetConfig {
    fn default() -> Self {
        Self {
            max_wakes_per_day: default_max_wakes_per_day(),
            max_writes_per_hour: default_max_writes_per_hour(),
            max_turn_secs: default_max_turn_secs(),
            max_budget_usd: None,
        }
    }
}

/// Fields under one `[archons.<name>]` table in `~/.config/egregore/config.toml`.
///
/// An archon is a long-lived persistent agent that tends a domain (such as a repository, inbox, or schedule).
/// `aeon` is the built-in resident archon configured under `[aeon]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchonFields {
    /// Execution lifecycle: `on_demand` (warm daemon-owned stdio worker). `resident` is reserved for `[aeon]`.
    #[serde(default)]
    lifecycle: ArchonLifecycleConfig,
    /// Filesystem isolation profile for the archon process. Defaults to `read_only`.
    #[serde(default)]
    sandbox: SandboxProfileConfig,
    /// Network namespace policy for sandboxed runs. Defaults to `host` so harnesses can reach model APIs.
    #[serde(default)]
    network: NetworkPolicyConfig,
    /// Reasoning effort passed to the harness when no `[[role_slots]]` entry overrides it.
    #[serde(default)]
    effort: String,
    /// Optional path to a markdown file supplying the archon's standing system prompt.
    prompt_file: Option<PathBuf>,
    /// Additional host files or directories (such as local repository checkouts) mounted read-only inside the sandbox.
    #[serde(default)]
    read_only_paths: Vec<PathBuf>,
    /// Optional event-source subscriptions (for example `[archons.<name>.watch.factory]`).
    #[serde(default)]
    watch: ArchonWatchConfig,
    /// Seconds an `on_demand` worker stays warm after a turn before hibernating (0 means cold single-turn).
    #[serde(default = "default_idle_ttl_secs")]
    idle_ttl_secs: u64,
    /// Context token threshold at which the wake envelope asks the archon to prepare a handoff note.
    #[serde(default = "default_handoff_warn_tokens")]
    handoff_warn_tokens: u64,
    /// Context token threshold at which the daemon triggers a handoff turn and rotates to a fresh session.
    #[serde(default = "default_handoff_max_tokens")]
    handoff_max_tokens: u64,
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
    /// Wake, outbound write, turn duration, and optional spend caps.
    #[serde(default)]
    budget: ArchonBudgetConfig,
}

/// Configured archon (long-lived persistent agent) parsed from `[archons.<name>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonConfig {
    pub name: String,
    pub lifecycle: ArchonLifecycleConfig,
    pub sandbox: SandboxProfileConfig,
    pub network: NetworkPolicyConfig,
    pub effort: String,
    pub prompt_file: Option<PathBuf>,
    pub read_only_paths: Vec<PathBuf>,
    pub watch: ArchonWatchConfig,
    pub idle_ttl_secs: u64,
    pub handoff_warn_tokens: u64,
    pub handoff_max_tokens: u64,
    pub swarm_grants: Vec<SwarmCapabilityConfig>,
    pub cpu_share: Option<CpuShare>,
    pub memory_share: Option<MemoryShare>,
    pub schedule: Option<ArchonScheduleConfig>,
    pub wake: ArchonWakeConfig,
    pub budget: ArchonBudgetConfig,
}

impl Keyed for ArchonConfig {
    type Fields = ArchonFields;

    fn from_keyed(name: String, fields: ArchonFields) -> Self {
        Self {
            name,
            lifecycle: fields.lifecycle,
            sandbox: fields.sandbox,
            network: fields.network,
            effort: fields.effort,
            prompt_file: fields.prompt_file,
            read_only_paths: fields.read_only_paths,
            watch: fields.watch,
            idle_ttl_secs: fields.idle_ttl_secs,
            handoff_warn_tokens: fields.handoff_warn_tokens,
            handoff_max_tokens: fields.handoff_max_tokens,
            swarm_grants: fields.swarm_grants,
            cpu_share: fields.cpu_share,
            memory_share: fields.memory_share,
            schedule: fields.schedule,
            wake: fields.wake,
            budget: fields.budget,
        }
    }
}

impl ArchonConfig {
    /// Validates archon naming, token thresholds, schedules, wake windows, and budget bounds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if any invariant fails.
    pub fn validate(&self) -> Result<()> {
        validate_custom_archon_name(&self.name)?;
        if self.lifecycle == ArchonLifecycleConfig::Resident {
            return Err(Error::Config(format!(
                "[archons.{}] lifecycle = \"resident\" is reserved for the built-in [aeon]; configured archons must use lifecycle = \"on_demand\"",
                self.name
            )));
        }
        if self.handoff_warn_tokens >= self.handoff_max_tokens {
            return Err(Error::Config(format!(
                "[archons.{}] handoff_warn_tokens ({}) must be less than handoff_max_tokens ({})",
                self.name, self.handoff_warn_tokens, self.handoff_max_tokens
            )));
        }
        if self.wake.settle_secs > self.wake.max_wait_secs {
            return Err(Error::Config(format!(
                "[archons.{}.wake] settle_secs ({}) must not exceed max_wait_secs ({})",
                self.name, self.wake.settle_secs, self.wake.max_wait_secs
            )));
        }
        if self.wake.reoffer_after_secs > self.wake.reoffer_window_secs {
            return Err(Error::Config(format!(
                "[archons.{}.wake] reoffer_after_secs ({}) must not exceed reoffer_window_secs ({})",
                self.name, self.wake.reoffer_after_secs, self.wake.reoffer_window_secs
            )));
        }
        if let Some(schedule) = &self.schedule {
            if schedule.every_minutes.is_none() && schedule.daily_hours.is_empty() {
                return Err(Error::Config(format!(
                    "[archons.{}.schedule] must set every_minutes or daily_hours",
                    self.name
                )));
            }
            if schedule.every_minutes == Some(0) {
                return Err(Error::Config(format!(
                    "[archons.{}.schedule] every_minutes must be greater than zero",
                    self.name
                )));
            }
            if let Some(&bad_hour) = schedule.daily_hours.iter().find(|&&hour| hour > 23) {
                return Err(Error::Config(format!(
                    "[archons.{}.schedule] daily_hours entry {bad_hour} must be in 0..=23",
                    self.name
                )));
            }
        }
        if self.budget.max_turn_secs == 0 {
            return Err(Error::Config(format!(
                "[archons.{}.budget] max_turn_secs must be greater than zero",
                self.name
            )));
        }
        if let Some(usd) = self.budget.max_budget_usd
            && (!usd.is_finite() || usd <= 0.0)
        {
            return Err(Error::Config(format!(
                "[archons.{}.budget] max_budget_usd must be a finite positive number",
                self.name
            )));
        }
        for path in &self.read_only_paths {
            let raw = path.to_string_lossy();
            if raw.trim().is_empty() {
                return Err(Error::Config(format!(
                    "[archons.{}] read_only_paths entries must not be empty",
                    self.name
                )));
            }
            if !path.is_absolute() && !raw.starts_with("~/") {
                return Err(Error::Config(format!(
                    "[archons.{}] read_only_paths entry `{raw}` must be absolute or start with `~/`",
                    self.name
                )));
            }
        }
        if let Some(watch) = &self.watch.factory {
            if watch.events.is_empty() {
                return Err(Error::Config(format!("[archons.{}.watch.factory] events must not be empty", self.name)));
            }
            for repo in &watch.repos {
                let parts: Vec<&str> = repo.split('/').collect();
                if parts.len() != 2 || parts[0].trim().is_empty() || parts[1].trim().is_empty() {
                    return Err(Error::Config(format!(
                        "[archons.{}.watch.factory] repo `{repo}` must be in `owner/repo` form",
                        self.name
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Checks that `name` is a valid non-reserved custom archon name (`[a-z0-9][a-z0-9_-]{0,31}`).
///
/// # Errors
///
/// Returns [`Error::Config`] if the name is malformed or collides with a reserved role.
pub fn validate_custom_archon_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 32 {
        return Err(Error::Config(format!("archon name `{name}` must be 1 to 32 characters long")));
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(Error::Config("archon name must not be empty".to_owned()));
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(Error::Config(format!("archon name `{name}` must start with an ASCII lowercase letter or digit")));
    }
    if !chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-') {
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

fn default_factory_watch_events() -> Vec<FactoryWatchEventConfig> {
    vec![FactoryWatchEventConfig::PrMerged, FactoryWatchEventConfig::PrClosed]
}

const fn default_idle_ttl_secs() -> u64 {
    3_000
}

const fn default_handoff_warn_tokens() -> u64 {
    250_000
}

const fn default_handoff_max_tokens() -> u64 {
    300_000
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

const fn default_max_wakes_per_day() -> u32 {
    48
}

const fn default_max_writes_per_hour() -> u32 {
    16
}

const fn default_max_turn_secs() -> u64 {
    600
}

#[cfg(test)]
mod tests {
    use crate::machine::DaemonConfig;

    use super::{
        ArchonLifecycleConfig, FactoryWatchEventConfig, FactoryWatchPriorityConfig, NetworkPolicyConfig,
        SandboxProfileConfig, SwarmCapabilityConfig,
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
sandbox = "workspace"
network = "host"
effort = "medium"
read_only_paths = ["~/dev/projects/egregore"]
swarm_grants = ["observe", "mailbox_ingress"]

[archons.herald.watch.factory]
repos = ["xarillian/egregore"]

[archons.herald.schedule]
every_minutes = 60
daily_hours = [8, 20]

[archons.herald.wake]
settle_secs = 120
max_wait_secs = 600

[archons.herald.budget]
max_wakes_per_day = 24
max_budget_usd = 2.5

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
        assert_eq!(herald.sandbox, SandboxProfileConfig::Workspace);
        assert_eq!(herald.network, NetworkPolicyConfig::Host);
        assert_eq!(herald.swarm_grants, [SwarmCapabilityConfig::Observe, SwarmCapabilityConfig::MailboxIngress]);
        assert_eq!(herald.read_only_paths.len(), 1);
        let watch = herald.watch.factory.as_ref().expect("watch.factory");
        assert_eq!(watch.repos, ["xarillian/egregore"]);
        assert_eq!(watch.events, [FactoryWatchEventConfig::PrMerged, FactoryWatchEventConfig::PrClosed]);
        assert_eq!(watch.priority, FactoryWatchPriorityConfig::Waking);
        assert_eq!(herald.budget.max_wakes_per_day, 24);
    }

    #[test]
    fn archon_validation_rejects_reserved_names_and_inverted_thresholds() {
        // Setup
        let reserved = "[archons.aeon]\n";
        let resident = "[archons.herald]\nlifecycle = \"resident\"\n";
        let inverted = "[archons.herald]\nhandoff_warn_tokens = 300000\nhandoff_max_tokens = 250000\n";
        let aeon_grants = "[aeon]\nswarm_grants = [\"observe\"]\n";

        // Execute / Assert
        assert!(DaemonConfig::parse(reserved).expect_err("reserved").to_string().contains("reserved"));
        assert!(DaemonConfig::parse(resident).expect_err("resident").to_string().contains("on_demand"));
        assert!(DaemonConfig::parse(inverted).expect_err("inverted").to_string().contains("handoff_warn_tokens"));
        assert!(DaemonConfig::parse(aeon_grants).expect_err("aeon grants").to_string().contains("fixed in code"));
        let default_net = DaemonConfig::parse("[archons.herald]\n").expect("default net");
        assert_eq!(default_net.archons[0].network, NetworkPolicyConfig::Host);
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
[archons.herald.budget]
max_turn_secs = 60
max_budget_usd = 1.0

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
        let bad_turn = "[archons.h]\n[archons.h.budget]\nmax_turn_secs = 0\n";
        let bad_budget = "[archons.h]\n[archons.h.budget]\nmax_budget_usd = 0.0\n";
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
            bad_turn,
            bad_budget,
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
