//! Typed async RPC client helpers over [`sc::swarm_service::Client`].

use egregore_contracts::error::{Error, Result};
use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::{
    ActivityMark, AgentCounts, Cooldown, DaemonPollingState, HeldMessage, LogRecord, TerminalInfo,
};

use crate::wire::{
    from_capnp_polling, read_activity_mark, read_agent_counts, read_cooldown, read_held_message, read_log_record,
    read_terminal, to_capnp_polling,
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
