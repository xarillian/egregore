//! Cap'n Proto capability implementations for `swarm`.

use std::path::Path;

use capnp::capability::Rc;
use egregore_contracts::SwarmRuntimeState as _;
use egregore_contracts::error::Result;
use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::{AgentCounts, LogRecord};
use egregore_ipc::rpc::{UdsServerHandle, spawn_uds_server};
use egregore_ipc::uds::PrivateUnixListener;
use tokio::sync::broadcast::error::RecvError;

use crate::handle::SwarmHandle;
use crate::wire::{
    from_capnp_polling, to_capnp_polling, write_activity_mark, write_agent_counts, write_held_message,
    write_log_record, write_terminal,
};

struct SwarmServiceServer {
    handle: SwarmHandle,
}

impl sc::swarm_service::Server for SwarmServiceServer {
    async fn observer(
        self: Rc<Self>,
        _params: sc::swarm_service::ObserverParams,
        mut results: sc::swarm_service::ObserverResults,
    ) -> capnp::Result<()> {
        results.get().set_observer(swarm_observer_client(self.handle.clone()));
        Ok(())
    }

    async fn log_stream(
        self: Rc<Self>,
        _params: sc::swarm_service::LogStreamParams,
        mut results: sc::swarm_service::LogStreamResults,
    ) -> capnp::Result<()> {
        results.get().set_stream(log_stream_client(self.handle.clone()));
        Ok(())
    }

    async fn daemon_control(
        self: Rc<Self>,
        _params: sc::swarm_service::DaemonControlParams,
        mut results: sc::swarm_service::DaemonControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(daemon_control_client(self.handle.clone()));
        Ok(())
    }

    async fn swarm_control(
        self: Rc<Self>,
        _params: sc::swarm_service::SwarmControlParams,
        mut results: sc::swarm_service::SwarmControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(swarm_control_client(self.handle.clone()));
        Ok(())
    }
}

struct SwarmObserverServer {
    handle: SwarmHandle,
}

impl sc::swarm_observer::Server for SwarmObserverServer {
    async fn snapshot(
        self: Rc<Self>,
        _params: sc::swarm_observer::SnapshotParams,
        mut results: sc::swarm_observer::SnapshotResults,
    ) -> capnp::Result<()> {
        let polling = self.handle.state.polling_state().map_err(|err| capnp_err(&err))?;
        let list = std::sync::Arc::clone(&self.handle.list_terminals);
        let terminals = off_thread(move || list()).await?;
        let counts = AgentCounts::from_terminals(&terminals);
        let now = (self.handle.now_epoch_secs)();
        let mut snap = results.get().init_snapshot();
        snap.set_polling(to_capnp_polling(polling));
        write_agent_counts(snap.reborrow().init_agents(), &counts);
        let mut out = snap.reborrow().init_terminals(u32::try_from(terminals.len()).unwrap_or(u32::MAX));
        for (idx, term) in terminals.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_terminal(out.reborrow().get(i), term);
            }
        }
        snap.set_now_epoch_secs(now);
        Ok(())
    }

    async fn agent_activity(
        self: Rc<Self>,
        _params: sc::swarm_observer::AgentActivityParams,
        mut results: sc::swarm_observer::AgentActivityResults,
    ) -> capnp::Result<()> {
        let marks = self.handle.state.load_agent_activity().map_err(|err| capnp_err(&err))?;
        let mut out = results.get().init_marks(u32::try_from(marks.len()).unwrap_or(u32::MAX));
        for (idx, mark) in marks.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_activity_mark(out.reborrow().get(i), mark);
            }
        }
        Ok(())
    }

    async fn held_messages(
        self: Rc<Self>,
        params: sc::swarm_observer::HeldMessagesParams,
        mut results: sc::swarm_observer::HeldMessagesResults,
    ) -> capnp::Result<()> {
        let repo = params.get()?.get_repo()?.to_str()?;
        let held = self.handle.state.held_messages(repo).map_err(|err| capnp_err(&err))?;
        let mut out = results.get().init_messages(u32::try_from(held.len()).unwrap_or(u32::MAX));
        for (idx, (msg, held_at)) in held.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_held_message(out.reborrow().get(i), msg, *held_at);
            }
        }
        Ok(())
    }

    async fn is_harness_in_cooldown(
        self: Rc<Self>,
        params: sc::swarm_observer::IsHarnessInCooldownParams,
        mut results: sc::swarm_observer::IsHarnessInCooldownResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let cooling = self
            .handle
            .state
            .is_harness_in_cooldown(p.get_harness()?.to_str()?, p.get_now_epoch_secs())
            .map_err(|err| capnp_err(&err))?;
        results.get().set_cooling(cooling);
        Ok(())
    }

    async fn is_model_in_cooldown(
        self: Rc<Self>,
        params: sc::swarm_observer::IsModelInCooldownParams,
        mut results: sc::swarm_observer::IsModelInCooldownResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let cooling = self
            .handle
            .state
            .is_model_in_cooldown(p.get_harness()?.to_str()?, p.get_model()?.to_str()?, p.get_now_epoch_secs())
            .map_err(|err| capnp_err(&err))?;
        results.get().set_cooling(cooling);
        Ok(())
    }
}

struct LogStreamServer {
    handle: SwarmHandle,
}

impl sc::log_stream::Server for LogStreamServer {
    async fn recent(
        self: Rc<Self>,
        params: sc::log_stream::RecentParams,
        mut results: sc::log_stream::RecentResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let after_seq = p.get_after_seq()?.get_after_seq();
        let limit = usize::try_from(p.get_limit()).unwrap_or(usize::MAX);
        let records = self.handle.log_hub.recent_after(after_seq, limit);
        let mut out = results.get().init_records(u32::try_from(records.len()).unwrap_or(u32::MAX));
        for (idx, rec) in records.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_log_record(out.reborrow().get(i), rec);
            }
        }
        Ok(())
    }

    async fn subscribe(
        self: Rc<Self>,
        params: sc::log_stream::SubscribeParams,
        _results: sc::log_stream::SubscribeResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let mut last_seq = p.get_after_seq()?.get_after_seq();
        let sink = p.get_sink()?;
        // Subscribe before replaying so no record slips between history and live broadcast.
        let mut rx = self.handle.log_hub.subscribe();
        let backlog = self.handle.log_hub.recent_after(last_seq, usize::MAX);
        for rec in backlog {
            if rec.seq > last_seq {
                last_seq = rec.seq;
                push_record(&sink, &rec).await?;
            }
        }
        tokio::task::spawn_local(async move {
            loop {
                match rx.recv().await {
                    Ok(rec) if rec.seq > last_seq => {
                        last_seq = rec.seq;
                        if push_record(&sink, &rec).await.is_err() {
                            break;
                        }
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        });
        Ok(())
    }
}

async fn push_record(sink: &sc::log_sink::Client, rec: &LogRecord) -> capnp::Result<()> {
    let mut req = sink.on_record_request();
    write_log_record(req.get().init_record(), rec);
    req.send().promise.await?;
    Ok(())
}

struct DaemonControlServer {
    handle: SwarmHandle,
}

impl sc::daemon_control::Server for DaemonControlServer {
    async fn polling_state(
        self: Rc<Self>,
        _params: sc::daemon_control::PollingStateParams,
        mut results: sc::daemon_control::PollingStateResults,
    ) -> capnp::Result<()> {
        let state = self.handle.state.polling_state().map_err(|err| capnp_err(&err))?;
        results.get().set_state(to_capnp_polling(state));
        Ok(())
    }

    async fn set_polling_state(
        self: Rc<Self>,
        params: sc::daemon_control::SetPollingStateParams,
        _results: sc::daemon_control::SetPollingStateResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let state = from_capnp_polling(p.get_state()?);
        let updated_at = p.get_updated_at();
        self.handle.state.set_polling_state(state).map_err(|err| capnp_err(&err))?;
        if let Some(hook) = &self.handle.on_polling_change {
            hook(state, updated_at).map_err(|err| capnp_err(&err))?;
        }
        Ok(())
    }

    async fn request_shutdown(
        self: Rc<Self>,
        _params: sc::daemon_control::RequestShutdownParams,
        _results: sc::daemon_control::RequestShutdownResults,
    ) -> capnp::Result<()> {
        self.handle.shutdown.request();
        Ok(())
    }
}

struct SwarmControlServer {
    handle: SwarmHandle,
}

impl sc::swarm_control::Server for SwarmControlServer {
    async fn send(
        self: Rc<Self>,
        params: sc::swarm_control::SendParams,
        _results: sc::swarm_control::SendResults,
    ) -> capnp::Result<()> {
        let hook = self
            .handle
            .send_terminal
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("swarm send control is not enabled".to_owned()))?;
        let p = params.get()?;
        let (hook, terminal, text) =
            (std::sync::Arc::clone(hook), p.get_terminal()?.to_string()?, p.get_text()?.to_string()?);
        off_thread(move || hook(&terminal, &text)).await
    }

    async fn kill_and_remove(
        self: Rc<Self>,
        params: sc::swarm_control::KillAndRemoveParams,
        _results: sc::swarm_control::KillAndRemoveResults,
    ) -> capnp::Result<()> {
        let hook = self
            .handle
            .kill_terminal
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("swarm kill control is not enabled".to_owned()))?;
        let (hook, terminal) = (std::sync::Arc::clone(hook), params.get()?.get_terminal()?.to_string()?);
        off_thread(move || hook(&terminal)).await
    }
}

/// Returns a [`sc::swarm_service::Client`] backed by `handle`.
#[must_use]
pub fn service_client(handle: SwarmHandle) -> sc::swarm_service::Client {
    capnp_rpc::new_client(SwarmServiceServer { handle })
}

/// Returns a [`sc::swarm_observer::Client`] backed by `handle`.
#[must_use]
pub fn swarm_observer_client(handle: SwarmHandle) -> sc::swarm_observer::Client {
    capnp_rpc::new_client(SwarmObserverServer { handle })
}

/// Returns a [`sc::log_stream::Client`] backed by `handle`.
#[must_use]
pub fn log_stream_client(handle: SwarmHandle) -> sc::log_stream::Client {
    capnp_rpc::new_client(LogStreamServer { handle })
}

/// Returns a [`sc::daemon_control::Client`] backed by `handle`.
#[must_use]
pub fn daemon_control_client(handle: SwarmHandle) -> sc::daemon_control::Client {
    capnp_rpc::new_client(DaemonControlServer { handle })
}

/// Returns a [`sc::swarm_control::Client`] backed by `handle`.
#[must_use]
pub fn swarm_control_client(handle: SwarmHandle) -> sc::swarm_control::Client {
    capnp_rpc::new_client(SwarmControlServer { handle })
}

/// Spawns a UDS Cap'n Proto RPC server serving [`sc::swarm_service::Client`] on `socket_path`.
///
/// # Errors
///
/// Returns [`egregore_contracts::error::Error::Io`] or [`egregore_contracts::error::Error::Ipc`] if binding fails.
pub fn spawn_swarm_uds_server(socket_path: &Path, handle: SwarmHandle) -> Result<UdsServerHandle> {
    let listener = PrivateUnixListener::bind(socket_path)?;
    Ok(spawn_uds_server(listener, move |_peer| service_client(handle.clone()).client))
}

/// Runs an `hc` hook on the blocking pool, so a slow Herdr call does not stall every other RPC on this thread.
async fn off_thread<T: Send + 'static>(hook: impl FnOnce() -> Result<T> + Send + 'static) -> capnp::Result<T> {
    tokio::task::spawn_blocking(hook)
        .await
        .map_err(|err| capnp::Error::failed(err.to_string()))?
        .map_err(|err| capnp_err(&err))
}

fn capnp_err(err: &egregore_contracts::error::Error) -> capnp::Error {
    capnp::Error::failed(err.to_string())
}
