//! Backend abstraction and SQLite-backed implementation for persistent-agent RPC services.

use std::fmt;
use std::sync::{Arc, Mutex};

use egregore_contracts::{Error, Result};
use egregore_swarm_core::{AgentAlarm, ItemClosure, MailboxPriority, PeerRole, PersistentAgentState};
use egregore_swarm_store::{EnqueueResult, NewMailboxItem, SwarmStore};

const SECONDS_PER_DAY: u64 = 86_400;

/// Request payload received by `MailboxIngress::enqueue`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcMailboxItemRequest {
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
}

/// Outcome returned by `MailboxIngress::enqueue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RpcEnqueueOutcome {
    Queued,
    Deduplicated,
    UnknownAgent,
}

/// Summary row returned by `PersistentAgentControl::listAgents`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistentAgentSummary {
    pub name: String,
    pub lifecycle: String,
    pub state: String,
    pub queued_waking: u32,
    pub queued_passive: u32,
    pub next_wake_at: Option<u64>,
    pub last_context_tokens: u64,
    pub wakes_today: u32,
    pub refused_wakes_today: u32,
    pub last_batch_outcome: String,
}

/// Session coordinates returned by `PersistentAgentControl::prepareAttach`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachPreparation {
    pub session_id: String,
    pub harness: String,
    pub model: String,
}

/// Whether `set_quiet` adds or removes a peer from the quiet list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuietAction {
    Mute,
    Unmute,
}

/// Callback invoked when `triggerWake` requests an immediate manual wake.
pub type WakeTriggerHook = Arc<dyn Fn(&str, &str) -> Result<()> + Send + Sync>;

/// Callback invoked when `prepareAttach` requests hibernating any warm worker and taking the attach lock.
pub type PrepareAttachHook = Arc<dyn Fn(&str, Option<i32>) -> Result<()> + Send + Sync>;

/// Callback invoked when `completeAttach` releases the attach lock.
pub type CompleteAttachHook = Arc<dyn Fn(&str) -> Result<()> + Send + Sync>;

/// Thread-safe backend serving `MailboxIngress` and `PersistentAgentControl` RPC calls.
pub trait PersistentSwarmBackend: Send + Sync {
    /// Enqueues a mailbox item for a registered persistent agent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or storage failure.
    fn enqueue(&self, item: &RpcMailboxItemRequest) -> Result<(RpcEnqueueOutcome, String)>;

    /// Marks one mailbox item as `answered`, `declined`, or `abstained`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] if the item is missing or owned by another agent.
    fn close_item(
        &self,
        agent: &str,
        item_id: &str,
        closure: ItemClosure,
        reason: &str,
        now_epoch_secs: u64,
    ) -> Result<()>;

    /// Lists summary rows for every persistent agent in the store.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on storage failure.
    fn list_agents(&self, now_epoch_secs: u64) -> Result<Vec<PersistentAgentSummary>>;

    /// Creates or replaces a keyed operator briefing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or storage failure.
    fn set_briefing(
        &self,
        agent: &str,
        key: &str,
        body: &str,
        expires_at: Option<u64>,
        now_epoch_secs: u64,
    ) -> Result<()>;

    /// Clears a keyed operator briefing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on storage failure.
    fn clear_briefing(&self, agent: &str, key: &str) -> Result<()>;

    /// Adds or removes a peer from an agent's quiet list.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or storage failure.
    fn set_quiet(
        &self,
        agent: &str,
        peer_id: &str,
        action: QuietAction,
        reason: &str,
        now_epoch_secs: u64,
    ) -> Result<()>;

    /// Requests an immediate manual wake for `agent`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `agent` is unknown or wake scheduling fails.
    fn trigger_wake(&self, agent: &str, reason: &str) -> Result<()>;

    /// Transitions an agent into `attached` state and returns its active session metadata.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the agent does not exist or is currently working.
    fn prepare_attach(&self, agent: &str, caller_pid: Option<i32>, now_epoch_secs: u64) -> Result<AttachPreparation>;

    /// Restores an attached agent to `sleeping` so automated wake delivery resumes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] if the agent does not exist or updating fails.
    fn complete_attach(&self, agent: &str, now_epoch_secs: u64) -> Result<()>;

    /// Schedules a one-shot alarm for `agent` at `fire_at`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `agent` is unknown, `reason` is empty, or the pending alarm
    /// limit is reached, or [`Error::Database`] on storage failure.
    fn schedule_alarm(
        &self,
        agent: &str,
        fire_at: u64,
        reason: &str,
        created_by: &str,
        now_epoch_secs: u64,
    ) -> Result<AgentAlarm>;

    /// Cancels a pending alarm owned by `agent`, returning whether an alarm was cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `agent` is unknown or [`Error::Database`] on storage failure.
    fn cancel_alarm(&self, agent: &str, alarm_id: &str) -> Result<bool>;

    /// Lists pending alarms for `agent`, soonest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `agent` is unknown or [`Error::Database`] on storage failure.
    fn list_alarms(&self, agent: &str) -> Result<Vec<AgentAlarm>>;
}

/// Default [`PersistentSwarmBackend`] backed directly by [`SwarmStore`] inside a mutex.
pub struct SwarmStoreBackend {
    store: Mutex<SwarmStore>,
    on_trigger_wake: Option<WakeTriggerHook>,
    on_prepare_attach: Option<PrepareAttachHook>,
    on_complete_attach: Option<CompleteAttachHook>,
}

impl fmt::Debug for SwarmStoreBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SwarmStoreBackend").finish_non_exhaustive()
    }
}

impl SwarmStoreBackend {
    /// Wraps `store` as a thread-safe persistent-agent backend.
    #[must_use]
    pub fn new(store: SwarmStore) -> Self {
        Self { store: Mutex::new(store), on_trigger_wake: None, on_prepare_attach: None, on_complete_attach: None }
    }

    /// Attaches a hook invoked whenever `triggerWake` is called.
    #[must_use]
    pub fn with_wake_hook(mut self, hook: WakeTriggerHook) -> Self {
        self.on_trigger_wake = Some(hook);
        self
    }

    /// Attaches hooks that hibernate warm workers and manage attach locks in the runtime worker pool.
    #[must_use]
    pub fn with_attach_hooks(mut self, on_prepare: PrepareAttachHook, on_complete: CompleteAttachHook) -> Self {
        self.on_prepare_attach = Some(on_prepare);
        self.on_complete_attach = Some(on_complete);
        self
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, SwarmStore>> {
        self.store.lock().map_err(|err| Error::Ipc(format!("swarm store lock poisoned: {err}")))
    }
}

impl PersistentSwarmBackend for SwarmStoreBackend {
    fn enqueue(&self, item: &RpcMailboxItemRequest) -> Result<(RpcEnqueueOutcome, String)> {
        let store = self.lock()?;
        if store.get_agent(&item.agent_name)?.is_none() {
            return Ok((RpcEnqueueOutcome::UnknownAgent, String::new()));
        }
        let outcome = store.enqueue_item(&NewMailboxItem {
            agent_name: item.agent_name.clone(),
            source: item.source.clone(),
            dedupe_key: item.dedupe_key.clone(),
            priority: item.priority,
            peer_id: item.peer_id.clone(),
            peer_role: item.peer_role,
            thread_id: item.thread_id.clone(),
            reply_channel: item.reply_channel.clone(),
            title: item.title.clone(),
            body: item.body.clone(),
            payload_json: item.payload_json.clone(),
            arrived_at: item.arrived_at,
            next_eligible_at: item.arrived_at,
        })?;
        match outcome {
            EnqueueResult::Queued { item_id } => Ok((RpcEnqueueOutcome::Queued, item_id)),
            EnqueueResult::Deduplicated { item_id } => Ok((RpcEnqueueOutcome::Deduplicated, item_id)),
        }
    }

    fn close_item(
        &self,
        agent: &str,
        item_id: &str,
        closure: ItemClosure,
        reason: &str,
        now_epoch_secs: u64,
    ) -> Result<()> {
        let store = self.lock()?;
        drop(store.close_item(agent, item_id, closure, reason, now_epoch_secs)?);
        Ok(())
    }

    fn list_agents(&self, now_epoch_secs: u64) -> Result<Vec<PersistentAgentSummary>> {
        let store = self.lock()?;
        let day_start = (now_epoch_secs / SECONDS_PER_DAY).saturating_mul(SECONDS_PER_DAY);
        let agents = store.list_agents()?;
        let mut out = Vec::with_capacity(agents.len());
        for agent in agents {
            let counts = store.count_pending_by_priority(&agent.name)?;
            let schedule = store.get_schedule(&agent.name)?;
            let wakes_today = store.count_wakes_since(&agent.name, day_start)?;
            let last_batch_outcome = store
                .recent_batches(&agent.name, 1)?
                .first()
                .map_or_else(String::new, |batch| batch.outcome.as_str().to_owned());
            out.push(PersistentAgentSummary {
                name: agent.name,
                lifecycle: agent.lifecycle.as_str().to_owned(),
                state: agent.state.as_str().to_owned(),
                queued_waking: counts.waking,
                queued_passive: counts.passive,
                next_wake_at: schedule.and_then(|s| s.next_due_at),
                last_context_tokens: agent.last_context_tokens,
                wakes_today,
                refused_wakes_today: agent.refused_wakes_today,
                last_batch_outcome,
            });
        }
        Ok(out)
    }

    fn set_briefing(
        &self,
        agent: &str,
        key: &str,
        body: &str,
        expires_at: Option<u64>,
        now_epoch_secs: u64,
    ) -> Result<()> {
        let store = self.lock()?;
        require_known_agent(&store, agent)?;
        drop(store.set_briefing(agent, key, body, expires_at, now_epoch_secs)?);
        Ok(())
    }

    fn clear_briefing(&self, agent: &str, key: &str) -> Result<()> {
        let store = self.lock()?;
        require_known_agent(&store, agent)?;
        let _cleared: bool = store.clear_briefing(agent, key)?;
        Ok(())
    }

    fn set_quiet(
        &self,
        agent: &str,
        peer_id: &str,
        action: QuietAction,
        reason: &str,
        now_epoch_secs: u64,
    ) -> Result<()> {
        let store = self.lock()?;
        require_known_agent(&store, agent)?;
        match action {
            QuietAction::Mute => store.add_quiet_peer(agent, peer_id, reason, now_epoch_secs)?,
            QuietAction::Unmute => {
                let _removed: bool = store.remove_quiet_peer(agent, peer_id)?;
            }
        }
        Ok(())
    }

    fn trigger_wake(&self, agent: &str, reason: &str) -> Result<()> {
        {
            let store = self.lock()?;
            require_known_agent(&store, agent)?;
        }
        if let Some(hook) = &self.on_trigger_wake {
            hook(agent, reason)?;
        }
        Ok(())
    }

    fn prepare_attach(&self, agent: &str, caller_pid: Option<i32>, now_epoch_secs: u64) -> Result<AttachPreparation> {
        {
            let store = self.lock()?;
            let row = store
                .get_agent(agent)?
                .ok_or_else(|| Error::Validation(format!("persistent agent `{agent}` not found")))?;
            if row.state == PersistentAgentState::Working {
                return Err(Error::Validation(format!(
                    "persistent agent `{agent}` is currently working; wait for the turn to finish before attaching"
                )));
            }
        }
        // Hibernate any live warm worker and lock the pool before marking the store row attached.
        if let Some(hook) = &self.on_prepare_attach {
            hook(agent, caller_pid)?;
        }
        let store = self.lock()?;
        let row = store
            .get_agent(agent)?
            .ok_or_else(|| Error::Validation(format!("persistent agent `{agent}` not found")))?;
        if row.state == PersistentAgentState::Working {
            if let Some(release) = &self.on_complete_attach {
                drop(release(agent));
            }
            return Err(Error::Validation(format!(
                "persistent agent `{agent}` is currently working; wait for the turn to finish before attaching"
            )));
        }
        store.set_agent_state(agent, PersistentAgentState::Attached, None, now_epoch_secs)?;
        Ok(AttachPreparation {
            session_id: row.active_session_id.unwrap_or_default(),
            harness: row.session_harness.unwrap_or_default(),
            model: row.session_model.unwrap_or_default(),
        })
    }

    fn complete_attach(&self, agent: &str, now_epoch_secs: u64) -> Result<()> {
        if let Some(hook) = &self.on_complete_attach {
            hook(agent)?;
        }
        let store = self.lock()?;
        require_known_agent(&store, agent)?;
        store.set_agent_state(agent, PersistentAgentState::Sleeping, None, now_epoch_secs)
    }

    fn schedule_alarm(
        &self,
        agent: &str,
        fire_at: u64,
        reason: &str,
        created_by: &str,
        now_epoch_secs: u64,
    ) -> Result<AgentAlarm> {
        let store = self.lock()?;
        require_known_agent(&store, agent)?;
        store.schedule_alarm(agent, fire_at, reason, created_by, now_epoch_secs)
    }

    fn cancel_alarm(&self, agent: &str, alarm_id: &str) -> Result<bool> {
        let store = self.lock()?;
        require_known_agent(&store, agent)?;
        store.cancel_alarm(agent, alarm_id)
    }

    fn list_alarms(&self, agent: &str) -> Result<Vec<AgentAlarm>> {
        let store = self.lock()?;
        require_known_agent(&store, agent)?;
        store.list_pending_alarms(agent)
    }
}

fn require_known_agent(store: &SwarmStore, agent: &str) -> Result<()> {
    if store.get_agent(agent)?.is_none() {
        return Err(Error::Validation(format!("persistent agent `{agent}` not found")));
    }
    Ok(())
}
