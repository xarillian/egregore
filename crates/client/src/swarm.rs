//! The calls a client makes on `swarm.sock`, through [`sc::swarm_service::Client`].

use egregore_contracts::error::{Error, Result};
use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::{
    ActivityMark, AgentCounts, Cooldown, DaemonPollingState, HeldMessage, LogRecord, PollingUndo, TerminalInfo,
};
use egregore_swarm_core::wire::{
    from_capnp_enqueue_outcome, from_capnp_polling, read_activity_mark, read_agent_counts, read_archon_activity,
    read_archon_alarm, read_archon_change, read_archon_summary, read_cooldown, read_held_message, read_log_record,
    read_polling_undo, read_terminal, to_capnp_closure, to_capnp_polling, write_mailbox_item_request,
};
use egregore_swarm_core::{
    AgentAlarm, ArchonActivity, ArchonChange, ArchonSummary, AttachPreparation, ItemClosure, MuteAction,
    RpcEnqueueOutcome, RpcMailboxItemRequest,
};

/// Decoded snapshot returned by [`rpc_swarm_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmSnapshot {
    pub polling: DaemonPollingState,
    pub agents: AgentCounts,
    pub terminals: Vec<TerminalInfo>,
    pub now_epoch_secs: u64,
    /// Harnesses and models cooling down, whole harnesses first.
    pub cooldowns: Vec<Cooldown>,
    /// When an agent can next start, or `None` while one can start now.
    pub no_agents_until: Option<u64>,
    /// When the live aeon's usage limit ends.
    pub aeon_limit_until: Option<u64>,
    /// Since when agents are at their shared memory limit, or `None` while they are below it.
    pub memory_limit_since: Option<u64>,
}

/// Reads a live [`SwarmSnapshot`] from `service`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC or decode failure.
pub async fn rpc_swarm_snapshot(service: &sc::swarm_service::Client) -> Result<SwarmSnapshot> {
    let obs = service.observer_request().send().promise.await?.get()?.get_observer()?;
    let resp = obs.snapshot_request().send().promise.await?;
    let snap = resp.get()?.get_snapshot()?;
    let polling = from_capnp_polling(snap.get_polling()?);
    let agents = read_agent_counts(snap.get_agents()?)?;
    let terminals = snap.get_terminals()?.iter().map(read_terminal).collect::<capnp::Result<_>>()?;
    let cooldowns = snap.get_cooldowns()?.iter().map(read_cooldown).collect::<capnp::Result<_>>()?;
    Ok(SwarmSnapshot {
        polling,
        agents,
        terminals,
        now_epoch_secs: snap.get_now_epoch_secs(),
        cooldowns,
        no_agents_until: snap.get_has_no_agents_until().then_some(snap.get_no_agents_until()),
        aeon_limit_until: snap.get_has_aeon_limit_until().then_some(snap.get_aeon_limit_until()),
        memory_limit_since: snap.get_has_memory_limit_since().then_some(snap.get_memory_limit_since()),
    })
}

/// Reads recent log records strictly after `after_seq`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC or decode failure.
pub async fn rpc_recent_logs(
    service: &sc::swarm_service::Client,
    after_seq: u64,
    limit: u32,
) -> Result<Vec<LogRecord>> {
    let stream = service.log_stream_request().send().promise.await?.get()?.get_stream()?;
    let mut req = stream.recent_request();
    req.get().init_after_seq().set_after_seq(after_seq);
    req.get().set_limit(limit);
    let resp = req.send().promise.await?;
    Ok(resp.get()?.get_records()?.iter().map(read_log_record).collect::<capnp::Result<_>>()?)
}

/// Subscribes `sink` to live log records strictly after `after_seq`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure.
pub async fn rpc_subscribe_logs(
    service: &sc::swarm_service::Client,
    after_seq: u64,
    sink: sc::log_sink::Client,
) -> Result<()> {
    let stream = service.log_stream_request().send().promise.await?.get()?.get_stream()?;
    let mut req = stream.subscribe_request();
    req.get().init_after_seq().set_after_seq(after_seq);
    req.get().set_sink(sink);
    req.send().promise.await?;
    Ok(())
}

/// Reads current polling state via `DaemonControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure.
pub async fn rpc_polling_state(service: &sc::swarm_service::Client) -> Result<DaemonPollingState> {
    let ctrl = service.daemon_control_request().send().promise.await?.get()?.get_control()?;
    let resp = ctrl.polling_state_request().send().promise.await?;
    Ok(from_capnp_polling(resp.get()?.get_state()?))
}

/// Updates daemon polling state via `DaemonControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure.
pub async fn rpc_set_polling_state(
    service: &sc::swarm_service::Client,
    state: DaemonPollingState,
    updated_at: u64,
) -> Result<()> {
    let ctrl = service.daemon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.set_polling_state_request();
    req.get().set_state(to_capnp_polling(state));
    req.get().set_updated_at(updated_at);
    req.send().promise.await?;
    Ok(())
}

/// Changes the polling state so that [`rpc_undo_polling`] can take it back, and returns the id that undoes it. Pause and
/// Stop are in force when this returns, and Play once the undo time ends. Returns `None` when `state` is already in
/// force, or a Play already waits.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure.
pub async fn rpc_change_polling(service: &sc::swarm_service::Client, state: DaemonPollingState) -> Result<Option<u64>> {
    let ctrl = service.daemon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.change_polling_request();
    req.get().set_state(to_capnp_polling(state));
    let resp = req.send().promise.await?;
    let answer = resp.get()?;
    Ok(answer.get_changed().then_some(answer.get_id()))
}

/// Undoes the change of the polling state `id`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] when the change can no longer be undone or the RPC fails.
pub async fn rpc_undo_polling(service: &sc::swarm_service::Client, id: u64) -> Result<()> {
    let ctrl = service.daemon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.undo_polling_request();
    req.get().set_id(id);
    req.send().promise.await?;
    Ok(())
}

/// Reads the polling state in force, with the change that can still be undone.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC or decode failure.
pub async fn rpc_polling_undo(
    service: &sc::swarm_service::Client,
) -> Result<(DaemonPollingState, Option<PollingUndo>)> {
    let ctrl = service.daemon_control_request().send().promise.await?.get()?.get_control()?;
    let resp = ctrl.polling_undo_request().send().promise.await?;
    let answer = resp.get()?;
    let undo = answer.get_found().then(|| read_polling_undo(answer.get_undo()?)).transpose()?;
    Ok((from_capnp_polling(answer.get_state()?), undo))
}

/// Tells the daemon to have `agent`, a terminal address or name, continue after it was asked to stop.
///
/// # Errors
///
/// Returns [`Error::Ipc`] when no stop request is open for `agent`, its terminal does not take the message, or the RPC
/// fails.
pub async fn rpc_resume_agent(service: &sc::swarm_service::Client, agent: &str) -> Result<()> {
    let ctrl = service.daemon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.resume_agent_request();
    req.get().set_agent(agent);
    req.send().promise.await?;
    Ok(())
}

/// Ends the cooldowns of `harness` and of every model on it, and returns whether any was running.
///
/// # Errors
///
/// Returns [`Error::Ipc`] when the daemon cannot record the end or the RPC fails.
pub async fn rpc_end_cooldown(service: &sc::swarm_service::Client, harness: &str) -> Result<bool> {
    let ctrl = service.daemon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.end_cooldown_request();
    req.get().set_harness(harness);
    Ok(req.send().promise.await?.get()?.get_ended())
}

/// Requests daemon shutdown via `DaemonControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure.
pub async fn rpc_request_shutdown(service: &sc::swarm_service::Client) -> Result<()> {
    let ctrl = service.daemon_control_request().send().promise.await?.get()?.get_control()?;
    ctrl.request_shutdown_request().send().promise.await?;
    Ok(())
}

/// Reads agent activity marks via `SwarmObserver`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC or decode failure.
pub async fn rpc_agent_activity(service: &sc::swarm_service::Client) -> Result<Vec<ActivityMark>> {
    let obs = service.observer_request().send().promise.await?.get()?.get_observer()?;
    let resp = obs.agent_activity_request().send().promise.await?;
    Ok(resp.get()?.get_marks()?.iter().map(read_activity_mark).collect::<capnp::Result<_>>()?)
}

/// Reads held messages for `repo` via `SwarmObserver`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC or decode failure.
pub async fn rpc_held_messages(service: &sc::swarm_service::Client, repo: &str) -> Result<Vec<(HeldMessage, u64)>> {
    let obs = service.observer_request().send().promise.await?.get()?.get_observer()?;
    let mut req = obs.held_messages_request();
    req.get().set_repo(repo);
    let resp = req.send().promise.await?;
    Ok(resp.get()?.get_messages()?.iter().map(read_held_message).collect::<capnp::Result<_>>()?)
}

/// Checks whether `harness` is in cooldown via `SwarmObserver`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure.
pub async fn rpc_is_harness_in_cooldown(
    service: &sc::swarm_service::Client,
    harness: &str,
    now_epoch_secs: u64,
) -> Result<bool> {
    let obs = service.observer_request().send().promise.await?.get()?.get_observer()?;
    let mut req = obs.is_harness_in_cooldown_request();
    req.get().set_harness(harness);
    req.get().set_now_epoch_secs(now_epoch_secs);
    Ok(req.send().promise.await?.get()?.get_cooling())
}

/// Checks whether `(harness, model)` is in cooldown via `SwarmObserver`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure.
pub async fn rpc_is_model_in_cooldown(
    service: &sc::swarm_service::Client,
    harness: &str,
    model: &str,
    now_epoch_secs: u64,
) -> Result<bool> {
    let obs = service.observer_request().send().promise.await?.get()?.get_observer()?;
    let mut req = obs.is_model_in_cooldown_request();
    req.get().set_harness(harness);
    req.get().set_model(model);
    req.get().set_now_epoch_secs(now_epoch_secs);
    Ok(req.send().promise.await?.get()?.get_cooling())
}

/// Reads a [`LogRecord`] from a Cap'n Proto sink event.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on decode failure.
pub fn decode_log_record(reader: sc::log_record::Reader<'_>) -> Result<LogRecord> {
    read_log_record(reader).map_err(|err| Error::Ipc(err.to_string()))
}

/// Enqueues a durable mailbox item via `MailboxIngress`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or permission denial.
pub async fn rpc_enqueue_mailbox_item(
    service: &sc::swarm_service::Client,
    item: &RpcMailboxItemRequest,
) -> Result<(RpcEnqueueOutcome, String)> {
    let ingress = service.mailbox_ingress_request().send().promise.await?.get()?.get_ingress()?;
    let mut req = ingress.enqueue_request();
    write_mailbox_item_request(req.get().init_item(), item);
    let resp = req.send().promise.await?;
    let reader = resp.get()?;
    let item_id = reader.get_item_id()?.to_string().map_err(|err| Error::Ipc(err.to_string()))?;
    Ok((from_capnp_enqueue_outcome(reader.get_outcome()?), item_id))
}

/// Closes a mailbox item via `MailboxIngress`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or permission denial.
pub async fn rpc_close_mailbox_item(
    service: &sc::swarm_service::Client,
    agent: &str,
    item_id: &str,
    closure: ItemClosure,
    reason: &str,
) -> Result<()> {
    let ingress = service.mailbox_ingress_request().send().promise.await?.get()?.get_ingress()?;
    let mut req = ingress.close_item_request();
    req.get().set_agent(agent);
    req.get().set_item_id(item_id);
    req.get().set_closure(to_capnp_closure(closure));
    req.get().set_reason(reason);
    req.send().promise.await?;
    Ok(())
}

/// Lists persistent agent summaries via `PersistentAgentControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or permission denial.
pub async fn rpc_list_archons(service: &sc::swarm_service::Client) -> Result<Vec<ArchonSummary>> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let resp = ctrl.list_archons_request().send().promise.await?;
    Ok(resp.get()?.get_archons()?.iter().map(read_archon_summary).collect::<capnp::Result<_>>()?)
}

/// Sets a keyed operator briefing via `PersistentAgentControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or permission denial.
pub async fn rpc_set_briefing(
    service: &sc::swarm_service::Client,
    agent: &str,
    key: &str,
    body: &str,
    expires_at: Option<u64>,
) -> Result<()> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.set_briefing_request();
    req.get().set_agent(agent);
    req.get().set_key(key);
    req.get().set_body(body);
    if let Some(exp) = expires_at {
        req.get().set_has_expires_at(true);
        req.get().set_expires_at(exp);
    } else {
        req.get().set_has_expires_at(false);
    }
    req.send().promise.await?;
    Ok(())
}

/// Clears a keyed operator briefing via `PersistentAgentControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or permission denial.
pub async fn rpc_clear_briefing(service: &sc::swarm_service::Client, agent: &str, key: &str) -> Result<()> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.clear_briefing_request();
    req.get().set_agent(agent);
    req.get().set_key(key);
    req.send().promise.await?;
    Ok(())
}

/// Adds or removes a peer from an agent's quiet list via `PersistentAgentControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or permission denial.
pub async fn rpc_set_mute(
    service: &sc::swarm_service::Client,
    agent: &str,
    peer_id: &str,
    action: MuteAction,
    reason: &str,
) -> Result<()> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.set_mute_request();
    req.get().set_agent(agent);
    req.get().set_peer_id(peer_id);
    req.get().set_muted(action == MuteAction::Mute);
    req.get().set_reason(reason);
    req.send().promise.await?;
    Ok(())
}

/// Triggers an immediate manual wake via `PersistentAgentControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or permission denial.
pub async fn rpc_trigger_wake(service: &sc::swarm_service::Client, agent: &str, reason: &str) -> Result<()> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.trigger_wake_request();
    req.get().set_agent(agent);
    req.get().set_reason(reason);
    req.send().promise.await?;
    Ok(())
}

/// Prepares interactive attachment to an agent via `PersistentAgentControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or permission denial.
pub async fn rpc_prepare_attach(service: &sc::swarm_service::Client, agent: &str) -> Result<AttachPreparation> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.prepare_attach_request();
    req.get().set_agent(agent);
    let resp = req.send().promise.await?;
    let r = resp.get()?;
    Ok(AttachPreparation {
        session_id: r.get_session_id()?.to_string().map_err(|err| Error::Ipc(err.to_string()))?,
        harness: r.get_harness()?.to_string().map_err(|err| Error::Ipc(err.to_string()))?,
        model: r.get_model()?.to_string().map_err(|err| Error::Ipc(err.to_string()))?,
    })
}

/// Completes interactive attachment to an agent via `PersistentAgentControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or permission denial.
pub async fn rpc_complete_attach(service: &sc::swarm_service::Client, agent: &str) -> Result<()> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.complete_attach_request();
    req.get().set_agent(agent);
    req.send().promise.await?;
    Ok(())
}

/// Schedules a one-shot alarm for `agent` at `fire_at` via `PersistentAgentControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure, validation error, or permission denial.
pub async fn rpc_schedule_alarm(
    service: &sc::swarm_service::Client,
    agent: &str,
    fire_at: u64,
    reason: &str,
) -> Result<AgentAlarm> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.schedule_alarm_request();
    req.get().set_agent(agent);
    req.get().set_fire_at(fire_at);
    req.get().set_reason(reason);
    let resp = req.send().promise.await?;
    read_archon_alarm(resp.get()?.get_alarm()?).map_err(|err| Error::Ipc(err.to_string()))
}

/// Cancels a pending alarm via `PersistentAgentControl`, returning whether one was cancelled.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or permission denial.
pub async fn rpc_cancel_alarm(service: &sc::swarm_service::Client, agent: &str, alarm_id: &str) -> Result<bool> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.cancel_alarm_request();
    req.get().set_agent(agent);
    req.get().set_alarm_id(alarm_id);
    let resp = req.send().promise.await?;
    Ok(resp.get()?.get_cancelled())
}

/// Lists pending alarms for `agent` via `PersistentAgentControl`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or permission denial.
pub async fn rpc_list_alarms(service: &sc::swarm_service::Client, agent: &str) -> Result<Vec<AgentAlarm>> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.list_alarms_request();
    req.get().set_agent(agent);
    let resp = req.send().promise.await?;
    let list = resp.get()?.get_alarms()?;
    let mut out = Vec::with_capacity(usize::try_from(list.len()).unwrap_or(0));
    for reader in list {
        out.push(read_archon_alarm(reader).map_err(|err| Error::Ipc(err.to_string()))?);
    }
    Ok(out)
}

/// Reads what the operator sees of every archon, with the changes that can still be undone, oldest first.
///
/// # Errors
///
/// Returns [`Error::Ipc`] on RPC failure or when the caller is an agent.
pub async fn rpc_archon_activity(
    service: &sc::swarm_service::Client,
) -> Result<(Vec<ArchonActivity>, Vec<ArchonChange>)> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let resp = ctrl.archon_activity_request().send().promise.await?;
    let answer = resp.get()?;
    let archons = answer.get_archons()?.iter().map(read_archon_activity).collect::<capnp::Result<_>>()?;
    let changes = answer.get_changes()?.iter().map(read_archon_change).collect::<capnp::Result<_>>()?;
    Ok((archons, changes))
}

/// Wakes `agent` once the undo time ends, and returns the id for [`rpc_undo_archon_change`]. Returns `None` while such
/// a wake already waits.
///
/// # Errors
///
/// Returns [`Error::Ipc`] when no archon has this name, the caller is an agent, or the RPC fails.
pub async fn rpc_wake_archon(service: &sc::swarm_service::Client, agent: &str) -> Result<Option<u64>> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.wake_archon_request();
    req.get().set_agent(agent);
    let resp = req.send().promise.await?;
    let answer = resp.get()?;
    Ok(answer.get_changed().then_some(answer.get_id()))
}

/// Sends `text` to `agent`, which gets it once the undo time ends, and returns the id for [`rpc_undo_archon_change`].
///
/// # Errors
///
/// Returns [`Error::Ipc`] when `text` is blank, no archon has this name, the caller is an agent, or the RPC fails.
pub async fn rpc_message_archon(service: &sc::swarm_service::Client, agent: &str, text: &str) -> Result<u64> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.message_archon_request();
    req.get().set_agent(agent);
    req.get().set_text(text);
    Ok(req.send().promise.await?.get()?.get_id())
}

/// Dismisses the pending mailbox item `item_id` of `agent`, and returns the id for [`rpc_undo_archon_change`].
///
/// # Errors
///
/// Returns [`Error::Ipc`] when the item is not pending, the caller is an agent, or the RPC fails.
pub async fn rpc_dismiss_mail(service: &sc::swarm_service::Client, agent: &str, item_id: &str) -> Result<u64> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.dismiss_mail_request();
    req.get().set_agent(agent);
    req.get().set_item_id(item_id);
    Ok(req.send().promise.await?.get()?.get_id())
}

/// Undoes the wake, message, or dismissal `id`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] when the change can no longer be undone, the caller is an agent, or the RPC fails.
pub async fn rpc_undo_archon_change(service: &sc::swarm_service::Client, id: u64) -> Result<()> {
    let ctrl = service.archon_control_request().send().promise.await?.get()?.get_control()?;
    let mut req = ctrl.undo_archon_change_request();
    req.get().set_id(id);
    req.send().promise.await?;
    Ok(())
}

#[cfg(test)]
mod tests;
