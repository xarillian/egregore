//! Pure wake evaluation engine and durable record types for persistent agents.

use std::collections::BTreeSet;
use std::fmt;

use egregore_contracts::{Error, Result};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::pacing::{PacingRecord, PairwisePacer};
use crate::persistent::{AgentLifecycle, ArchonSpec, ArchonState, SlotMode, WakeUsage};

const BUSY_RETRY_SECS: u64 = 30;
const BASE_RETRY_DELAY_SECS: u64 = 300;

/// Priority class of a queued mailbox item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MailboxPriority {
    /// Eligible to wake a sleeping agent.
    Waking,
    /// Piggybacked onto the next scheduled or waking turn without initiating a wake alone.
    Passive,
}

impl MailboxPriority {
    /// Returns the canonical SQLite and wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Waking => "waking",
            Self::Passive => "passive",
        }
    }

    /// Parses a priority string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` is not `waking` or `passive`.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "waking" => Ok(Self::Waking),
            "passive" => Ok(Self::Passive),
            other => Err(Error::Validation(format!("unknown mailbox priority `{other}`"))),
        }
    }
}

/// Lifecycle state of one mailbox item in `archon_mailbox`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MailboxStatus {
    Pending,
    InFlight,
    Answered,
    Dismissed,
    Expired,
}

impl MailboxStatus {
    /// Returns the canonical SQLite and wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InFlight => "in_flight",
            Self::Answered => "answered",
            Self::Dismissed => "dismissed",
            Self::Expired => "expired",
        }
    }

    /// Parses a mailbox status string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` is not a recognized status.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "in_flight" => Ok(Self::InFlight),
            "answered" => Ok(Self::Answered),
            "dismissed" => Ok(Self::Dismissed),
            "expired" => Ok(Self::Expired),
            other => Err(Error::Validation(format!("unknown mailbox status `{other}`"))),
        }
    }
}

/// Explicit terminal disposition recorded when an agent resolves a mailbox item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemClosure {
    Answered,
    Dismissed,
}

impl ItemClosure {
    /// Returns the corresponding [`MailboxStatus`].
    #[must_use]
    pub const fn to_status(self) -> MailboxStatus {
        match self {
            Self::Answered => MailboxStatus::Answered,
            Self::Dismissed => MailboxStatus::Dismissed,
        }
    }

    /// Returns the canonical wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.to_status().as_str()
    }

    /// Parses a closure disposition string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` is not `answered` or `dismissed`.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "answered" => Ok(Self::Answered),
            "dismissed" => Ok(Self::Dismissed),
            other => Err(Error::Validation(format!("unknown item closure `{other}`"))),
        }
    }
}

/// Provenance role of the author who produced a mailbox item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PeerRole {
    Operator,
    Servitor,
    Aeon,
    Archon,
    Bridge,
    System,
    Unknown,
}

impl PeerRole {
    /// Returns the canonical string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Servitor => "servitor",
            Self::Aeon => "aeon",
            Self::Archon => "archon",
            Self::Bridge => "bridge",
            Self::System => "system",
            Self::Unknown => "unknown",
        }
    }

    /// Parses a peer role string, mapping unrecognized non-empty strings to [`Self::Unknown`].
    #[must_use]
    pub fn parse_lossy(raw: &str) -> Self {
        match raw {
            "operator" => Self::Operator,
            "servitor" => Self::Servitor,
            "aeon" => Self::Aeon,
            "archon" => Self::Archon,
            "bridge" => Self::Bridge,
            "system" => Self::System,
            _ => Self::Unknown,
        }
    }

    /// Returns whether the role represents the trusted human operator.
    #[must_use]
    pub const fn is_operator(self) -> bool {
        matches!(self, Self::Operator)
    }

    /// Returns whether the role represents another agent whose wakes count against `agent_wakes_per_day`.
    #[must_use]
    pub const fn is_other_agent(self) -> bool {
        matches!(self, Self::Servitor | Self::Aeon | Self::Archon)
    }
}

/// Whether a wake counts against `agent_wakes_per_day`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WakeSource {
    /// Initiated solely by a servitor, the aeon, or another archon.
    OtherAgent,
    /// Initiated by the operator, an event, a schedule, an alarm, a retry, a reoffer, or a mixed batch.
    Exempt,
}

impl WakeSource {
    /// Returns the canonical SQLite and wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OtherAgent => "other_agent",
            Self::Exempt => "exempt",
        }
    }

    /// Parses a wake source string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` is not `other_agent` or `exempt`.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "other_agent" => Ok(Self::OtherAgent),
            "exempt" => Ok(Self::Exempt),
            other => Err(Error::Validation(format!("unknown wake source `{other}`"))),
        }
    }
}

impl fmt::Display for WakeSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Display for PeerRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cause that initiated a persistent agent wake batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TriggerKind {
    Mailbox,
    Schedule,
    Alarm,
    Manual,
    Retry,
    Reoffer,
}

impl TriggerKind {
    /// Returns the canonical SQLite and wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mailbox => "mailbox",
            Self::Schedule => "schedule",
            Self::Alarm => "alarm",
            Self::Manual => "manual",
            Self::Retry => "retry",
            Self::Reoffer => "reoffer",
        }
    }

    /// Parses a trigger kind string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not match a known trigger kind.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "mailbox" => Ok(Self::Mailbox),
            "schedule" => Ok(Self::Schedule),
            "alarm" => Ok(Self::Alarm),
            "manual" => Ok(Self::Manual),
            "retry" => Ok(Self::Retry),
            "reoffer" => Ok(Self::Reoffer),
            other => Err(Error::Validation(format!("unknown trigger kind `{other}`"))),
        }
    }
}

impl fmt::Display for TriggerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Outcome recorded for one persistent agent wake batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BatchOutcome {
    Running,
    Completed,
    Failed,
    RateLimited,
    Silent,
}

impl BatchOutcome {
    /// Returns the canonical SQLite and wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::RateLimited => "rate_limited",
            Self::Silent => "silent",
        }
    }

    /// Parses a batch outcome string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` is not a recognized outcome.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "rate_limited" => Ok(Self::RateLimited),
            "silent" => Ok(Self::Silent),
            other => Err(Error::Validation(format!("unknown batch outcome `{other}`"))),
        }
    }
}

/// Status of an `archon_alarms` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlarmStatus {
    Pending,
    Fired,
    Cancelled,
}

impl AlarmStatus {
    /// Returns the canonical SQLite spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Fired => "fired",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parses an alarm status string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` is not a recognized status.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "fired" => Ok(Self::Fired),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(Error::Validation(format!("unknown alarm status `{other}`"))),
        }
    }
}

/// Verification status of an outbound action in `archon_action_ledger`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionStatus {
    Recorded,
    Verified,
    Failed,
}

impl ActionStatus {
    /// Returns the canonical SQLite spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Recorded => "recorded",
            Self::Verified => "verified",
            Self::Failed => "failed",
        }
    }

    /// Parses an action status string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` is not a recognized status.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "recorded" => Ok(Self::Recorded),
            "verified" => Ok(Self::Verified),
            "failed" => Ok(Self::Failed),
            other => Err(Error::Validation(format!("unknown action status `{other}`"))),
        }
    }
}

/// Durable row stored in `archons`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonRecord {
    pub name: String,
    pub lifecycle: AgentLifecycle,
    pub state: ArchonState,
    pub terminal_address: Option<String>,
    pub active_session_id: Option<String>,
    pub session_harness: Option<String>,
    pub session_model: Option<String>,
    pub last_context_tokens: u64,
    pub last_wake_at: Option<u64>,
    pub last_turn_ended_at: Option<u64>,
    pub consecutive_failures: u32,
    /// Wakes refused on `refused_day_utc`, which [`Self::refused_wakes_on`] compares with the day asked about.
    pub refused_wakes: u32,
    pub refused_day_utc: Option<String>,
    pub updated_at: u64,
    /// When the archon left the config, or `None` while the config defines it.
    pub retired_at: Option<u64>,
}

impl ArchonRecord {
    /// Returns the session that the archon goes on with on `harness`. A session of another harness cannot be resumed there.
    #[must_use]
    pub fn session_on(&self, harness: &str) -> Option<&str> {
        self.active_session_id.as_deref().filter(|_| self.session_harness.as_deref().is_none_or(|own| own == harness))
    }

    /// Returns how many wakes were refused on the UTC day of `epoch_secs`, as far as the record's last refusal tells.
    #[must_use]
    pub fn refused_wakes_on(&self, epoch_secs: u64) -> u32 {
        if self.refused_day_utc.as_deref() == Some(utc_day(epoch_secs).as_str()) { self.refused_wakes } else { 0 }
    }
}

/// Returns the UTC day of `epoch_secs`, such as `2026-12-19`. A time past the year 9999 reads as 1970-01-01.
#[must_use]
pub fn utc_day(epoch_secs: u64) -> String {
    let at = i64::try_from(epoch_secs).ok().and_then(|secs| Timestamp::from_second(secs).ok());
    TimeZone::UTC.to_datetime(at.unwrap_or(Timestamp::UNIX_EPOCH)).date().to_string()
}

/// The source of the mailbox items about an archon's own pull requests, which close when a turn on them completes.
pub const PULL_REQUEST_SOURCE: &str = "pull_request";

/// Durable row stored in `archon_mailbox`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxItem {
    pub id: String,
    pub agent_name: String,
    pub source: String,
    pub dedupe_key: String,
    pub priority: MailboxPriority,
    pub peer_id: Option<String>,
    pub peer_role: Option<PeerRole>,
    pub thread_id: Option<String>,
    pub reply_channel: Option<String>,
    pub title: String,
    pub body: String,
    pub payload_json: String,
    pub arrived_at: u64,
    pub next_eligible_at: u64,
    pub batch_id: Option<String>,
    pub status: MailboxStatus,
    pub close_reason: Option<String>,
    pub closed_at: Option<u64>,
    pub reoffer_count: u32,
}

/// Durable row stored in `archon_wake_batches`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeBatchRecord {
    pub batch_id: String,
    pub agent_name: String,
    pub trigger_kind: TriggerKind,
    pub source: WakeSource,
    pub fired_at: u64,
    pub finished_at: Option<u64>,
    pub outcome: BatchOutcome,
    pub attempt: u32,
    pub answered_count: u32,
    pub dismissed_count: u32,
    pub untouched_count: u32,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub cost_microusd: u64,
    pub error_text: Option<String>,
    /// What the terminal had counted when the wake went to it, or `None` before that.
    pub start: Option<WakeStart>,
}

/// What an archon's terminal had counted when a wake went to it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeStart {
    /// The turns that had ended in the terminal.
    pub turns: u64,
    /// The cost of the harness's session so far, in millionths of a US dollar.
    pub cost_microusd: u64,
}

impl WakeStart {
    /// Returns what the session cost since this start, now that the harness counts `counted` for it. The harness counts
    /// from zero again when it resumes a session, so a lower count is all from after the start.
    #[must_use]
    pub fn cost_until(self, counted: u64) -> u64 {
        counted.checked_sub(self.cost_microusd).unwrap_or(counted)
    }
}

impl WakeBatchRecord {
    /// Returns whether this batch ran cleanly with waking items left untouched and zero explicit dispositions.
    #[must_use]
    pub const fn is_silent_untouched(&self) -> bool {
        let acted = self.answered_count.saturating_add(self.dismissed_count);
        matches!(self.outcome, BatchOutcome::Silent | BatchOutcome::Completed) && acted == 0 && self.untouched_count > 0
    }
}

/// Durable row stored in `archon_schedules`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentScheduleState {
    pub agent_name: String,
    pub launched_at: u64,
    pub last_fired_at: Option<u64>,
    pub last_boundary: u64,
    pub next_due_at: Option<u64>,
}

/// Durable row stored in `archon_alarms`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentAlarm {
    pub id: String,
    pub agent_name: String,
    pub fire_at: u64,
    pub reason: String,
    pub created_by: String,
    pub status: AlarmStatus,
    pub created_at: u64,
}

/// Durable row stored in `archon_briefings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentBriefing {
    pub id: String,
    pub agent_name: String,
    pub brief_key: String,
    pub body: String,
    pub expires_at: Option<u64>,
    pub created_at: u64,
}

/// Durable row stored in `archon_muted_peers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutedPeer {
    pub agent_name: String,
    pub peer_id: String,
    pub reason: String,
    pub created_at: u64,
}

/// Durable row stored in `archon_action_ledger`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionLedgerEntry {
    pub id: String,
    pub agent_name: String,
    pub batch_id: Option<String>,
    pub action_kind: String,
    pub target_ref: String,
    pub status: ActionStatus,
    pub detail_json: String,
    pub created_at: u64,
}

/// Whether the agent's harness slot pool can currently admit another turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotAvailability {
    Open,
    Full {
        retry_at: u64,
    },
    /// Agents are at their shared memory limit, so none starts, whether or not it takes a slot.
    AtMemoryLimit {
        retry_at: u64,
    },
    /// The operator has a turn running or an unsent draft in the archon's terminal.
    TerminalInUse {
        retry_at: u64,
    },
}

/// How the turn of a wake ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    Success,
    /// The turn did not end by itself, or the harness did not start.
    Error,
    RateLimited,
}

/// The tokens that the turn of a wake used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnUsage {
    /// The tokens that the model read outside its cache, cache writes included.
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
}

/// Current cooldown state for the agent's candidate harness and model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CooldownState {
    Ready,
    HarnessCooling { until: u64 },
    ModelCooling { until: u64 },
}

/// Explicit manual wake request from the operator or another archon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualWakeRequest {
    pub reason: String,
    pub source: WakeSource,
}

/// Whether the wake envelope should instruct the archon to inspect `archon_action_ledger` before writing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerCheckHint {
    NotNeeded,
    CheckBeforeWriting,
}

/// Reason a ready or pending wake is held instead of dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HoldReason {
    AgentBusy,
    TerminalInUse,
    Settling,
    Paced,
    SlotUnavailable,
    AtMemoryLimit,
    HarnessCooling,
    ModelCooling,
    AgentWakeLimit,
}

impl HoldReason {
    /// Returns whether this hold counts as an infrastructure or limit refusal for daily observability.
    #[must_use]
    pub const fn is_refusal(self) -> bool {
        match self {
            Self::SlotUnavailable
            | Self::AtMemoryLimit
            | Self::HarnessCooling
            | Self::ModelCooling
            | Self::AgentWakeLimit => true,
            Self::AgentBusy | Self::TerminalInUse | Self::Settling | Self::Paced => false,
        }
    }

    /// Returns whether the archon wakes at the time that the hold gives. Any other hold gives the time at which the
    /// daemon looks again, and at the limit of wakes by other agents the schedule can wake the archon before it.
    #[must_use]
    pub const fn ends_with_a_wake(self) -> bool {
        match self {
            Self::Settling | Self::Paced | Self::HarnessCooling | Self::ModelCooling => true,
            Self::AgentBusy
            | Self::TerminalInUse
            | Self::SlotUnavailable
            | Self::AtMemoryLimit
            | Self::AgentWakeLimit => false,
        }
    }
}

/// Concrete execution plan returned when [`WakeEvaluator::evaluate`] decides to wake an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakePlan {
    pub trigger: TriggerKind,
    pub source: WakeSource,
    pub waking_items: Vec<MailboxItem>,
    pub passive_items: Vec<MailboxItem>,
    pub muted_count: usize,
    pub paced_count: usize,
    pub next_paced_at: Option<u64>,
    pub retry_attempt: u32,
    pub reoffer_batch_id: Option<String>,
    pub alarm_ids: Vec<String>,
    /// Fired alarm `(id, reason)` pairs rendered into the wake envelope.
    pub alarm_reasons: Vec<(String, String)>,
    pub manual_reason: Option<String>,
    pub previous_batch: Option<WakeBatchRecord>,
    pub ledger_check: LedgerCheckHint,
}

/// Pure outcome of evaluating one persistent agent's wake policy at a point in time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeDecision {
    Sleep { next_check_at: Option<u64> },
    Hold { reason: HoldReason, retry_at: u64 },
    Wake(Box<WakePlan>),
}

/// Pure snapshot of all inputs needed to evaluate whether a persistent agent should wake.
#[derive(Debug, Clone)]
pub struct AgentWakeContext<'a> {
    pub spec: &'a ArchonSpec,
    pub agent_state: ArchonState,
    pub pending_items: &'a [MailboxItem],
    pub schedule_next_due_at: Option<u64>,
    pub pending_alarms: &'a [AgentAlarm],
    pub pacing_records: &'a [PacingRecord],
    pub muted_peers: &'a BTreeSet<String>,
    pub latest_batch: Option<&'a WakeBatchRecord>,
    pub slot_availability: SlotAvailability,
    pub cooldown_state: CooldownState,
    pub wake_usage: WakeUsage,
    pub manual_wake: Option<&'a ManualWakeRequest>,
    pub now_epoch_secs: u64,
    /// Epoch second of the next midnight in the system time zone.
    pub next_local_day_start: u64,
}

/// Pure, zero-I/O wake policy evaluator for persistent agents.
#[derive(Debug, Clone, Copy, Default)]
pub struct WakeEvaluator;

impl WakeEvaluator {
    /// Evaluates wake eligibility, coalescing, pairwise pacing, retries, silent reoffers, schedules,
    /// reserved alarms, and backpressure without mutating external state.
    #[must_use]
    pub fn evaluate(ctx: &AgentWakeContext<'_>) -> WakeDecision {
        // 1. Single-writer serialization.
        if ctx.agent_state.is_busy() {
            return WakeDecision::Hold {
                reason: HoldReason::AgentBusy,
                retry_at: ctx.now_epoch_secs.saturating_add(BUSY_RETRY_SECS),
            };
        }

        // 2 & 3. Quiet list filtering + pairwise pacing classification.
        let classified = classify_pending_items(ctx);
        let mut next_check_at = classified.earliest_deferred_at;
        let limit_reached = agent_wake_limit_reached(ctx);

        // 4 & 5. Select highest-priority ready trigger.
        let mut candidate_plan: Option<WakePlan> = None;
        let mut held_agent_manual = false;

        if let Some(manual) = ctx.manual_wake {
            if manual.source == WakeSource::OtherAgent && limit_reached {
                held_agent_manual = true;
            } else {
                let mut waking = classified.operator_items.clone();
                waking.extend(classified.fresh_non_operator.iter().cloned());
                waking.extend(classified.reoffered_or_retried.iter().cloned());
                let source = if manual.source == WakeSource::OtherAgent && all_other_agents(&waking) {
                    WakeSource::OtherAgent
                } else {
                    WakeSource::Exempt
                };
                candidate_plan = Some(build_plan(
                    ctx,
                    &classified,
                    PlanSeed {
                        trigger: TriggerKind::Manual,
                        source,
                        waking_items: waking,
                        retry_attempt: 1,
                        reoffer_batch_id: None,
                        alarm_ids: Vec::new(),
                        alarm_reasons: Vec::new(),
                        manual_reason: Some(manual.reason.clone()),
                        ledger_check: LedgerCheckHint::NotNeeded,
                    },
                ));
            }
        }

        if candidate_plan.is_none()
            && let Some(batch) = ctx.latest_batch
            && matches!(batch.outcome, BatchOutcome::Failed | BatchOutcome::RateLimited)
            && batch.attempt < ctx.spec.wake.max_retry_attempts
        {
            let shift = batch.attempt.saturating_sub(1);
            let multiplier = 1_u64.checked_shl(shift).unwrap_or(u64::MAX);
            let delay = BASE_RETRY_DELAY_SECS.saturating_mul(multiplier);
            let retry_at = batch.finished_at.unwrap_or(batch.fired_at).saturating_add(delay);
            if ctx.now_epoch_secs >= retry_at {
                let mut waking = classified.operator_items.clone();
                waking.extend(classified.reoffered_or_retried.iter().cloned());
                waking.extend(classified.fresh_non_operator.iter().cloned());
                candidate_plan = Some(build_plan(
                    ctx,
                    &classified,
                    PlanSeed {
                        trigger: TriggerKind::Retry,
                        source: WakeSource::Exempt,
                        waking_items: waking,
                        retry_attempt: batch.attempt.saturating_add(1),
                        reoffer_batch_id: None,
                        alarm_ids: Vec::new(),
                        alarm_reasons: Vec::new(),
                        manual_reason: None,
                        ledger_check: LedgerCheckHint::CheckBeforeWriting,
                    },
                ));
            } else {
                next_check_at = min_opt(next_check_at, Some(retry_at));
            }
        }

        if candidate_plan.is_none() && !classified.operator_items.is_empty() {
            let mut waking = classified.operator_items.clone();
            waking.extend(classified.fresh_non_operator.iter().cloned());
            waking.extend(classified.reoffered_or_retried.iter().cloned());
            let ledger_check = if waking.iter().any(|item| item.batch_id.is_some()) {
                LedgerCheckHint::CheckBeforeWriting
            } else {
                LedgerCheckHint::NotNeeded
            };
            candidate_plan = Some(build_plan(
                ctx,
                &classified,
                PlanSeed {
                    trigger: TriggerKind::Mailbox,
                    source: WakeSource::Exempt,
                    waking_items: waking,
                    retry_attempt: 1,
                    reoffer_batch_id: None,
                    alarm_ids: Vec::new(),
                    alarm_reasons: Vec::new(),
                    manual_reason: None,
                    ledger_check,
                },
            ));
        }

        let settle_ready_at = settle_deadline(&classified.fresh_non_operator, &ctx.spec.wake);
        if candidate_plan.is_none()
            && let Some(ready_at) = settle_ready_at
            && ctx.now_epoch_secs >= ready_at
        {
            let mut waking = classified.fresh_non_operator.clone();
            waking.extend(classified.reoffered_or_retried.iter().cloned());
            let source = if !waking.is_empty() && all_other_agents(&waking) {
                WakeSource::OtherAgent
            } else {
                WakeSource::Exempt
            };
            let ledger_check = if waking.iter().any(|item| item.batch_id.is_some()) {
                LedgerCheckHint::CheckBeforeWriting
            } else {
                LedgerCheckHint::NotNeeded
            };
            candidate_plan = Some(build_plan(
                ctx,
                &classified,
                PlanSeed {
                    trigger: TriggerKind::Mailbox,
                    source,
                    waking_items: waking,
                    retry_attempt: 1,
                    reoffer_batch_id: None,
                    alarm_ids: Vec::new(),
                    alarm_reasons: Vec::new(),
                    manual_reason: None,
                    ledger_check,
                },
            ));
        }

        if candidate_plan.is_none()
            && let Some(batch) = ctx.latest_batch
            && batch.is_silent_untouched()
            && ctx.wake_usage.reoffers_today < ctx.spec.wake.max_reoffers_per_day
        {
            let reoffer_items: Vec<MailboxItem> = classified
                .reoffered_or_retried
                .iter()
                .filter(|item| item.batch_id.as_deref() == Some(batch.batch_id.as_str()) && item.reoffer_count == 0)
                .cloned()
                .collect();
            if !reoffer_items.is_empty() {
                let reoffer_at = batch.fired_at.saturating_add(ctx.spec.wake.reoffer_after_secs);
                let window_end = batch.fired_at.saturating_add(ctx.spec.wake.reoffer_window_secs);
                if ctx.now_epoch_secs >= reoffer_at && ctx.now_epoch_secs <= window_end {
                    candidate_plan = Some(build_plan(
                        ctx,
                        &classified,
                        PlanSeed {
                            trigger: TriggerKind::Reoffer,
                            source: WakeSource::Exempt,
                            waking_items: reoffer_items,
                            retry_attempt: 1,
                            reoffer_batch_id: Some(batch.batch_id.clone()),
                            alarm_ids: Vec::new(),
                            alarm_reasons: Vec::new(),
                            manual_reason: None,
                            ledger_check: LedgerCheckHint::CheckBeforeWriting,
                        },
                    ));
                } else if ctx.now_epoch_secs < reoffer_at {
                    next_check_at = min_opt(next_check_at, Some(reoffer_at));
                }
            }
        }

        if candidate_plan.is_none() {
            let mut due_alarms = Vec::new();
            let mut due_reasons = Vec::new();
            for alarm in ctx.pending_alarms {
                if alarm.status != AlarmStatus::Pending {
                    continue;
                }
                if alarm.fire_at <= ctx.now_epoch_secs {
                    due_alarms.push(alarm.id.clone());
                    due_reasons.push((alarm.id.clone(), alarm.reason.clone()));
                } else {
                    next_check_at = min_opt(next_check_at, Some(alarm.fire_at));
                }
            }
            if !due_alarms.is_empty() {
                candidate_plan = Some(build_plan(
                    ctx,
                    &classified,
                    PlanSeed {
                        trigger: TriggerKind::Alarm,
                        source: WakeSource::Exempt,
                        waking_items: Vec::new(),
                        retry_attempt: 1,
                        reoffer_batch_id: None,
                        alarm_ids: due_alarms,
                        alarm_reasons: due_reasons,
                        manual_reason: None,
                        ledger_check: LedgerCheckHint::NotNeeded,
                    },
                ));
            }
        }

        if candidate_plan.is_none()
            && ctx.spec.schedule.is_some()
            && let Some(due_at) = ctx.schedule_next_due_at
        {
            if ctx.now_epoch_secs >= due_at {
                // Piggyback previously failed/released items (with reoffer_count == 0) onto a scheduled wake so they
                // are not stranded after retry exhaustion.
                let waking: Vec<MailboxItem> =
                    classified.reoffered_or_retried.iter().filter(|item| item.reoffer_count == 0).cloned().collect();
                let ledger_check =
                    if waking.is_empty() { LedgerCheckHint::NotNeeded } else { LedgerCheckHint::CheckBeforeWriting };
                candidate_plan = Some(build_plan(
                    ctx,
                    &classified,
                    PlanSeed {
                        trigger: TriggerKind::Schedule,
                        source: WakeSource::Exempt,
                        waking_items: waking,
                        retry_attempt: 1,
                        reoffer_batch_id: None,
                        alarm_ids: Vec::new(),
                        alarm_reasons: Vec::new(),
                        manual_reason: None,
                        ledger_check,
                    },
                ));
            } else {
                next_check_at = min_opt(next_check_at, Some(due_at));
            }
        }

        let Some(plan) = candidate_plan else {
            // An alarm, a retry, or the schedule can wake the archon before the hold ends.
            let hold = |reason, until: u64| WakeDecision::Hold {
                reason,
                retry_at: next_check_at.map_or(until, |next| next.min(until)),
            };
            if let Some(ready_at) = settle_ready_at {
                return hold(HoldReason::Settling, ready_at);
            }
            if let Some(paced_at) = classified.next_paced_at {
                return hold(HoldReason::Paced, paced_at);
            }
            if classified.held_agent_items > 0 || held_agent_manual {
                return WakeDecision::Hold { reason: HoldReason::AgentWakeLimit, retry_at: ctx.next_local_day_start };
            }
            return WakeDecision::Sleep { next_check_at };
        };

        // 6. Backpressure (hold, never drop).
        if let Some(hold) = check_backpressure(ctx) {
            return hold;
        }

        WakeDecision::Wake(Box::new(plan))
    }
}

struct ClassifiedItems {
    operator_items: Vec<MailboxItem>,
    fresh_non_operator: Vec<MailboxItem>,
    reoffered_or_retried: Vec<MailboxItem>,
    passive_items: Vec<MailboxItem>,
    muted_count: usize,
    paced_count: usize,
    held_agent_items: usize,
    next_paced_at: Option<u64>,
    earliest_deferred_at: Option<u64>,
}

const fn agent_wake_limit_reached(ctx: &AgentWakeContext<'_>) -> bool {
    ctx.spec.agent_wakes_per_day > 0 && ctx.wake_usage.agent_wakes_today >= ctx.spec.agent_wakes_per_day
}

fn all_other_agents(items: &[MailboxItem]) -> bool {
    items.iter().all(|item| item.peer_role.is_some_and(PeerRole::is_other_agent))
}

fn classify_pending_items(ctx: &AgentWakeContext<'_>) -> ClassifiedItems {
    let mut out = ClassifiedItems {
        operator_items: Vec::new(),
        fresh_non_operator: Vec::new(),
        reoffered_or_retried: Vec::new(),
        passive_items: Vec::new(),
        muted_count: 0,
        paced_count: 0,
        held_agent_items: 0,
        next_paced_at: None,
        earliest_deferred_at: None,
    };
    let limit_reached = agent_wake_limit_reached(ctx);

    for item in ctx.pending_items {
        if item.status != MailboxStatus::Pending {
            continue;
        }
        if item.peer_id.as_deref().is_some_and(|peer| ctx.muted_peers.contains(peer)) {
            out.muted_count = out.muted_count.saturating_add(1);
            continue;
        }
        if item.priority == MailboxPriority::Passive {
            out.passive_items.push(item.clone());
            continue;
        }
        if item.next_eligible_at > ctx.now_epoch_secs {
            out.earliest_deferred_at = min_opt(out.earliest_deferred_at, Some(item.next_eligible_at));
            continue;
        }
        if item.batch_id.is_some() {
            let owned_by_latest_gated_batch = ctx.latest_batch.is_some_and(|batch| {
                item.batch_id.as_deref() == Some(batch.batch_id.as_str())
                    && (matches!(batch.outcome, BatchOutcome::Failed | BatchOutcome::RateLimited)
                        || batch.is_silent_untouched())
            });
            if item.reoffer_count > 0 || owned_by_latest_gated_batch {
                if !item.peer_role.is_some_and(PeerRole::is_operator)
                    && let Some(until) = active_pacing_until(ctx.pacing_records, item, ctx.now_epoch_secs)
                {
                    out.paced_count = out.paced_count.saturating_add(1);
                    out.next_paced_at = min_opt(out.next_paced_at, Some(until));
                    continue;
                }
                out.reoffered_or_retried.push(item.clone());
                continue;
            }
            // Items released from a completed partial batch or superseded by a newer batch return to ordinary mailbox
            // eligibility once `next_eligible_at` passes.
        }
        if item.peer_role.is_some_and(PeerRole::is_operator) {
            out.operator_items.push(item.clone());
            continue;
        }
        if let Some(until) = active_pacing_until(ctx.pacing_records, item, ctx.now_epoch_secs) {
            out.paced_count = out.paced_count.saturating_add(1);
            out.next_paced_at = min_opt(out.next_paced_at, Some(until));
            continue;
        }
        // Hold fresh messages from other agents at the daily limit so they neither move an event's settle deadline nor
        // ride along on exempt wakes.
        if limit_reached && item.peer_role.is_some_and(PeerRole::is_other_agent) {
            out.held_agent_items = out.held_agent_items.saturating_add(1);
            continue;
        }
        out.fresh_non_operator.push(item.clone());
    }
    out
}

fn active_pacing_until(records: &[PacingRecord], item: &MailboxItem, now: u64) -> Option<u64> {
    let peer = item.peer_id.as_deref()?;
    let thread = item.thread_id.as_deref()?;
    records
        .iter()
        .find(|rec| rec.peer_id == peer && rec.thread_id == thread && PairwisePacer::is_paced(rec, now))
        .map(|rec| rec.next_wake_at)
}

fn settle_deadline(items: &[MailboxItem], policy: &crate::persistent::WakePolicy) -> Option<u64> {
    let oldest = items.iter().map(|item| item.arrived_at).min()?;
    let newest = items.iter().map(|item| item.arrived_at).max()?;
    let settle_at = newest.saturating_add(policy.settle_secs);
    let max_wait_at = oldest.saturating_add(policy.max_wait_secs);
    Some(settle_at.min(max_wait_at))
}

struct PlanSeed {
    trigger: TriggerKind,
    source: WakeSource,
    waking_items: Vec<MailboxItem>,
    retry_attempt: u32,
    reoffer_batch_id: Option<String>,
    alarm_ids: Vec<String>,
    alarm_reasons: Vec<(String, String)>,
    manual_reason: Option<String>,
    ledger_check: LedgerCheckHint,
}

fn build_plan(ctx: &AgentWakeContext<'_>, classified: &ClassifiedItems, seed: PlanSeed) -> WakePlan {
    WakePlan {
        trigger: seed.trigger,
        source: seed.source,
        waking_items: seed.waking_items,
        passive_items: classified.passive_items.clone(),
        muted_count: classified.muted_count,
        paced_count: classified.paced_count,
        next_paced_at: classified.next_paced_at,
        retry_attempt: seed.retry_attempt,
        reoffer_batch_id: seed.reoffer_batch_id,
        alarm_ids: seed.alarm_ids,
        alarm_reasons: seed.alarm_reasons,
        manual_reason: seed.manual_reason,
        previous_batch: ctx.latest_batch.cloned(),
        ledger_check: seed.ledger_check,
    }
}

fn check_backpressure(ctx: &AgentWakeContext<'_>) -> Option<WakeDecision> {
    let jitter = PairwisePacer::deterministic_jitter_secs(&ctx.spec.name);
    if let SlotAvailability::AtMemoryLimit { retry_at } = ctx.slot_availability {
        return Some(WakeDecision::Hold {
            reason: HoldReason::AtMemoryLimit,
            retry_at: retry_at.saturating_add(jitter),
        });
    }
    if let SlotAvailability::TerminalInUse { retry_at } = ctx.slot_availability {
        return Some(WakeDecision::Hold { reason: HoldReason::TerminalInUse, retry_at });
    }
    match ctx.cooldown_state {
        CooldownState::Ready => {}
        CooldownState::HarnessCooling { until } => {
            return Some(WakeDecision::Hold {
                reason: HoldReason::HarnessCooling,
                retry_at: until.saturating_add(jitter),
            });
        }
        CooldownState::ModelCooling { until } => {
            return Some(WakeDecision::Hold {
                reason: HoldReason::ModelCooling,
                retry_at: until.saturating_add(jitter),
            });
        }
    }
    if ctx.spec.slot_mode == SlotMode::HoldsSlot
        && let SlotAvailability::Full { retry_at } = ctx.slot_availability
    {
        return Some(WakeDecision::Hold {
            reason: HoldReason::SlotUnavailable,
            retry_at: retry_at.saturating_add(jitter),
        });
    }
    None
}

const fn min_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => {
            if x < y {
                Some(x)
            } else {
                Some(y)
            }
        }
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use proptest::prelude::*;

    use super::{
        ActionStatus, AgentAlarm, AgentWakeContext, AlarmStatus, ArchonRecord, BatchOutcome, CooldownState, HoldReason,
        ItemClosure, LedgerCheckHint, MailboxItem, MailboxPriority, MailboxStatus, ManualWakeRequest, PeerRole,
        SlotAvailability, TriggerKind, WakeBatchRecord, WakeDecision, WakeEvaluator, WakeSource, WakeStart, utc_day,
    };
    use crate::pacing::{PacingRecord, PairwisePacer};
    use crate::persistent::{
        AgentLifecycle, ArchonSpec, ArchonState, NetworkPolicy, ScheduleSpec, SlotMode, SwarmGrants, WakePolicy,
        WakeUsage,
    };

    const NEXT_DAY: u64 = 86_400;

    #[test]
    fn yesterdays_refused_wakes_do_not_count_today() {
        // Setup
        let refused_at = 1_798_340_300;
        let record = ArchonRecord {
            name: "delvetown".to_owned(),
            lifecycle: AgentLifecycle::OnDemand,
            state: ArchonState::Sleeping,
            terminal_address: None,
            active_session_id: None,
            session_harness: None,
            session_model: None,
            last_context_tokens: 0,
            last_wake_at: None,
            last_turn_ended_at: None,
            consecutive_failures: 0,
            refused_wakes: 3,
            refused_day_utc: Some(utc_day(refused_at)),
            updated_at: refused_at,
            retired_at: None,
        };

        // Execute
        let that_day = record.refused_wakes_on(refused_at + 60);
        let next_day = record.refused_wakes_on(refused_at + 86_400);

        // Assert
        assert_eq!((that_day, next_day), (3, 0));
        assert_eq!(record.refused_day_utc.as_deref(), Some("2026-12-27"));
    }

    fn test_spec() -> ArchonSpec {
        ArchonSpec {
            name: "delvetown".to_owned(),
            lifecycle: AgentLifecycle::OnDemand,
            network: NetworkPolicy::Host,
            slot_mode: SlotMode::HoldsSlot,
            grants: SwarmGrants::empty(),
            schedule: Some(ScheduleSpec { every_minutes: Some(120), daily_hours: Vec::new() }),
            wake: WakePolicy::default(),
            agent_wakes_per_day: 20,
        }
    }

    #[test]
    fn an_archon_goes_on_with_its_session_only_on_the_harness_that_holds_it() {
        // Setup
        let archon = |session: Option<&str>, harness: Option<&str>| ArchonRecord {
            name: "delvetown".to_owned(),
            lifecycle: AgentLifecycle::OnDemand,
            state: ArchonState::Sleeping,
            terminal_address: None,
            active_session_id: session.map(str::to_owned),
            session_harness: harness.map(str::to_owned),
            session_model: None,
            last_context_tokens: 0,
            last_wake_at: None,
            last_turn_ended_at: None,
            consecutive_failures: 0,
            refused_wakes: 0,
            refused_day_utc: None,
            updated_at: 100,
            retired_at: None,
        };
        let archons = [(Some("s1"), Some("claude")), (Some("s1"), Some("pi")), (Some("s1"), None), (None, None)];

        // Execute
        let sessions =
            archons.map(|(session, harness)| archon(session, harness).session_on("claude").map(str::to_owned));

        // Assert
        assert_eq!(sessions, [Some("s1".to_owned()), None, Some("s1".to_owned()), None]);
    }

    #[test]
    fn a_wake_costs_what_the_session_added_and_all_of_a_count_that_began_again_at_zero() {
        // Setup
        let start = WakeStart { turns: 2, cost_microusd: 30 };

        // Execute
        let costs = [50, 30, 5].map(|counted| start.cost_until(counted));

        // Assert
        assert_eq!(costs, [20, 0, 5]);
    }

    fn waking_item(id: &str, peer: &str, role: PeerRole, thread: &str, arrived_at: u64) -> MailboxItem {
        MailboxItem {
            id: id.to_owned(),
            agent_name: "delvetown".to_owned(),
            source: "divining".to_owned(),
            dedupe_key: id.to_owned(),
            priority: MailboxPriority::Waking,
            peer_id: Some(peer.to_owned()),
            peer_role: Some(role),
            thread_id: Some(thread.to_owned()),
            reply_channel: Some(format!("egregore divine reply {thread}")),
            title: "Hello".to_owned(),
            body: "Ping".to_owned(),
            payload_json: "{}".to_owned(),
            arrived_at,
            next_eligible_at: arrived_at,
            batch_id: None,
            status: MailboxStatus::Pending,
            close_reason: None,
            closed_at: None,
            reoffer_count: 0,
        }
    }

    fn base_ctx<'a>(
        spec: &'a ArchonSpec,
        items: &'a [MailboxItem],
        quiet: &'a BTreeSet<String>,
        now: u64,
    ) -> AgentWakeContext<'a> {
        AgentWakeContext {
            spec,
            agent_state: ArchonState::Sleeping,
            pending_items: items,
            schedule_next_due_at: None,
            pending_alarms: &[],
            pacing_records: &[],
            muted_peers: quiet,
            latest_batch: None,
            slot_availability: SlotAvailability::Open,
            cooldown_state: CooldownState::Ready,
            wake_usage: WakeUsage::default(),
            manual_wake: None,
            now_epoch_secs: now,
            next_local_day_start: NEXT_DAY,
        }
    }

    #[test]
    fn busy_agent_holds_with_agent_busy_instead_of_overlapping_turns() {
        // Setup
        let spec = test_spec();
        let items = [waking_item("mbx-1", "xarillian", PeerRole::Operator, "thr-1", 1_000)];
        let quiet = BTreeSet::new();
        let mut ctx = base_ctx(&spec, &items, &quiet, 1_000);
        ctx.agent_state = ArchonState::Working;

        // Execute
        let decision = WakeEvaluator::evaluate(&ctx);

        // Assert
        assert_eq!(decision, WakeDecision::Hold { reason: HoldReason::AgentBusy, retry_at: 1_030 });
    }

    #[test]
    fn operator_item_bypasses_settle_and_pairwise_pacing() {
        // Setup
        let spec = test_spec();
        let items = [waking_item("mbx-1", "xarillian", PeerRole::Operator, "thr-1", 5_000)];
        let quiet = BTreeSet::new();
        let pacing = [PacingRecord {
            agent_name: "delvetown".to_owned(),
            peer_id: "xarillian".to_owned(),
            thread_id: "thr-1".to_owned(),
            consecutive_replies: 3,
            last_reply_at: 4_900,
            next_wake_at: 9_000,
        }];
        let mut ctx = base_ctx(&spec, &items, &quiet, 5_000);
        ctx.pacing_records = &pacing;

        // Execute
        let decision = WakeEvaluator::evaluate(&ctx);

        // Assert
        let WakeDecision::Wake(plan) = decision else {
            panic!("expected immediate wake, got {decision:?}");
        };
        assert_eq!(plan.trigger, TriggerKind::Mailbox);
        assert_eq!(plan.waking_items.len(), 1);
        assert_eq!(plan.waking_items[0].id, "mbx-1");
    }

    #[test]
    fn non_operator_burst_settles_and_respects_max_wait_bound() {
        // Setup
        let spec = test_spec();
        let items = [
            waking_item("mbx-1", "peer-a", PeerRole::Archon, "thr-1", 1_000),
            waking_item("mbx-2", "peer-a", PeerRole::Archon, "thr-1", 1_400),
        ];
        let quiet = BTreeSet::new();

        // Execute: at 1_800, newest (1_400) + settle (600) = 2_000, oldest (1_000) + max_wait (2_700) = 3_700
        let holding = WakeEvaluator::evaluate(&base_ctx(&spec, &items, &quiet, 1_800));
        let ready = WakeEvaluator::evaluate(&base_ctx(&spec, &items, &quiet, 2_000));

        // Continuous arrivals past max_wait still wake at oldest + max_wait (3_700)
        let burst = [
            waking_item("mbx-1", "peer-a", PeerRole::Archon, "thr-1", 1_000),
            waking_item("mbx-2", "peer-a", PeerRole::Archon, "thr-1", 3_500),
        ];
        let bounded = WakeEvaluator::evaluate(&base_ctx(&spec, &burst, &quiet, 3_700));

        // Assert
        assert_eq!(holding, WakeDecision::Hold { reason: HoldReason::Settling, retry_at: 2_000 });
        assert!(matches!(ready, WakeDecision::Wake(plan) if plan.waking_items.len() == 2));
        assert!(matches!(bounded, WakeDecision::Wake(plan) if plan.waking_items.len() == 2));
    }

    #[test]
    fn the_next_wake_covers_settling_mail_alarms_and_the_schedule() {
        // Setup
        let spec = test_spec();
        let items = [waking_item("mbx-1", "peer-a", PeerRole::Archon, "thr-1", 1_000)];
        let quiet = BTreeSet::new();
        let alarms = [AgentAlarm {
            id: "alm-1".to_owned(),
            agent_name: "delvetown".to_owned(),
            fire_at: 1_300,
            reason: "check CI".to_owned(),
            created_by: "delvetown".to_owned(),
            status: AlarmStatus::Pending,
            created_at: 900,
        }];
        let next = |items, alarms, due_at| {
            let mut ctx = base_ctx(&spec, items, &quiet, 1_100);
            (ctx.pending_alarms, ctx.schedule_next_due_at) = (alarms, due_at);
            match WakeEvaluator::evaluate(&ctx) {
                WakeDecision::Sleep { next_check_at } => next_check_at,
                WakeDecision::Hold { reason, retry_at } => reason.ends_with_a_wake().then_some(retry_at),
                WakeDecision::Wake(plan) => panic!("nothing is due yet: {plan:?}"),
            }
        };

        // Execute
        let times = [
            next(&items, &[], None),
            next(&items, &alarms, Some(1_500)),
            next(&items, &[], Some(1_200)),
            next(&[], &alarms, Some(1_500)),
            next(&[], &[], None),
        ];

        // Assert
        assert_eq!(times, [Some(1_600), Some(1_300), Some(1_200), Some(1_300), None]);
    }

    #[test]
    fn muted_peers_never_wake_and_are_counted_on_next_real_wake() {
        // Setup
        let spec = test_spec();
        let items = [waking_item("mbx-1", "noisy-bot", PeerRole::Bridge, "thr-9", 1_000)];
        let quiet = BTreeSet::from(["noisy-bot".to_owned()]);

        // Execute
        let alone = WakeEvaluator::evaluate(&base_ctx(&spec, &items, &quiet, 5_000));
        let mut with_schedule = base_ctx(&spec, &items, &quiet, 5_000);
        with_schedule.schedule_next_due_at = Some(5_000);
        let on_tick = WakeEvaluator::evaluate(&with_schedule);

        // Assert
        assert_eq!(alone, WakeDecision::Sleep { next_check_at: None });
        let WakeDecision::Wake(plan) = on_tick else {
            panic!("expected scheduled wake, got {on_tick:?}");
        };
        assert_eq!(plan.trigger, TriggerKind::Schedule);
        assert!(plan.waking_items.is_empty());
        assert_eq!(plan.muted_count, 1);
    }

    #[test]
    fn pairwise_paced_item_holds_until_backoff_expires() {
        // Setup
        let spec = test_spec();
        let items = [waking_item("mbx-1", "peer-a", PeerRole::Archon, "thr-1", 1_000)];
        let quiet = BTreeSet::new();
        let pacing = [PacingRecord {
            agent_name: "delvetown".to_owned(),
            peer_id: "peer-a".to_owned(),
            thread_id: "thr-1".to_owned(),
            consecutive_replies: 1,
            last_reply_at: 1_000,
            next_wake_at: 2_200,
        }];
        let mut ctx = base_ctx(&spec, &items, &quiet, 2_199);
        ctx.pacing_records = &pacing;

        // Execute
        let paced = WakeEvaluator::evaluate(&ctx);
        ctx.now_epoch_secs = 2_200;
        let released = WakeEvaluator::evaluate(&ctx);

        // Assert
        assert_eq!(paced, WakeDecision::Hold { reason: HoldReason::Paced, retry_at: 2_200 });
        assert!(matches!(released, WakeDecision::Wake(plan) if plan.trigger == TriggerKind::Mailbox));
    }

    #[test]
    fn failed_batch_retries_with_exponential_backoff_and_requests_ledger_check() {
        // Setup
        let spec = test_spec();
        let mut item = waking_item("mbx-1", "peer-a", PeerRole::Archon, "thr-1", 1_000);
        item.batch_id = Some("batch-1".to_owned());
        let items = [item];
        let quiet = BTreeSet::new();
        let failed = WakeBatchRecord {
            batch_id: "batch-1".to_owned(),
            agent_name: "delvetown".to_owned(),
            trigger_kind: TriggerKind::Mailbox,
            source: WakeSource::OtherAgent,
            fired_at: 2_000,
            finished_at: Some(2_010),
            outcome: BatchOutcome::RateLimited,
            attempt: 2,
            answered_count: 0,
            dismissed_count: 0,
            untouched_count: 1,
            input_tokens: 0,
            cache_read_tokens: 0,
            output_tokens: 0,
            cost_microusd: 0,
            error_text: Some("429".to_owned()),
            start: None,
        };

        // Execute: attempt 2 -> delay is 300 * 2^1 = 600s -> retry at 2_610
        let mut ctx = base_ctx(&spec, &items, &quiet, 2_609);
        ctx.latest_batch = Some(&failed);
        let waiting = WakeEvaluator::evaluate(&ctx);
        ctx.now_epoch_secs = 2_610;
        let retrying = WakeEvaluator::evaluate(&ctx);

        // Assert
        assert_eq!(waiting, WakeDecision::Sleep { next_check_at: Some(2_610) });
        let WakeDecision::Wake(plan) = retrying else {
            panic!("expected retry wake, got {retrying:?}");
        };
        assert_eq!(plan.trigger, TriggerKind::Retry);
        assert_eq!(plan.retry_attempt, 3);
        assert_eq!(plan.ledger_check, LedgerCheckHint::CheckBeforeWriting);
        assert_eq!(plan.waking_items.len(), 1);
    }

    #[test]
    fn silent_untouched_batch_reoffers_once_within_window_and_respects_daily_cap() {
        // Setup
        let spec = test_spec();
        let mut item = waking_item("mbx-1", "peer-a", PeerRole::Archon, "thr-1", 1_000);
        item.batch_id = Some("batch-1".to_owned());
        let items = [item];
        let quiet = BTreeSet::new();
        let silent = WakeBatchRecord {
            batch_id: "batch-1".to_owned(),
            agent_name: "delvetown".to_owned(),
            trigger_kind: TriggerKind::Mailbox,
            source: WakeSource::OtherAgent,
            fired_at: 2_000,
            finished_at: Some(2_050),
            outcome: BatchOutcome::Silent,
            attempt: 1,
            answered_count: 0,
            dismissed_count: 0,
            untouched_count: 1,
            input_tokens: 100,
            cache_read_tokens: 0,
            output_tokens: 20,
            cost_microusd: 10,
            error_text: None,
            start: None,
        };

        // Execute
        let mut ctx = base_ctx(&spec, &items, &quiet, 4_699);
        ctx.latest_batch = Some(&silent);
        let before_reoffer = WakeEvaluator::evaluate(&ctx);

        ctx.now_epoch_secs = 4_700;
        let in_window = WakeEvaluator::evaluate(&ctx);

        ctx.now_epoch_secs = 9_201;
        let past_window = WakeEvaluator::evaluate(&ctx);

        ctx.now_epoch_secs = 4_700;
        ctx.wake_usage.reoffers_today = spec.wake.max_reoffers_per_day;
        let cap_hit = WakeEvaluator::evaluate(&ctx);

        // Assert
        assert_eq!(before_reoffer, WakeDecision::Sleep { next_check_at: Some(4_700) });
        let WakeDecision::Wake(plan) = in_window else {
            panic!("expected reoffer wake, got {in_window:?}");
        };
        assert_eq!(plan.trigger, TriggerKind::Reoffer);
        assert_eq!(plan.reoffer_batch_id.as_deref(), Some("batch-1"));
        assert_eq!(plan.ledger_check, LedgerCheckHint::CheckBeforeWriting);
        assert_eq!(past_window, WakeDecision::Sleep { next_check_at: None });
        assert_eq!(cap_hit, WakeDecision::Sleep { next_check_at: None });
    }

    #[test]
    fn reserved_alarm_hook_fires_when_due_and_schedules_sleep_check_when_future() {
        // Setup
        let spec = test_spec();
        let quiet = BTreeSet::new();
        let alarm = AgentAlarm {
            id: "alm-1".to_owned(),
            agent_name: "delvetown".to_owned(),
            fire_at: 5_000,
            reason: "follow up".to_owned(),
            created_by: "operator".to_owned(),
            status: AlarmStatus::Pending,
            created_at: 4_000,
        };
        let alarms = [alarm];
        let mut ctx = base_ctx(&spec, &[], &quiet, 4_500);
        ctx.pending_alarms = &alarms;

        // Execute
        let future = WakeEvaluator::evaluate(&ctx);
        ctx.now_epoch_secs = 5_000;
        let due = WakeEvaluator::evaluate(&ctx);

        // Assert
        assert_eq!(future, WakeDecision::Sleep { next_check_at: Some(5_000) });
        let WakeDecision::Wake(plan) = due else {
            panic!("expected alarm wake, got {due:?}");
        };
        assert_eq!(plan.trigger, TriggerKind::Alarm);
        assert_eq!(plan.alarm_ids, vec!["alm-1".to_owned()]);
    }

    #[test]
    fn backpressure_holds_on_agent_wake_limit_cooldowns_and_full_slots_with_jitter() {
        // Setup
        let spec = test_spec();
        let agent_items = [waking_item("mbx-1", "peer-a", PeerRole::Archon, "thr-1", 10_000)];
        let op_items = [waking_item("mbx-op", "xarillian", PeerRole::Operator, "thr-1", 10_000)];
        let quiet = BTreeSet::new();
        let jitter = PairwisePacer::deterministic_jitter_secs(&spec.name);

        // Execute
        let mut under_limit = base_ctx(&spec, &agent_items, &quiet, 10_600);
        under_limit.wake_usage.agent_wakes_today = 19;
        let allowed_19 = WakeEvaluator::evaluate(&under_limit);

        let mut at_limit = base_ctx(&spec, &agent_items, &quiet, 10_600);
        at_limit.wake_usage.agent_wakes_today = 20;
        let held_20 = WakeEvaluator::evaluate(&at_limit);

        let mut unlimited_spec = spec.clone();
        unlimited_spec.agent_wakes_per_day = 0;
        let mut unlimited_ctx = base_ctx(&unlimited_spec, &agent_items, &quiet, 10_600);
        unlimited_ctx.wake_usage.agent_wakes_today = 500;
        let allowed_unlimited = WakeEvaluator::evaluate(&unlimited_ctx);

        let mut harness_ctx = base_ctx(&spec, &op_items, &quiet, 10_000);
        harness_ctx.cooldown_state = CooldownState::HarnessCooling { until: 10_500 };
        let harness_cool = WakeEvaluator::evaluate(&harness_ctx);

        let mut model_ctx = base_ctx(&spec, &op_items, &quiet, 10_000);
        model_ctx.cooldown_state = CooldownState::ModelCooling { until: 10_600 };
        let model_cool = WakeEvaluator::evaluate(&model_ctx);

        let mut slot_ctx = base_ctx(&spec, &op_items, &quiet, 10_000);
        slot_ctx.slot_availability = SlotAvailability::Full { retry_at: 10_200 };
        let slot_full = WakeEvaluator::evaluate(&slot_ctx);

        let mut slotless_spec = spec.clone();
        slotless_spec.slot_mode = SlotMode::Slotless;
        let mut slotless_ctx = base_ctx(&slotless_spec, &op_items, &quiet, 10_000);
        slotless_ctx.slot_availability = SlotAvailability::Full { retry_at: 10_200 };
        let slotless_wake = WakeEvaluator::evaluate(&slotless_ctx);

        // Assert
        assert!(matches!(allowed_19, WakeDecision::Wake(plan) if plan.source == WakeSource::OtherAgent));
        assert_eq!(held_20, WakeDecision::Hold { reason: HoldReason::AgentWakeLimit, retry_at: NEXT_DAY });
        assert!(matches!(allowed_unlimited, WakeDecision::Wake(plan) if plan.source == WakeSource::OtherAgent));
        assert_eq!(harness_cool, WakeDecision::Hold { reason: HoldReason::HarnessCooling, retry_at: 10_500 + jitter });
        assert_eq!(model_cool, WakeDecision::Hold { reason: HoldReason::ModelCooling, retry_at: 10_600 + jitter });
        assert_eq!(slot_full, WakeDecision::Hold { reason: HoldReason::SlotUnavailable, retry_at: 10_200 + jitter });
        assert!(matches!(slotless_wake, WakeDecision::Wake(plan) if plan.source == WakeSource::Exempt));
        assert!(HoldReason::AgentWakeLimit.is_refusal());
        assert!(HoldReason::HarnessCooling.is_refusal());
        assert!(HoldReason::ModelCooling.is_refusal());
        assert!(HoldReason::SlotUnavailable.is_refusal());
        assert!(!HoldReason::AgentBusy.is_refusal());
        assert!(!HoldReason::Settling.is_refusal());
        assert!(!HoldReason::Paced.is_refusal());
    }

    #[test]
    fn a_hold_that_only_looks_again_later_gives_no_time_of_a_wake() {
        // Setup
        let wakes = [HoldReason::Settling, HoldReason::Paced, HoldReason::HarnessCooling, HoldReason::ModelCooling];
        let looks_again =
            [HoldReason::AgentBusy, HoldReason::SlotUnavailable, HoldReason::AtMemoryLimit, HoldReason::AgentWakeLimit];

        // Execute
        let ends = [wakes, looks_again].map(|reasons| reasons.map(HoldReason::ends_with_a_wake));

        // Assert
        assert_eq!(ends, [[true; 4], [false; 4]]);
    }

    #[test]
    fn at_the_memory_limit_a_due_wake_is_held_in_either_slot_mode_and_an_archon_with_nothing_due_sleeps() {
        // Setup
        let holds_slot = test_spec();
        let slotless = ArchonSpec { slot_mode: SlotMode::Slotless, ..holds_slot.clone() };
        let items = [waking_item("mbx-op", "xarillian", PeerRole::Operator, "thr-1", 10_000)];
        let quiet = BTreeSet::new();
        let jitter = PairwisePacer::deterministic_jitter_secs(&holds_slot.name);
        let evaluate = |spec: &ArchonSpec, items: &[MailboxItem]| {
            let mut ctx = base_ctx(spec, items, &quiet, 10_000);
            ctx.slot_availability = SlotAvailability::AtMemoryLimit { retry_at: 10_300 };
            ctx.cooldown_state = CooldownState::HarnessCooling { until: 10_500 };
            WakeEvaluator::evaluate(&ctx)
        };

        // Execute
        let due = [&holds_slot, &slotless].map(|spec| evaluate(spec, &items));
        let nothing_due = evaluate(&slotless, &[]);

        // Assert
        let held = WakeDecision::Hold { reason: HoldReason::AtMemoryLimit, retry_at: 10_300 + jitter };
        assert_eq!(due, [held.clone(), held]);
        assert!(matches!(nothing_due, WakeDecision::Sleep { .. }), "{nothing_due:?}");
        assert!(HoldReason::AtMemoryLimit.is_refusal());
    }

    #[test]
    fn operator_event_and_schedule_wake_at_limit_without_carrying_held_agent_messages() {
        // Setup
        let spec = test_spec();
        let quiet = BTreeSet::new();
        let held_agent = waking_item("mbx-agent", "peer-a", PeerRole::Archon, "thr-a", 1_000);
        let op = waking_item("mbx-op", "xarillian", PeerRole::Operator, "thr-op", 1_200);
        let event = waking_item("mbx-evt", "memory", PeerRole::System, "thr-evt", 1_200);
        let full = WakeUsage { agent_wakes_today: 20, reoffers_today: 0 };

        // Execute
        let op_items = [held_agent.clone(), op];
        let mut op_ctx = base_ctx(&spec, &op_items, &quiet, 1_200);
        op_ctx.wake_usage = full;
        let op_decision = WakeEvaluator::evaluate(&op_ctx);

        let evt_items = [held_agent.clone(), event];
        let mut evt_ctx = base_ctx(&spec, &evt_items, &quiet, 1_800);
        evt_ctx.wake_usage = full;
        let evt_decision = WakeEvaluator::evaluate(&evt_ctx);

        let sched_items = [held_agent];
        let mut sched_ctx = base_ctx(&spec, &sched_items, &quiet, 2_000);
        sched_ctx.wake_usage = full;
        sched_ctx.schedule_next_due_at = Some(2_000);
        let sched_decision = WakeEvaluator::evaluate(&sched_ctx);

        // Assert
        let WakeDecision::Wake(op_plan) = op_decision else { panic!("expected operator wake: {op_decision:?}") };
        assert_eq!(op_plan.source, WakeSource::Exempt);
        assert_eq!(op_plan.waking_items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["mbx-op"]);

        let WakeDecision::Wake(evt_plan) = evt_decision else { panic!("expected event wake: {evt_decision:?}") };
        assert_eq!(evt_plan.source, WakeSource::Exempt);
        assert_eq!(evt_plan.waking_items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["mbx-evt"]);

        let WakeDecision::Wake(sched_plan) = sched_decision else {
            panic!("expected schedule wake: {sched_decision:?}");
        };
        assert_eq!(sched_plan.trigger, TriggerKind::Schedule);
        assert_eq!(sched_plan.source, WakeSource::Exempt);
        assert!(sched_plan.waking_items.is_empty());
    }

    #[test]
    fn retry_reoffer_alarm_and_operator_manual_still_wake_at_limit_while_agent_manual_holds() {
        // Setup
        let spec = test_spec();
        let quiet = BTreeSet::new();
        let full = WakeUsage { agent_wakes_today: 20, reoffers_today: 0 };

        let mut failed_item = waking_item("mbx-fail", "peer-a", PeerRole::Archon, "thr-1", 1_000);
        failed_item.batch_id = Some("b-fail".to_owned());
        let failed_batch = WakeBatchRecord {
            batch_id: "b-fail".to_owned(),
            agent_name: "delvetown".to_owned(),
            trigger_kind: TriggerKind::Mailbox,
            source: WakeSource::OtherAgent,
            fired_at: 1_000,
            finished_at: Some(1_010),
            outcome: BatchOutcome::Failed,
            attempt: 1,
            answered_count: 0,
            dismissed_count: 0,
            untouched_count: 1,
            input_tokens: 0,
            cache_read_tokens: 0,
            output_tokens: 0,
            cost_microusd: 0,
            error_text: Some("stalled".to_owned()),
            start: None,
        };

        let mut silent_item = waking_item("mbx-silent", "peer-a", PeerRole::Archon, "thr-2", 1_000);
        silent_item.batch_id = Some("b-silent".to_owned());
        let silent_batch = WakeBatchRecord {
            batch_id: "b-silent".to_owned(),
            outcome: BatchOutcome::Silent,
            error_text: None,
            ..failed_batch.clone()
        };

        let alarm = AgentAlarm {
            id: "alm-1".to_owned(),
            agent_name: "delvetown".to_owned(),
            fire_at: 2_000,
            reason: "check".to_owned(),
            created_by: "delvetown".to_owned(),
            status: AlarmStatus::Pending,
            created_at: 1_000,
        };
        let agent_manual = ManualWakeRequest { reason: "from archon".to_owned(), source: WakeSource::OtherAgent };
        let op_manual = ManualWakeRequest { reason: "from operator".to_owned(), source: WakeSource::Exempt };

        // Execute
        let retry_items = [failed_item];
        let mut retry_ctx = base_ctx(&spec, &retry_items, &quiet, 1_310);
        retry_ctx.latest_batch = Some(&failed_batch);
        retry_ctx.wake_usage = full;
        let retry_decision = WakeEvaluator::evaluate(&retry_ctx);

        let reoffer_items = [silent_item];
        let mut reoffer_ctx = base_ctx(&spec, &reoffer_items, &quiet, 3_700);
        reoffer_ctx.latest_batch = Some(&silent_batch);
        reoffer_ctx.wake_usage = full;
        let reoffer_decision = WakeEvaluator::evaluate(&reoffer_ctx);

        let alarms = [alarm];
        let mut alarm_ctx = base_ctx(&spec, &[], &quiet, 2_000);
        alarm_ctx.pending_alarms = &alarms;
        alarm_ctx.wake_usage = full;
        let alarm_decision = WakeEvaluator::evaluate(&alarm_ctx);

        let mut agent_manual_ctx = base_ctx(&spec, &[], &quiet, 2_000);
        agent_manual_ctx.manual_wake = Some(&agent_manual);
        agent_manual_ctx.wake_usage = full;
        let agent_manual_decision = WakeEvaluator::evaluate(&agent_manual_ctx);

        let mut op_manual_ctx = base_ctx(&spec, &[], &quiet, 2_000);
        op_manual_ctx.manual_wake = Some(&op_manual);
        op_manual_ctx.wake_usage = full;
        let op_manual_decision = WakeEvaluator::evaluate(&op_manual_ctx);

        // Assert
        assert!(matches!(
            retry_decision,
            WakeDecision::Wake(plan) if plan.trigger == TriggerKind::Retry
                && plan.source == WakeSource::Exempt
                && plan.waking_items.len() == 1
        ));
        assert!(matches!(
            reoffer_decision,
            WakeDecision::Wake(plan) if plan.trigger == TriggerKind::Reoffer
                && plan.source == WakeSource::Exempt
                && plan.waking_items.len() == 1
        ));
        assert!(matches!(
            alarm_decision,
            WakeDecision::Wake(plan) if plan.trigger == TriggerKind::Alarm && plan.source == WakeSource::Exempt
        ));
        assert_eq!(
            agent_manual_decision,
            WakeDecision::Hold { reason: HoldReason::AgentWakeLimit, retry_at: NEXT_DAY }
        );
        assert!(matches!(
            op_manual_decision,
            WakeDecision::Wake(plan) if plan.trigger == TriggerKind::Manual && plan.source == WakeSource::Exempt
        ));
    }

    #[test]
    fn manual_wake_bypasses_settle_and_carries_reason() {
        // Setup
        let spec = test_spec();
        let items = [waking_item("mbx-1", "peer-a", PeerRole::Archon, "thr-1", 10_000)];
        let quiet = BTreeSet::new();
        let manual = ManualWakeRequest { reason: "operator requested check".to_owned(), source: WakeSource::Exempt };
        let mut ctx = base_ctx(&spec, &items, &quiet, 10_005);
        ctx.manual_wake = Some(&manual);

        // Execute
        let decision = WakeEvaluator::evaluate(&ctx);

        // Assert
        let WakeDecision::Wake(plan) = decision else {
            panic!("expected manual wake, got {decision:?}");
        };
        assert_eq!(plan.trigger, TriggerKind::Manual);
        assert_eq!(plan.source, WakeSource::Exempt);
        assert_eq!(plan.manual_reason.as_deref(), Some("operator requested check"));
        assert_eq!(plan.waking_items.len(), 1);
    }

    #[test]
    fn manual_wake_from_other_agent_is_exempt_when_carrying_operator_or_event_item() {
        // Setup
        let spec = test_spec();
        let quiet = BTreeSet::new();
        let agent_manual = ManualWakeRequest { reason: "from archon".to_owned(), source: WakeSource::OtherAgent };

        // Execute
        let mut empty_ctx = base_ctx(&spec, &[], &quiet, 10_000);
        empty_ctx.manual_wake = Some(&agent_manual);
        let empty = WakeEvaluator::evaluate(&empty_ctx);

        let agent_items = [waking_item("m-agent", "peer-a", PeerRole::Archon, "t-1", 10_000)];
        let mut agent_ctx = base_ctx(&spec, &agent_items, &quiet, 10_000);
        agent_ctx.manual_wake = Some(&agent_manual);
        let only_agent = WakeEvaluator::evaluate(&agent_ctx);

        let op_items = [waking_item("m-op", "xarillian", PeerRole::Operator, "t-2", 10_000)];
        let mut op_ctx = base_ctx(&spec, &op_items, &quiet, 10_000);
        op_ctx.manual_wake = Some(&agent_manual);
        let with_operator = WakeEvaluator::evaluate(&op_ctx);

        let evt_items = [
            waking_item("m-agent", "peer-a", PeerRole::Archon, "t-1", 10_000),
            waking_item("m-evt", "memory", PeerRole::System, "t-3", 10_000),
        ];
        let mut evt_ctx = base_ctx(&spec, &evt_items, &quiet, 10_000);
        evt_ctx.manual_wake = Some(&agent_manual);
        let with_event = WakeEvaluator::evaluate(&evt_ctx);

        // Assert
        assert!(matches!(
            empty,
            WakeDecision::Wake(plan) if plan.trigger == TriggerKind::Manual && plan.source == WakeSource::OtherAgent
        ));
        assert!(matches!(
            only_agent,
            WakeDecision::Wake(plan) if plan.trigger == TriggerKind::Manual && plan.source == WakeSource::OtherAgent
        ));
        assert!(matches!(
            with_operator,
            WakeDecision::Wake(plan) if plan.trigger == TriggerKind::Manual && plan.source == WakeSource::Exempt
        ));
        assert!(matches!(
            with_event,
            WakeDecision::Wake(plan) if plan.trigger == TriggerKind::Manual && plan.source == WakeSource::Exempt
        ));
    }

    fn peer_role_strategy() -> impl Strategy<Value = PeerRole> {
        prop::sample::select(vec![
            PeerRole::Operator,
            PeerRole::Servitor,
            PeerRole::Aeon,
            PeerRole::Archon,
            PeerRole::Bridge,
            PeerRole::System,
            PeerRole::Unknown,
        ])
    }

    proptest! {
        #[test]
        fn combined_wake_states_never_carry_fresh_agent_mail_at_limit_and_count_only_pure_agent_wakes(
            roles in prop::collection::vec(peer_role_strategy(), 0..=10),
            failed_roles in prop::collection::vec(peer_role_strategy(), 0..=4),
            limit in prop_oneof![Just(0_u32), 1_u32..=25],
            offset in -5_i32..=5,
            manual_choice in prop::sample::select(vec![None, Some(WakeSource::Exempt), Some(WakeSource::OtherAgent)]),
            schedule_due in any::<bool>(),
            alarm_due in any::<bool>(),
        ) {
            // Setup
            let mut spec = test_spec();
            spec.agent_wakes_per_day = limit;
            let agent_wakes_today = if limit == 0 {
                offset.unsigned_abs()
            } else {
                u32::try_from((i64::from(limit) + i64::from(offset)).max(0)).expect("non-negative")
            };
            let limit_reached = limit > 0 && agent_wakes_today >= limit;
            let quiet = BTreeSet::new();
            let now = 10_000_u64;

            let mut items: Vec<MailboxItem> = roles
                .iter()
                .enumerate()
                .map(|(i, &role)| waking_item(&format!("m-{i}"), &format!("peer-{i}"), role, &format!("t-{i}"), 1_000))
                .collect();
            let has_failed_items = !failed_roles.is_empty();
            for (i, &role) in failed_roles.iter().enumerate() {
                let mut item =
                    waking_item(&format!("f-{i}"), &format!("fpeer-{i}"), role, &format!("ft-{i}"), 1_000);
                item.batch_id = Some("b-fail".to_owned());
                items.push(item);
            }
            let failed_batch = WakeBatchRecord {
                batch_id: "b-fail".to_owned(),
                agent_name: "delvetown".to_owned(),
                trigger_kind: TriggerKind::Mailbox,
                source: WakeSource::OtherAgent,
                fired_at: 1_000,
                finished_at: Some(1_010),
                outcome: BatchOutcome::Failed,
                attempt: 1,
                answered_count: 0,
                dismissed_count: 0,
                untouched_count: u32::try_from(failed_roles.len()).expect("len"),
                input_tokens: 0,
                cache_read_tokens: 0,
                output_tokens: 0,
                cost_microusd: 0,
                error_text: Some("failed".to_owned()),
                start: None,
            };
            let alarm = AgentAlarm {
                id: "alm-1".to_owned(),
                agent_name: "delvetown".to_owned(),
                fire_at: now,
                reason: "check".to_owned(),
                created_by: "delvetown".to_owned(),
                status: AlarmStatus::Pending,
                created_at: 1_000,
            };
            let alarms: Vec<AgentAlarm> = if alarm_due { vec![alarm] } else { Vec::new() };
            let manual = manual_choice.map(|source| ManualWakeRequest { reason: "req".to_owned(), source });
            let has_exempt_fresh = roles.iter().any(|role| !role.is_other_agent());
            let must_wake = has_exempt_fresh
                || schedule_due
                || alarm_due
                || has_failed_items
                || manual_choice == Some(WakeSource::Exempt);

            let mut ctx = base_ctx(&spec, &items, &quiet, now);
            ctx.wake_usage = WakeUsage { agent_wakes_today, reoffers_today: 0 };
            ctx.manual_wake = manual.as_ref();
            ctx.schedule_next_due_at = schedule_due.then_some(now);
            ctx.pending_alarms = &alarms;
            ctx.latest_batch = has_failed_items.then_some(&failed_batch);

            // Execute
            let decision = WakeEvaluator::evaluate(&ctx);

            // Assert
            if must_wake {
                prop_assert!(matches!(decision, WakeDecision::Wake(_)), "expected wake, got {decision:?}");
            }
            if let WakeDecision::Wake(plan) = decision {
                if limit_reached {
                    prop_assert!(
                        plan.waking_items
                            .iter()
                            .filter(|item| item.batch_id.is_none())
                            .all(|item| !item.peer_role.is_some_and(PeerRole::is_other_agent)),
                        "fresh agent message leaked at limit: {plan:?}"
                    );
                }
                if plan.source == WakeSource::OtherAgent {
                    prop_assert!(matches!(plan.trigger, TriggerKind::Mailbox | TriggerKind::Manual));
                    prop_assert!(
                        plan.waking_items.iter().all(|item| item.peer_role.is_some_and(PeerRole::is_other_agent)),
                        "non-agent item counted as OtherAgent: {plan:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn wake_enum_parsers_round_trip_and_reject_invalid_values() {
        // Setup / Execute / Assert
        for priority in [MailboxPriority::Waking, MailboxPriority::Passive] {
            assert_eq!(MailboxPriority::parse(priority.as_str()).expect("parse"), priority);
        }
        assert!(MailboxPriority::parse("urgent").is_err());

        for status in [
            MailboxStatus::Pending,
            MailboxStatus::InFlight,
            MailboxStatus::Answered,
            MailboxStatus::Dismissed,
            MailboxStatus::Expired,
        ] {
            assert_eq!(MailboxStatus::parse(status.as_str()).expect("parse"), status);
        }
        assert!(MailboxStatus::parse("dropped").is_err());

        for closure in [ItemClosure::Answered, ItemClosure::Dismissed] {
            assert_eq!(ItemClosure::parse(closure.as_str()).expect("parse"), closure);
        }
        assert!(ItemClosure::parse("pending").is_err());

        for trigger in [
            TriggerKind::Mailbox,
            TriggerKind::Schedule,
            TriggerKind::Alarm,
            TriggerKind::Manual,
            TriggerKind::Retry,
            TriggerKind::Reoffer,
        ] {
            assert_eq!(TriggerKind::parse(trigger.as_str()).expect("parse"), trigger);
            assert_eq!(trigger.to_string(), trigger.as_str());
        }
        assert!(TriggerKind::parse("webhook").is_err());

        for outcome in [
            BatchOutcome::Running,
            BatchOutcome::Completed,
            BatchOutcome::Failed,
            BatchOutcome::RateLimited,
            BatchOutcome::Silent,
        ] {
            assert_eq!(BatchOutcome::parse(outcome.as_str()).expect("parse"), outcome);
        }
        assert!(BatchOutcome::parse("timeout").is_err());

        for status in [AlarmStatus::Pending, AlarmStatus::Fired, AlarmStatus::Cancelled] {
            assert_eq!(AlarmStatus::parse(status.as_str()).expect("parse"), status);
        }
        assert!(AlarmStatus::parse("snoozed").is_err());

        for status in [ActionStatus::Recorded, ActionStatus::Verified, ActionStatus::Failed] {
            assert_eq!(ActionStatus::parse(status.as_str()).expect("parse"), status);
        }
        assert_eq!(PeerRole::parse_lossy("aeon"), PeerRole::Aeon);
        assert_eq!(PeerRole::parse_lossy("system"), PeerRole::System);
        assert_eq!(PeerRole::parse_lossy("operator"), PeerRole::Operator);
        assert_eq!(PeerRole::parse_lossy("bridge"), PeerRole::Bridge);
        assert_eq!(PeerRole::parse_lossy("unknown"), PeerRole::Unknown);

        for source in [WakeSource::OtherAgent, WakeSource::Exempt] {
            assert_eq!(WakeSource::parse(source.as_str()).expect("parse"), source);
            assert_eq!(source.to_string(), source.as_str());
        }
        assert!(WakeSource::parse("system").is_err());

        let clean_batch = WakeBatchRecord {
            batch_id: "b-0".to_owned(),
            agent_name: "a".to_owned(),
            trigger_kind: TriggerKind::Mailbox,
            source: WakeSource::Exempt,
            fired_at: 100,
            finished_at: Some(110),
            outcome: BatchOutcome::Completed,
            attempt: 1,
            answered_count: 0,
            dismissed_count: 0,
            untouched_count: 0,
            input_tokens: 0,
            cache_read_tokens: 0,
            output_tokens: 0,
            cost_microusd: 0,
            error_text: None,
            start: None,
        };
        assert!(!clean_batch.is_silent_untouched());

        // Retried operator item is not blocked by pairwise pacing, whereas a retried peer item is.
        let unlimited_spec = ArchonSpec { agent_wakes_per_day: 0, ..test_spec() };
        let mut retried_op = waking_item("m-rop", "xarillian", PeerRole::Operator, "thr-1", 100);
        retried_op.batch_id = Some("b-fail".to_owned());
        let failed_batch = WakeBatchRecord {
            batch_id: "b-fail".to_owned(),
            outcome: BatchOutcome::Failed,
            fired_at: 100,
            attempt: 1,
            ..clean_batch
        };
        let pacing = PacingRecord {
            agent_name: "delvetown".to_owned(),
            peer_id: "xarillian".to_owned(),
            thread_id: "thr-1".to_owned(),
            consecutive_replies: 2,
            last_reply_at: 100,
            next_wake_at: 9_999,
        };
        let ctx_retry_op = AgentWakeContext {
            spec: &unlimited_spec,
            agent_state: ArchonState::Sleeping,
            pending_items: &[retried_op],
            schedule_next_due_at: None,
            pending_alarms: &[],
            pacing_records: &[pacing],
            muted_peers: &BTreeSet::new(),
            latest_batch: Some(&failed_batch),
            slot_availability: SlotAvailability::Open,
            cooldown_state: CooldownState::Ready,
            wake_usage: WakeUsage::default(),
            manual_wake: None,
            now_epoch_secs: 500,
            next_local_day_start: NEXT_DAY,
        };
        assert!(matches!(WakeEvaluator::evaluate(&ctx_retry_op), WakeDecision::Wake(_)));
        assert!(ActionStatus::parse("queued").is_err());

        assert_eq!(PeerRole::parse_lossy("operator"), PeerRole::Operator);
        assert_eq!(PeerRole::parse_lossy("archon"), PeerRole::Archon);
        assert_eq!(PeerRole::parse_lossy("something-else"), PeerRole::Unknown);
    }

    #[test]
    fn reoffer_filters_already_reoffered_items_unlimited_wakes_never_hold_and_min_opt_picks_earliest() {
        // Setup: silent batch with one item at reoffer_count = 0 and one already reoffered (reoffer_count = 1).
        let mut spec = test_spec();
        spec.agent_wakes_per_day = 0;
        let silent_batch = WakeBatchRecord {
            batch_id: "b-silent".to_owned(),
            agent_name: "delvetown".to_owned(),
            trigger_kind: TriggerKind::Mailbox,
            source: WakeSource::OtherAgent,
            fired_at: 1_000,
            finished_at: Some(1_020),
            outcome: BatchOutcome::Silent,
            attempt: 1,
            answered_count: 0,
            dismissed_count: 0,
            untouched_count: 2,
            input_tokens: 0,
            cache_read_tokens: 0,
            output_tokens: 0,
            cost_microusd: 0,
            error_text: None,
            start: None,
        };
        let mut fresh_reoffer = waking_item("m-0", "peer", PeerRole::Archon, "thr-1", 900);
        fresh_reoffer.batch_id = Some("b-silent".to_owned());
        fresh_reoffer.reoffer_count = 0;
        let mut already_reoffered = waking_item("m-1", "peer", PeerRole::Archon, "thr-1", 900);
        already_reoffered.batch_id = Some("b-silent".to_owned());
        already_reoffered.reoffer_count = 1;

        let mut superseded_reoffered = waking_item("m-2", "peer", PeerRole::Archon, "thr-2", 800);
        superseded_reoffered.batch_id = Some("b-older".to_owned());
        superseded_reoffered.reoffer_count = 2;

        let muted = BTreeSet::new();
        let due_at = 1_000 + spec.wake.reoffer_after_secs;
        let items = [fresh_reoffer, already_reoffered];

        // Execute 1: before reoffer_at -> sleeps until reoffer_at; past window_end -> does not reoffer or schedule reoffer_at.
        let before_reoffer = WakeEvaluator::evaluate(&AgentWakeContext {
            spec: &spec,
            agent_state: ArchonState::Sleeping,
            pending_items: &items,
            schedule_next_due_at: None,
            pending_alarms: &[],
            pacing_records: &[],
            muted_peers: &muted,
            latest_batch: Some(&silent_batch),
            slot_availability: SlotAvailability::Open,
            cooldown_state: CooldownState::Ready,
            wake_usage: WakeUsage { agent_wakes_today: 50, reoffers_today: 0 },
            manual_wake: None,
            now_epoch_secs: due_at - 10,
            next_local_day_start: NEXT_DAY,
        });
        let at_reoffer = WakeEvaluator::evaluate(&AgentWakeContext {
            spec: &spec,
            agent_state: ArchonState::Sleeping,
            pending_items: &items,
            schedule_next_due_at: None,
            pending_alarms: &[],
            pacing_records: &[],
            muted_peers: &muted,
            latest_batch: Some(&silent_batch),
            slot_availability: SlotAvailability::Open,
            cooldown_state: CooldownState::Ready,
            wake_usage: WakeUsage { agent_wakes_today: 50, reoffers_today: 0 },
            manual_wake: None,
            now_epoch_secs: due_at,
            next_local_day_start: NEXT_DAY,
        });
        let after_window = WakeEvaluator::evaluate(&AgentWakeContext {
            spec: &spec,
            agent_state: ArchonState::Sleeping,
            pending_items: &items,
            schedule_next_due_at: None,
            pending_alarms: &[],
            pacing_records: &[],
            muted_peers: &muted,
            latest_batch: Some(&silent_batch),
            slot_availability: SlotAvailability::Open,
            cooldown_state: CooldownState::Ready,
            wake_usage: WakeUsage::default(),
            manual_wake: None,
            now_epoch_secs: 1_000 + spec.wake.reoffer_window_secs + 1,
            next_local_day_start: NEXT_DAY,
        });

        // Execute 2: item with reoffer_count = 2 from an older batch stays gated out of fresh mailbox wakes.
        let older_reoffered_sleep = WakeEvaluator::evaluate(&AgentWakeContext {
            spec: &spec,
            agent_state: ArchonState::Sleeping,
            pending_items: std::slice::from_ref(&superseded_reoffered),
            schedule_next_due_at: None,
            pending_alarms: &[],
            pacing_records: &[],
            muted_peers: &muted,
            latest_batch: Some(&silent_batch),
            slot_availability: SlotAvailability::Open,
            cooldown_state: CooldownState::Ready,
            wake_usage: WakeUsage::default(),
            manual_wake: None,
            now_epoch_secs: 50_000,
            next_local_day_start: NEXT_DAY,
        });

        // Execute 3: two future wake times (alarm at 5_300, schedule at 5_100) pick the earlier one (5_100).
        let later_alarm = AgentAlarm {
            id: "alm-later".to_owned(),
            agent_name: "delvetown".to_owned(),
            fire_at: 5_300,
            reason: "later".to_owned(),
            created_by: "delvetown".to_owned(),
            status: AlarmStatus::Pending,
            created_at: 5_000,
        };
        let earliest_sleep = WakeEvaluator::evaluate(&AgentWakeContext {
            spec: &spec,
            agent_state: ArchonState::Sleeping,
            pending_items: &[],
            schedule_next_due_at: Some(5_100),
            pending_alarms: std::slice::from_ref(&later_alarm),
            pacing_records: &[],
            muted_peers: &muted,
            latest_batch: None,
            slot_availability: SlotAvailability::Open,
            cooldown_state: CooldownState::Ready,
            wake_usage: WakeUsage::default(),
            manual_wake: None,
            now_epoch_secs: 5_000,
            next_local_day_start: NEXT_DAY,
        });

        // Assert
        assert_eq!(before_reoffer, WakeDecision::Sleep { next_check_at: Some(due_at) });
        let WakeDecision::Wake(plan) = at_reoffer else {
            panic!("expected reoffer wake even when agent_wakes_per_day = 0, got {at_reoffer:?}");
        };
        assert_eq!(plan.trigger, TriggerKind::Reoffer);
        assert_eq!(plan.waking_items.len(), 1, "already-reoffered item must not be reoffered again");
        assert_eq!(plan.waking_items[0].id, "m-0");
        assert_eq!(after_window, WakeDecision::Sleep { next_check_at: None });
        assert_eq!(older_reoffered_sleep, WakeDecision::Sleep { next_check_at: None });
        assert_eq!(earliest_sleep, WakeDecision::Sleep { next_check_at: Some(5_100) });
    }
}
