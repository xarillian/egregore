//! Domain specifications for persistent agents: lifecycle, sandbox profile,
//! capability grants, schedules, wake policies, budgets, and prompt composition.

use std::collections::BTreeSet;
use std::fmt;

use egregore_contracts::{Error, PromptSection, Result};
use jiff::Timestamp;
use jiff::tz::TimeZone;

const RESERVED_AGENT_NAMES: [&str; 6] = ["spec", "implementation", "daemon", "operator", "swarm", "factory"];

/// Execution lifecycle for a persistent agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AgentLifecycle {
    /// Long-lived interactive pane kept alive by the daemon.
    Resident,
    /// Daemon-owned stdio worker started on demand, held warm, and hibernated when idle.
    OnDemand,
}

impl AgentLifecycle {
    /// Returns the canonical wire and SQLite representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Resident => "resident",
            Self::OnDemand => "on_demand",
        }
    }

    /// Parses a canonical lifecycle string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not name a known lifecycle.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "resident" => Ok(Self::Resident),
            "on_demand" => Ok(Self::OnDemand),
            other => Err(Error::Validation(format!("unknown agent lifecycle `{other}`"))),
        }
    }
}

impl fmt::Display for AgentLifecycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Durable runtime state of a persistent agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArchonState {
    Sleeping,
    Starting,
    Working,
    WarmIdle,
    Attached,
    Error,
}

impl ArchonState {
    /// Returns the canonical wire and SQLite representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sleeping => "sleeping",
            Self::Starting => "starting",
            Self::Working => "working",
            Self::WarmIdle => "warm_idle",
            Self::Attached => "attached",
            Self::Error => "error",
        }
    }

    /// Parses a canonical state string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not name a known state.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "sleeping" => Ok(Self::Sleeping),
            "starting" => Ok(Self::Starting),
            "working" => Ok(Self::Working),
            "warm_idle" => Ok(Self::WarmIdle),
            "attached" => Ok(Self::Attached),
            "error" => Ok(Self::Error),
            other => Err(Error::Validation(format!("unknown persistent agent state `{other}`"))),
        }
    }

    /// Returns whether the agent currently owns an active turn or interactive attachment.
    #[must_use]
    pub const fn is_busy(self) -> bool {
        match self {
            Self::Starting | Self::Working | Self::Attached => true,
            Self::Sleeping | Self::WarmIdle | Self::Error => false,
        }
    }
}

impl fmt::Display for ArchonState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Isolation profile applied when launching an agent process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SandboxProfile {
    Worktree,
    Workspace,
    ReadOnly,
    Unsandboxed,
}

impl SandboxProfile {
    /// Returns the canonical string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::Workspace => "workspace",
            Self::ReadOnly => "read_only",
            Self::Unsandboxed => "unsandboxed",
        }
    }

    /// Parses a sandbox profile name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` is not a recognized profile.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "worktree" => Ok(Self::Worktree),
            "workspace" => Ok(Self::Workspace),
            "read_only" => Ok(Self::ReadOnly),
            "unsandboxed" => Ok(Self::Unsandboxed),
            other => Err(Error::Validation(format!("unknown sandbox profile `{other}`"))),
        }
    }
}

impl fmt::Display for SandboxProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Network namespace policy for sandboxed persistent agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NetworkPolicy {
    /// Isolates the sandbox from network access with `--unshare-net`.
    None,
    /// Shares the host network namespace.
    Host,
}

impl NetworkPolicy {
    /// Returns the canonical string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Host => "host",
        }
    }

    /// Parses a network policy name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` is not `none` or `host`.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "none" => Ok(Self::None),
            "host" => Ok(Self::Host),
            other => Err(Error::Validation(format!("unknown network policy `{other}`"))),
        }
    }
}

/// Whether a persistent agent consumes a harness slot while working.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlotMode {
    HoldsSlot,
    Slotless,
}

/// Individual RPC capability granted on a per-agent swarm socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SwarmCapability {
    Observe,
    Logs,
    DaemonControl,
    SwarmControl,
    MailboxIngress,
}

impl SwarmCapability {
    /// Lists every swarm capability in canonical order.
    pub const ALL: [Self; 5] =
        [Self::Observe, Self::Logs, Self::DaemonControl, Self::SwarmControl, Self::MailboxIngress];

    /// Returns the canonical `snake_case` name of the capability.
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

    /// Parses a `snake_case` capability name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not match a known capability.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "observe" => Ok(Self::Observe),
            "logs" => Ok(Self::Logs),
            "daemon_control" => Ok(Self::DaemonControl),
            "swarm_control" => Ok(Self::SwarmControl),
            "mailbox_ingress" => Ok(Self::MailboxIngress),
            other => Err(Error::Validation(format!("unknown swarm capability `{other}`"))),
        }
    }
}

impl fmt::Display for SwarmCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Attenuated capability set attached to a per-agent swarm socket.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwarmGrants(BTreeSet<SwarmCapability>);

impl SwarmGrants {
    /// Returns an empty grant set (default for servitors and unconfigured persistent agents).
    #[must_use]
    pub fn empty() -> Self {
        Self(BTreeSet::new())
    }

    /// Returns the code-fixed capability set granted to the built-in `aeon` agent.
    #[must_use]
    pub fn aeon() -> Self {
        Self(SwarmCapability::ALL.into_iter().collect())
    }

    /// Builds a grant set from an iterator of capabilities.
    #[must_use]
    pub fn from_capabilities(capabilities: impl IntoIterator<Item = SwarmCapability>) -> Self {
        Self(capabilities.into_iter().collect())
    }

    /// Returns whether `capability` is granted.
    #[must_use]
    pub fn allows(&self, capability: SwarmCapability) -> bool {
        self.0.contains(&capability)
    }

    /// Returns whether no capabilities are granted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the number of granted capabilities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Iterates over granted capabilities in deterministic order.
    pub fn iter(&self) -> impl Iterator<Item = SwarmCapability> + '_ {
        self.0.iter().copied()
    }
}

/// Validates a persistent agent identifier against naming and reservation rules.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `name` is empty, longer than 32 bytes, contains disallowed
/// characters, does not start with an ASCII lowercase letter or digit, or collides with a reserved name.
pub fn validate_archon_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 32 {
        return Err(Error::Validation(format!("persistent agent name `{name}` must be 1 to 32 characters long")));
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(Error::Validation("persistent agent name must not be empty".to_owned()));
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(Error::Validation(format!(
            "persistent agent name `{name}` must start with an ASCII lowercase letter or digit"
        )));
    }
    if !chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-') {
        return Err(Error::Validation(format!(
            "persistent agent name `{name}` may contain only lowercase ASCII letters, digits, `_`, and `-`"
        )));
    }
    if RESERVED_AGENT_NAMES.contains(&name) {
        return Err(Error::Validation(format!("persistent agent name `{name}` is reserved")));
    }
    Ok(())
}

/// Typed wake schedule supporting fixed intervals and local wall-clock hours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleSpec {
    pub every_minutes: Option<u32>,
    pub daily_hours: Vec<u8>,
}

impl ScheduleSpec {
    /// Checks that at least one schedule field is populated and every value is in range.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if both fields are empty, `every_minutes` is 0, or any hour exceeds 23.
    pub fn validate(&self) -> Result<()> {
        if self.every_minutes.is_none() && self.daily_hours.is_empty() {
            return Err(Error::Validation("schedule must set `every_minutes` or `daily_hours`".to_owned()));
        }
        if self.every_minutes == Some(0) {
            return Err(Error::Validation("schedule `every_minutes` must be at least 1".to_owned()));
        }
        if let Some(&bad_hour) = self.daily_hours.iter().find(|&&hour| hour > 23) {
            return Err(Error::Validation(format!("schedule `daily_hours` entry {bad_hour} exceeds 23")));
        }
        Ok(())
    }

    /// Computes the next UTC epoch second strictly after `anchor_secs` when a scheduled tick comes due.
    ///
    /// Missed intervals collapse to the latest missed boundary so downtime never causes a catch-up storm.
    #[must_use]
    pub fn next_due_at(&self, anchor_secs: u64, now_secs: u64, tz: &TimeZone) -> Option<u64> {
        let interval_due = self.every_minutes.and_then(|minutes| {
            let period = u64::from(minutes).checked_mul(60)?;
            if period == 0 {
                return None;
            }
            let first_due = anchor_secs.saturating_add(period);
            if now_secs >= first_due {
                // Collapse any missed periods into the most recent elapsed boundary.
                let elapsed = now_secs.saturating_sub(anchor_secs);
                let completed_steps = elapsed / period;
                Some(anchor_secs.saturating_add(completed_steps.saturating_mul(period)))
            } else {
                Some(first_due)
            }
        });

        let daily_due = self.next_daily_due_at(anchor_secs, now_secs, tz);

        match (interval_due, daily_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn next_daily_due_at(&self, anchor_secs: u64, now_secs: u64, tz: &TimeZone) -> Option<u64> {
        if self.daily_hours.is_empty() {
            return None;
        }
        let mut sorted_hours = self.daily_hours.clone();
        sorted_hours.sort_unstable();
        sorted_hours.dedup();

        let now_i64 = i64::try_from(now_secs).ok()?;
        let today = tz.to_datetime(Timestamp::from_second(now_i64).ok()?).date();
        let yesterday = today.yesterday().ok()?;
        let tomorrow = today.tomorrow().ok()?;

        // Check candidate wall-clock boundaries across yesterday, today, and tomorrow so timezone offsets
        // and late-night crossings always find both the latest missed slot and the next upcoming slot.
        let mut latest_missed: Option<u64> = None;
        let mut next_future: Option<u64> = None;
        for date in [yesterday, today, tomorrow] {
            for &hour in &sorted_hours {
                let Ok(hour_i8) = i8::try_from(hour) else {
                    continue;
                };
                let Ok(candidate) = tz.to_timestamp(date.at(hour_i8, 0, 0, 0)) else {
                    continue;
                };
                let Ok(epoch) = u64::try_from(candidate.as_second()) else {
                    continue;
                };
                if epoch <= anchor_secs {
                    continue;
                }
                if epoch <= now_secs {
                    latest_missed = Some(latest_missed.map_or(epoch, |prev| prev.max(epoch)));
                } else {
                    next_future = Some(next_future.map_or(epoch, |prev| prev.min(epoch)));
                }
            }
        }
        latest_missed.or(next_future)
    }
}

/// Coalescing, pacing, retry, and silent-run reoffer parameters for a persistent agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakePolicy {
    pub settle_secs: u64,
    pub max_wait_secs: u64,
    pub pairwise_base_secs: u64,
    pub pairwise_reset_secs: u64,
    pub max_retry_attempts: u32,
    pub reoffer_after_secs: u64,
    pub reoffer_window_secs: u64,
    pub max_reoffers_per_day: u32,
}

impl Default for WakePolicy {
    fn default() -> Self {
        Self {
            settle_secs: 600,
            max_wait_secs: 2_700,
            pairwise_base_secs: 1_200,
            pairwise_reset_secs: 21_600,
            max_retry_attempts: 3,
            reoffer_after_secs: 2_700,
            reoffer_window_secs: 7_200,
            max_reoffers_per_day: 12,
        }
    }
}

impl WakePolicy {
    /// Checks internal invariants on settle, pacing, and reoffer windows.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `settle_secs > max_wait_secs` or `reoffer_after_secs > reoffer_window_secs`.
    pub fn validate(&self) -> Result<()> {
        if self.settle_secs > self.max_wait_secs {
            return Err(Error::Validation(format!(
                "wake `settle_secs` ({}) must not exceed `max_wait_secs` ({})",
                self.settle_secs, self.max_wait_secs
            )));
        }
        if self.reoffer_after_secs > self.reoffer_window_secs {
            return Err(Error::Validation(format!(
                "wake `reoffer_after_secs` ({}) must not exceed `reoffer_window_secs` ({})",
                self.reoffer_after_secs, self.reoffer_window_secs
            )));
        }
        Ok(())
    }
}

/// Per-agent wake, write, turn duration, and spend caps.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentBudget {
    pub max_wakes_per_day: u32,
    pub max_writes_per_hour: u32,
    pub max_turn_secs: u64,
    pub max_budget_usd: Option<f64>,
}

impl Default for AgentBudget {
    fn default() -> Self {
        Self { max_wakes_per_day: 48, max_writes_per_hour: 16, max_turn_secs: 600, max_budget_usd: None }
    }
}

impl AgentBudget {
    /// Validates budget limits.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `max_turn_secs` is 0 or `max_budget_usd` is non-positive or non-finite.
    pub fn validate(&self) -> Result<()> {
        if self.max_turn_secs == 0 {
            return Err(Error::Validation("budget `max_turn_secs` must be at least 1".to_owned()));
        }
        if let Some(usd) = self.max_budget_usd
            && (!usd.is_finite() || usd <= 0.0)
        {
            return Err(Error::Validation("budget `max_budget_usd` must be a finite positive number".to_owned()));
        }
        Ok(())
    }
}

/// Observed rolling budget consumption supplied to [`crate::wake::WakeEvaluator`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BudgetUsage {
    pub wakes_today: u32,
    pub writes_this_hour: u32,
    pub reoffers_today: u32,
    pub refused_wakes_today: u32,
}

/// Full runtime specification of one persistent agent.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchonSpec {
    pub name: String,
    pub lifecycle: AgentLifecycle,
    pub sandbox: SandboxProfile,
    pub network: NetworkPolicy,
    pub slot_mode: SlotMode,
    pub idle_ttl_secs: u64,
    pub handoff_warn_tokens: u64,
    pub handoff_max_tokens: u64,
    pub grants: SwarmGrants,
    pub schedule: Option<ScheduleSpec>,
    pub wake: WakePolicy,
    pub budget: AgentBudget,
}

impl ArchonSpec {
    /// Constructs the built-in contractual specification for `aeon`.
    #[must_use]
    pub fn builtin_aeon(watch_minutes: u32) -> Self {
        Self {
            name: "aeon".to_owned(),
            lifecycle: AgentLifecycle::Resident,
            sandbox: SandboxProfile::Unsandboxed,
            network: NetworkPolicy::Host,
            slot_mode: SlotMode::Slotless,
            idle_ttl_secs: 0,
            handoff_warn_tokens: 250_000,
            handoff_max_tokens: 300_000,
            grants: SwarmGrants::aeon(),
            schedule: if watch_minutes > 0 {
                Some(ScheduleSpec { every_minutes: Some(watch_minutes), daily_hours: Vec::new() })
            } else {
                None
            },
            wake: WakePolicy { settle_secs: 0, max_wait_secs: 0, ..WakePolicy::default() },
            budget: AgentBudget { max_wakes_per_day: 240, max_writes_per_hour: 0, ..AgentBudget::default() },
        }
    }

    /// Validates every invariant on the specification.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] on invalid names, token thresholds, schedules, wake windows, or budgets.
    pub fn validate(&self) -> Result<()> {
        validate_archon_name(&self.name)?;
        if self.handoff_warn_tokens >= self.handoff_max_tokens {
            return Err(Error::Validation(format!(
                "agent `{}` `handoff_warn_tokens` ({}) must be strictly less than `handoff_max_tokens` ({})",
                self.name, self.handoff_warn_tokens, self.handoff_max_tokens
            )));
        }
        if let Some(schedule) = &self.schedule {
            schedule.validate()?;
        }
        self.wake.validate()?;
        self.budget.validate()?;
        Ok(())
    }
}

/// Composes a standing prompt from a base template, sorted domain sections, and optional CLI help text.
#[must_use]
pub fn compose_standing_prompt(base: &str, sections: &[PromptSection], cli_reference: Option<&str>) -> String {
    let mut ordered: Vec<&PromptSection> = sections.iter().filter(|s| !s.body.trim().is_empty()).collect();
    ordered.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));

    let mut parts = Vec::new();
    let base_trimmed = base.trim();
    if !base_trimmed.is_empty() {
        parts.push(base_trimmed.to_owned());
    }
    for section in ordered {
        parts.push(section.body.trim().to_owned());
    }
    if let Some(cli) = cli_reference.map(str::trim).filter(|text| !text.is_empty()) {
        parts.push(format!("## CLI reference\n\n```\n{cli}\n```"));
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use jiff::tz::TimeZone;

    use super::{
        AgentBudget, AgentLifecycle, ArchonSpec, ArchonState, NetworkPolicy, PromptSection, SandboxProfile,
        ScheduleSpec, SlotMode, SwarmCapability, SwarmGrants, WakePolicy, compose_standing_prompt,
        validate_archon_name,
    };

    #[test]
    fn validates_agent_names_and_rejects_reserved_or_malformed_ones() {
        // Setup
        let valid = ["aeon", "delvetown", "repo_gardener-1", "a", "x0123456789012345678901234567890"];
        let invalid = [
            "",
            "-leading",
            "_leading",
            "UpperCase",
            "has space",
            "dot.name",
            "a01234567890123456789012345678901",
            "spec",
            "implementation",
            "daemon",
            "operator",
            "swarm",
            "factory",
        ];

        // Execute / Assert
        for name in valid {
            assert!(validate_archon_name(name).is_ok(), "expected `{name}` to be valid");
        }
        for name in invalid {
            assert!(validate_archon_name(name).is_err(), "expected `{name}` to be rejected");
        }
    }

    #[test]
    fn enum_parse_and_as_str_round_trip_and_reject_unknown_values() {
        // Setup / Execute / Assert
        for lifecycle in [AgentLifecycle::Resident, AgentLifecycle::OnDemand] {
            assert_eq!(AgentLifecycle::parse(lifecycle.as_str()).expect("parse"), lifecycle);
            assert_eq!(lifecycle.to_string(), lifecycle.as_str());
        }
        assert!(AgentLifecycle::parse("ephemeral").is_err());

        for state in [
            ArchonState::Sleeping,
            ArchonState::Starting,
            ArchonState::Working,
            ArchonState::WarmIdle,
            ArchonState::Attached,
            ArchonState::Error,
        ] {
            assert_eq!(ArchonState::parse(state.as_str()).expect("parse"), state);
            assert_eq!(state.to_string(), state.as_str());
        }
        assert!(ArchonState::Starting.is_busy());
        assert!(ArchonState::Working.is_busy());
        assert!(ArchonState::Attached.is_busy());
        assert!(!ArchonState::Sleeping.is_busy());
        assert!(!ArchonState::WarmIdle.is_busy());
        assert!(!ArchonState::Error.is_busy());
        assert!(ArchonState::parse("paused").is_err());

        for profile in
            [SandboxProfile::Worktree, SandboxProfile::Workspace, SandboxProfile::ReadOnly, SandboxProfile::Unsandboxed]
        {
            assert_eq!(SandboxProfile::parse(profile.as_str()).expect("parse"), profile);
            assert_eq!(profile.to_string(), profile.as_str());
        }
        assert!(SandboxProfile::parse("container").is_err());

        for network in [NetworkPolicy::None, NetworkPolicy::Host] {
            assert_eq!(NetworkPolicy::parse(network.as_str()).expect("parse"), network);
        }
        assert!(NetworkPolicy::parse("bridge").is_err());

        for cap in SwarmCapability::ALL {
            assert_eq!(SwarmCapability::parse(cap.as_str()).expect("parse"), cap);
            assert_eq!(cap.to_string(), cap.as_str());
        }
        assert!(SwarmCapability::parse("admin").is_err());
    }

    #[test]
    fn swarm_grants_distinguishes_empty_configured_and_aeon_sets() {
        // Setup
        let empty = SwarmGrants::empty();
        let observer = SwarmGrants::from_capabilities([SwarmCapability::Observe, SwarmCapability::Logs]);
        let aeon = SwarmGrants::aeon();

        // Execute / Assert
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert!(!empty.allows(SwarmCapability::Observe));

        assert!(!observer.is_empty());
        assert_eq!(observer.len(), 2);
        assert!(observer.allows(SwarmCapability::Observe));
        assert!(observer.allows(SwarmCapability::Logs));
        assert!(!observer.allows(SwarmCapability::DaemonControl));
        assert_eq!(observer.iter().collect::<Vec<_>>(), vec![SwarmCapability::Observe, SwarmCapability::Logs]);

        assert_eq!(aeon.len(), SwarmCapability::ALL.len());
        for cap in SwarmCapability::ALL {
            assert!(aeon.allows(cap));
        }
    }

    #[test]
    fn interval_schedule_collapses_missed_boundaries_into_latest_elapsed_tick() {
        // Setup
        let schedule = ScheduleSpec { every_minutes: Some(15), daily_hours: Vec::new() };
        let tz = TimeZone::UTC;

        // Execute
        let upcoming = schedule.next_due_at(1_000, 1_200, &tz);
        let exact = schedule.next_due_at(1_000, 1_900, &tz);
        let missed_three = schedule.next_due_at(1_000, 4_000, &tz);

        // Assert
        assert_eq!(upcoming, Some(1_900));
        assert_eq!(exact, Some(1_900));
        assert_eq!(missed_three, Some(3_700));
    }

    #[test]
    fn daily_hours_schedule_finds_missed_or_next_wall_clock_boundary() {
        // Setup: 2026-12-19T00:00:00Z = 1797638400
        let day_start = 1_797_638_400_u64;
        let schedule = ScheduleSpec { every_minutes: None, daily_hours: vec![20, 8] };
        let tz = TimeZone::UTC;

        // Execute: anchor at 07:00, now at 07:30 -> next is 08:00
        let before_eight = schedule.next_due_at(day_start + 7 * 3600, day_start + 7 * 3600 + 1800, &tz);
        // anchor at 07:00, now at 21:00 -> 08:00 and 20:00 both missed, collapse to 20:00
        let missed_two = schedule.next_due_at(day_start + 7 * 3600, day_start + 21 * 3600, &tz);
        // anchor at 20:00, now at 21:00 -> next is tomorrow 08:00
        let tomorrow_eight = schedule.next_due_at(day_start + 20 * 3600, day_start + 21 * 3600, &tz);

        // Assert
        assert_eq!(before_eight, Some(day_start + 8 * 3600));
        assert_eq!(missed_two, Some(day_start + 20 * 3600));
        assert_eq!(tomorrow_eight, Some(day_start + 32 * 3600));
    }

    #[test]
    fn spec_validation_enforces_token_schedule_wake_and_budget_invariants() {
        // Setup
        let base = ArchonSpec::builtin_aeon(15);

        // Execute / Assert
        assert!(base.validate().is_ok());

        let mut bad_tokens = base.clone();
        bad_tokens.handoff_warn_tokens = 300_000;
        bad_tokens.handoff_max_tokens = 300_000;
        assert!(bad_tokens.validate().is_err());

        let mut bad_wake = base.clone();
        bad_wake.wake = WakePolicy { settle_secs: 900, max_wait_secs: 600, ..WakePolicy::default() };
        assert!(bad_wake.validate().is_err());

        let mut bad_reoffer = base.clone();
        bad_reoffer.wake =
            WakePolicy { reoffer_after_secs: 8_000, reoffer_window_secs: 7_200, ..WakePolicy::default() };
        assert!(bad_reoffer.validate().is_err());

        let mut bad_schedule_empty = base.clone();
        bad_schedule_empty.schedule = Some(ScheduleSpec { every_minutes: None, daily_hours: Vec::new() });
        assert!(bad_schedule_empty.validate().is_err());

        let mut bad_schedule_zero = base.clone();
        bad_schedule_zero.schedule = Some(ScheduleSpec { every_minutes: Some(0), daily_hours: Vec::new() });
        assert!(bad_schedule_zero.validate().is_err());

        let mut valid_schedule_hour_23 = base.clone();
        valid_schedule_hour_23.schedule = Some(ScheduleSpec { every_minutes: None, daily_hours: vec![23] });
        assert!(valid_schedule_hour_23.validate().is_ok());

        let mut bad_schedule_hour = base.clone();
        bad_schedule_hour.schedule = Some(ScheduleSpec { every_minutes: None, daily_hours: vec![24] });
        assert!(bad_schedule_hour.validate().is_err());

        let mut bad_budget_turn = base.clone();
        bad_budget_turn.budget = AgentBudget { max_turn_secs: 0, ..AgentBudget::default() };
        assert!(bad_budget_turn.validate().is_err());

        let mut valid_budget_usd = base.clone();
        valid_budget_usd.budget = AgentBudget { max_budget_usd: Some(2.5), ..AgentBudget::default() };
        assert!(valid_budget_usd.validate().is_ok());

        let mut bad_budget_nan = base.clone();
        bad_budget_nan.budget = AgentBudget { max_budget_usd: Some(f64::NAN), ..AgentBudget::default() };
        assert!(bad_budget_nan.validate().is_err());

        let mut bad_budget_usd = base.clone();
        bad_budget_usd.budget = AgentBudget { max_budget_usd: Some(-1.0), ..AgentBudget::default() };
        assert!(bad_budget_usd.validate().is_err());

        let zero_watch_aeon = ArchonSpec::builtin_aeon(0);
        assert!(zero_watch_aeon.schedule.is_none());
        assert_eq!(zero_watch_aeon.slot_mode, SlotMode::Slotless);
        assert_eq!(zero_watch_aeon.budget.max_wakes_per_day, 240);
        assert_eq!(zero_watch_aeon.budget.max_writes_per_hour, 0);
    }

    #[test]
    fn composes_standing_prompt_in_deterministic_order() {
        // Setup
        let sections = vec![
            PromptSection { id: "z-extra".to_owned(), order: 20, body: "## Extra\nDetails".to_owned() },
            PromptSection { id: "blank".to_owned(), order: 5, body: "   ".to_owned() },
            PromptSection { id: "factory".to_owned(), order: 10, body: "## Factory\nDuties".to_owned() },
        ];

        // Execute
        let prompt = compose_standing_prompt("# Base\nCore", &sections, Some("egregore [COMMAND]"));

        // Assert
        assert_eq!(
            prompt,
            "# Base\nCore\n\n## Factory\nDuties\n\n## Extra\nDetails\n\n## CLI reference\n\n```\negregore [COMMAND]\n```"
        );
    }
}
