//! Backend abstraction and SQLite-backed implementation for persistent-agent RPC services.

use std::fmt;
use std::sync::{Arc, Mutex};

use egregore_contracts::{Error, Result};
use egregore_swarm_core::{
    AgentAlarm, AgentLifecycle, ArchonActivity, ArchonMail, ArchonRecord, ArchonSession, ArchonState, ArchonSummary,
    ArchonWake, AttachPreparation, ItemClosure, MailboxItem, MuteAction, RpcEnqueueOutcome, RpcMailboxItemRequest,
    WakeBatchRecord, WakeSource,
};
use egregore_swarm_store::{EnqueueResult, NewMailboxItem, SwarmStore};

const SECONDS_PER_DAY: u64 = 86_400;

/// How many wakes of each archon the operator sees.
const SHOWN_WAKES: usize = 8;

/// Callback invoked when `triggerWake` requests an immediate manual wake.
pub type WakeTriggerHook = Arc<dyn Fn(&str, &str, WakeSource) -> Result<()> + Send + Sync>;

/// Callback returning when the archon with the given name wakes next, as the daemon last evaluated it, in seconds since
/// the epoch.
pub type NextWakeHook = Arc<dyn Fn(&str) -> Result<Option<u64>> + Send + Sync>;

/// Callback invoked when `prepareAttach` requests hibernating any warm worker and taking the attach lock.
pub type PrepareAttachHook = Arc<dyn Fn(&str, Option<i32>) -> Result<()> + Send + Sync>;

/// Callback invoked when `completeAttach` releases the attach lock.
pub type CompleteAttachHook = Arc<dyn Fn(&str) -> Result<()> + Send + Sync>;

/// Thread-safe backend serving `MailboxIngress` and `PersistentAgentControl` RPC calls.
pub trait ArchonSwarmBackend: Send + Sync {
    /// Enqueues a mailbox item for a registered persistent agent, which gets it at once.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or storage failure.
    fn enqueue(&self, item: &RpcMailboxItemRequest) -> Result<(RpcEnqueueOutcome, String)> {
        self.enqueue_at(item, item.arrived_at)
    }

    /// Enqueues a mailbox item for a registered persistent agent, which gets it from `next_eligible_at` on.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or storage failure.
    fn enqueue_at(&self, item: &RpcMailboxItemRequest, next_eligible_at: u64) -> Result<(RpcEnqueueOutcome, String)>;

    /// Deletes an item that `agent` cannot get yet, dismissed or not, and returns whether there was one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on storage failure.
    fn delete_held(&self, agent: &str, item_id: &str, now_epoch_secs: u64) -> Result<bool>;

    /// Dismisses an item that no turn reads, and returns whether it was pending.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on storage failure.
    fn dismiss_pending(&self, agent: &str, item_id: &str, reason: &str, now_epoch_secs: u64) -> Result<bool>;

    /// Makes a dismissed item pending again, and returns whether it was dismissed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on storage failure.
    fn reopen(&self, agent: &str, item_id: &str) -> Result<bool>;

    /// Returns the state, pending mail, and last wakes of every archon in the config.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on storage failure.
    fn archon_activity(&self, now_epoch_secs: u64) -> Result<Vec<ArchonActivity>>;

    /// Refuses an `agent` that is not in the config.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `agent` is unknown, or [`Error::Database`] on storage failure.
    fn require_archon(&self, agent: &str) -> Result<()>;

    /// Marks one mailbox item as `answered` or `dismissed`.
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
    fn list_archons(&self, now_epoch_secs: u64) -> Result<Vec<ArchonSummary>>;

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
    fn set_mute(&self, agent: &str, peer_id: &str, action: MuteAction, reason: &str, now_epoch_secs: u64)
    -> Result<()>;

    /// Requests an immediate manual wake for `agent`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `agent` is unknown or wake scheduling fails.
    fn trigger_wake(&self, agent: &str, reason: &str, source: WakeSource) -> Result<()>;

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

/// Default [`ArchonSwarmBackend`] backed directly by [`SwarmStore`] inside a mutex.
pub struct SwarmStoreBackend {
    store: Mutex<SwarmStore>,
    on_trigger_wake: Option<WakeTriggerHook>,
    next_wake: Option<NextWakeHook>,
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
        Self {
            store: Mutex::new(store),
            on_trigger_wake: None,
            next_wake: None,
            on_prepare_attach: None,
            on_complete_attach: None,
        }
    }

    /// Attaches a hook that tells when an archon wakes next.
    #[must_use]
    pub fn with_next_wake_hook(mut self, hook: NextWakeHook) -> Self {
        self.next_wake = Some(hook);
        self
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

    fn next_wake_after(&self, agent: &str, now_epoch_secs: u64) -> Result<Option<u64>> {
        let next = self.next_wake.as_ref().map_or(Ok(None), |hook| hook(agent))?;
        Ok(next.filter(|at| *at > now_epoch_secs))
    }
}

impl ArchonSwarmBackend for SwarmStoreBackend {
    fn enqueue_at(&self, item: &RpcMailboxItemRequest, next_eligible_at: u64) -> Result<(RpcEnqueueOutcome, String)> {
        let store = self.lock()?;
        if active_agent(&store, &item.agent_name)?.is_none() {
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
            next_eligible_at,
        })?;
        match outcome {
            EnqueueResult::Queued { item_id } => Ok((RpcEnqueueOutcome::Queued, item_id)),
            EnqueueResult::Deduplicated { item_id } => Ok((RpcEnqueueOutcome::Deduplicated, item_id)),
        }
    }

    fn delete_held(&self, agent: &str, item_id: &str, now_epoch_secs: u64) -> Result<bool> {
        self.lock()?.delete_held_item(agent, item_id, now_epoch_secs)
    }

    fn dismiss_pending(&self, agent: &str, item_id: &str, reason: &str, now_epoch_secs: u64) -> Result<bool> {
        self.lock()?.dismiss_pending_item(agent, item_id, reason, now_epoch_secs)
    }

    fn reopen(&self, agent: &str, item_id: &str) -> Result<bool> {
        self.lock()?.reopen_item(agent, item_id)
    }

    fn archon_activity(&self, now_epoch_secs: u64) -> Result<Vec<ArchonActivity>> {
        let store = self.lock()?;
        let archons = store.list_agents()?.into_iter().filter(is_archon);
        archons
            .map(|row| {
                Ok(ArchonActivity {
                    next_wake_at: self.next_wake_after(&row.name, now_epoch_secs)?,
                    mail: store.list_pending_items(&row.name)?.into_iter().rev().map(shown_mail).collect(),
                    wakes: store.recent_batches(&row.name, SHOWN_WAKES)?.iter().map(shown_wake).collect(),
                    session: row.active_session_id.map_or(ArchonSession::Missing, |_| ArchonSession::Kept),
                    state: row.state,
                    name: row.name,
                })
            })
            .collect()
    }

    fn require_archon(&self, agent: &str) -> Result<()> {
        let store = self.lock()?;
        match active_agent(&store, agent)?.filter(is_archon) {
            Some(_) => Ok(()),
            None => Err(Error::Validation(format!("There is no archon `{agent}`."))),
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

    fn list_archons(&self, now_epoch_secs: u64) -> Result<Vec<ArchonSummary>> {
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
            out.push(ArchonSummary {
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
        drop(require_active_agent(&store, agent)?);
        drop(store.set_briefing(agent, key, body, expires_at, now_epoch_secs)?);
        Ok(())
    }

    fn clear_briefing(&self, agent: &str, key: &str) -> Result<()> {
        let store = self.lock()?;
        drop(require_active_agent(&store, agent)?);
        let _cleared: bool = store.clear_briefing(agent, key)?;
        Ok(())
    }

    fn set_mute(
        &self,
        agent: &str,
        peer_id: &str,
        action: MuteAction,
        reason: &str,
        now_epoch_secs: u64,
    ) -> Result<()> {
        let store = self.lock()?;
        drop(require_active_agent(&store, agent)?);
        match action {
            MuteAction::Mute => store.add_muted_peer(agent, peer_id, reason, now_epoch_secs)?,
            MuteAction::Unmute => {
                let _removed: bool = store.remove_muted_peer(agent, peer_id)?;
            }
        }
        Ok(())
    }

    fn trigger_wake(&self, agent: &str, reason: &str, source: WakeSource) -> Result<()> {
        {
            let store = self.lock()?;
            drop(require_active_agent(&store, agent)?);
        }
        if let Some(hook) = &self.on_trigger_wake {
            hook(agent, reason, source)?;
        }
        Ok(())
    }

    fn prepare_attach(&self, agent: &str, caller_pid: Option<i32>, now_epoch_secs: u64) -> Result<AttachPreparation> {
        {
            let store = self.lock()?;
            let row = require_active_agent(&store, agent)?;
            if row.state == ArchonState::Working {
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
        let row = require_active_agent(&store, agent)?;
        if row.state == ArchonState::Working {
            if let Some(release) = &self.on_complete_attach {
                drop(release(agent));
            }
            return Err(Error::Validation(format!(
                "persistent agent `{agent}` is currently working; wait for the turn to finish before attaching"
            )));
        }
        store.set_agent_state(agent, ArchonState::Attached, None, now_epoch_secs)?;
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
        // Release a retired archon too. Its row would otherwise stay attached, and it would never wake after it returns.
        if store.get_agent(agent)?.is_none() {
            return Err(not_found(agent));
        }
        store.set_agent_state(agent, ArchonState::Sleeping, None, now_epoch_secs)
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
        drop(require_active_agent(&store, agent)?);
        store.schedule_alarm(agent, fire_at, reason, created_by, now_epoch_secs)
    }

    fn cancel_alarm(&self, agent: &str, alarm_id: &str) -> Result<bool> {
        let store = self.lock()?;
        drop(require_active_agent(&store, agent)?);
        store.cancel_alarm(agent, alarm_id)
    }

    fn list_alarms(&self, agent: &str) -> Result<Vec<AgentAlarm>> {
        let store = self.lock()?;
        drop(require_active_agent(&store, agent)?);
        store.list_pending_alarms(agent)
    }
}

fn shown_mail(item: MailboxItem) -> ArchonMail {
    ArchonMail {
        id: item.id,
        title: item.title,
        body: item.body,
        from_role: item.peer_role,
        from_id: item.peer_id,
        source: item.source,
        arrived_at: item.arrived_at,
    }
}

const fn shown_wake(batch: &WakeBatchRecord) -> ArchonWake {
    ArchonWake {
        fired_at: batch.fired_at,
        trigger: batch.trigger_kind,
        outcome: batch.outcome,
        tokens: batch.input_tokens.saturating_add(batch.cache_read_tokens).saturating_add(batch.output_tokens),
    }
}

/// Returns the row of `agent`, or `None` when it has none or left the config.
fn active_agent(store: &SwarmStore, agent: &str) -> Result<Option<ArchonRecord>> {
    Ok(store.get_agent(agent)?.filter(|row| row.retired_at.is_none()))
}

fn require_active_agent(store: &SwarmStore, agent: &str) -> Result<ArchonRecord> {
    active_agent(store, agent)?.ok_or_else(|| not_found(agent))
}

/// Returns whether `row` is an archon and not the aeon, which has a row too.
fn is_archon(row: &ArchonRecord) -> bool {
    row.lifecycle == AgentLifecycle::OnDemand
}

fn not_found(agent: &str) -> Error {
    Error::Validation(format!("persistent agent `{agent}` not found"))
}

#[cfg(test)]
mod tests {
    use egregore_swarm_core::{AgentLifecycle, ArchonState, MailboxPriority, RpcEnqueueOutcome, RpcMailboxItemRequest};
    use egregore_swarm_store::SwarmStore;

    use super::{ArchonSwarmBackend as _, SwarmStoreBackend};

    #[test]
    fn an_archon_retired_while_attached_takes_no_mail_or_attach_and_can_be_released() {
        // Setup
        let store = SwarmStore::open_in_memory().expect("store");
        drop(store.ensure_agent("herald", AgentLifecycle::OnDemand, 100).expect("agent"));
        let backend = SwarmStoreBackend::new(store);
        drop(backend.prepare_attach("herald", None, 110).expect("attach"));
        backend.lock().expect("store").retire_archon("herald", 120).expect("retire");
        let mail = RpcMailboxItemRequest {
            agent_name: "herald".to_owned(),
            source: "sensor".to_owned(),
            dedupe_key: "k1".to_owned(),
            priority: MailboxPriority::Waking,
            peer_id: None,
            peer_role: None,
            thread_id: None,
            reply_channel: None,
            title: "CI failed".to_owned(),
            body: "On main.".to_owned(),
            payload_json: String::new(),
            arrived_at: 130,
        };

        // Execute
        let (sent, _) = backend.enqueue(&mail).expect("enqueue");
        let attached_again = backend.prepare_attach("herald", None, 140);
        let released = backend.complete_attach("herald", 150);

        // Assert
        assert_eq!(sent, RpcEnqueueOutcome::UnknownAgent);
        assert!(attached_again.is_err() && released.is_ok(), "{attached_again:?} {released:?}");
        let row = backend.lock().expect("store").get_agent("herald").expect("read").expect("row");
        assert_eq!(row.state, ArchonState::Sleeping);
    }
}
