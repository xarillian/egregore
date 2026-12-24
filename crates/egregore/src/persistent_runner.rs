//! Daemon-side runtime runner for configured `[persistent_agents.<name>]`: ingests `divining` replies
//! and verdicts into `agent_mailbox`, routes wakes through [`WakeRouter`], and executes `on_demand`
//! workers via [`WarmWorkerPool`] or `resident` panes via [`HarnessLauncher`].

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egregore_contracts::ids::Cursor;
use egregore_contracts::xdg::{agent_socket_path, agent_swarm_socket_path};
use egregore_contracts::{Error, HarnessLauncher, Result, SwarmRuntimeState};
use egregore_divining_domain::{AuthorRole, ThreadEvent, ThreadEventBody};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::environment::AgentEnvironment;
use egregore_factory_rules::persistent::{PersistentAgentConfig, PersistentLifecycleConfig};
use egregore_factory_workflows::time::regina_hour;
use egregore_harness_adapters::stdio::build_stdio_command;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::stdio::{StdioConfinement, StdioLaunchSpec, TurnOutcome, TurnUsage};
use egregore_harness_env::environment::Machine;
use egregore_harness_env::identity::AgentIdentityConfig;
use egregore_swarm_core::launch::to_environment_spec;
use egregore_swarm_core::{
    CooldownState, MailboxPriority, ManualWakeRequest, NetworkPolicy, PeerRole, PersistentAgentSpec,
    PersistentAgentState, SandboxProfile, SlotAvailability,
};
use egregore_swarm_daemon::{
    RouteOutcome, WakeRouter, WakeTurnDelivery, WakeTurnExecutor, grants_from_config, sync_persistent_registry,
};
use egregore_swarm_runtime::sandbox::{PersistentRoom, ResourceLimits, Sandbox, SandboxHost};
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_runtime::worker_pool::{WarmWorkerPool, WorkerSpawnConfig};
use egregore_swarm_server::WakeTriggerHook;
use egregore_swarm_store::{NewMailboxItem, SwarmStore};
use jiff::tz::TimeZone;
use tokio::runtime::Runtime;

use crate::divining_adapter::DiviningSpecStore;

/// Pending manual wake requests queued via `PersistentAgentControl::triggerWake`.
#[derive(Clone, Default)]
pub(crate) struct ManualWakeQueue {
    pending: Arc<Mutex<BTreeMap<String, String>>>,
}

impl ManualWakeQueue {
    /// Returns a [`WakeTriggerHook`] that enqueues manual wakes and wakes the daemon loop immediately.
    pub(crate) fn hook(&self, shutdown: ShutdownSignal) -> WakeTriggerHook {
        let pending = Arc::clone(&self.pending);
        Arc::new(move |agent: &str, reason: &str| {
            let mut map = pending.lock().map_err(|err| Error::Ipc(format!("manual wake queue poisoned: {err}")))?;
            map.insert(agent.to_owned(), reason.to_owned());
            shutdown.wake();
            Ok(())
        })
    }

    fn take(&self, agent: &str) -> Result<Option<ManualWakeRequest>> {
        let mut map = self.pending.lock().map_err(|err| Error::Ipc(format!("manual wake queue poisoned: {err}")))?;
        Ok(map.remove(agent).map(|reason| ManualWakeRequest { reason }))
    }
}

/// Supervises all configured `[persistent_agents.<name>]` alongside the factory controller.
pub(crate) struct PersistentRunner {
    router: WakeRouter,
    pool: WarmWorkerPool,
    runtime: Runtime,
    sandbox_host: SandboxHost,
    machine_env: Machine,
    manual_wakes: ManualWakeQueue,
    tz: TimeZone,
}

impl PersistentRunner {
    /// Initializes a runner backed by a dedicated single-threaded tokio runtime for stdio workers.
    ///
    /// # Errors
    ///
    /// Returns an error if the tokio runtime or host environment paths cannot be created.
    pub(crate) fn new(sandbox_host: SandboxHost, manual_wakes: ManualWakeQueue) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| Error::Config(format!("failed to start persistent worker runtime: {err}")))?;
        let machine_env = Machine::from_env()?;
        let tz = TimeZone::get("America/Regina").unwrap_or(TimeZone::UTC);
        Ok(Self {
            router: WakeRouter::new("America/Regina"),
            pool: WarmWorkerPool::new(),
            runtime,
            sandbox_host,
            machine_env,
            manual_wakes,
            tz,
        })
    }

    /// Runs one supervision pass across every configured `[persistent_agents.<name>]`.
    ///
    /// # Errors
    ///
    /// Returns an error if SQLite persistence or board queries fail.
    pub(crate) fn tick(
        &mut self,
        config: &DaemonConfig,
        store: &SwarmStore,
        divining: &DiviningSpecStore,
        runtime_state: &dyn SwarmRuntimeState,
        launcher: &dyn HarnessLauncher,
        now_secs: u64,
    ) -> Result<Vec<(String, RouteOutcome)>> {
        let _expired: usize = self.router.expire_stale(store, now_secs)?;
        let hibernated = self.runtime.block_on(self.pool.hibernate_idle(now_secs));
        for agent_name in hibernated {
            store.set_agent_state(&agent_name, PersistentAgentState::Sleeping, None, now_secs)?;
        }
        if config.persistent_agents.is_empty() {
            return Ok(Vec::new());
        }
        let specs = sync_persistent_registry(store, config, now_secs, &self.tz)?;
        ingest_board_events(store, divining, config)?;

        let current_hour = regina_hour(now_secs);
        let mut outcomes = Vec::with_capacity(specs.len());
        for (cfg, spec) in config.persistent_agents.iter().zip(&specs) {
            let manual = self.manual_wakes.take(&spec.name)?;
            let mut executor = LiveWakeExecutor {
                config,
                agent_cfg: cfg,
                current_hour,
                pool: &mut self.pool,
                runtime: &self.runtime,
                sandbox_host: &self.sandbox_host,
                machine_env: &self.machine_env,
                launcher,
                store,
            };
            let outcome =
                self.router.route_agent(store, spec, runtime_state, &mut executor, manual.as_ref(), now_secs)?;
            outcomes.push((spec.name.clone(), outcome));
        }
        Ok(outcomes)
    }

    /// Cleanly hibernates every warm `on_demand` worker on daemon exit.
    pub(crate) fn shutdown(&mut self) {
        self.runtime.block_on(self.pool.shutdown_all());
    }
}

/// Converts unread `divining` replies and verdicts on threads authored by configured persistent agents
/// into deduplicated `agent_mailbox` items.
pub(crate) fn ingest_board_events(
    store: &SwarmStore,
    divining: &DiviningSpecStore,
    config: &DaemonConfig,
) -> Result<usize> {
    let mut queued = 0_usize;
    for agent in &config.persistent_agents {
        let events = divining.with_store(|board| board.answers_to(&agent.name, Cursor::START))?;
        for event in events {
            let Some(item) = mailbox_item_from_board_event(&agent.name, &event) else {
                continue;
            };
            if matches!(store.enqueue_item(&item)?, egregore_swarm_store::EnqueueResult::Queued { .. }) {
                queued = queued.saturating_add(1);
            }
        }
    }
    Ok(queued)
}

fn mailbox_item_from_board_event(agent_name: &str, event: &ThreadEvent) -> Option<NewMailboxItem> {
    let thread_id = event.thread_id.to_string();
    let reply_channel = Some(format!("egregore divine reply {thread_id} \"<text>\""));
    let (peer_id, peer_role, title, body) = match &event.body {
        ThreadEventBody::ThreadPosted(_) => return None,
        ThreadEventBody::ReplyPosted(reply) => (
            reply.author_id.clone(),
            map_author_role(reply.author_role),
            format!("Reply on thread {thread_id}"),
            reply.body.clone(),
        ),
        ThreadEventBody::AttachmentResolved(verdict) => {
            let choice = verdict.choice.as_ref().map_or_else(String::new, |c| format!(" ({c})"));
            let note = if verdict.note.is_empty() { String::new() } else { format!("\n\n{}", verdict.note) };
            (
                verdict.actor_id.clone(),
                map_author_role(verdict.actor_role),
                format!("Verdict {} on thread {thread_id}", verdict.verdict.as_str()),
                format!("Verdict: {}{choice}{note}", verdict.verdict.as_str()),
            )
        }
    };
    Some(NewMailboxItem {
        agent_name: agent_name.to_owned(),
        source: "divining".to_owned(),
        dedupe_key: format!("event-{}", event.seq),
        priority: MailboxPriority::Waking,
        peer_id: Some(peer_id),
        peer_role: Some(peer_role),
        thread_id: Some(thread_id),
        reply_channel,
        title,
        body,
        payload_json: "{}".to_owned(),
        arrived_at: event.created_at,
        next_eligible_at: event.created_at,
    })
}

const fn map_author_role(role: AuthorRole) -> PeerRole {
    match role {
        AuthorRole::Operator => PeerRole::Operator,
        AuthorRole::Persistent | AuthorRole::Aeon => PeerRole::Persistent,
        AuthorRole::Servitor => PeerRole::Servitor,
        AuthorRole::Bridge => PeerRole::Bridge,
        AuthorRole::Swarm | AuthorRole::Factory | AuthorRole::System => PeerRole::System,
    }
}

struct LiveWakeExecutor<'a> {
    config: &'a DaemonConfig,
    agent_cfg: &'a PersistentAgentConfig,
    current_hour: u8,
    pool: &'a mut WarmWorkerPool,
    runtime: &'a Runtime,
    sandbox_host: &'a SandboxHost,
    machine_env: &'a Machine,
    launcher: &'a dyn HarnessLauncher,
    store: &'a SwarmStore,
}

impl WakeTurnExecutor for LiveWakeExecutor<'_> {
    fn check_availability(
        &self,
        spec: &PersistentAgentSpec,
        runtime_state: &dyn SwarmRuntimeState,
        now_secs: u64,
    ) -> Result<(SlotAvailability, CooldownState)> {
        let candidates = self.config.persistent_candidates(&spec.name, self.current_hour);
        if candidates.is_empty() {
            return Ok((SlotAvailability::Full { retry_at: now_secs.saturating_add(300) }, CooldownState::Ready));
        }
        let mut first_cooling = None;
        for candidate in &candidates {
            if runtime_state.is_harness_in_cooldown(&candidate.harness, now_secs)? {
                first_cooling
                    .get_or_insert(CooldownState::HarnessCooling { until: self.config.default_cooldown_end(now_secs) });
                continue;
            }
            if runtime_state.is_model_in_cooldown(&candidate.harness, &candidate.model, now_secs)? {
                first_cooling
                    .get_or_insert(CooldownState::ModelCooling { until: self.config.default_cooldown_end(now_secs) });
                continue;
            }
            return Ok((SlotAvailability::Open, CooldownState::Ready));
        }
        Ok((SlotAvailability::Open, first_cooling.unwrap_or(CooldownState::Ready)))
    }

    fn execute(
        &mut self,
        spec: &PersistentAgentSpec,
        envelope: &str,
        active_session_id: Option<&str>,
        now_secs: u64,
    ) -> Result<WakeTurnDelivery> {
        match self.agent_cfg.lifecycle {
            PersistentLifecycleConfig::Resident => self.execute_resident(spec, envelope),
            PersistentLifecycleConfig::OnDemand => self.execute_on_demand(spec, envelope, active_session_id, now_secs),
        }
    }
}

impl LiveWakeExecutor<'_> {
    fn execute_resident(&self, spec: &PersistentAgentSpec, envelope: &str) -> Result<WakeTurnDelivery> {
        let record = self.store.get_agent(&spec.name)?;
        let Some(address) = record.and_then(|row| row.terminal_address) else {
            return Err(Error::Config(format!(
                "resident persistent agent `{}` has no live terminal address",
                spec.name
            )));
        };
        self.launcher.send(&address, envelope)?;
        Ok(WakeTurnDelivery {
            session_id: None,
            terminal_address: Some(address),
            harness: None,
            model: None,
            usage: TurnUsage::default(),
            context_tokens: 0,
            cost_microusd: 0,
            outcome: TurnOutcome::Success,
            error_text: None,
            handoff_captured: None,
        })
    }

    fn execute_on_demand(
        &mut self,
        spec: &PersistentAgentSpec,
        envelope: &str,
        active_session_id: Option<&str>,
        now_secs: u64,
    ) -> Result<WakeTurnDelivery> {
        let candidates = self.config.persistent_candidates(&spec.name, self.current_hour);
        let candidate = candidates
            .first()
            .ok_or_else(|| Error::Config(format!("no [[role_slots]] candidate available for `{}`", spec.name)))?;
        let harness = HarnessKind::named(&candidate.harness)
            .ok_or_else(|| Error::Config(format!("unsupported harness `{}`", candidate.harness)))?;
        let cwd = persistent_cwd(self.sandbox_host, spec)?;
        let system_prompt = self.agent_cfg.prompt_file.as_ref().map(fs::read_to_string).transpose()?;
        let agent_env = AgentEnvironment::for_persistent(&spec.name, &self.config.agents);
        let env_spec = to_environment_spec(&agent_env.to_environment_bundle());
        let confinement = match (spec.sandbox, spec.network) {
            (SandboxProfile::ReadOnly, NetworkPolicy::None) => StdioConfinement::ReadOnlyOffline,
            (SandboxProfile::ReadOnly, NetworkPolicy::Host) => StdioConfinement::ReadOnly,
            (_, NetworkPolicy::None) => StdioConfinement::Offline,
            (_, NetworkPolicy::Host) => StdioConfinement::Standard,
        };
        let session_dir = (spec.sandbox == SandboxProfile::AgentWorkspace)
            .then(|| self.sandbox_host.state_dir.join("agents").join(&spec.name).join("sessions"));
        if let Some(dir) = &session_dir {
            fs::create_dir_all(dir)?;
        }
        let stdio_spec = StdioLaunchSpec {
            harness,
            model: candidate.model.clone(),
            effort: self.agent_cfg.effort.clone(),
            mode: candidate.mode.clone(),
            cwd: cwd.clone(),
            system_prompt,
            environment: env_spec,
            resume_session_id: active_session_id.map(str::to_owned),
            session_dir,
            max_budget_usd: spec.budget.max_budget_usd,
            max_turn_secs: Some(spec.budget.max_turn_secs),
            confinement,
        };
        let identity = AgentIdentityConfig::operator(Vec::<String>::new());
        let harness_argv = build_stdio_command(&stdio_spec, &identity, self.machine_env)?;
        let board_socket = agent_socket_path(&spec.name)?;
        let grants = grants_from_config(&self.agent_cfg.swarm_grants);
        let swarm_socket = (!grants.is_empty()).then(|| agent_swarm_socket_path(&spec.name)).transpose()?;
        let room = PersistentRoom {
            agent_name: &spec.name,
            profile: spec.sandbox,
            network: spec.network,
            cwd: &cwd,
            overlay_source: None,
            board_socket: Some(&board_socket),
            swarm_socket: swarm_socket.as_deref(),
            env_allowlist: BTreeMap::new(),
            limits: ResourceLimits {
                memory_max: self.agent_cfg.memory_max.clone(),
                tasks_max: self.agent_cfg.tasks_max,
                cpu_quota: self.agent_cfg.cpu_quota.clone(),
            },
        };
        let mut argv = Sandbox::new(self.sandbox_host.clone()).wrap_persistent(&room)?;
        argv.extend(harness_argv);

        let mut env = BTreeMap::new();
        if spec.sandbox == SandboxProfile::Unsandboxed {
            env.insert(egregore_contracts::xdg::BOARD_SOCKET_ENV.to_owned(), board_socket.display().to_string());
            if let Some(sock) = &swarm_socket {
                env.insert(egregore_contracts::xdg::SWARM_SOCKET_ENV.to_owned(), sock.display().to_string());
            }
        }
        let spawn = WorkerSpawnConfig {
            agent_name: spec.name.clone(),
            harness,
            argv,
            cwd,
            env,
            idle_ttl_secs: spec.idle_ttl_secs,
            max_turn_secs: spec.budget.max_turn_secs,
            handoff_max_tokens: spec.handoff_max_tokens,
        };
        let turn = self.runtime.block_on(self.pool.run_turn(&spawn, envelope, now_secs))?;
        Ok(WakeTurnDelivery {
            session_id: turn.session_id,
            terminal_address: None,
            harness: Some(candidate.harness.clone()),
            model: Some(candidate.model.clone()),
            usage: turn.usage,
            context_tokens: turn.context_tokens,
            cost_microusd: turn.cost_microusd,
            outcome: turn.outcome,
            error_text: turn.error_text,
            handoff_captured: turn.handoff_captured,
        })
    }
}

fn persistent_cwd(host: &SandboxHost, spec: &PersistentAgentSpec) -> Result<PathBuf> {
    let dir = match spec.sandbox {
        SandboxProfile::AgentWorkspace => host.state_dir.join("agents").join(&spec.name).join("workspace"),
        SandboxProfile::ReadOnly | SandboxProfile::Unsandboxed | SandboxProfile::Worktree => {
            host.state_dir.join("agents").join(&spec.name)
        }
    };
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use egregore_contracts::ids::BoardId;
    use egregore_divining_domain::{AuthorRole, NewReply, NewThread, Urgency};
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_swarm_core::AgentLifecycle;
    use egregore_swarm_store::SwarmStore;

    use super::ingest_board_events;
    use crate::divining_adapter::DiviningSpecStore;

    #[test]
    fn ingest_board_events_enqueues_new_replies_and_deduplicates_on_re_ingest() {
        // Setup
        let cfg = DaemonConfig::parse("[persistent_agents.herald]\n").expect("cfg");
        let swarm_store = SwarmStore::open_in_memory().expect("swarm store");
        drop(swarm_store.ensure_agent("herald", AgentLifecycle::OnDemand, 100).expect("ensure"));
        let divining = DiviningSpecStore::in_memory();

        // Execute: nothing on board yet -> 0 queued
        let empty = ingest_board_events(&swarm_store, &divining, &cfg).expect("empty");
        let thread = divining
            .with_store(|board| {
                board.post_thread(&NewThread {
                    id: None,
                    board_id: BoardId::parse("general").expect("board"),
                    author_id: "herald".to_owned(),
                    author_role: AuthorRole::Persistent,
                    title: "Status".to_owned(),
                    body: "Opening thread".to_owned(),
                    urgency: Urgency::Normal,
                    tags: Vec::new(),
                    parent_ref: None,
                    attachments: Vec::new(),
                    created_at: 100,
                })
            })
            .expect("post");
        drop(
            divining
                .with_store(|board| {
                    board.add_reply(&NewReply::by_operator(thread.summary.id.clone(), "Looks good".to_owned(), 200))
                })
                .expect("reply"),
        );
        let first = ingest_board_events(&swarm_store, &divining, &cfg).expect("first");
        let second = ingest_board_events(&swarm_store, &divining, &cfg).expect("second");

        // Assert
        assert_eq!(empty, 0);
        assert_eq!(first, 1);
        assert_eq!(second, 0);
        assert_eq!(swarm_store.list_pending_items("herald").expect("pending").len(), 1);
    }
}
