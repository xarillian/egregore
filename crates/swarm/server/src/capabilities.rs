//! Cap'n Proto capability implementations for `swarm`.

use std::path::Path;
use std::sync::Arc;

use capnp::capability::Rc;
use egregore_contracts::SwarmRuntimeState as _;
use egregore_contracts::error::Result;
use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::wire::list_len;
use egregore_contracts::{AgentCounts, LogRecord, RepoId};
use egregore_ipc::rpc::{UdsServerHandle, spawn_uds_server};
use egregore_ipc::uds::PrivateUnixListener;
use egregore_swarm_core::wire::{
    from_capnp_closure, from_capnp_polling, read_mailbox_item_request, to_capnp_enqueue_outcome, to_capnp_polling,
    write_activity_mark, write_agent_counts, write_archon_activity, write_archon_alarm, write_archon_change,
    write_archon_summary, write_cooldown, write_held_message, write_log_record, write_polling_undo, write_terminal,
};
use egregore_swarm_core::{MuteAction, PULL_REQUEST_SOURCE, SwarmCapability, SwarmGrants, WakeSource};
use tokio::sync::broadcast::error::RecvError;

use crate::archon_changes::{self, ArchonChanges};
use crate::handle::SwarmHandle;
use crate::persistent::ArchonSwarmBackend;
use crate::polling;

/// Identity and attenuated capability grant bound to a per-agent `swarm` socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSwarmIdentity {
    pub name: String,
    pub grants: SwarmGrants,
}

impl AgentSwarmIdentity {
    /// Returns the code-fixed identity and grant set for the built-in `aeon` agent.
    #[must_use]
    pub fn aeon() -> Self {
        Self { name: "aeon".to_owned(), grants: SwarmGrants::aeon() }
    }

    /// Returns an attenuated identity for a configured archon (long-lived persistent agent).
    #[must_use]
    pub const fn archon(name: String, grants: SwarmGrants) -> Self {
        Self { name, grants }
    }
}

struct SwarmServiceServer {
    handle: SwarmHandle,
    identity: Option<AgentSwarmIdentity>,
    peer_pid: Option<i32>,
}

impl SwarmServiceServer {
    fn require(&self, cap: SwarmCapability) -> capnp::Result<()> {
        let Some(identity) = &self.identity else {
            return Ok(());
        };
        if identity.grants.allows(cap) {
            return Ok(());
        }
        Err(capnp::Error::failed(format!("agent `{}` does not hold the `{cap}` swarm capability", identity.name)))
    }
}

impl sc::swarm_service::Server for SwarmServiceServer {
    async fn observer(
        self: Rc<Self>,
        _params: sc::swarm_service::ObserverParams,
        mut results: sc::swarm_service::ObserverResults,
    ) -> capnp::Result<()> {
        self.require(SwarmCapability::Observe)?;
        results.get().set_observer(swarm_observer_client(self.handle.clone()));
        Ok(())
    }

    async fn log_stream(
        self: Rc<Self>,
        _params: sc::swarm_service::LogStreamParams,
        mut results: sc::swarm_service::LogStreamResults,
    ) -> capnp::Result<()> {
        self.require(SwarmCapability::Logs)?;
        results.get().set_stream(log_stream_client(self.handle.clone()));
        Ok(())
    }

    async fn daemon_control(
        self: Rc<Self>,
        _params: sc::swarm_service::DaemonControlParams,
        mut results: sc::swarm_service::DaemonControlResults,
    ) -> capnp::Result<()> {
        self.require(SwarmCapability::DaemonControl)?;
        results.get().set_control(daemon_control_client(self.handle.clone()));
        Ok(())
    }

    async fn swarm_control(
        self: Rc<Self>,
        _params: sc::swarm_service::SwarmControlParams,
        mut results: sc::swarm_service::SwarmControlResults,
    ) -> capnp::Result<()> {
        self.require(SwarmCapability::SwarmControl)?;
        results.get().set_control(swarm_control_client(self.handle.clone()));
        Ok(())
    }

    async fn mailbox_ingress(
        self: Rc<Self>,
        _params: sc::swarm_service::MailboxIngressParams,
        mut results: sc::swarm_service::MailboxIngressResults,
    ) -> capnp::Result<()> {
        results.get().set_ingress(capnp_rpc::new_client(MailboxIngressServer {
            handle: self.handle.clone(),
            identity: self.identity.clone(),
        }));
        Ok(())
    }

    async fn archon_control(
        self: Rc<Self>,
        _params: sc::swarm_service::ArchonControlParams,
        mut results: sc::swarm_service::ArchonControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(capnp_rpc::new_client(ArchonControlServer {
            handle: self.handle.clone(),
            identity: self.identity.clone(),
            peer_pid: self.peer_pid,
        }));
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
        let polling = self.handle.state.polling_state()?;
        let list = Arc::clone(&self.handle.list_terminals);
        let terminals = off_thread(move || list()).await?;
        let requests = Arc::clone(&self.handle.stop_requests);
        let requests = off_thread(move || requests()).await?;
        let counts = AgentCounts::from_terminals(&terminals, &requests);
        let now = (self.handle.now_epoch_secs)();
        let cooldowns = self.handle.state.cooldowns(now)?;
        let no_agents_until = (self.handle.launch_stop)(now)?;
        let aeon_limit_until = self.handle.state.aeon_limit(&counts.aeon, now)?;
        let memory_limit_since = self.handle.state.memory_limit_since()?;
        let mut snap = results.get().init_snapshot();
        snap.set_polling(to_capnp_polling(polling));
        write_agent_counts(snap.reborrow().init_agents(), &counts);
        let mut out = snap.reborrow().init_terminals(list_len(terminals.len()));
        for (i, term) in (0..).zip(&terminals) {
            write_terminal(out.reborrow().get(i), term);
        }
        let mut out = snap.reborrow().init_cooldowns(list_len(cooldowns.len()));
        for (i, cooldown) in (0..).zip(&cooldowns) {
            write_cooldown(out.reborrow().get(i), cooldown);
        }
        if let Some(until) = no_agents_until {
            snap.set_has_no_agents_until(true);
            snap.set_no_agents_until(until);
        }
        if let Some(until) = aeon_limit_until {
            snap.set_has_aeon_limit_until(true);
            snap.set_aeon_limit_until(until);
        }
        if let Some(since) = memory_limit_since {
            snap.set_has_memory_limit_since(true);
            snap.set_memory_limit_since(since);
        }
        snap.set_now_epoch_secs(now);
        Ok(())
    }

    async fn agent_activity(
        self: Rc<Self>,
        _params: sc::swarm_observer::AgentActivityParams,
        mut results: sc::swarm_observer::AgentActivityResults,
    ) -> capnp::Result<()> {
        let marks = self.handle.state.load_agent_activity()?;
        let mut out = results.get().init_marks(list_len(marks.len()));
        for (i, mark) in (0..).zip(&marks) {
            write_activity_mark(out.reborrow().get(i), mark);
        }
        Ok(())
    }

    async fn held_messages(
        self: Rc<Self>,
        params: sc::swarm_observer::HeldMessagesParams,
        mut results: sc::swarm_observer::HeldMessagesResults,
    ) -> capnp::Result<()> {
        let repo = RepoId::parse(params.get()?.get_repo()?.to_str()?)?;
        let held = self.handle.state.held_messages(&repo)?;
        let mut out = results.get().init_messages(list_len(held.len()));
        for (i, (msg, held_at)) in (0..).zip(&held) {
            write_held_message(out.reborrow().get(i), msg, *held_at);
        }
        Ok(())
    }

    async fn is_harness_in_cooldown(
        self: Rc<Self>,
        params: sc::swarm_observer::IsHarnessInCooldownParams,
        mut results: sc::swarm_observer::IsHarnessInCooldownResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let cooling = self.handle.state.is_harness_in_cooldown(p.get_harness()?.to_str()?, p.get_now_epoch_secs())?;
        results.get().set_cooling(cooling);
        Ok(())
    }

    async fn is_model_in_cooldown(
        self: Rc<Self>,
        params: sc::swarm_observer::IsModelInCooldownParams,
        mut results: sc::swarm_observer::IsModelInCooldownResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let cooling = self.handle.state.is_model_in_cooldown(
            p.get_harness()?.to_str()?,
            p.get_model()?.to_str()?,
            p.get_now_epoch_secs(),
        )?;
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
        let mut out = results.get().init_records(list_len(records.len()));
        for (i, rec) in (0..).zip(&records) {
            write_log_record(out.reborrow().get(i), rec);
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
        let state = self.handle.state.polling_state()?;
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
        self.handle.state.set_polling_state(state)?;
        self.handle.report_polling(state, updated_at)?;
        Ok(())
    }

    async fn change_polling(
        self: Rc<Self>,
        params: sc::daemon_control::ChangePollingParams,
        mut results: sc::daemon_control::ChangePollingResults,
    ) -> capnp::Result<()> {
        let state = from_capnp_polling(params.get()?.get_state()?);
        if let Some(id) = polling::change(&self.handle, state)? {
            results.get().set_changed(true);
            results.get().set_id(id);
        }
        Ok(())
    }

    async fn undo_polling(
        self: Rc<Self>,
        params: sc::daemon_control::UndoPollingParams,
        _results: sc::daemon_control::UndoPollingResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_id();
        if let Some(asked_since) = polling::undo(&self.handle, id)? {
            polling::start_resuming(self.handle.clone(), asked_since);
        }
        Ok(())
    }

    async fn polling_undo(
        self: Rc<Self>,
        _params: sc::daemon_control::PollingUndoParams,
        mut results: sc::daemon_control::PollingUndoResults,
    ) -> capnp::Result<()> {
        let (state, undo) = self.handle.state.polling_undo()?;
        let mut out = results.get();
        out.set_state(to_capnp_polling(state));
        if let Some(undo) = undo {
            out.set_found(true);
            write_polling_undo(out.init_undo(), &undo);
        }
        Ok(())
    }

    async fn resume_agent(
        self: Rc<Self>,
        params: sc::daemon_control::ResumeAgentParams,
        _results: sc::daemon_control::ResumeAgentResults,
    ) -> capnp::Result<()> {
        let agent = params.get()?.get_agent()?.to_string()?;
        let hook = self
            .handle
            .resume_agent
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("swarm resume control is not enabled".to_owned()))?;
        let hook = Arc::clone(hook);
        off_thread(move || hook(&agent)).await
    }

    async fn end_cooldown(
        self: Rc<Self>,
        params: sc::daemon_control::EndCooldownParams,
        mut results: sc::daemon_control::EndCooldownResults,
    ) -> capnp::Result<()> {
        let harness = params.get()?.get_harness()?.to_string()?;
        let hook = self
            .handle
            .end_cooldown
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("swarm cooldown control is not enabled".to_owned()))?;
        let hook = Arc::clone(hook);
        let ended = off_thread(move || hook(&harness)).await?;
        if ended {
            self.handle.request_pass()?;
        }
        results.get().set_ended(ended);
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
        let (hook, terminal, text) = (Arc::clone(hook), p.get_terminal()?.to_string()?, p.get_text()?.to_string()?);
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
        let (hook, terminal) = (Arc::clone(hook), params.get()?.get_terminal()?.to_string()?);
        off_thread(move || hook(&terminal)).await
    }
}

struct MailboxIngressServer {
    handle: SwarmHandle,
    identity: Option<AgentSwarmIdentity>,
}

impl MailboxIngressServer {
    fn backend(&self) -> capnp::Result<Arc<dyn ArchonSwarmBackend>> {
        self.handle.persistent.clone().ok_or_else(|| capnp::Error::failed("archon store is not enabled".to_owned()))
    }
}

impl sc::mailbox_ingress::Server for MailboxIngressServer {
    async fn enqueue(
        self: Rc<Self>,
        params: sc::mailbox_ingress::EnqueueParams,
        mut results: sc::mailbox_ingress::EnqueueResults,
    ) -> capnp::Result<()> {
        if let Some(identity) = &self.identity
            && !identity.grants.allows(SwarmCapability::MailboxIngress)
        {
            return Err(capnp::Error::failed(format!(
                "agent `{}` does not hold the `mailbox_ingress` swarm capability",
                identity.name
            )));
        }
        let backend = self.backend()?;
        let mut item = read_mailbox_item_request(params.get()?.get_item()?)?;
        if item.source == PULL_REQUEST_SOURCE {
            return Err(capnp::Error::failed(format!(
                "the source `{PULL_REQUEST_SOURCE}` is only for the daemon's own mail about pull requests"
            )));
        }
        if let Some(identity) = &self.identity {
            // Pin sender provenance to the socket's identity so no agent can forge operator mail.
            item.peer_id = Some(identity.name.clone());
            item.peer_role = Some(egregore_swarm_core::PeerRole::Archon);
        }
        let (outcome, item_id) = off_thread(move || backend.enqueue(&item)).await?;
        let mut res = results.get();
        res.set_outcome(to_capnp_enqueue_outcome(outcome));
        res.set_item_id(&item_id);
        Ok(())
    }

    async fn close_item(
        self: Rc<Self>,
        params: sc::mailbox_ingress::CloseItemParams,
        _results: sc::mailbox_ingress::CloseItemResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let (target_agent, _) =
            resolve_scoped_target(self.identity.as_ref(), p.get_agent()?.to_str()?, "close its own mailbox items")?;
        let backend = self.backend()?;
        let item_id = p.get_item_id()?.to_string()?;
        let closure = from_capnp_closure(p.get_closure()?);
        let reason = p.get_reason()?.to_string()?;
        let now = (self.handle.now_epoch_secs)();
        off_thread(move || backend.close_item(&target_agent, &item_id, closure, &reason, now)).await
    }
}

/// Resolves `(target_agent, actor)` for self-scoped archon RPCs: an archon may act on its own
/// resources without extra grants, whereas the operator or a `swarm_control` holder may name any archon.
fn resolve_scoped_target(
    identity: Option<&AgentSwarmIdentity>,
    requested_agent: &str,
    self_only_rule: &str,
) -> capnp::Result<(String, String)> {
    let trimmed = requested_agent.trim();
    match identity {
        None => Ok((trimmed.to_owned(), "operator".to_owned())),
        Some(identity) if identity.grants.allows(SwarmCapability::SwarmControl) => {
            let target = if trimmed.is_empty() { identity.name.clone() } else { trimmed.to_owned() };
            Ok((target, identity.name.clone()))
        }
        Some(identity) => {
            if !trimmed.is_empty() && trimmed != identity.name {
                return Err(capnp::Error::failed(format!(
                    "agent `{}` may only {self_only_rule}, not `{trimmed}`",
                    identity.name
                )));
            }
            Ok((identity.name.clone(), identity.name.clone()))
        }
    }
}

struct ArchonControlServer {
    handle: SwarmHandle,
    identity: Option<AgentSwarmIdentity>,
    peer_pid: Option<i32>,
}

impl ArchonControlServer {
    fn backend(&self) -> capnp::Result<Arc<dyn ArchonSwarmBackend>> {
        self.handle.persistent.clone().ok_or_else(|| capnp::Error::failed("archon store is not enabled".to_owned()))
    }

    fn require_observe_or_control(&self) -> capnp::Result<()> {
        let Some(identity) = &self.identity else {
            return Ok(());
        };
        if identity.grants.allows(SwarmCapability::Observe) || identity.grants.allows(SwarmCapability::SwarmControl) {
            return Ok(());
        }
        Err(capnp::Error::failed(format!("agent `{}` does not hold `observe` or `swarm_control`", identity.name)))
    }

    fn require_control(&self) -> capnp::Result<()> {
        let Some(identity) = &self.identity else {
            return Ok(());
        };
        if identity.grants.allows(SwarmCapability::SwarmControl) {
            return Ok(());
        }
        Err(capnp::Error::failed(format!(
            "agent `{}` does not hold the `swarm_control` swarm capability",
            identity.name
        )))
    }

    fn require_operator(&self) -> capnp::Result<()> {
        self.identity.as_ref().map_or(Ok(()), |identity| {
            Err(capnp::Error::failed(format!("agent `{}` cannot act as the operator", identity.name)))
        })
    }

    fn changes(&self) -> capnp::Result<ArchonChanges> {
        self.require_operator()?;
        Ok(ArchonChanges { handle: self.handle.clone(), backend: self.backend()? })
    }

    /// Resolves `(target_agent, actor)` for alarm operations: every archon may manage its own
    /// alarms without extra `swarm_grants`; only the operator or `swarm_control` may manage
    /// another archon's alarms.
    fn resolve_alarm_target(&self, requested_agent: &str) -> capnp::Result<(String, String)> {
        let (target, actor) = resolve_scoped_target(self.identity.as_ref(), requested_agent, "manage its own alarms")?;
        if target.is_empty() {
            return Err(capnp::Error::failed("alarm operation requires an agent name".to_owned()));
        }
        Ok((target, actor))
    }
}

impl sc::archon_control::Server for ArchonControlServer {
    async fn list_archons(
        self: Rc<Self>,
        _params: sc::archon_control::ListArchonsParams,
        mut results: sc::archon_control::ListArchonsResults,
    ) -> capnp::Result<()> {
        self.require_observe_or_control()?;
        let backend = self.backend()?;
        let now = (self.handle.now_epoch_secs)();
        let archons = off_thread(move || backend.list_archons(now)).await?;
        let mut out = results.get().init_archons(list_len(archons.len()));
        for (i, summary) in (0..).zip(&archons) {
            write_archon_summary(out.reborrow().get(i), summary);
        }
        Ok(())
    }

    async fn set_briefing(
        self: Rc<Self>,
        params: sc::archon_control::SetBriefingParams,
        _results: sc::archon_control::SetBriefingResults,
    ) -> capnp::Result<()> {
        self.require_control()?;
        let p = params.get()?;
        let backend = self.backend()?;
        let agent = p.get_agent()?.to_string()?;
        let key = p.get_key()?.to_string()?;
        let body = p.get_body()?.to_string()?;
        let expires_at = p.get_has_expires_at().then_some(p.get_expires_at());
        let now = (self.handle.now_epoch_secs)();
        off_thread(move || backend.set_briefing(&agent, &key, &body, expires_at, now)).await
    }

    async fn clear_briefing(
        self: Rc<Self>,
        params: sc::archon_control::ClearBriefingParams,
        _results: sc::archon_control::ClearBriefingResults,
    ) -> capnp::Result<()> {
        self.require_control()?;
        let p = params.get()?;
        let backend = self.backend()?;
        let agent = p.get_agent()?.to_string()?;
        let key = p.get_key()?.to_string()?;
        off_thread(move || backend.clear_briefing(&agent, &key)).await
    }

    async fn set_mute(
        self: Rc<Self>,
        params: sc::archon_control::SetMuteParams,
        _results: sc::archon_control::SetMuteResults,
    ) -> capnp::Result<()> {
        self.require_control()?;
        let p = params.get()?;
        let backend = self.backend()?;
        let agent = p.get_agent()?.to_string()?;
        let peer_id = p.get_peer_id()?.to_string()?;
        let action = if p.get_muted() { MuteAction::Mute } else { MuteAction::Unmute };
        let reason = p.get_reason()?.to_string()?;
        let now = (self.handle.now_epoch_secs)();
        off_thread(move || backend.set_mute(&agent, &peer_id, action, &reason, now)).await
    }

    async fn trigger_wake(
        self: Rc<Self>,
        params: sc::archon_control::TriggerWakeParams,
        _results: sc::archon_control::TriggerWakeResults,
    ) -> capnp::Result<()> {
        self.require_control()?;
        let p = params.get()?;
        let backend = self.backend()?;
        let agent = p.get_agent()?.to_string()?;
        let reason = p.get_reason()?.to_string()?;
        let source = match &self.identity {
            Some(identity) if identity.name != agent => WakeSource::OtherAgent,
            Some(_) | None => WakeSource::Exempt,
        };
        off_thread(move || backend.trigger_wake(&agent, &reason, source)).await
    }

    async fn prepare_attach(
        self: Rc<Self>,
        params: sc::archon_control::PrepareAttachParams,
        mut results: sc::archon_control::PrepareAttachResults,
    ) -> capnp::Result<()> {
        self.require_control()?;
        let backend = self.backend()?;
        let agent = params.get()?.get_agent()?.to_string()?;
        let peer_pid = self.peer_pid;
        let now = (self.handle.now_epoch_secs)();
        let prep = off_thread(move || backend.prepare_attach(&agent, peer_pid, now)).await?;
        let mut res = results.get();
        res.set_session_id(&prep.session_id);
        res.set_harness(&prep.harness);
        res.set_model(&prep.model);
        Ok(())
    }

    async fn complete_attach(
        self: Rc<Self>,
        params: sc::archon_control::CompleteAttachParams,
        _results: sc::archon_control::CompleteAttachResults,
    ) -> capnp::Result<()> {
        self.require_control()?;
        let backend = self.backend()?;
        let agent = params.get()?.get_agent()?.to_string()?;
        let now = (self.handle.now_epoch_secs)();
        off_thread(move || backend.complete_attach(&agent, now)).await
    }

    async fn schedule_alarm(
        self: Rc<Self>,
        params: sc::archon_control::ScheduleAlarmParams,
        mut results: sc::archon_control::ScheduleAlarmResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let (target, created_by) = self.resolve_alarm_target(p.get_agent()?.to_str()?)?;
        let fire_at = p.get_fire_at();
        let reason = p.get_reason()?.to_string()?;
        let backend = self.backend()?;
        let now = (self.handle.now_epoch_secs)();
        let alarm = off_thread(move || backend.schedule_alarm(&target, fire_at, &reason, &created_by, now)).await?;
        write_archon_alarm(results.get().init_alarm(), &alarm);
        Ok(())
    }

    async fn cancel_alarm(
        self: Rc<Self>,
        params: sc::archon_control::CancelAlarmParams,
        mut results: sc::archon_control::CancelAlarmResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let (target, _) = self.resolve_alarm_target(p.get_agent()?.to_str()?)?;
        let alarm_id = p.get_alarm_id()?.to_string()?;
        let backend = self.backend()?;
        let cancelled = off_thread(move || backend.cancel_alarm(&target, &alarm_id)).await?;
        results.get().set_cancelled(cancelled);
        Ok(())
    }

    async fn list_alarms(
        self: Rc<Self>,
        params: sc::archon_control::ListAlarmsParams,
        mut results: sc::archon_control::ListAlarmsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let (target, _) = self.resolve_alarm_target(p.get_agent()?.to_str()?)?;
        let backend = self.backend()?;
        let alarms = off_thread(move || backend.list_alarms(&target)).await?;
        let mut out = results.get().init_alarms(list_len(alarms.len()));
        for (i, alarm) in (0..).zip(&alarms) {
            write_archon_alarm(out.reborrow().get(i), alarm);
        }
        Ok(())
    }

    async fn archon_activity(
        self: Rc<Self>,
        _params: sc::archon_control::ArchonActivityParams,
        mut results: sc::archon_control::ArchonActivityResults,
    ) -> capnp::Result<()> {
        self.require_operator()?;
        let backend = self.backend()?;
        let now = (self.handle.now_epoch_secs)();
        let archons = off_thread(move || backend.archon_activity(now)).await?;
        let changes = self.handle.state.archon_changes()?;
        let mut answer = results.get();
        let mut out = answer.reborrow().init_archons(list_len(archons.len()));
        for (i, activity) in (0..).zip(&archons) {
            write_archon_activity(out.reborrow().get(i), activity);
        }
        let mut out = answer.init_changes(list_len(changes.len()));
        for (i, change) in (0..).zip(&changes) {
            write_archon_change(out.reborrow().get(i), change);
        }
        Ok(())
    }

    async fn wake_archon(
        self: Rc<Self>,
        params: sc::archon_control::WakeArchonParams,
        mut results: sc::archon_control::WakeArchonResults,
    ) -> capnp::Result<()> {
        let agent = params.get()?.get_agent()?.to_string()?;
        if let Some(id) = self.changes()?.wake(agent).await? {
            results.get().set_changed(true);
            results.get().set_id(id);
        }
        Ok(())
    }

    async fn message_archon(
        self: Rc<Self>,
        params: sc::archon_control::MessageArchonParams,
        mut results: sc::archon_control::MessageArchonResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let (agent, text) = (p.get_agent()?.to_string()?, p.get_text()?.to_string()?);
        results.get().set_id(self.changes()?.message(agent, text).await?);
        Ok(())
    }

    async fn dismiss_mail(
        self: Rc<Self>,
        params: sc::archon_control::DismissMailParams,
        mut results: sc::archon_control::DismissMailResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let (agent, item) = (p.get_agent()?.to_string()?, p.get_item_id()?.to_string()?);
        results.get().set_id(self.changes()?.dismiss(agent, item).await?);
        Ok(())
    }

    async fn undo_archon_change(
        self: Rc<Self>,
        params: sc::archon_control::UndoArchonChangeParams,
        _results: sc::archon_control::UndoArchonChangeResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_id();
        Ok(self.changes()?.undo_change(id).await?)
    }
}

/// Returns an unrestricted [`sc::swarm_service::Client`] backed by `handle`.
#[must_use]
pub fn service_client(handle: SwarmHandle) -> sc::swarm_service::Client {
    capnp_rpc::new_client(SwarmServiceServer { handle, identity: None, peer_pid: None })
}

/// Returns a per-agent attenuated [`sc::swarm_service::Client`] enforcing `identity.grants`.
#[must_use]
pub fn agent_service_client(handle: SwarmHandle, identity: AgentSwarmIdentity) -> sc::swarm_service::Client {
    capnp_rpc::new_client(SwarmServiceServer { handle, identity: Some(identity), peer_pid: None })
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
    Ok(spawn_uds_server(listener, move |peer| {
        let client: sc::swarm_service::Client =
            capnp_rpc::new_client(SwarmServiceServer { handle: handle.clone(), identity: None, peer_pid: peer.pid });
        client.client
    }))
}

/// Spawns a per-agent attenuated UDS Cap'n Proto RPC server enforcing `identity.grants`.
///
/// # Errors
///
/// Returns [`egregore_contracts::error::Error::Io`] or [`egregore_contracts::error::Error::Ipc`] if binding fails.
pub fn spawn_agent_swarm_uds_server(
    socket_path: &Path,
    handle: SwarmHandle,
    identity: AgentSwarmIdentity,
) -> Result<UdsServerHandle> {
    let listener = PrivateUnixListener::bind(socket_path)?;
    Ok(spawn_uds_server(listener, move |peer| {
        let client: sc::swarm_service::Client = capnp_rpc::new_client(SwarmServiceServer {
            handle: handle.clone(),
            identity: Some(identity.clone()),
            peer_pid: peer.pid,
        });
        client.client
    }))
}

/// Runs `hook` on the blocking pool and reports its error to the caller.
async fn off_thread<T: Send + 'static>(hook: impl FnOnce() -> Result<T> + Send + 'static) -> capnp::Result<T> {
    archon_changes::off_thread(hook).await.map_err(capnp::Error::from)
}
