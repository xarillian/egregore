//! Daemon-side runtime runner for configured `[persistent_agents.<name>]`: ingests `divining` replies
//! and verdicts into `agent_mailbox`, routes wakes through [`WakeRouter`], reconciles board replies
//! against in-flight mailbox items, and runs `on_demand` workers asynchronously via [`WarmWorkerPool`].

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use egregore_contracts::ids::{Cursor, ThreadId};
use egregore_contracts::xdg::{agent_socket_path, agent_swarm_socket_path};
use egregore_contracts::{
    Error, HARNESS_LABEL, MODEL_LABEL, Result, SwarmRuntimeState, TerminalActivity, TerminalInfo,
};
use egregore_divining_domain::{AuthorRole, ThreadEvent, ThreadEventBody};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::environment::AgentEnvironment;
use egregore_factory_rules::persistent::{
    FactoryWatchConfig, FactoryWatchEventConfig, FactoryWatchPriorityConfig, PersistentAgentConfig,
};
use egregore_factory_rules::ports::Change;
use egregore_factory_rules::roles::PersistentModelCandidate;
use egregore_factory_rules::strata::{StrataModel, strata_model_for};
use egregore_factory_workflows::time::regina_hour;
use egregore_harness_adapters::stdio::build_stdio_command;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::stdio::{StdioConfinement, StdioLaunchSpec, TurnOutcome, TurnUsage};
use egregore_harness_env::environment::Machine;
use egregore_harness_env::identity::AgentIdentityConfig;
use egregore_swarm_core::launch::to_environment_spec;
use egregore_swarm_core::{
    CooldownState, ItemClosure, MailboxPriority, MailboxStatus, ManualWakeRequest, NetworkPolicy, PeerRole,
    PersistentAgentSpec, PersistentAgentState, SandboxProfile, SlotAvailability,
};
use egregore_swarm_daemon::{
    PrepareOutcome, PreparedWake, RouteOutcome, SettleTiming, WakeRouter, WakeTurnDelivery, sync_persistent_registry,
};
use egregore_swarm_runtime::sandbox::{PersistentRoom, ResourceLimits, Sandbox, SandboxHost};
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_runtime::strata::StrataServer;
use egregore_swarm_runtime::worker_pool::{WarmWorkerPool, WorkerSpawnConfig};
use egregore_swarm_server::{CompleteAttachHook, PrepareAttachHook, WakeTriggerHook};
use egregore_swarm_store::{NewMailboxItem, SwarmStore};
use jiff::tz::TimeZone;
use tokio::runtime::Handle as RuntimeHandle;
use tokio::sync::{Mutex as AsyncMutex, oneshot};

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

    fn peek(&self, agent: &str) -> Result<Option<ManualWakeRequest>> {
        let map = self.pending.lock().map_err(|err| Error::Ipc(format!("manual wake queue poisoned: {err}")))?;
        Ok(map.get(agent).map(|reason| ManualWakeRequest { reason: reason.clone() }))
    }

    fn remove(&self, agent: &str) -> Result<()> {
        let mut map = self.pending.lock().map_err(|err| Error::Ipc(format!("manual wake queue poisoned: {err}")))?;
        drop(map.remove(agent));
        Ok(())
    }
}

/// Shared handle to the background persistent-agent tokio runtime and [`WarmWorkerPool`], used by
/// RPC attach hooks, `StrataKeeper` active-user tracking, and [`PersistentRunner`].
#[derive(Clone)]
pub(crate) struct PersistentPoolHandle {
    runtime: RuntimeHandle,
    pool: Arc<AsyncMutex<WarmWorkerPool>>,
    stop_runtime: Arc<Mutex<Option<oneshot::Sender<()>>>>,
}

impl PersistentPoolHandle {
    /// Starts a dedicated background OS thread running a tokio runtime for persistent-agent stdio
    /// workers so turns execute concurrently without blocking the daemon loop.
    ///
    /// # Errors
    ///
    /// Returns an error if spawning the background thread or building its tokio runtime fails.
    pub(crate) fn new() -> Result<Self> {
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(RuntimeHandle, oneshot::Sender<()>)>>();
        let _thread = thread::Builder::new()
            .name("egregore-persistent".to_owned())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(rt) => rt,
                    Err(err) => {
                        drop(
                            ready_tx
                                .send(Err(Error::Config(format!("failed to start persistent worker runtime: {err}")))),
                        );
                        return;
                    }
                };
                let (stop_tx, stop_rx) = oneshot::channel::<()>();
                let handle = runtime.handle().clone();
                if ready_tx.send(Ok((handle, stop_tx))).is_err() {
                    return;
                }
                runtime.block_on(async move {
                    drop(stop_rx.await);
                });
            })
            .map_err(|err| Error::Config(format!("failed to spawn persistent worker thread: {err}")))?;
        let (runtime, stop_tx) = ready_rx
            .recv()
            .map_err(|err| Error::Config(format!("persistent worker runtime exited during startup: {err}")))??;
        Ok(Self {
            runtime,
            pool: Arc::new(AsyncMutex::new(WarmWorkerPool::new())),
            stop_runtime: Arc::new(Mutex::new(Some(stop_tx))),
        })
    }

    /// Returns `(on_prepare_attach, on_complete_attach)` hooks for [`egregore_swarm_server::SwarmStoreBackend`].
    pub(crate) fn attach_hooks(&self) -> (PrepareAttachHook, CompleteAttachHook) {
        let rt_prep = self.runtime.clone();
        let pool_prep = Arc::clone(&self.pool);
        let on_prepare: PrepareAttachHook = Arc::new(move |agent: &str, caller_pid: Option<i32>| {
            let name = agent.to_owned();
            let pool = Arc::clone(&pool_prep);
            rt_prep.block_on(async move {
                let mut guard = pool.lock().await;
                let _session: Option<String> = guard.prepare_attach(&name, caller_pid).await?;
                Ok(())
            })
        });

        let rt_done = self.runtime.clone();
        let pool_done = Arc::clone(&self.pool);
        let on_complete: CompleteAttachHook = Arc::new(move |agent: &str| {
            let name = agent.to_owned();
            let pool = Arc::clone(&pool_done);
            rt_done.block_on(async move {
                pool.lock().await.complete_attach(&name);
            });
            Ok(())
        });

        (on_prepare, on_complete)
    }

    /// Shuts down all warm workers and stops the background tokio runtime thread.
    pub(crate) fn shutdown(&self) {
        self.runtime.block_on(async {
            self.pool.lock().await.shutdown_all().await;
        });
        if let Ok(mut guard) = self.stop_runtime.lock()
            && let Some(stop_tx) = guard.take()
        {
            let _sent: std::result::Result<(), ()> = stop_tx.send(());
        }
    }

    /// Returns synthetic terminal rows for warm and in-flight persistent workers so `StrataKeeper`
    /// keeps Strata servers alive while persistent agents use them.
    pub(crate) fn active_worker_terminals(&self) -> Vec<TerminalInfo> {
        let models = self.runtime.block_on(async { self.pool.lock().await.active_models() });
        models
            .into_iter()
            .map(|(name, harness, model)| TerminalInfo {
                address: format!("persistent:{name}"),
                name: Some(name),
                cwd: PathBuf::new(),
                status_state: "working".to_owned(),
                labels: BTreeMap::from([
                    (HARNESS_LABEL.to_owned(), harness.as_str().to_owned()),
                    (MODEL_LABEL.to_owned(), model),
                ]),
                activity: TerminalActivity::default(),
            })
            .collect()
    }
}

struct InFlightTurn {
    spec: PersistentAgentSpec,
    prepared: PreparedWake,
    rx: mpsc::Receiver<WakeTurnDelivery>,
}

/// Supervises all configured `[persistent_agents.<name>]` alongside the factory controller without
/// blocking the daemon loop while turns execute.
pub(crate) struct PersistentRunner {
    router: WakeRouter,
    pool_handle: PersistentPoolHandle,
    sandbox_host: SandboxHost,
    machine_env: Machine,
    manual_wakes: ManualWakeQueue,
    strata_server: StrataServer,
    shutdown: ShutdownSignal,
    in_flight: BTreeMap<String, InFlightTurn>,
    tz: TimeZone,
}

impl PersistentRunner {
    /// Initializes a runner backed by `pool_handle` for non-blocking background stdio workers.
    ///
    /// # Errors
    ///
    /// Returns an error if host environment paths cannot be read.
    pub(crate) fn new(
        pool_handle: PersistentPoolHandle,
        sandbox_host: SandboxHost,
        manual_wakes: ManualWakeQueue,
        strata_server: StrataServer,
        shutdown: ShutdownSignal,
    ) -> Result<Self> {
        let machine_env = Machine::from_env()?;
        let tz = TimeZone::get("America/Regina").unwrap_or(TimeZone::UTC);
        Ok(Self {
            router: WakeRouter::new("America/Regina"),
            pool_handle,
            sandbox_host,
            machine_env,
            manual_wakes,
            strata_server,
            shutdown,
            in_flight: BTreeMap::new(),
            tz,
        })
    }

    /// Runs one non-blocking supervision pass across every configured `[persistent_agents.<name>]`:
    /// reaps dead attaches and completed turns, hibernates idle workers, ingests board events, and
    /// spawns newly eligible turns onto background tasks.
    ///
    /// # Errors
    ///
    /// Returns an error if shared SQLite persistence or board ingestion fails.
    pub(crate) fn tick(
        &mut self,
        config: &DaemonConfig,
        store: &SwarmStore,
        divining: &DiviningSpecStore,
        ledger: &SqliteLedger,
        runtime_state: &dyn SwarmRuntimeState,
        now_secs: u64,
    ) -> Result<Vec<(String, RouteOutcome)>> {
        let mut outcomes = Vec::new();

        // 1. Release attach locks whose CLI process exited unexpectedly (for example SIGKILL).
        let reaped_attaches =
            self.pool_handle.runtime.block_on(async { self.pool_handle.pool.lock().await.reap_dead_attaches() });
        for agent_name in reaped_attaches {
            if store.get_agent(&agent_name)?.is_some_and(|row| row.state == PersistentAgentState::Attached) {
                store.set_agent_state(&agent_name, PersistentAgentState::Sleeping, None, now_secs)?;
            }
        }

        // 2. Reap any background turns that finished since the last tick.
        outcomes.extend(self.reap_completed_turns(config, store, divining, runtime_state, now_secs)?);

        // 3. Expire stale mailbox items and hibernate idle workers (never overwriting `attached`).
        let _expired: usize = self.router.expire_stale(store, now_secs)?;
        let hibernated = self
            .pool_handle
            .runtime
            .block_on(async { self.pool_handle.pool.lock().await.hibernate_idle(now_secs).await });
        for agent_name in hibernated {
            if store.get_agent(&agent_name)?.is_some_and(|row| row.state == PersistentAgentState::WarmIdle) {
                store.set_agent_state(&agent_name, PersistentAgentState::Sleeping, None, now_secs)?;
            }
        }

        if config.persistent_agents.is_empty() {
            return Ok(outcomes);
        }
        let specs = sync_persistent_registry(store, config, now_secs, &self.tz)?;
        ingest_board_events(store, divining, config)?;
        let _factory_queued: usize = ingest_factory_events(store, ledger, config, now_secs)?;

        // 4. Evaluate each configured agent and launch eligible turns asynchronously.
        let current_hour = regina_hour(now_secs);
        for (cfg, spec) in config.persistent_agents.iter().zip(&specs) {
            if self.in_flight.contains_key(&spec.name) {
                continue;
            }
            let eval = EvalContext { config, agent_cfg: cfg, spec, store, runtime_state, current_hour, now_secs };
            match self.evaluate_and_spawn(eval) {
                Ok(Some(outcome)) => outcomes.push((spec.name.clone(), outcome)),
                Ok(None) => {}
                Err(err) => {
                    outcomes.push((
                        spec.name.clone(),
                        RouteOutcome::Dispatched {
                            batch_id: format!("error: {err}"),
                            trigger: egregore_swarm_core::TriggerKind::Mailbox,
                            outcome: egregore_swarm_core::BatchOutcome::Failed,
                        },
                    ));
                }
            }
        }
        Ok(outcomes)
    }

    /// Waits for all currently in-flight background turns to complete and settles them (used by
    /// `egregore daemon run --once`).
    ///
    /// # Errors
    ///
    /// Returns an error if settling any completed turn fails.
    pub(crate) fn drain_in_flight(
        &mut self,
        config: &DaemonConfig,
        store: &SwarmStore,
        divining: &DiviningSpecStore,
        runtime_state: &dyn SwarmRuntimeState,
        now_fn: impl Fn() -> u64,
    ) -> Result<Vec<(String, RouteOutcome)>> {
        let mut outcomes = Vec::new();
        let pending = std::mem::take(&mut self.in_flight);
        for (name, turn) in pending {
            let now_secs = now_fn();
            let delivery = turn.rx.recv().unwrap_or_else(|_| interrupted_delivery(&turn.prepared));
            reconcile_board_replies(store, divining, &name, &turn.prepared.batch_id, turn.prepared.fired_at, now_secs)?;
            let outcome = self.router.settle_prepared(
                store,
                &turn.spec,
                &turn.prepared,
                &delivery,
                runtime_state,
                SettleTiming { now_secs, default_cooldown_end: config.default_cooldown_end(now_secs) },
            )?;
            outcomes.push((name, outcome));
        }
        Ok(outcomes)
    }

    /// Cleanly hibernates every warm `on_demand` worker on daemon exit.
    pub(crate) fn shutdown(&mut self) {
        self.pool_handle.shutdown();
    }

    fn reap_completed_turns(
        &mut self,
        config: &DaemonConfig,
        store: &SwarmStore,
        divining: &DiviningSpecStore,
        runtime_state: &dyn SwarmRuntimeState,
        now_secs: u64,
    ) -> Result<Vec<(String, RouteOutcome)>> {
        let mut finished = Vec::new();
        for (name, turn) in &self.in_flight {
            match turn.rx.try_recv() {
                Ok(delivery) => finished.push((name.clone(), delivery)),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    finished.push((name.clone(), interrupted_delivery(&turn.prepared)));
                }
            }
        }
        let mut outcomes = Vec::with_capacity(finished.len());
        for (name, delivery) in finished {
            let Some(turn) = self.in_flight.remove(&name) else {
                continue;
            };
            reconcile_board_replies(store, divining, &name, &turn.prepared.batch_id, turn.prepared.fired_at, now_secs)?;
            let outcome = self.router.settle_prepared(
                store,
                &turn.spec,
                &turn.prepared,
                &delivery,
                runtime_state,
                SettleTiming { now_secs, default_cooldown_end: config.default_cooldown_end(now_secs) },
            )?;
            outcomes.push((name, outcome));
        }
        Ok(outcomes)
    }

    fn evaluate_and_spawn(&mut self, eval: EvalContext<'_>) -> Result<Option<RouteOutcome>> {
        let EvalContext { config, agent_cfg, spec, store, runtime_state, current_hour, now_secs } = eval;
        let selection = select_persistent_candidate(config, &spec.name, current_hour, runtime_state, now_secs)?;
        let (availability, chosen) = match selection {
            CandidateSelection::Ready(candidate) => ((SlotAvailability::Open, CooldownState::Ready), Some(candidate)),
            CandidateSelection::Blocked(avail) => (avail, None),
        };
        let manual = self.manual_wakes.peek(&spec.name)?;
        let chosen_harness = chosen.as_ref().map(|c| c.harness.as_str());
        match self.router.prepare_agent(store, spec, availability, chosen_harness, manual.as_ref(), now_secs)? {
            PrepareOutcome::Slept { next_check_at } => {
                if manual.is_some() {
                    self.manual_wakes.remove(&spec.name)?;
                }
                Ok(Some(RouteOutcome::Slept { next_check_at }))
            }
            PrepareOutcome::Held { reason, retry_at } => {
                // Keep manual wake requests queued while held so they fire once the hold clears.
                Ok(Some(RouteOutcome::Held { reason, retry_at }))
            }
            PrepareOutcome::Ready(prepared) => {
                if manual.is_some() {
                    self.manual_wakes.remove(&spec.name)?;
                }
                let Some(candidate) = chosen else {
                    let delivery =
                        error_delivery(&prepared, format!("no [[role_slots]] candidate available for `{}`", spec.name));
                    let settled = self.router.settle_prepared(
                        store,
                        spec,
                        &prepared,
                        &delivery,
                        runtime_state,
                        SettleTiming { now_secs, default_cooldown_end: config.default_cooldown_end(now_secs) },
                    )?;
                    return Ok(Some(settled));
                };
                match build_worker_spawn_config(
                    config,
                    agent_cfg,
                    spec,
                    &candidate,
                    prepared.resumed_session_id.as_deref(),
                    &self.sandbox_host,
                    &self.machine_env,
                ) {
                    Ok(spawn) => {
                        let strata_entry =
                            strata_model_for(&config.strata, &candidate.harness, &candidate.model).cloned();
                        let (tx, rx) = mpsc::channel();
                        let pool = Arc::clone(&self.pool_handle.pool);
                        let strata_server = self.strata_server.clone();
                        let shutdown = self.shutdown.clone();
                        let envelope = prepared.envelope.clone();
                        let harness_name = candidate.harness.clone();
                        let model_name = candidate.model.clone();
                        let fallback_delivery = interrupted_delivery(&prepared);

                        let task_input = BackgroundTurnTask {
                            pool,
                            strata_server,
                            strata_entry,
                            spawn,
                            envelope,
                            harness_name,
                            model_name,
                            fallback: fallback_delivery,
                            now_secs,
                        };

                        drop(self.pool_handle.runtime.spawn(async move {
                            let delivery = execute_background_turn(task_input).await;
                            drop(tx.send(delivery));
                            shutdown.wake();
                        }));

                        self.in_flight
                            .insert(spec.name.clone(), InFlightTurn { spec: spec.clone(), prepared: *prepared, rx });
                        Ok(None)
                    }
                    Err(err) => {
                        let delivery = error_delivery(&prepared, err.to_string());
                        let settled = self.router.settle_prepared(
                            store,
                            spec,
                            &prepared,
                            &delivery,
                            runtime_state,
                            SettleTiming { now_secs, default_cooldown_end: config.default_cooldown_end(now_secs) },
                        )?;
                        Ok(Some(settled))
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct EvalContext<'a> {
    config: &'a DaemonConfig,
    agent_cfg: &'a PersistentAgentConfig,
    spec: &'a PersistentAgentSpec,
    store: &'a SwarmStore,
    runtime_state: &'a dyn SwarmRuntimeState,
    current_hour: u8,
    now_secs: u64,
}

struct BackgroundTurnTask {
    pool: Arc<AsyncMutex<WarmWorkerPool>>,
    strata_server: StrataServer,
    strata_entry: Option<StrataModel>,
    spawn: WorkerSpawnConfig,
    envelope: String,
    harness_name: String,
    model_name: String,
    fallback: WakeTurnDelivery,
    now_secs: u64,
}

async fn execute_background_turn(task: BackgroundTurnTask) -> WakeTurnDelivery {
    let BackgroundTurnTask {
        pool,
        strata_server,
        strata_entry,
        spawn,
        envelope,
        harness_name,
        model_name,
        fallback,
        now_secs,
    } = task;
    if let Some(entry) = strata_entry {
        let ready = tokio::task::spawn_blocking(move || strata_server.ensure_ready(&entry)).await;
        match ready {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                return WakeTurnDelivery {
                    harness: Some(harness_name),
                    model: Some(model_name),
                    outcome: TurnOutcome::Error,
                    error_text: Some(err.to_string()),
                    ..fallback
                };
            }
            Err(err) => {
                return WakeTurnDelivery {
                    harness: Some(harness_name),
                    model: Some(model_name),
                    outcome: TurnOutcome::Error,
                    error_text: Some(format!("strata readiness task failed: {err}")),
                    ..fallback
                };
            }
        }
    }

    let checked_out = {
        let mut guard = pool.lock().await;
        guard.checkout_worker(&spawn)
    };
    let checked_out = match checked_out {
        Ok(worker) => worker,
        Err(err) => {
            return WakeTurnDelivery {
                harness: Some(harness_name),
                model: Some(model_name),
                outcome: TurnOutcome::Error,
                error_text: Some(err.to_string()),
                ..fallback
            };
        }
    };

    let completed = checked_out.run_turn(&spawn, &envelope, now_secs).await;
    let turn_result = {
        let mut guard = pool.lock().await;
        guard.checkin_worker(&spawn.agent_name, completed).await
    };

    match turn_result {
        Ok(turn) => WakeTurnDelivery {
            session_id: turn.session_id,
            terminal_address: None,
            harness: Some(harness_name),
            model: Some(model_name),
            usage: turn.usage,
            context_tokens: turn.context_tokens,
            cost_microusd: turn.cost_microusd,
            outcome: turn.outcome,
            error_text: turn.error_text,
            rate_limit_resets_at: turn.rate_limit_resets_at,
            handoff_captured: turn.handoff_captured,
        },
        Err(err) => WakeTurnDelivery {
            harness: Some(harness_name),
            model: Some(model_name),
            outcome: TurnOutcome::Error,
            error_text: Some(err.to_string()),
            ..fallback
        },
    }
}

fn interrupted_delivery(prepared: &PreparedWake) -> WakeTurnDelivery {
    error_delivery(prepared, "background worker task exited before reporting a result".to_owned())
}

fn error_delivery(prepared: &PreparedWake, error_text: String) -> WakeTurnDelivery {
    WakeTurnDelivery {
        session_id: prepared.agent.active_session_id.clone(),
        terminal_address: prepared.agent.terminal_address.clone(),
        harness: prepared.agent.session_harness.clone(),
        model: prepared.agent.session_model.clone(),
        usage: TurnUsage::default(),
        context_tokens: prepared.agent.last_context_tokens,
        cost_microusd: 0,
        outcome: TurnOutcome::Error,
        error_text: Some(error_text),
        rate_limit_resets_at: None,
        handoff_captured: None,
    }
}

enum CandidateSelection {
    Ready(PersistentModelCandidate),
    Blocked((SlotAvailability, CooldownState)),
}

/// Selects the first non-cooling launch candidate for `agent_name` at `current_hour`, ensuring
/// availability checks and actual launches always pick the exact same fallback candidate.
fn select_persistent_candidate(
    config: &DaemonConfig,
    agent_name: &str,
    current_hour: u8,
    runtime_state: &dyn SwarmRuntimeState,
    now_secs: u64,
) -> Result<CandidateSelection> {
    let candidates = config.persistent_candidates(agent_name, current_hour);
    if candidates.is_empty() {
        return Ok(CandidateSelection::Blocked((
            SlotAvailability::Full { retry_at: now_secs.saturating_add(300) },
            CooldownState::Ready,
        )));
    }
    let mut first_cooling = None;
    for candidate in candidates {
        if runtime_state.is_harness_in_cooldown(&candidate.harness, now_secs)? {
            first_cooling.get_or_insert(CooldownState::HarnessCooling { until: config.default_cooldown_end(now_secs) });
            continue;
        }
        if runtime_state.is_model_in_cooldown(&candidate.harness, &candidate.model, now_secs)? {
            first_cooling.get_or_insert(CooldownState::ModelCooling { until: config.default_cooldown_end(now_secs) });
            continue;
        }
        return Ok(CandidateSelection::Ready(candidate));
    }
    Ok(CandidateSelection::Blocked((SlotAvailability::Open, first_cooling.unwrap_or(CooldownState::Ready))))
}

fn build_worker_spawn_config(
    config: &DaemonConfig,
    agent_cfg: &PersistentAgentConfig,
    spec: &PersistentAgentSpec,
    candidate: &PersistentModelCandidate,
    active_session_id: Option<&str>,
    sandbox_host: &SandboxHost,
    machine_env: &Machine,
) -> Result<WorkerSpawnConfig> {
    let harness = HarnessKind::named(&candidate.harness)
        .ok_or_else(|| Error::Config(format!("unsupported harness `{}`", candidate.harness)))?;
    let cwd = persistent_cwd(sandbox_host, &spec.name, spec.sandbox)?;
    let system_prompt = agent_cfg
        .prompt_file
        .as_ref()
        .map(|path| fs::read_to_string(expand_tilde_path(path, &sandbox_host.home)))
        .transpose()?;
    let read_only_paths: Vec<PathBuf> =
        agent_cfg.read_only_paths.iter().map(|path| expand_tilde_path(path, &sandbox_host.home)).collect();
    let agent_env = AgentEnvironment::for_persistent(&spec.name, &config.agents);
    let env_spec = to_environment_spec(&agent_env.to_environment_bundle());
    let confinement = match (spec.sandbox, spec.network) {
        (SandboxProfile::ReadOnly, NetworkPolicy::None) => StdioConfinement::ReadOnlyOffline,
        (SandboxProfile::ReadOnly, NetworkPolicy::Host) => StdioConfinement::ReadOnly,
        (_, NetworkPolicy::None) => StdioConfinement::Offline,
        (_, NetworkPolicy::Host) => StdioConfinement::Standard,
    };
    let session_dir = (spec.sandbox == SandboxProfile::AgentWorkspace)
        .then(|| sandbox_host.state_dir.join("agents").join(&spec.name).join("sessions"));
    if let Some(dir) = &session_dir {
        fs::create_dir_all(dir)?;
    }
    let stdio_spec = StdioLaunchSpec {
        harness,
        model: candidate.model.clone(),
        effort: candidate.effort.clone(),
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
    let harness_argv = build_stdio_command(&stdio_spec, &identity, machine_env)?;
    let board_socket = agent_socket_path(&spec.name)?;
    // Always bind the agent's own attenuated swarm socket (even when grants are empty) so it can
    // close its own mailbox items and an unsandboxed agent never falls back to the operator's socket.
    let swarm_socket = agent_swarm_socket_path(&spec.name)?;
    let room = PersistentRoom {
        agent_name: &spec.name,
        profile: spec.sandbox,
        network: spec.network,
        cwd: &cwd,
        overlay_source: None,
        read_only_paths: &read_only_paths,
        board_socket: Some(&board_socket),
        swarm_socket: Some(&swarm_socket),
        env_allowlist: BTreeMap::new(),
        limits: ResourceLimits {
            memory_max: agent_cfg.memory_max.clone(),
            tasks_max: agent_cfg.tasks_max,
            cpu_quota: agent_cfg.cpu_quota.clone(),
        },
    };
    let mut argv = Sandbox::new(sandbox_host.clone()).wrap_persistent(&room)?;
    argv.extend(harness_argv);

    let mut env = BTreeMap::new();
    if spec.sandbox == SandboxProfile::Unsandboxed {
        env.insert(egregore_contracts::xdg::BOARD_SOCKET_ENV.to_owned(), board_socket.display().to_string());
        env.insert(egregore_contracts::xdg::SWARM_SOCKET_ENV.to_owned(), swarm_socket.display().to_string());
    }
    Ok(WorkerSpawnConfig {
        agent_name: spec.name.clone(),
        harness,
        model: candidate.model.clone(),
        argv,
        cwd,
        env,
        idle_ttl_secs: spec.idle_ttl_secs,
        max_turn_secs: spec.budget.max_turn_secs,
        handoff_max_tokens: spec.handoff_max_tokens,
    })
}

/// Closes in-flight `divining` mailbox items as `Answered` when the agent posted a reply on the
/// corresponding thread during the batch, recording both the action ledger entry and pacing input.
pub(crate) fn reconcile_board_replies(
    store: &SwarmStore,
    divining: &DiviningSpecStore,
    agent_name: &str,
    batch_id: &str,
    batch_fired_at: u64,
    now_secs: u64,
) -> Result<usize> {
    let items = store.list_items_for_batch(batch_id)?;
    let mut closed = 0_usize;
    for item in items {
        if item.status != MailboxStatus::InFlight || item.source != "divining" {
            continue;
        }
        let Some(thread_raw) = item.thread_id.as_deref() else {
            continue;
        };
        let Ok(thread_id) = ThreadId::parse(thread_raw) else {
            continue;
        };
        let replied = divining.with_store(|board| {
            Ok(board.get_thread(&thread_id)?.is_some_and(|detail| {
                detail.messages.iter().any(|msg| msg.author_id == agent_name && msg.created_at >= batch_fired_at)
            }))
        })?;
        if replied {
            drop(store.close_item(agent_name, &item.id, ItemClosure::Answered, "replied on board", now_secs)?);
            closed = closed.saturating_add(1);
        }
    }
    Ok(closed)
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

/// Converts new factory state changes (`PR #N merged`, `PR #N closed`, `PR #N opened`, `run ended`)
/// matching each persistent agent's `[persistent_agents.<name>.watch_factory]` subscription into
/// deduplicated `agent_mailbox` items.
pub(crate) fn ingest_factory_events(
    store: &SwarmStore,
    ledger: &SqliteLedger,
    config: &DaemonConfig,
    now_secs: u64,
) -> Result<usize> {
    let mut queued = 0_usize;
    for agent in &config.persistent_agents {
        let Some(watch) = &agent.watch_factory else {
            continue;
        };
        let reader = format!("persistent:{}", agent.name);
        let changes = ledger.take_new_changes_from_tail(&reader)?;
        for change in changes {
            let Some(item) = mailbox_item_from_factory_change(&agent.name, watch, &change, now_secs) else {
                continue;
            };
            if matches!(store.enqueue_item(&item)?, egregore_swarm_store::EnqueueResult::Queued { .. }) {
                queued = queued.saturating_add(1);
            }
        }
    }
    Ok(queued)
}

fn mailbox_item_from_factory_change(
    agent_name: &str,
    watch: &FactoryWatchConfig,
    change: &Change,
    now_secs: u64,
) -> Option<NewMailboxItem> {
    let event_kind = classify_factory_change(change)?;
    if !watch.events.contains(&event_kind) {
        return None;
    }
    let entry = &change.entry;
    let repo_str = entry.repo.as_ref().map(ToString::to_string);
    if !watch.repos.is_empty() && !repo_str.as_deref().is_some_and(|r| watch.repos.iter().any(|w| w == r)) {
        return None;
    }
    let label = match event_kind {
        FactoryWatchEventConfig::PrMerged => "pr_merged",
        FactoryWatchEventConfig::PrClosed => "pr_closed",
        FactoryWatchEventConfig::PrOpened => "pr_opened",
        FactoryWatchEventConfig::RunEnded => "run_ended",
    };
    let priority = match watch.priority {
        FactoryWatchPriorityConfig::Waking => MailboxPriority::Waking,
        FactoryWatchPriorityConfig::Passive => MailboxPriority::Passive,
    };
    let repo_display = repo_str.as_deref().unwrap_or("factory");
    let title = format!("Factory {label}: {repo_display} {}", entry.subject);
    let mut body = format!(
        "event: {label}\nrepo: {repo_display}\nsubject: {}\nfield: {}\nold: {}\nnew: {}",
        entry.subject,
        entry.field,
        entry.old.as_deref().unwrap_or("none"),
        entry.new.as_deref().unwrap_or("none"),
    );
    if let Some(reason) = &entry.reason {
        body.push_str(&format!("\nreason: {reason}"));
    }
    Some(NewMailboxItem {
        agent_name: agent_name.to_owned(),
        source: "factory".to_owned(),
        dedupe_key: format!("change-{}", change.id),
        priority,
        peer_id: Some("factory".to_owned()),
        peer_role: Some(PeerRole::System),
        thread_id: Some(format!("{repo_display}:{}", entry.subject)),
        reply_channel: None,
        title,
        body,
        payload_json: "{}".to_owned(),
        arrived_at: now_secs,
        next_eligible_at: now_secs,
    })
}

fn classify_factory_change(change: &Change) -> Option<FactoryWatchEventConfig> {
    let entry = &change.entry;
    if entry.field == "state"
        && entry
            .subject
            .strip_prefix("PR ")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    {
        return match (entry.old.as_deref(), entry.new.as_deref()) {
            (_, Some("merged")) => Some(FactoryWatchEventConfig::PrMerged),
            (_, Some("closed")) => Some(FactoryWatchEventConfig::PrClosed),
            (None, Some("open")) => Some(FactoryWatchEventConfig::PrOpened),
            _ => None,
        };
    }
    if entry.field == "outcome" {
        return Some(FactoryWatchEventConfig::RunEnded);
    }
    None
}

/// Expands a leading `~/` against `home`, leaving absolute and other paths unchanged.
pub(crate) fn expand_tilde_path(path: &std::path::Path, home: &std::path::Path) -> PathBuf {
    if let Some(rest) = path.to_str().and_then(|s| s.strip_prefix("~/")) { home.join(rest) } else { path.to_path_buf() }
}

/// Returns the working directory for persistent agent `name` under `host.state_dir`, creating it if absent.
pub(crate) fn persistent_cwd(host: &SandboxHost, name: &str, sandbox: SandboxProfile) -> Result<PathBuf> {
    let dir = match sandbox {
        SandboxProfile::AgentWorkspace => host.state_dir.join("agents").join(name).join("workspace"),
        SandboxProfile::ReadOnly | SandboxProfile::Unsandboxed | SandboxProfile::Worktree => {
            host.state_dir.join("agents").join(name)
        }
    };
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use egregore_contracts::SwarmRuntimeState as _;
    use egregore_contracts::ids::BoardId;
    use egregore_divining_domain::{AuthorRole, NewReply, NewThread, Urgency};
    use egregore_factory_ledger::SqliteLedger;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::ports::{
        ClosedObservation, PullRequestEnding, PullRequestObservation, RepoId, StateStore as _,
    };
    use egregore_swarm_core::{AgentLifecycle, InMemorySwarmState, MailboxPriority, MailboxStatus, TriggerKind};
    use egregore_swarm_store::{NewWakeBatch, SwarmStore};

    use super::{
        CandidateSelection, ingest_board_events, ingest_factory_events, reconcile_board_replies,
        select_persistent_candidate,
    };
    use crate::divining_adapter::DiviningSpecStore;

    #[test]
    fn ingest_board_events_enqueues_new_replies_and_reconciles_when_agent_replies() {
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
        let item = swarm_store.list_pending_items("herald").expect("pending").pop().expect("item");
        let batch = swarm_store
            .start_batch(&NewWakeBatch {
                agent_name: "herald".to_owned(),
                trigger_kind: TriggerKind::Mailbox,
                fired_at: 250,
                attempt: 1,
            })
            .expect("batch");
        let _claimed: usize =
            swarm_store.claim_items_for_batch(std::slice::from_ref(&item.id), &batch.batch_id).expect("claim");
        let before_reply =
            reconcile_board_replies(&swarm_store, &divining, "herald", &batch.batch_id, 250, 260).expect("before");
        drop(
            divining
                .with_store(|board| {
                    board.add_reply(&NewReply {
                        id: None,
                        thread_id: thread.summary.id.clone(),
                        parent_message_id: None,
                        author_id: "herald".to_owned(),
                        author_role: AuthorRole::Persistent,
                        body: "Acknowledged.".to_owned(),
                        created_at: 265,
                    })
                })
                .expect("agent reply"),
        );
        let after_reply =
            reconcile_board_replies(&swarm_store, &divining, "herald", &batch.batch_id, 250, 270).expect("after");
        let closed_item = swarm_store.get_mailbox_item(&item.id).expect("get").expect("item");

        // Assert
        assert_eq!(empty, 0);
        assert_eq!(first, 1);
        assert_eq!(second, 0);
        assert_eq!(before_reply, 0);
        assert_eq!(after_reply, 1);
        assert_eq!(closed_item.status, MailboxStatus::Answered);
    }

    #[test]
    fn select_persistent_candidate_falls_back_past_cooling_harness_to_ready_slot() {
        // Setup
        let cfg = DaemonConfig::parse(
            r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1

[harnesses.antigravity]
daytime_slots = 1
nighttime_slots = 1
default_effort = "high"

[persistent_agents.herald]

[[role_slots]]
role = "herald"
harness = "claude"
model = "opus"
daytime_slots = 1
nighttime_slots = 1

[[role_slots]]
role = "herald"
harness = "antigravity"
model = "gemini"
effort = "medium"
daytime_slots = 1
nighttime_slots = 1
"#,
        )
        .expect("cfg");
        let state = InMemorySwarmState::new();
        state.set_harness_cooldown("claude", 500).expect("cooldown");

        // Execute
        let selected = select_persistent_candidate(&cfg, "herald", 12, &state, 100).expect("select");

        // Assert
        match selected {
            CandidateSelection::Ready(cand) => {
                assert_eq!(cand.harness, "antigravity");
                assert_eq!(cand.model, "gemini");
                assert_eq!(cand.effort, "medium");
            }
            CandidateSelection::Blocked(_) => panic!("expected fallback candidate to be selected"),
        }
    }

    #[test]
    fn ingest_factory_events_anchors_at_tail_and_filters_by_repo_and_event_kind() {
        // Setup
        let cfg = DaemonConfig::parse(
            r#"
[persistent_agents.stitch]
[persistent_agents.stitch.watch_factory]
repos = ["owner/app"]
events = ["pr_merged", "pr_closed"]
priority = "waking"
"#,
        )
        .expect("cfg");
        let swarm_store = SwarmStore::open_in_memory().expect("swarm store");
        drop(swarm_store.ensure_agent("stitch", AgentLifecycle::OnDemand, 100).expect("ensure"));
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let app = RepoId::parse("owner/app").expect("app");
        let other = RepoId::parse("owner/other").expect("other");

        // Record historical PR open+merge before the watcher ever runs.
        drop(
            ledger
                .observe_pull_requests(
                    &app,
                    &[PullRequestObservation {
                        number: 1,
                        issue: Some(10),
                        head_sha: "aaa".to_owned(),
                        ci: "passed".to_owned(),
                        ci_run: None,
                        review: None,
                    }],
                    &[],
                    100,
                )
                .expect("historical open"),
        );
        drop(
            ledger
                .observe_pull_requests(
                    &app,
                    &[],
                    &[ClosedObservation { number: 1, ending: PullRequestEnding::Merged }],
                    110,
                )
                .expect("historical merge"),
        );

        // Execute: first call anchors at tail and replays nothing.
        let initial = ingest_factory_events(&swarm_store, &ledger, &cfg, 120).expect("initial");

        // Now open PR 2 in owner/app (unsubscribed event) and PR 3 in owner/other (unsubscribed repo), then merge both.
        drop(
            ledger
                .observe_pull_requests(
                    &app,
                    &[PullRequestObservation {
                        number: 2,
                        issue: Some(20),
                        head_sha: "bbb".to_owned(),
                        ci: "passed".to_owned(),
                        ci_run: None,
                        review: None,
                    }],
                    &[],
                    200,
                )
                .expect("open 2"),
        );
        drop(
            ledger
                .observe_pull_requests(
                    &other,
                    &[PullRequestObservation {
                        number: 3,
                        issue: Some(30),
                        head_sha: "ccc".to_owned(),
                        ci: "passed".to_owned(),
                        ci_run: None,
                        review: None,
                    }],
                    &[],
                    205,
                )
                .expect("open 3"),
        );
        drop(
            ledger
                .observe_pull_requests(
                    &app,
                    &[],
                    &[ClosedObservation { number: 2, ending: PullRequestEnding::Merged }],
                    210,
                )
                .expect("merge 2"),
        );
        drop(
            ledger
                .observe_pull_requests(
                    &other,
                    &[],
                    &[ClosedObservation { number: 3, ending: PullRequestEnding::Merged }],
                    215,
                )
                .expect("merge 3"),
        );

        let after_merge = ingest_factory_events(&swarm_store, &ledger, &cfg, 220).expect("after merge");
        let after_noop = ingest_factory_events(&swarm_store, &ledger, &cfg, 230).expect("after noop");
        let pending = swarm_store.list_pending_items("stitch").expect("pending");

        // Assert
        assert_eq!(initial, 0, "first ingest anchors at tail without replaying history");
        assert_eq!(after_merge, 1, "only owner/app pr_merged matches subscription");
        assert_eq!(after_noop, 0);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].source, "factory");
        assert_eq!(pending[0].priority, MailboxPriority::Waking);
        assert!(pending[0].title.contains("pr_merged: owner/app PR 2"), "{}", pending[0].title);
        assert!(pending[0].body.contains("new: merged"), "{}", pending[0].body);
    }
}
