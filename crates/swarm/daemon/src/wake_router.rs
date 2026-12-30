//! Durable wake router connecting `SwarmStore`, `WakeEvaluator`, `WakeEnvelope`, and `OnDemand` / `Resident`
//! persistent-agent executors.

use std::collections::{BTreeMap, BTreeSet};

use egregore_config::DaemonConfig;
use egregore_config::persistent::{ArchonConfig, ArchonLifecycleConfig, NetworkPolicyConfig, SwarmCapabilityConfig};
use egregore_config::roles::ArchonModelCandidate;
use egregore_contracts::usage::AllowanceLimit;
use egregore_contracts::{Cooldown, DEFAULT_CONTEXT_LIMIT, Result, SwarmRuntimeState};
use egregore_harness_core::stdio::{TurnOutcome, TurnUsage};
use egregore_swarm_core::{
    AgentLifecycle, AgentScheduleState, AgentWakeContext, ArchonSpec, ArchonState, BatchOutcome, CooldownState,
    HoldReason, LocalDay, MailboxStatus, ManualWakeRequest, NetworkPolicy, PULL_REQUEST_SOURCE, PairwisePacer,
    PeerRole, ScheduleSpec, SlotAvailability, SlotMode, SwarmCapability, SwarmGrants, TriggerKind, WakeDecision,
    WakeEnvelope, WakeEvaluator, WakePlan, WakePolicy, WakeUsage,
};
use egregore_swarm_runtime::worker_pool::HandoffCapture;
use egregore_swarm_store::{
    FinishWakeBatch, NewWakeBatch, ReofferCountUpdate, SessionBinding, SwarmStore, TurnCompletionUpdate,
};
use jiff::Timestamp;
use jiff::tz::TimeZone;

const SECONDS_PER_DAY: u64 = 86_400;
/// Pending mailbox items older than 14 days expire cleanly so dead queues do not accumulate forever.
const MAILBOX_RETENTION_SECS: u64 = 14 * SECONDS_PER_DAY;
const BASE_RETRY_DELAY_SECS: u64 = 300;

/// Converts the config of an archon into a domain [`ArchonSpec`].
#[must_use]
pub fn spec_from_config(cfg: &ArchonConfig) -> ArchonSpec {
    let lifecycle = match cfg.lifecycle {
        ArchonLifecycleConfig::Resident => AgentLifecycle::Resident,
        ArchonLifecycleConfig::OnDemand => AgentLifecycle::OnDemand,
    };
    let network = match cfg.network {
        NetworkPolicyConfig::None => NetworkPolicy::None,
        NetworkPolicyConfig::Host => NetworkPolicy::Host,
    };
    let slot_mode = match lifecycle {
        AgentLifecycle::Resident => SlotMode::Slotless,
        AgentLifecycle::OnDemand => SlotMode::HoldsSlot,
    };
    let schedule = cfg
        .schedule
        .as_ref()
        .map(|s| ScheduleSpec { every_minutes: s.every_minutes, daily_hours: s.daily_hours.clone() });
    ArchonSpec {
        name: cfg.name.clone(),
        lifecycle,
        network,
        slot_mode,
        idle_ttl_secs: cfg.idle_ttl_secs,
        grants: grants_from_config(&cfg.swarm_grants),
        schedule,
        wake: WakePolicy {
            settle_secs: cfg.wake.settle_secs,
            max_wait_secs: cfg.wake.max_wait_secs,
            pairwise_base_secs: cfg.wake.pairwise_base_secs,
            pairwise_reset_secs: cfg.wake.pairwise_reset_secs,
            max_retry_attempts: cfg.wake.max_retry_attempts,
            reoffer_after_secs: cfg.wake.reoffer_after_secs,
            reoffer_window_secs: cfg.wake.reoffer_window_secs,
            max_reoffers_per_day: cfg.wake.max_reoffers_per_day,
        },
        agent_wakes_per_day: cfg.agent_wakes_per_day,
    }
}

/// Converts configured capability names into a [`SwarmGrants`] set.
#[must_use]
pub fn grants_from_config(capabilities: &[SwarmCapabilityConfig]) -> SwarmGrants {
    SwarmGrants::from_capabilities(capabilities.iter().map(|cap| match cap {
        SwarmCapabilityConfig::Observe => SwarmCapability::Observe,
        SwarmCapabilityConfig::Logs => SwarmCapability::Logs,
        SwarmCapabilityConfig::DaemonControl => SwarmCapability::DaemonControl,
        SwarmCapabilityConfig::SwarmControl => SwarmCapability::SwarmControl,
        SwarmCapabilityConfig::MailboxIngress => SwarmCapability::MailboxIngress,
    }))
}

/// Brings the registry in line with `config`: every configured archon has a row in `archons` and, when scheduled, a
/// cursor in `archon_schedules` that follows its schedule. An archon that left the config is retired. The aeon is not.
///
/// # Errors
///
/// Returns an error if SQLite reads or writes fail.
pub fn sync_archon_registry(
    store: &SwarmStore,
    config: &DaemonConfig,
    now_secs: u64,
    tz: &TimeZone,
) -> Result<Vec<ArchonSpec>> {
    let mut specs = Vec::with_capacity(config.archons.len());
    for cfg in &config.archons {
        let spec = spec_from_config(cfg);
        drop(store.ensure_agent(&spec.name, spec.lifecycle, now_secs)?);
        sync_schedule_cursor(store, &spec, now_secs, tz)?;
        specs.push(spec);
    }
    retire_unconfigured_archons(store, config, now_secs)?;
    Ok(specs)
}

/// Stores the cursor of a new or edited schedule, and forgets the one of a removed schedule.
fn sync_schedule_cursor(store: &SwarmStore, spec: &ArchonSpec, now_secs: u64, tz: &TimeZone) -> Result<()> {
    let stored = store.get_schedule(&spec.name)?;
    let Some(schedule) = &spec.schedule else {
        return if stored.is_some() { store.forget_schedule(&spec.name) } else { Ok(()) };
    };
    let is_new = stored.is_none();
    let cursor = stored.unwrap_or_else(|| AgentScheduleState {
        agent_name: spec.name.clone(),
        launched_at: now_secs,
        last_fired_at: None,
        last_boundary: 0,
        next_due_at: None,
    });
    // Every writer of a cursor derives it from the moment of the write, so another result means that the schedule or
    // the time zone changed.
    let anchor = cursor.last_fired_at.unwrap_or(cursor.launched_at);
    let next_due_at = schedule.next_due_at(anchor, anchor, tz);
    if !is_new && cursor.next_due_at == next_due_at {
        return Ok(());
    }
    // An hour that passed before the edit must not wake the archon, so start the edited schedule now.
    let edited = if next_due_at.is_some_and(|due| due <= now_secs) {
        let next_due_at = schedule.next_due_at(now_secs, now_secs, tz);
        AgentScheduleState { launched_at: now_secs, last_fired_at: None, next_due_at, ..cursor }
    } else {
        AgentScheduleState { next_due_at, ..cursor }
    };
    store.upsert_schedule(&edited)
}

fn retire_unconfigured_archons(store: &SwarmStore, config: &DaemonConfig, now_secs: u64) -> Result<()> {
    let is_configured = |name: &str| config.archons.iter().any(|archon| archon.name == name);
    for row in store.list_agents()? {
        if row.lifecycle == AgentLifecycle::OnDemand && !is_configured(&row.name) {
            store.retire_archon(&row.name, now_secs)?;
        }
    }
    Ok(())
}

/// Result returned by a [`WakeTurnExecutor`] after delivering one wake envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeTurnDelivery {
    pub session_id: Option<String>,
    pub terminal_address: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub usage: TurnUsage,
    pub context_tokens: u64,
    pub cost_microusd: u64,
    pub outcome: TurnOutcome,
    pub error_text: Option<String>,
    pub rate_limit_resets_at: Option<u64>,
    /// The limits that the harness last reported during the turn. Empty when it reported none.
    pub allowance: Vec<AllowanceLimit>,
    pub handoff_captured: Option<HandoffCapture>,
}

/// Claimed wake batch ready for background execution and later settlement via [`WakeRouter::settle_prepared`].
#[derive(Debug, Clone)]
pub struct PreparedWake {
    pub batch_id: String,
    pub fired_at: u64,
    pub plan: WakePlan,
    pub agent: egregore_swarm_core::ArchonRecord,
    pub envelope: String,
    pub resumed_session_id: Option<String>,
}

/// Timestamps passed to [`WakeRouter::settle_prepared`] so callers cannot swap `now_secs` and
/// `default_cooldown_end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettleTiming {
    pub now_secs: u64,
    pub default_cooldown_end: u64,
}

/// Result of evaluating and claiming one persistent agent without running the turn yet.
#[derive(Debug, Clone)]
pub enum PrepareOutcome {
    Slept { next_check_at: Option<u64> },
    Held { reason: HoldReason, retry_at: u64 },
    Ready(Box<PreparedWake>),
}

/// Execution port translating a rendered `[egregore-wake]` envelope into a worker or pane turn.
pub trait WakeTurnExecutor {
    /// Checks slot and cooldown availability for `spec` before starting a wake batch.
    ///
    /// # Errors
    ///
    /// Returns an error if querying runtime cooldowns or slots fails.
    fn check_availability(
        &self,
        spec: &ArchonSpec,
        runtime_state: &dyn SwarmRuntimeState,
        now_secs: u64,
    ) -> Result<(SlotAvailability, CooldownState)>;

    /// Delivers `envelope` for `spec` and returns the completed turn metrics and disposition.
    ///
    /// # Errors
    ///
    /// Returns an error if launching or communicating with the worker fails before a turn completes.
    fn execute(
        &mut self,
        spec: &ArchonSpec,
        envelope: &str,
        active_session_id: Option<&str>,
        now_secs: u64,
    ) -> Result<WakeTurnDelivery>;
}

/// Outcome of routing one persistent agent on a single pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteOutcome {
    Slept { next_check_at: Option<u64> },
    Held { reason: HoldReason, retry_at: u64 },
    Dispatched { batch_id: String, trigger: TriggerKind, outcome: BatchOutcome, error_text: Option<String> },
}

/// Coordinates durable wake evaluation, refusal deduplication, envelope rendering, and batch settlement.
#[derive(Debug, Clone)]
pub struct WakeRouter {
    tz: TimeZone,
    /// Tracks the last recorded refusal window `(reason, retry_at)` per agent so one cooldown/cap window
    /// increments `refused_wakes_today` once rather than on every polling tick.
    last_refusal: BTreeMap<String, (HoldReason, u64)>,
}

#[derive(Clone, Copy)]
struct DispatchContext<'a> {
    store: &'a SwarmStore,
    spec: &'a ArchonSpec,
    agent: &'a egregore_swarm_core::ArchonRecord,
    plan: &'a WakePlan,
    wake_usage: WakeUsage,
    schedule: Option<&'a AgentScheduleState>,
    now_secs: u64,
}

impl WakeRouter {
    /// Creates a wake router that counts agent wakes by calendar day and formats envelopes in `tz`.
    #[must_use]
    pub const fn new(tz: TimeZone) -> Self {
        Self { tz, last_refusal: BTreeMap::new() }
    }

    /// Expires stale pending mailbox items older than 14 days.
    ///
    /// # Errors
    ///
    /// Returns an error if updating SQLite fails.
    pub fn expire_stale(&self, store: &SwarmStore, now_secs: u64) -> Result<usize> {
        let cutoff = now_secs.saturating_sub(MAILBOX_RETENTION_SECS);
        store.expire_stale_pending_items(cutoff, now_secs)
    }

    /// Recovers turns interrupted by a previous daemon crash or restart.
    ///
    /// # Errors
    ///
    /// Returns an error if updating SQLite fails.
    pub fn recover_interrupted_turns(&self, store: &SwarmStore, now_secs: u64) -> Result<usize> {
        store.recover_interrupted_turns(now_secs)
    }

    /// Evaluates one persistent agent, claims its batch and items when ready, advances any due
    /// schedule cursor, and returns a [`PreparedWake`] for synchronous or asynchronous execution.
    ///
    /// # Errors
    ///
    /// Returns an error if reading or updating `store` fails.
    pub fn prepare_agent(
        &mut self,
        store: &SwarmStore,
        spec: &ArchonSpec,
        availability: (SlotAvailability, CooldownState),
        chosen: Option<&ArchonModelCandidate>,
        manual_wake: Option<&ManualWakeRequest>,
        now_secs: u64,
    ) -> Result<PrepareOutcome> {
        let agent = store.ensure_agent(&spec.name, spec.lifecycle, now_secs)?;
        let pending_items = store.list_pending_items(&spec.name)?;
        let schedule = store.get_schedule(&spec.name)?;
        let pending_alarms = store.list_pending_alarms(&spec.name)?;
        let pacing_records = store.list_pacing(&spec.name)?;
        let muted_peers: BTreeSet<String> =
            store.list_muted_peers(&spec.name)?.into_iter().map(|m| m.peer_id).collect();
        let recent_batches = store.recent_batches(&spec.name, 1)?;
        let latest_batch = recent_batches.first();
        let (slot_availability, cooldown_state) = availability;
        let local_day = LocalDay::containing(now_secs, &self.tz)?;
        let wake_usage = load_wake_usage(store, &agent.name, now_secs, &local_day)?;

        let ctx = AgentWakeContext {
            spec,
            agent_state: agent.state,
            pending_items: &pending_items,
            schedule_next_due_at: schedule.as_ref().and_then(|s| s.next_due_at),
            pending_alarms: &pending_alarms,
            pacing_records: &pacing_records,
            muted_peers: &muted_peers,
            latest_batch,
            slot_availability,
            cooldown_state,
            wake_usage,
            manual_wake,
            now_epoch_secs: now_secs,
            next_local_day_start: local_day.next_start,
        };

        match WakeEvaluator::evaluate(&ctx) {
            WakeDecision::Sleep { next_check_at } => {
                self.last_refusal.remove(&spec.name);
                Ok(PrepareOutcome::Slept { next_check_at })
            }
            WakeDecision::Hold { reason, retry_at } => {
                if reason.is_refusal() {
                    let window = (reason, retry_at);
                    if self.last_refusal.get(&spec.name) != Some(&window) {
                        let day_utc = utc_day_label(now_secs);
                        let _refusals: u32 = store.record_refused_wake(&spec.name, &day_utc, now_secs)?;
                        self.last_refusal.insert(spec.name.clone(), window);
                    }
                }
                Ok(PrepareOutcome::Held { reason, retry_at })
            }
            WakeDecision::Wake(plan) => {
                self.last_refusal.remove(&spec.name);
                let prepared = self.claim_plan(
                    DispatchContext {
                        store,
                        spec,
                        agent: &agent,
                        plan: &plan,
                        wake_usage,
                        schedule: schedule.as_ref(),
                        now_secs,
                    },
                    chosen,
                )?;
                Ok(PrepareOutcome::Ready(Box::new(prepared)))
            }
        }
    }

    /// Settles a previously prepared wake after its turn finishes, updating batch metrics, pacing,
    /// cooldowns, and session state.
    ///
    /// # Errors
    ///
    /// Returns an error if updating `store` or `runtime_state` fails.
    pub fn settle_prepared(
        &self,
        store: &SwarmStore,
        spec: &ArchonSpec,
        prepared: &PreparedWake,
        delivery: &WakeTurnDelivery,
        runtime_state: &dyn SwarmRuntimeState,
        timing: SettleTiming,
    ) -> Result<RouteOutcome> {
        let batch_outcome = settle_batch(store, spec, prepared, delivery, runtime_state, timing)?;
        Ok(RouteOutcome::Dispatched {
            batch_id: prepared.batch_id.clone(),
            trigger: prepared.plan.trigger,
            outcome: batch_outcome,
            error_text: delivery.error_text.clone(),
        })
    }

    /// Evaluates one persistent agent and dispatches a wake turn synchronously when [`WakeEvaluator`] emits
    /// [`WakeDecision::Wake`].
    ///
    /// # Errors
    ///
    /// Returns an error if reading or updating `store` fails.
    pub fn route_agent(
        &mut self,
        store: &SwarmStore,
        spec: &ArchonSpec,
        runtime_state: &dyn SwarmRuntimeState,
        executor: &mut dyn WakeTurnExecutor,
        manual_wake: Option<&ManualWakeRequest>,
        now_secs: u64,
    ) -> Result<RouteOutcome> {
        let availability = executor.check_availability(spec, runtime_state, now_secs)?;
        match self.prepare_agent(store, spec, availability, None, manual_wake, now_secs)? {
            PrepareOutcome::Slept { next_check_at } => Ok(RouteOutcome::Slept { next_check_at }),
            PrepareOutcome::Held { reason, retry_at } => Ok(RouteOutcome::Held { reason, retry_at }),
            PrepareOutcome::Ready(prepared) => {
                let delivery = match executor.execute(
                    spec,
                    &prepared.envelope,
                    prepared.resumed_session_id.as_deref(),
                    now_secs,
                ) {
                    Ok(delivery) => delivery,
                    Err(err) => WakeTurnDelivery {
                        session_id: prepared.agent.active_session_id.clone(),
                        terminal_address: prepared.agent.terminal_address.clone(),
                        harness: prepared.agent.session_harness.clone(),
                        model: prepared.agent.session_model.clone(),
                        usage: TurnUsage::default(),
                        context_tokens: prepared.agent.last_context_tokens,
                        cost_microusd: 0,
                        outcome: TurnOutcome::Error,
                        error_text: Some(err.to_string()),
                        rate_limit_resets_at: None,
                        allowance: Vec::new(),
                        handoff_captured: None,
                    },
                };
                self.settle_prepared(
                    store,
                    spec,
                    &prepared,
                    &delivery,
                    runtime_state,
                    SettleTiming { now_secs, default_cooldown_end: now_secs.saturating_add(BASE_RETRY_DELAY_SECS) },
                )
            }
        }
    }

    fn claim_plan(&self, ctx: DispatchContext<'_>, chosen: Option<&ArchonModelCandidate>) -> Result<PreparedWake> {
        let DispatchContext { store, spec, agent, plan, wake_usage, schedule, now_secs } = ctx;
        let batch = store.start_batch(&NewWakeBatch {
            agent_name: spec.name.clone(),
            trigger_kind: plan.trigger,
            source: plan.source,
            fired_at: now_secs,
            attempt: plan.retry_attempt,
        })?;
        let item_ids: Vec<String> =
            plan.waking_items.iter().chain(plan.passive_items.iter()).map(|item| item.id.clone()).collect();
        if !item_ids.is_empty() {
            let _claimed: usize = store.claim_items_for_batch(&item_ids, &batch.batch_id)?;
        }
        // Mark due alarms as fired when the batch starts so a failed wake retries under backoff instead of
        // re-firing the same alarm on every pass.
        if !plan.alarm_ids.is_empty() {
            let _fired: usize = store.mark_alarms_fired(&plan.alarm_ids)?;
        }
        // Advance the schedule cursor when the schedule fires so a failed run retries under the retry policy
        // rather than re-triggering `Schedule` on every daemon pass.
        if plan.trigger == TriggerKind::Schedule
            && let Some(sched_spec) = &spec.schedule
        {
            let launched_at = schedule.map_or(now_secs, |s| s.launched_at);
            let last_boundary = schedule.map_or(0, |s| s.last_boundary.saturating_add(1));
            let next_due_at = sched_spec.next_due_at(now_secs, now_secs, &self.tz);
            store.upsert_schedule(&AgentScheduleState {
                agent_name: spec.name.clone(),
                launched_at,
                last_fired_at: Some(now_secs),
                last_boundary,
                next_due_at,
            })?;
        }
        store.set_agent_state(&spec.name, ArchonState::Working, Some(now_secs), now_secs)?;

        let briefings = store.list_active_briefings(&spec.name, now_secs)?;
        let harness_changed =
            chosen.is_some_and(|c| agent.session_harness.as_deref().is_some_and(|prev| prev != c.harness));
        let starting_fresh = agent.active_session_id.is_none() || harness_changed;
        let handoff_note = if starting_fresh { agent.handoff_note.as_deref() } else { None };
        let envelope = WakeEnvelope {
            agent_name: &spec.name,
            now_epoch_secs: now_secs,
            tz: &self.tz,
            plan,
            agent_wakes_per_day: spec.agent_wakes_per_day,
            wake_usage,
            briefings: &briefings,
            handoff_note,
            last_context_tokens: if starting_fresh { 0 } else { agent.last_context_tokens },
            context_limit: chosen.map_or(DEFAULT_CONTEXT_LIMIT, |c| c.context_limit.tokens()),
        }
        .render();

        let resumed_session_id = if starting_fresh { None } else { agent.active_session_id.clone() };
        Ok(PreparedWake {
            batch_id: batch.batch_id,
            fired_at: now_secs,
            plan: plan.clone(),
            agent: agent.clone(),
            envelope,
            resumed_session_id,
        })
    }
}

fn settle_batch(
    store: &SwarmStore,
    spec: &ArchonSpec,
    prepared: &PreparedWake,
    delivery: &WakeTurnDelivery,
    runtime_state: &dyn SwarmRuntimeState,
    timing: SettleTiming,
) -> Result<BatchOutcome> {
    let SettleTiming { now_secs, default_cooldown_end } = timing;
    let batch_id = prepared.batch_id.as_str();
    let plan = &prepared.plan;
    let agent = &prepared.agent;
    let items = store.list_items_for_batch(batch_id)?;
    let mut answered = 0_u32;
    let mut dismissed = 0_u32;
    for item in &items {
        match item.status {
            MailboxStatus::Answered => {
                answered = answered.saturating_add(1);
                record_reply_pacing(store, spec, item, now_secs)?;
            }
            MailboxStatus::Dismissed => dismissed = dismissed.saturating_add(1),
            MailboxStatus::Pending | MailboxStatus::InFlight | MailboxStatus::Expired => {}
        }
    }

    let (batch_outcome, untouched) = match delivery.outcome {
        TurnOutcome::Success => {
            let reoffer_update = match plan.trigger {
                TriggerKind::Reoffer => ReofferCountUpdate::Increment,
                TriggerKind::Mailbox
                | TriggerKind::Schedule
                | TriggerKind::Alarm
                | TriggerKind::Manual
                | TriggerKind::Retry => ReofferCountUpdate::Keep,
            };
            let next_eligible = now_secs.saturating_add(spec.wake.reoffer_after_secs);
            let untouched = store.release_untouched_batch_items(batch_id, next_eligible, reoffer_update)?;
            let acted = answered.saturating_add(dismissed);
            let outcome = if untouched > 0 && acted == 0 { BatchOutcome::Silent } else { BatchOutcome::Completed };
            (outcome, untouched)
        }
        TurnOutcome::Error | TurnOutcome::Refused => {
            let retry_delay = retry_backoff_secs(plan.retry_attempt);
            let untouched = store.release_untouched_batch_items(
                batch_id,
                now_secs.saturating_add(retry_delay),
                ReofferCountUpdate::Keep,
            )?;
            (BatchOutcome::Failed, untouched)
        }
        TurnOutcome::RateLimited => {
            let cooldown_until =
                delivery.rate_limit_resets_at.filter(|&until| until > now_secs).unwrap_or(default_cooldown_end);
            if let Some(harness) = &delivery.harness {
                let model = delivery.model.clone().filter(|model| harness != "claude" && !model.is_empty());
                let cooldown = Cooldown { harness: harness.clone(), model, until: cooldown_until };
                // The operator can end the harness's cooldown while the turn runs, and the turn's limit is then old.
                runtime_state.set_cooldown_unless_ended(&cooldown, prepared.fired_at)?;
            }
            // Leave out the cooldown's end, since the cooldown itself holds the wake and the operator can end it early.
            let retry_at = now_secs.saturating_add(retry_backoff_secs(plan.retry_attempt));
            let untouched = store.release_untouched_batch_items(batch_id, retry_at, ReofferCountUpdate::Keep)?;
            (BatchOutcome::RateLimited, untouched)
        }
    };

    drop(store.finish_batch(
        batch_id,
        &FinishWakeBatch {
            finished_at: now_secs,
            outcome: batch_outcome,
            answered_count: answered,
            dismissed_count: dismissed,
            untouched_count: untouched,
            input_tokens: delivery.usage.input_tokens,
            cache_read_tokens: delivery.usage.cache_read_tokens,
            output_tokens: delivery.usage.output_tokens,
            cost_microusd: delivery.cost_microusd,
            error_text: delivery.error_text.clone(),
        },
    )?);
    // The daemon holds back all other work on a pull request while it has an open item, so no later mail would bring a
    // stranded one along.
    if matches!(batch_outcome, BatchOutcome::Failed | BatchOutcome::RateLimited)
        && plan.retry_attempt >= spec.wake.max_retry_attempts
    {
        let next_eligible = now_secs.saturating_add(spec.wake.reoffer_after_secs);
        store.requeue_items_from(PULL_REQUEST_SOURCE, batch_id, next_eligible)?;
    }

    match delivery.outcome {
        TurnOutcome::Success => {
            if let Some(handoff) = &delivery.handoff_captured {
                store.save_handoff_note(&spec.name, &handoff.note, handoff.session_id.as_deref(), now_secs)?;
                store.update_session(
                    &spec.name,
                    &SessionBinding {
                        terminal_address: delivery.terminal_address.clone().or_else(|| agent.terminal_address.clone()),
                        session_id: None,
                        harness: delivery.harness.clone().or_else(|| agent.session_harness.clone()),
                        model: delivery.model.clone().or_else(|| agent.session_model.clone()),
                        updated_at: now_secs,
                    },
                )?;
                store.record_turn_completion(
                    &spec.name,
                    &TurnCompletionUpdate {
                        state: ArchonState::Sleeping,
                        last_context_tokens: 0,
                        turn_ended_at: now_secs,
                        idle_until: None,
                    },
                )?;
            } else {
                store.update_session(
                    &spec.name,
                    &SessionBinding {
                        terminal_address: delivery.terminal_address.clone().or_else(|| agent.terminal_address.clone()),
                        session_id: delivery.session_id.clone().or_else(|| agent.active_session_id.clone()),
                        harness: delivery.harness.clone().or_else(|| agent.session_harness.clone()),
                        model: delivery.model.clone().or_else(|| agent.session_model.clone()),
                        updated_at: now_secs,
                    },
                )?;
                let (next_state, idle_until) = match spec.lifecycle {
                    AgentLifecycle::Resident => (ArchonState::WarmIdle, None),
                    AgentLifecycle::OnDemand if spec.idle_ttl_secs > 0 => {
                        (ArchonState::WarmIdle, Some(now_secs.saturating_add(spec.idle_ttl_secs)))
                    }
                    AgentLifecycle::OnDemand => (ArchonState::Sleeping, None),
                };
                store.record_turn_completion(
                    &spec.name,
                    &TurnCompletionUpdate {
                        state: next_state,
                        last_context_tokens: delivery.context_tokens,
                        turn_ended_at: now_secs,
                        idle_until,
                    },
                )?;
            }
        }
        TurnOutcome::Error => {
            // Drop a broken session ID after a failed resume so retries start cleanly instead of failing forever.
            if prepared.resumed_session_id.is_some() {
                store.clear_active_session(&spec.name, now_secs)?;
            }
            let _failures: u32 = store.record_agent_failure(&spec.name, now_secs)?;
        }
        TurnOutcome::Refused | TurnOutcome::RateLimited => {
            let _failures: u32 = store.record_agent_failure(&spec.name, now_secs)?;
        }
    }

    Ok(batch_outcome)
}

fn record_reply_pacing(
    store: &SwarmStore,
    spec: &ArchonSpec,
    item: &egregore_swarm_core::MailboxItem,
    now_secs: u64,
) -> Result<()> {
    if item.peer_role == Some(PeerRole::Operator) {
        return Ok(());
    }
    let (Some(peer_id), Some(thread_id)) = (item.peer_id.as_deref(), item.thread_id.as_deref()) else {
        return Ok(());
    };
    let existing = store.get_pacing(&spec.name, peer_id, thread_id)?;
    let updated = PairwisePacer::record_reply(existing.as_ref(), &spec.name, peer_id, thread_id, &spec.wake, now_secs);
    store.upsert_pacing(&updated)
}

fn load_wake_usage(store: &SwarmStore, agent_name: &str, now_secs: u64, local_day: &LocalDay) -> Result<WakeUsage> {
    let utc_day_start = (now_secs / SECONDS_PER_DAY).saturating_mul(SECONDS_PER_DAY);
    Ok(WakeUsage {
        agent_wakes_today: store.count_agent_wakes_since(agent_name, local_day.start)?,
        reoffers_today: store.count_reoffers_since(agent_name, utc_day_start)?,
    })
}

fn retry_backoff_secs(attempt: u32) -> u64 {
    let shift = attempt.saturating_sub(1).min(10);
    BASE_RETRY_DELAY_SECS.saturating_mul(1_u64 << shift)
}

fn utc_day_label(epoch_secs: u64) -> String {
    let Ok(secs) = i64::try_from(epoch_secs) else {
        return "1970-01-01".to_owned();
    };
    let Ok(ts) = Timestamp::from_second(secs) else {
        return "1970-01-01".to_owned();
    };
    TimeZone::UTC.to_datetime(ts).date().to_string()
}

#[cfg(test)]
mod tests {
    use egregore_config::DaemonConfig;
    use egregore_config::roles::ArchonModelCandidate;
    use egregore_contracts::{ContextLimit, DEFAULT_CONTEXT_LIMIT, Result, SwarmRuntimeState};
    use egregore_harness_core::stdio::{TurnOutcome, TurnUsage};
    use egregore_swarm_core::{
        AgentLifecycle, ArchonSpec, ArchonState, BatchOutcome, CooldownState, HoldReason, InMemorySwarmState,
        ItemClosure, LocalDay, MailboxPriority, ManualWakeRequest, PULL_REQUEST_SOURCE, PeerRole, SlotAvailability,
        TriggerKind, WakeSource,
    };
    use egregore_swarm_runtime::worker_pool::HandoffCapture;
    use egregore_swarm_store::{NewMailboxItem, NewWakeBatch, SessionBinding, SwarmStore};
    use jiff::tz::TimeZone;

    use super::{
        PrepareOutcome, PreparedWake, RouteOutcome, WakeRouter, WakeTurnDelivery, WakeTurnExecutor,
        sync_archon_registry,
    };

    struct ScriptedExecutor<'a> {
        store: &'a SwarmStore,
        availability: (SlotAvailability, CooldownState),
        close_items: bool,
        handoff: Option<HandoffCapture>,
        seen_envelopes: Vec<String>,
        seen_sessions: Vec<Option<String>>,
    }

    /// An executor whose every turn fails, as during an outage of the model's API.
    struct FailingExecutor;

    impl WakeTurnExecutor for FailingExecutor {
        fn check_availability(
            &self,
            _spec: &ArchonSpec,
            _runtime_state: &dyn SwarmRuntimeState,
            _now_secs: u64,
        ) -> Result<(SlotAvailability, CooldownState)> {
            Ok((SlotAvailability::Open, CooldownState::Ready))
        }

        fn execute(
            &mut self,
            _spec: &ArchonSpec,
            _envelope: &str,
            _active_session_id: Option<&str>,
            _now_secs: u64,
        ) -> Result<WakeTurnDelivery> {
            Err(egregore_contracts::Error::Database("the API is down".to_owned()))
        }
    }

    #[test]
    fn mail_about_a_pull_request_wakes_the_archon_again_after_its_retries_ran_out() {
        // Setup
        let cfg = DaemonConfig::parse("[archons.herald]\nlifecycle = \"on_demand\"\n").expect("cfg");
        let store = SwarmStore::open_in_memory().expect("store");
        let specs = sync_archon_registry(&store, &cfg, 1_000, &TimeZone::UTC).expect("sync");
        let state = InMemorySwarmState::new();
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: PULL_REQUEST_SOURCE.to_owned(),
                    dedupe_key: "sha-1".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: None,
                    peer_role: Some(PeerRole::System),
                    thread_id: Some("acme/app#7".to_owned()),
                    reply_channel: None,
                    title: "Your pull request".to_owned(),
                    body: "CI failed.".to_owned(),
                    payload_json: String::new(),
                    arrived_at: 1_000,
                    next_eligible_at: 1_000,
                })
                .expect("enqueue"),
        );
        let mut router = WakeRouter::new(TimeZone::UTC);

        // Execute
        let triggers: Vec<TriggerKind> = (1_u64..=8)
            .filter_map(|hour| {
                let now = 1_000 + hour * 3_600;
                let routed = router.route_agent(&store, &specs[0], &state, &mut FailingExecutor, None, now);
                match routed.expect("route") {
                    RouteOutcome::Dispatched { trigger, .. } => Some(trigger),
                    RouteOutcome::Slept { .. } | RouteOutcome::Held { .. } => None,
                }
            })
            .collect();

        // Assert
        let cycle = [TriggerKind::Mailbox, TriggerKind::Retry, TriggerKind::Retry];
        assert_eq!(triggers[..6], [cycle, cycle].concat());
    }

    #[test]
    fn an_archon_that_left_the_config_is_not_listed_until_it_returns_with_its_session_and_a_new_schedule() {
        // Setup
        let cfg = |text: &str| DaemonConfig::parse(text).expect("cfg");
        let hourly = cfg("[archons.herald]\nschedule = { every_minutes = 60 }\n[archons.scribe]\n");
        let store = SwarmStore::open_in_memory().expect("store");
        let sync = |config: &DaemonConfig, now: u64| {
            drop(sync_archon_registry(&store, config, now, &TimeZone::UTC).expect("sync"));
            let listed = store.list_agents().expect("agents").into_iter().map(|row| row.name).collect::<Vec<_>>();
            (listed, store.get_schedule("herald").expect("schedule").and_then(|cursor| cursor.next_due_at))
        };
        let first = sync(&hourly, 1_000);
        store.set_agent_state("herald", ArchonState::Attached, None, 1_000).expect("state");

        // Execute
        let left = sync(&cfg("[archons.scribe]\n"), 2_000);
        let none = sync(&cfg(""), 2_100);
        let retired = store.get_agent("herald").expect("read").expect("row");
        let returned = sync(&hourly, 9_000);
        let row = store.get_agent("herald").expect("read").expect("row");

        // Assert
        let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        assert_eq!(first, (names(&["herald", "scribe"]), Some(4_600)));
        assert_eq!(left, (names(&["scribe"]), None));
        assert_eq!(none, (Vec::new(), None));
        assert_eq!(retired.retired_at, Some(2_000));
        assert_eq!(returned, (names(&["herald", "scribe"]), Some(12_600)));
        assert_eq!((row.retired_at, row.state), (None, ArchonState::Attached));
    }

    #[test]
    fn the_aeon_is_never_retired() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("store");
        drop(store.ensure_agent("aeon", AgentLifecycle::Resident, 100).expect("aeon"));

        // Execute
        let config = DaemonConfig::parse("").expect("cfg");
        drop(sync_archon_registry(&store, &config, 200, &TimeZone::UTC).expect("sync"));

        // Assert
        assert_eq!(store.get_agent("aeon").expect("read").expect("row").retired_at, None);
    }

    #[test]
    fn an_edited_schedule_moves_the_next_wake_and_an_unedited_or_removed_one_does_not() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("store");
        let next_wake = |schedule: &str, now: u64| {
            let config = DaemonConfig::parse(&["[archons.herald]\n", schedule].concat()).expect("cfg");
            drop(sync_archon_registry(&store, &config, now, &TimeZone::UTC).expect("sync"));
            store.get_schedule("herald").expect("schedule").map(|cursor| cursor.next_due_at)
        };

        // Execute
        let started = next_wake("schedule = { every_minutes = 60 }\n", 1_000);
        let unedited = next_wake("schedule = { every_minutes = 60 }\n", 2_000);
        let edited = next_wake("schedule = { every_minutes = 120 }\n", 3_000);
        let removed = next_wake("", 4_000);

        // Assert
        assert_eq!(
            [started, unedited, edited, removed],
            [Some(Some(4_600)), Some(Some(4_600)), Some(Some(8_200)), None]
        );
    }

    #[test]
    fn a_schedule_edited_to_an_hour_that_already_passed_waits_for_that_hour_of_the_next_day() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("store");
        let hour = |hour: u64| hour * 3_600;
        let next_wake = |daily_hour: u64, now: u64| {
            let text = format!("[archons.herald]\nschedule = {{ daily_hours = [{daily_hour}] }}\n");
            let config = DaemonConfig::parse(&text).expect("cfg");
            drop(sync_archon_registry(&store, &config, now, &TimeZone::UTC).expect("sync"));
            store.get_schedule("herald").expect("schedule").and_then(|cursor| cursor.next_due_at)
        };

        // Execute
        let started = next_wake(20, hour(8));
        let edited = next_wake(9, hour(15));
        let unedited = next_wake(9, hour(16));

        // Assert
        assert_eq!([started, edited, unedited], [Some(hour(20)), Some(hour(24 + 9)), Some(hour(24 + 9))]);
    }

    #[test]
    fn an_edited_schedule_that_is_overdue_stays_due_until_it_fires() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("store");
        let hour = |hour: u64| hour * 3_600;
        let next_wake = |daily_hour: u64, now: u64| {
            let text = format!("[archons.herald]\nschedule = {{ daily_hours = [{daily_hour}] }}\n");
            let config = DaemonConfig::parse(&text).expect("cfg");
            drop(sync_archon_registry(&store, &config, now, &TimeZone::UTC).expect("sync"));
            store.get_schedule("herald").expect("schedule").expect("cursor")
        };
        let started = next_wake(20, hour(8));
        let fired = egregore_swarm_core::AgentScheduleState {
            last_fired_at: Some(hour(20)),
            next_due_at: Some(hour(44)),
            ..started
        };
        store.upsert_schedule(&fired).expect("fired");

        // Execute
        let edited = next_wake(9, hour(24 + 15));
        let overdue = next_wake(9, hour(48 + 10));

        // Assert
        assert_eq!([edited.next_due_at, overdue.next_due_at], [Some(hour(48 + 9)); 2]);
        assert_eq!(overdue, edited);
    }

    impl WakeTurnExecutor for ScriptedExecutor<'_> {
        fn check_availability(
            &self,
            _spec: &ArchonSpec,
            _runtime_state: &dyn SwarmRuntimeState,
            _now_secs: u64,
        ) -> Result<(SlotAvailability, CooldownState)> {
            Ok(self.availability)
        }

        fn execute(
            &mut self,
            spec: &ArchonSpec,
            envelope: &str,
            active_session_id: Option<&str>,
            now_secs: u64,
        ) -> Result<WakeTurnDelivery> {
            self.seen_envelopes.push(envelope.to_owned());
            self.seen_sessions.push(active_session_id.map(str::to_owned));
            if self.close_items
                && let Some(batch) = self.store.recent_batches(&spec.name, 1)?.first()
            {
                for item in self.store.list_items_for_batch(&batch.batch_id)? {
                    drop(self.store.close_item(&spec.name, &item.id, ItemClosure::Answered, "replied", now_secs)?);
                }
            }
            Ok(WakeTurnDelivery {
                session_id: Some("sess-1".to_owned()),
                terminal_address: None,
                harness: Some("claude".to_owned()),
                model: Some("sonnet".to_owned()),
                usage: TurnUsage {
                    input_tokens: 1_000,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 500,
                    output_tokens: 100,
                    thinking_tokens: 0,
                },
                context_tokens: 1_600,
                cost_microusd: 50,
                outcome: TurnOutcome::Success,
                error_text: None,
                rate_limit_resets_at: None,
                allowance: Vec::new(),
                handoff_captured: self.handoff.take(),
            })
        }
    }

    fn herald_config() -> DaemonConfig {
        DaemonConfig::parse(
            r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1

[archons.herald]
lifecycle = "on_demand"
idle_ttl_secs = 300

[archons.herald.wake]
settle_secs = 60
max_wait_secs = 300
pairwise_base_secs = 1200
pairwise_reset_secs = 21600
reoffer_after_secs = 600
reoffer_window_secs = 3600

[[role_slots]]
role = "herald"
harness = "claude"
model = "sonnet"
daytime_slots = 1
nighttime_slots = 1
"#,
        )
        .expect("config")
    }

    #[test]
    fn holds_during_cooldown_records_single_refusal_and_delivers_after_cooldown() {
        // Setup
        let cfg = herald_config();
        let store = SwarmStore::open_in_memory().expect("store");
        let specs = sync_archon_registry(&store, &cfg, 1_000, &TimeZone::UTC).expect("sync");
        let spec = &specs[0];
        let state = InMemorySwarmState::new();
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: "divining".to_owned(),
                    dedupe_key: "op-1".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: Some("xarillian".to_owned()),
                    peer_role: Some(PeerRole::Operator),
                    thread_id: Some("thr-1".to_owned()),
                    reply_channel: Some("egregore divine reply thr-1 \"...\"".to_owned()),
                    title: "Ping".to_owned(),
                    body: "Please inspect.".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: 1_000,
                    next_eligible_at: 1_000,
                })
                .expect("enqueue"),
        );
        let mut router = WakeRouter::new(TimeZone::UTC);
        let mut exec = ScriptedExecutor {
            store: &store,
            availability: (SlotAvailability::Open, CooldownState::HarnessCooling { until: 2_000 }),
            close_items: true,
            handoff: None,
            seen_envelopes: Vec::new(),
            seen_sessions: Vec::new(),
        };

        // Execute
        let held1 = router.route_agent(&store, spec, &state, &mut exec, None, 1_010).expect("hold 1");
        let held2 = router.route_agent(&store, spec, &state, &mut exec, None, 1_020).expect("hold 2");
        exec.availability = (SlotAvailability::Open, CooldownState::Ready);
        let woke = router.route_agent(&store, spec, &state, &mut exec, None, 2_050).expect("wake");
        let agent = store.get_agent("herald").expect("agent").expect("present");

        // Assert
        assert!(matches!(held1, RouteOutcome::Held { reason: HoldReason::HarnessCooling, .. }));
        assert!(matches!(held2, RouteOutcome::Held { reason: HoldReason::HarnessCooling, .. }));
        assert_eq!(agent.refused_wakes_today, 1, "one cooldown window counts as one refusal");
        assert!(matches!(
            woke,
            RouteOutcome::Dispatched { trigger: TriggerKind::Mailbox, outcome: BatchOutcome::Completed, .. }
        ));
        assert_eq!(store.list_pending_items("herald").expect("pending").len(), 0);
    }

    #[test]
    fn silent_run_reoffers_once_and_never_twice() {
        // Setup
        let cfg = herald_config();
        let store = SwarmStore::open_in_memory().expect("store");
        let specs = sync_archon_registry(&store, &cfg, 1_000, &TimeZone::UTC).expect("sync");
        let spec = &specs[0];
        let state = InMemorySwarmState::new();
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: "divining".to_owned(),
                    dedupe_key: "op-silent".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: Some("xarillian".to_owned()),
                    peer_role: Some(PeerRole::Operator),
                    thread_id: Some("thr-2".to_owned()),
                    reply_channel: None,
                    title: "Check".to_owned(),
                    body: "Silent test".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: 1_000,
                    next_eligible_at: 1_000,
                })
                .expect("enqueue"),
        );
        let mut router = WakeRouter::new(TimeZone::UTC);
        let mut exec = ScriptedExecutor {
            store: &store,
            availability: (SlotAvailability::Open, CooldownState::Ready),
            close_items: false,
            handoff: None,
            seen_envelopes: Vec::new(),
            seen_sessions: Vec::new(),
        };

        // Execute
        let first = router.route_agent(&store, spec, &state, &mut exec, None, 1_000).expect("first");
        let too_early = router.route_agent(&store, spec, &state, &mut exec, None, 1_500).expect("early");
        let reoffer = router.route_agent(&store, spec, &state, &mut exec, None, 1_650).expect("reoffer");
        let no_second = router.route_agent(&store, spec, &state, &mut exec, None, 2_500).expect("no second");

        // Assert
        assert!(matches!(first, RouteOutcome::Dispatched { outcome: BatchOutcome::Silent, .. }));
        assert!(matches!(too_early, RouteOutcome::Slept { .. }));
        assert!(matches!(
            reoffer,
            RouteOutcome::Dispatched { trigger: TriggerKind::Reoffer, outcome: BatchOutcome::Silent, .. }
        ));
        assert!(matches!(no_second, RouteOutcome::Slept { .. }));
        assert_eq!(exec.seen_envelopes.len(), 2);
    }

    #[test]
    fn handoff_capture_clears_session_and_delivers_handoff_note_on_next_fresh_wake() {
        // Setup
        let cfg = herald_config();
        let store = SwarmStore::open_in_memory().expect("store");
        let specs = sync_archon_registry(&store, &cfg, 1_000, &TimeZone::UTC).expect("sync");
        let spec = &specs[0];
        let state = InMemorySwarmState::new();
        for (idx, key) in ["msg-1", "msg-2"].into_iter().enumerate() {
            let ts = 1_000 + u64::try_from(idx).expect("idx") * 1_000;
            drop(
                store
                    .enqueue_item(&NewMailboxItem {
                        agent_name: "herald".to_owned(),
                        source: "divining".to_owned(),
                        dedupe_key: key.to_owned(),
                        priority: MailboxPriority::Waking,
                        peer_id: Some("xarillian".to_owned()),
                        peer_role: Some(PeerRole::Operator),
                        thread_id: Some("thr-3".to_owned()),
                        reply_channel: None,
                        title: key.to_owned(),
                        body: "Hello".to_owned(),
                        payload_json: "{}".to_owned(),
                        arrived_at: ts,
                        next_eligible_at: ts,
                    })
                    .expect("enqueue"),
            );
        }
        let mut router = WakeRouter::new(TimeZone::UTC);
        let mut exec = ScriptedExecutor {
            store: &store,
            availability: (SlotAvailability::Open, CooldownState::Ready),
            close_items: true,
            handoff: Some(HandoffCapture {
                note: "Open: review queue; discarded: old CI logs.".to_owned(),
                session_id: Some("sess-1".to_owned()),
            }),
            seen_envelopes: Vec::new(),
            seen_sessions: Vec::new(),
        };

        // Execute: first wake hits handoff and retires session; second wake starts fresh with handoff_note.
        let _first = router.route_agent(&store, spec, &state, &mut exec, None, 1_000).expect("first");
        let after_handoff = store.get_agent("herald").expect("agent").expect("present");
        let _second = router.route_agent(&store, spec, &state, &mut exec, None, 2_000).expect("second");

        // Assert
        assert_eq!(after_handoff.state, ArchonState::Sleeping);
        assert_eq!(after_handoff.active_session_id, None);
        assert_eq!(after_handoff.handoff_note.as_deref(), Some("Open: review queue; discarded: old CI logs."));
        assert_eq!(after_handoff.handoff_session_id.as_deref(), Some("sess-1"));
        assert_eq!(exec.seen_sessions, vec![None, None]);
        assert!(exec.seen_envelopes[1].contains("<<<HANDOFF:"));
        assert!(exec.seen_envelopes[1].contains("Open: review queue; discarded: old CI logs."));
    }

    #[test]
    fn grants_pacing_schedule_advancement_backoff_and_utc_day_label_work_accurately() {
        // Setup
        let cfg = DaemonConfig::parse(
            r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1

[archons.herald]
lifecycle = "on_demand"
idle_ttl_secs = 0
swarm_grants = ["observe", "logs", "daemon_control", "swarm_control", "mailbox_ingress"]

[archons.herald.schedule]
every_minutes = 15

[archons.herald.wake]
settle_secs = 0
max_wait_secs = 60
pairwise_base_secs = 1200
pairwise_reset_secs = 21600

[[role_slots]]
role = "herald"
harness = "claude"
model = "sonnet"
daytime_slots = 1
nighttime_slots = 1
"#,
        )
        .expect("cfg");
        let store = SwarmStore::open_in_memory().expect("store");
        let specs = sync_archon_registry(&store, &cfg, 1_000, &TimeZone::UTC).expect("sync");
        let spec = &specs[0];
        let state = InMemorySwarmState::new();
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: "divining".to_owned(),
                    dedupe_key: "peer-1".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: Some("peer-bot".to_owned()),
                    peer_role: Some(PeerRole::Archon),
                    thread_id: Some("thr-p".to_owned()),
                    reply_channel: None,
                    title: "Peer".to_owned(),
                    body: "Ping".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: 1_000,
                    next_eligible_at: 1_000,
                })
                .expect("enqueue"),
        );
        let mut router = WakeRouter::new(TimeZone::UTC);
        let mut exec = ScriptedExecutor {
            store: &store,
            availability: (SlotAvailability::Open, CooldownState::Ready),
            close_items: true,
            handoff: None,
            seen_envelopes: Vec::new(),
            seen_sessions: Vec::new(),
        };

        // Execute
        let grants = super::grants_from_config(&cfg.archons[0].swarm_grants);
        let peer_wake = router.route_agent(&store, spec, &state, &mut exec, None, 1_000).expect("peer wake");
        let after_cold = store.get_agent("herald").expect("agent").expect("present");
        let pacing = store.get_pacing("herald", "peer-bot", "thr-p").expect("pacing");
        let sched_wake = router.route_agent(&store, spec, &state, &mut exec, None, 1_900).expect("sched wake");
        let sched = store.get_schedule("herald").expect("sched").expect("present");

        // Assert
        assert_eq!(grants.len(), 5);
        assert!(matches!(peer_wake, RouteOutcome::Dispatched { outcome: BatchOutcome::Completed, .. }));
        assert_eq!(after_cold.state, ArchonState::Sleeping, "idle_ttl_secs=0 transitions to Sleeping");
        assert!(pacing.is_some_and(|p| p.next_wake_at == 2_200));
        assert!(matches!(sched_wake, RouteOutcome::Dispatched { trigger: TriggerKind::Schedule, .. }));
        assert_eq!(sched.last_fired_at, Some(1_900));
        assert_eq!(sched.next_due_at, Some(2_800));
        assert_eq!(super::retry_backoff_secs(1), 300);
        assert_eq!(super::retry_backoff_secs(2), 600);
        assert_eq!(super::utc_day_label(1_797_638_400), "2026-12-19");

        // Verify expire_stale expires items older than 14 days and keeps recent ones.
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: "sensor".to_owned(),
                    dedupe_key: "ancient".to_owned(),
                    priority: MailboxPriority::Passive,
                    peer_id: None,
                    peer_role: None,
                    thread_id: None,
                    reply_channel: None,
                    title: "Old".to_owned(),
                    body: "Old".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: 1_000,
                    next_eligible_at: 1_000,
                })
                .expect("enqueue old"),
        );
        let day_two = 1_797_638_400_u64 + 3_600;
        let expired = router.expire_stale(&store, day_two).expect("expire");
        assert_eq!(expired, 1);

        // Verify warm session continuity (active_session_id passed when context < context limit)
        // and daily wake counting across UTC day boundary.
        let mut warm_spec = spec.clone();
        warm_spec.idle_ttl_secs = 600;
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: "divining".to_owned(),
                    dedupe_key: "warm-1".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: Some("xarillian".to_owned()),
                    peer_role: Some(PeerRole::Operator),
                    thread_id: Some("thr-w".to_owned()),
                    reply_channel: None,
                    title: "Warm 1".to_owned(),
                    body: "First".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: day_two,
                    next_eligible_at: day_two,
                })
                .expect("enqueue warm 1"),
        );
        drop(router.route_agent(&store, &warm_spec, &state, &mut exec, None, day_two).expect("warm 1"));
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: "divining".to_owned(),
                    dedupe_key: "warm-2".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: Some("xarillian".to_owned()),
                    peer_role: Some(PeerRole::Operator),
                    thread_id: Some("thr-w".to_owned()),
                    reply_channel: None,
                    title: "Warm 2".to_owned(),
                    body: "Second".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: day_two + 60,
                    next_eligible_at: day_two + 60,
                })
                .expect("enqueue warm 2"),
        );
        drop(router.route_agent(&store, &warm_spec, &state, &mut exec, None, day_two + 60).expect("warm 2"));
        assert_eq!(exec.seen_sessions.last().and_then(|s| s.as_deref()), Some("sess-1"));
        let usage = super::load_wake_usage(
            &store,
            "herald",
            day_two + 120,
            &egregore_swarm_core::LocalDay::containing(day_two + 120, &TimeZone::UTC).expect("day"),
        )
        .expect("budget usage");
        assert_eq!(usage.agent_wakes_today, 0, "operator wakes do not count toward agent_wakes_today");
        assert_eq!(
            store.count_wakes_since("herald", day_two - 3_600).expect("total wakes"),
            2,
            "only wakes since UTC midnight count toward total wakes"
        );
    }

    #[test]
    fn a_reoffer_counts_toward_the_daily_limit_only_on_the_utc_day_it_fired() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("store");
        let utc_midnight = 1_797_638_400_u64;
        drop(store.ensure_agent("herald", AgentLifecycle::OnDemand, utc_midnight - 3_600).expect("register"));
        for fired_at in [utc_midnight - 1, utc_midnight, utc_midnight + 3_600] {
            let reoffer = NewWakeBatch {
                agent_name: "herald".to_owned(),
                trigger_kind: TriggerKind::Reoffer,
                source: WakeSource::Exempt,
                fired_at,
                attempt: 1,
            };
            drop(store.start_batch(&reoffer).expect("reoffer batch"));
        }
        let now = utc_midnight + 43_200;
        let local_day = LocalDay::containing(now, &TimeZone::UTC).expect("day");

        // Execute
        let usage = super::load_wake_usage(&store, "herald", now, &local_day).expect("wake usage");

        // Assert
        assert_eq!(usage.reoffers_today, 2);
    }

    #[test]
    fn router_enforces_local_day_agent_wake_limit_and_exempts_operator_events_and_schedule() {
        // Setup: Asia/Tokyo (UTC+9). At 2026-12-19T14:59:00Z it is 2026-12-19T23:59:00+09:00;
        // 2 minutes later (15:01:00Z) it is 2026-12-20T00:01:00+09:00 (still the same UTC day).
        let tokyo = TimeZone::get("Asia/Tokyo").expect("Asia/Tokyo");
        let cfg = DaemonConfig::parse(
            r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1

[archons.herald]
lifecycle = "on_demand"
idle_ttl_secs = 0
agent_wakes_per_day = 2

[archons.herald.wake]
settle_secs = 0
max_wait_secs = 0
pairwise_base_secs = 0
pairwise_reset_secs = 0

[archons.herald.schedule]
every_minutes = 60

[[role_slots]]
role = "herald"
harness = "claude"
model = "sonnet"
daytime_slots = 1
nighttime_slots = 1
"#,
        )
        .expect("cfg");
        let store = SwarmStore::open_in_memory().expect("store");
        let base_t = 1_797_692_340_u64; // 2026-12-19T14:59:00Z
        // Schedule every 60m starting at base_t - 3_597 puts next_due_at at base_t + 3 (after the hold check at base_t).
        let specs = sync_archon_registry(&store, &cfg, base_t - 3_597, &tokyo).expect("sync");
        let spec = &specs[0];
        let state = InMemorySwarmState::new();
        let mut router = WakeRouter::new(tokyo.clone());
        let mut exec = ScriptedExecutor {
            store: &store,
            availability: (SlotAvailability::Open, CooldownState::Ready),
            close_items: true,
            handoff: None,
            seen_envelopes: Vec::new(),
            seen_sessions: Vec::new(),
        };
        let enqueue = |key: &str, role: PeerRole, at: u64| {
            drop(
                store
                    .enqueue_item(&NewMailboxItem {
                        agent_name: "herald".to_owned(),
                        source: "divining".to_owned(),
                        dedupe_key: key.to_owned(),
                        priority: MailboxPriority::Waking,
                        peer_id: Some(format!("peer-{key}")),
                        peer_role: Some(role),
                        thread_id: Some(format!("thr-{key}")),
                        reply_channel: None,
                        title: key.to_owned(),
                        body: "msg".to_owned(),
                        payload_json: "{}".to_owned(),
                        arrived_at: at,
                        next_eligible_at: at,
                    })
                    .expect("enqueue"),
            );
        };

        // Execute 1: two agent wakes hit the limit.
        enqueue("a1", PeerRole::Archon, base_t - 100);
        let w1 = router.route_agent(&store, spec, &state, &mut exec, None, base_t - 100).expect("w1");
        enqueue("a2", PeerRole::Servitor, base_t - 50);
        let w2 = router.route_agent(&store, spec, &state, &mut exec, None, base_t - 50).expect("w2");
        enqueue("a3", PeerRole::Aeon, base_t);
        let held = router.route_agent(&store, spec, &state, &mut exec, None, base_t).expect("held");

        // Execute 2: operator, event, and schedule still wake without incrementing agent_wakes_today.
        enqueue("op", PeerRole::Operator, base_t + 1);
        let op_wake = router.route_agent(&store, spec, &state, &mut exec, None, base_t + 1).expect("op");
        enqueue("evt", PeerRole::System, base_t + 2);
        let evt_wake = router.route_agent(&store, spec, &state, &mut exec, None, base_t + 2).expect("evt");
        let sched_wake = router.route_agent(&store, spec, &state, &mut exec, None, base_t + 3).expect("sched");
        let count_before_midnight = store
            .count_agent_wakes_since(
                "herald",
                egregore_swarm_core::LocalDay::containing(base_t, &tokyo).expect("d").start,
            )
            .expect("count");

        // Execute 3: after local midnight (still same UTC day), held message `a3` wakes.
        let after_local_midnight = base_t + 120; // 2026-12-19T15:01:00Z = 2026-12-20T00:01:00+09:00
        let woken_next_day =
            router.route_agent(&store, spec, &state, &mut exec, None, after_local_midnight).expect("next day");

        // Execute 4: mixed batch of event + agent does not count.
        enqueue("mix-evt", PeerRole::System, after_local_midnight + 10);
        enqueue("mix-agent", PeerRole::Archon, after_local_midnight + 10);
        let _mixed =
            router.route_agent(&store, spec, &state, &mut exec, None, after_local_midnight + 10).expect("mixed");
        let count_after_mixed = store
            .count_agent_wakes_since(
                "herald",
                egregore_swarm_core::LocalDay::containing(after_local_midnight, &tokyo).expect("d2").start,
            )
            .expect("count2");

        // Assert
        assert!(matches!(w1, RouteOutcome::Dispatched { outcome: BatchOutcome::Completed, .. }));
        assert!(matches!(w2, RouteOutcome::Dispatched { outcome: BatchOutcome::Completed, .. }));
        let expected_midnight = base_t + 60; // 2026-12-19T15:00:00Z
        assert_eq!(held, RouteOutcome::Held { reason: HoldReason::AgentWakeLimit, retry_at: expected_midnight });
        assert!(matches!(op_wake, RouteOutcome::Dispatched { outcome: BatchOutcome::Completed, .. }));
        assert!(matches!(evt_wake, RouteOutcome::Dispatched { outcome: BatchOutcome::Completed, .. }));
        assert!(matches!(sched_wake, RouteOutcome::Dispatched { trigger: TriggerKind::Schedule, .. }));
        assert_eq!(count_before_midnight, 2, "operator, event, and schedule leave agent count unchanged");
        assert!(matches!(woken_next_day, RouteOutcome::Dispatched { outcome: BatchOutcome::Completed, .. }));
        assert_eq!(count_after_mixed, 1, "only a3 counts on the new local day; mixed batch is exempt");
    }

    #[test]
    fn interrupted_turn_recovery_failed_schedule_backoff_and_rate_limit_cooldown_work() {
        // Setup
        let cfg = DaemonConfig::parse(
            r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1

[archons.herald]
lifecycle = "on_demand"
idle_ttl_secs = 300

[archons.herald.schedule]
every_minutes = 60

[[role_slots]]
role = "herald"
harness = "claude"
model = "sonnet"
daytime_slots = 1
nighttime_slots = 1
"#,
        )
        .expect("cfg");
        let store = SwarmStore::open_in_memory().expect("store");
        let specs = sync_archon_registry(&store, &cfg, 1_000, &TimeZone::UTC).expect("sync");
        let spec = &specs[0];
        let state = InMemorySwarmState::new();
        let mut router = WakeRouter::new(TimeZone::UTC);

        // Execute 1: prepare a scheduled wake (at 1000 + 3600 = 4600), simulate crash before settlement, recover.
        let prep = router
            .prepare_agent(
                &store,
                spec,
                (SlotAvailability::Open, CooldownState::Ready),
                Some(&candidate("claude")),
                None,
                4_600,
            )
            .expect("prep");
        let super::PrepareOutcome::Ready(prepared) = prep else {
            panic!("expected schedule ready");
        };
        let sched_after_fire = store.get_schedule("herald").expect("sched").expect("present");
        assert_eq!(sched_after_fire.next_due_at, Some(8_200), "schedule cursor advances immediately on fire");

        let recovered = router.recover_interrupted_turns(&store, 4_650).expect("recover");
        let agent_after_recover = store.get_agent("herald").expect("agent").expect("present");
        assert_eq!(recovered, 1);
        assert_eq!(agent_after_recover.state, ArchonState::Sleeping);

        // Execute 2: settle a rate-limited turn with resets_at = 9_000 and verify claude enters harness cooldown.
        let rate_limited_delivery = rate_limited_turn("claude", "sonnet", 9_000);
        let outcome = router
            .settle_prepared(
                &store,
                spec,
                &prepared,
                &rate_limited_delivery,
                &state,
                super::SettleTiming { now_secs: 4_700, default_cooldown_end: 5_000 },
            )
            .expect("settle");

        // Assert
        assert!(matches!(outcome, RouteOutcome::Dispatched { outcome: BatchOutcome::RateLimited, .. }));
        assert!(state.is_harness_in_cooldown("claude", 8_999).expect("cooling until the reported reset"));
        assert!(!state.is_harness_in_cooldown("claude", 9_001).expect("cleared after reset"));
    }

    /// A turn on `harness` and `model` that ended at a usage limit until `resets_at`.
    fn rate_limited_turn(harness: &str, model: &str, resets_at: u64) -> WakeTurnDelivery {
        WakeTurnDelivery {
            session_id: None,
            terminal_address: None,
            harness: Some(harness.to_owned()),
            model: Some(model.to_owned()),
            usage: TurnUsage::default(),
            context_tokens: 0,
            cost_microusd: 0,
            outcome: TurnOutcome::RateLimited,
            error_text: Some("limited".to_owned()),
            rate_limit_resets_at: Some(resets_at),
            allowance: Vec::new(),
            handoff_captured: None,
        }
    }

    #[test]
    fn mail_of_a_rate_limited_turn_waits_out_the_backoff_and_the_cooldown_but_not_the_cooldowns_first_end() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("store");
        let specs = sync_archon_registry(&store, &herald_config(), 1_000, &TimeZone::UTC).expect("sync");
        let spec = &specs[0];
        let state = InMemorySwarmState::new();
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: "divining".to_owned(),
                    dedupe_key: "op-1".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: Some("xarillian".to_owned()),
                    peer_role: Some(PeerRole::Operator),
                    thread_id: Some("thr-1".to_owned()),
                    reply_channel: None,
                    title: "Ping".to_owned(),
                    body: "Please inspect.".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: 1_000,
                    next_eligible_at: 1_000,
                })
                .expect("enqueue"),
        );
        let mut router = WakeRouter::new(TimeZone::UTC);
        let ready = (SlotAvailability::Open, CooldownState::Ready);
        let prepared = router.prepare_agent(&store, spec, ready, Some(&candidate("claude")), None, 1_010);
        let PrepareOutcome::Ready(prepared) = prepared.expect("prepare") else {
            panic!("expected a ready wake");
        };
        let mut exec = ScriptedExecutor {
            store: &store,
            availability: (SlotAvailability::Open, CooldownState::HarnessCooling { until: 9_000 }),
            close_items: true,
            handoff: None,
            seen_envelopes: Vec::new(),
            seen_sessions: Vec::new(),
        };

        // Execute
        let timing = super::SettleTiming { now_secs: 1_100, default_cooldown_end: 3_000 };
        let turn = rate_limited_turn("claude", "sonnet", 9_000);
        drop(router.settle_prepared(&store, spec, &prepared, &turn, &state, timing).expect("settle"));
        let pending = store.list_pending_items("herald").expect("pending");
        let cooling = router.route_agent(&store, spec, &state, &mut exec, None, 1_400).expect("while cooling");
        exec.availability = ready;
        let ended = router.route_agent(&store, spec, &state, &mut exec, None, 1_401).expect("once ended");

        // Assert
        assert_eq!(pending.iter().map(|item| item.next_eligible_at).collect::<Vec<_>>(), [1_400]);
        assert!(matches!(cooling, RouteOutcome::Held { reason: HoldReason::HarnessCooling, .. }), "{cooling:?}");
        assert!(matches!(ended, RouteOutcome::Dispatched { outcome: BatchOutcome::Completed, .. }), "{ended:?}");
        assert!(exec.seen_envelopes[0].contains("Please inspect."), "{:?}", exec.seen_envelopes);
    }

    #[test]
    fn a_turn_that_started_before_its_harnesss_cooldown_was_ended_starts_no_cooldown() {
        for (harness, model) in [("claude", "sonnet"), ("pi", "qwen")] {
            for (ended_at, cools) in [(1_099, true), (1_100, false), (1_250, false)] {
                // Setup
                let store = SwarmStore::open_in_memory().expect("store");
                let (router, spec, prepared) = prepare_on_pi_session(&store, harness);
                let state = InMemorySwarmState::new();
                state.set_harness_cooldown(harness, 9_000).expect("cooldown");
                state.end_cooldowns(harness, ended_at).expect("end");

                // Execute
                let timing = super::SettleTiming { now_secs: 1_300, default_cooldown_end: 3_000 };
                let turn = rate_limited_turn(harness, model, 9_000);
                drop(router.settle_prepared(&store, &spec, &prepared, &turn, &state, timing).expect("settle"));

                // Assert
                assert_eq!(prepared.fired_at, 1_100);
                let cooldowns = state.cooldowns(1_300).expect("cooldowns");
                assert_eq!(!cooldowns.is_empty(), cools, "{harness} ended at {ended_at}: {cooldowns:?}");
            }
        }
    }

    fn candidate(harness: &str) -> ArchonModelCandidate {
        ArchonModelCandidate {
            harness: harness.to_owned(),
            model: String::new(),
            effort: String::new(),
            mode: None,
            context_limit: ContextLimit::Default,
        }
    }

    /// Prepares a manual wake on `harness` for herald, whose session `sess-old` runs on pi.
    fn prepare_on_pi_session(store: &SwarmStore, harness: &str) -> (WakeRouter, ArchonSpec, Box<PreparedWake>) {
        let mut specs = sync_archon_registry(store, &herald_config(), 1_000, &TimeZone::UTC).expect("sync");
        let binding = SessionBinding {
            terminal_address: None,
            session_id: Some("sess-old".to_owned()),
            harness: Some("pi".to_owned()),
            model: Some("qwen".to_owned()),
            updated_at: 1_000,
        };
        store.update_session("herald", &binding).expect("bind session");
        let mut router = WakeRouter::new(TimeZone::UTC);
        let manual = ManualWakeRequest { reason: "manual".to_owned(), source: egregore_swarm_core::WakeSource::Exempt };
        let availability = (SlotAvailability::Open, CooldownState::Ready);
        let PrepareOutcome::Ready(prepared) = router
            .prepare_agent(store, &specs[0], availability, Some(&candidate(harness)), Some(&manual), 1_100)
            .expect("prepare")
        else {
            panic!("expected a prepared wake");
        };
        (router, specs.remove(0), prepared)
    }

    #[test]
    fn a_wake_on_another_harness_than_the_sessions_starts_a_fresh_session() {
        // Setup: the harness of the wake, and the session it resumes.
        let cases = [("pi", Some("sess-old")), ("claude", None)];

        for (harness, expected) in cases {
            let store = SwarmStore::open_in_memory().expect("store");

            // Execute
            let (_, _, prepared) = prepare_on_pi_session(&store, harness);

            // Assert
            assert_eq!(prepared.resumed_session_id.as_deref(), expected, "{harness}");
        }
    }

    #[test]
    fn a_refused_wake_keeps_the_archons_session_and_a_failed_one_drops_it() {
        // Setup: the outcome of a resumed wake, and the session the archon holds afterwards.
        let cases = [(TurnOutcome::Refused, Some("sess-old")), (TurnOutcome::Error, None)];

        for (outcome, expected) in cases {
            let store = SwarmStore::open_in_memory().expect("store");
            let (router, spec, prepared) = prepare_on_pi_session(&store, "pi");
            let delivery = WakeTurnDelivery {
                session_id: Some("sess-old".to_owned()),
                terminal_address: None,
                harness: Some("pi".to_owned()),
                model: Some("qwen".to_owned()),
                usage: TurnUsage::default(),
                context_tokens: 0,
                cost_microusd: 0,
                outcome,
                error_text: Some("no turn".to_owned()),
                rate_limit_resets_at: None,
                allowance: Vec::new(),
                handoff_captured: None,
            };
            let timing = super::SettleTiming { now_secs: 1_200, default_cooldown_end: 3_000 };

            // Execute
            let state = InMemorySwarmState::new();
            router.settle_prepared(&store, &spec, &prepared, &delivery, &state, timing).expect("settle");

            // Assert
            let agent = store.get_agent("herald").expect("get").expect("present");
            assert_eq!(agent.active_session_id.as_deref(), expected, "{outcome:?}");
        }
    }

    #[test]
    fn scheduled_alarm_wakes_with_reason_and_marks_alarm_fired_so_it_does_not_refire() {
        // Setup
        let cfg = herald_config();
        let store = SwarmStore::open_in_memory().expect("store");
        let specs = sync_archon_registry(&store, &cfg, 1_000, &TimeZone::UTC).expect("sync");
        let spec = &specs[0];
        let state = InMemorySwarmState::new();
        let alarm = store.schedule_alarm("herald", 2_000, "check factory PR #99", "herald", 1_000).expect("alarm");
        let mut router = WakeRouter::new(TimeZone::UTC);
        let mut exec = ScriptedExecutor {
            store: &store,
            availability: (SlotAvailability::Open, CooldownState::Ready),
            close_items: true,
            handoff: None,
            seen_envelopes: Vec::new(),
            seen_sessions: Vec::new(),
        };

        // Execute
        let before = router.route_agent(&store, spec, &state, &mut exec, None, 1_999).expect("before");
        let fired = router.route_agent(&store, spec, &state, &mut exec, None, 2_000).expect("fired");
        let after = router.route_agent(&store, spec, &state, &mut exec, None, 2_060).expect("after");

        // Assert
        assert!(matches!(before, RouteOutcome::Slept { .. }));
        assert!(matches!(
            fired,
            RouteOutcome::Dispatched { trigger: TriggerKind::Alarm, outcome: BatchOutcome::Completed, .. }
        ));
        assert!(matches!(after, RouteOutcome::Slept { .. }));
        assert!(store.list_pending_alarms("herald").expect("pending").is_empty());
        assert_eq!(exec.seen_envelopes.len(), 1);
        assert!(exec.seen_envelopes[0].contains(&format!("- [{}] check factory PR #99", alarm.id)));
    }

    #[test]
    fn the_daemons_alarm_wakes_at_once_beside_a_full_set_of_the_archons_own_and_a_settling_item() {
        // Setup
        let cfg = herald_config();
        let store = SwarmStore::open_in_memory().expect("store");
        let specs = sync_archon_registry(&store, &cfg, 1_000, &TimeZone::UTC).expect("sync");
        for _ in 0..SwarmStore::MAX_PENDING_ALARMS_PER_AGENT {
            drop(store.schedule_alarm("herald", 9_000, "look again", "herald", 1_000).expect("own alarm"));
        }
        let refused = store.schedule_alarm("herald", 9_000, "one more", "herald", 1_000);
        let ready = "Your worktree is ready";
        drop(store.schedule_alarm("herald", 1_000, ready, SwarmStore::DAEMON, 1_000).expect("daemon alarm"));
        let mut exec = ScriptedExecutor {
            store: &store,
            availability: (SlotAvailability::Open, CooldownState::Ready),
            close_items: true,
            handoff: None,
            seen_envelopes: Vec::new(),
            seen_sessions: Vec::new(),
        };

        // Execute
        let woken = WakeRouter::new(TimeZone::UTC)
            .route_agent(&store, &specs[0], &InMemorySwarmState::new(), &mut exec, None, 1_000)
            .expect("route");

        // Assert
        assert!(refused.is_err());
        assert!(matches!(woken, RouteOutcome::Dispatched { trigger: TriggerKind::Alarm, .. }), "{woken:?}");
        assert!(exec.seen_envelopes[0].contains(ready), "{:?}", exec.seen_envelopes);
    }

    #[test]
    fn mailbox_retention_session_resume_at_the_limit_and_rate_limit_reset_boundaries_hold() {
        // Setup
        let cfg = herald_config();
        let store = SwarmStore::open_in_memory().expect("store");
        let specs = sync_archon_registry(&store, &cfg, 1_000, &TimeZone::UTC).expect("sync");
        let spec = &specs[0];
        let state = InMemorySwarmState::new();
        let mut router = WakeRouter::new(TimeZone::UTC);

        // Enqueue one 2-day-old item (retained) and one 15-day-old item (expired).
        let now = 20 * 86_400;
        let two_days_ago = now - 2 * 86_400;
        let fifteen_days_ago = now - 15 * 86_400;
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: "divining".to_owned(),
                    dedupe_key: "recent".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: Some("xarillian".to_owned()),
                    peer_role: Some(PeerRole::Operator),
                    thread_id: Some("thr-recent".to_owned()),
                    reply_channel: None,
                    title: "Recent item".to_owned(),
                    body: "Still valid".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: two_days_ago,
                    next_eligible_at: two_days_ago,
                })
                .expect("recent"),
        );
        drop(
            store
                .enqueue_item(&NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: "divining".to_owned(),
                    dedupe_key: "stale".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: Some("xarillian".to_owned()),
                    peer_role: Some(PeerRole::Operator),
                    thread_id: Some("thr-stale".to_owned()),
                    reply_channel: None,
                    title: "Stale item".to_owned(),
                    body: "Should expire".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: fifteen_days_ago,
                    next_eligible_at: fifteen_days_ago,
                })
                .expect("stale"),
        );

        // Give herald an existing session whose context already reached its limit, plus an older handoff note.
        store
            .update_session(
                "herald",
                &egregore_swarm_store::SessionBinding {
                    terminal_address: None,
                    session_id: Some("sess-old".to_owned()),
                    harness: Some("claude".to_owned()),
                    model: Some("sonnet".to_owned()),
                    updated_at: two_days_ago,
                },
            )
            .expect("session");
        store.set_agent_state("herald", ArchonState::WarmIdle, Some(two_days_ago), two_days_ago).expect("warm");
        store
            .record_turn_completion(
                "herald",
                &egregore_swarm_store::TurnCompletionUpdate {
                    state: ArchonState::WarmIdle,
                    last_context_tokens: DEFAULT_CONTEXT_LIMIT,
                    idle_until: Some(now + 600),
                    turn_ended_at: two_days_ago,
                },
            )
            .expect("tokens");
        store
            .save_handoff_note("herald", "Carry CODENAME-77 across rotation.", Some("sess-old"), two_days_ago)
            .expect("handoff");

        // Execute
        let expired = router.expire_stale(&store, now).expect("expire");
        let prep = router
            .prepare_agent(
                &store,
                spec,
                (SlotAvailability::Open, CooldownState::Ready),
                Some(&candidate("claude")),
                None,
                now,
            )
            .expect("prepare");
        let super::PrepareOutcome::Ready(prepared) = prep else {
            panic!("expected ready batch with recent item");
        };

        // Settle with rate_limit_resets_at == now (not strictly in the future): must use default_cooldown_end.
        let at_boundary = rate_limited_turn("pi", "qwen", now);
        let default_end = now + 1_800;
        drop(
            router
                .settle_prepared(
                    &store,
                    spec,
                    &prepared,
                    &at_boundary,
                    &state,
                    super::SettleTiming { now_secs: now, default_cooldown_end: default_end },
                )
                .expect("settle boundary"),
        );

        // Assert
        assert_eq!(expired, 1, "only the 15-day-old item expires while the 2-day-old item stays pending");
        assert_eq!(prepared.plan.waking_items.len(), 1, "two-day item stays pending while 15-day item expires");
        assert!(prepared.envelope.contains("Recent item"));
        assert!(!prepared.envelope.contains("Stale item"));
        assert_eq!(
            prepared.resumed_session_id.as_deref(),
            Some("sess-old"),
            "a session over the limit without a new note is resumed"
        );
        assert!(prepared.envelope.contains("egregore asks for a handoff note after this turn"));
        assert!(!prepared.envelope.contains("Carry CODENAME-77"), "an older note is not repeated on resume");
        assert!(
            state.is_model_in_cooldown("pi", "qwen", now + 900).expect("cooling until default_end"),
            "reset timestamp equal to now must fall back to default_cooldown_end"
        );
    }
}
