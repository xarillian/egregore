//! Daemon-side runtime runner for configured archons: ingests `divining` replies
//! and verdicts into `archon_mailbox`, routes wakes through [`WakeRouter`], reconciles board replies
//! against in-flight mailbox items, and runs `on_demand` workers asynchronously via [`WarmWorkerPool`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use egregore_contracts::ids::{Cursor, ThreadId};
use egregore_contracts::{
    Error, HARNESS_LABEL, MODEL_LABEL, Result, SwarmRuntimeState, TerminalActivity, TerminalInfo,
};
use egregore_divining_domain::{AuthorRole, ThreadEvent, ThreadEventBody, mentions};
use egregore_divining_store::DiviningStore;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::environment::AgentEnvironment;
use egregore_factory_rules::persistent::{
    ArchonConfig, FactoryWatchConfig, FactoryWatchEventConfig, FactoryWatchPriorityConfig,
};
use egregore_factory_rules::ports::{
    ArchonActivity, ArchonWorktree, Change, LedgerStore as _, Letter, StateStore as _, UsageLimitObservation,
};
use egregore_factory_rules::roles::ArchonModelCandidate;
use egregore_factory_rules::strata::{StrataModel, strata_model_for};
use egregore_factory_workflows::time::regina_hour;
use egregore_harness_adapters::stdio::build_stdio_command;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::environment::Compaction;
use egregore_harness_core::stdio::{StdioConfinement, StdioLaunchSpec, TurnOutcome, TurnUsage};
use egregore_harness_env::environment::Machine;
use egregore_swarm_core::launch::to_environment_spec;
use egregore_swarm_core::{
    ArchonSpec, ArchonState, CooldownState, InMemorySwarmState, ItemClosure, MailboxPriority, MailboxStatus,
    ManualWakeRequest, NetworkPolicy, PeerRole, SlotAvailability, TriggerKind, WakeSource,
};
use egregore_swarm_daemon::{
    PrepareOutcome, PreparedWake, RouteOutcome, SettleTiming, WakeRouter, WakeTurnDelivery, sync_archon_registry,
};
use egregore_swarm_runtime::agent_limits::{ArchonLimits, agent_limits_context};
use egregore_swarm_runtime::agent_slice::Shares;
use egregore_swarm_runtime::sandbox::SandboxHost;
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_runtime::strata::StrataServer;
use egregore_swarm_runtime::worker_pool::{WarmWorkerPool, WorkerSpawnConfig};
use egregore_swarm_server::{CompleteAttachHook, NextWakeHook, PrepareAttachHook, WakeTriggerHook};
use egregore_swarm_store::{NewMailboxItem, SwarmStore};
use jiff::tz::TimeZone;
use tokio::runtime::Handle as RuntimeHandle;
use tokio::sync::{Mutex as AsyncMutex, oneshot};

use crate::archon_mailbox::close_pull_request_items;
use crate::archon_room::{ArchonLaunch, archon_launch};
use crate::divining_adapter::DiviningSpecStore;
use crate::wiring::agent_identity;

/// Pending manual wake requests queued via `PersistentAgentControl::triggerWake`.
#[derive(Clone, Default)]
pub(crate) struct ManualWakeQueue {
    pending: Arc<Mutex<BTreeMap<String, (String, WakeSource)>>>,
}

impl ManualWakeQueue {
    /// Returns a [`WakeTriggerHook`] that enqueues manual wakes and wakes the daemon loop immediately.
    pub(crate) fn hook(&self, shutdown: ShutdownSignal) -> WakeTriggerHook {
        let pending = Arc::clone(&self.pending);
        Arc::new(move |agent: &str, reason: &str, source: WakeSource| {
            let mut map = pending.lock().map_err(|err| Error::Ipc(format!("manual wake queue poisoned: {err}")))?;
            // Never let a wake from another agent overwrite a pending exempt (operator) wake.
            if source == WakeSource::OtherAgent
                && map.get(agent).is_some_and(|(_, existing)| *existing == WakeSource::Exempt)
            {
                return Ok(());
            }
            map.insert(agent.to_owned(), (reason.to_owned(), source));
            shutdown.wake();
            Ok(())
        })
    }

    fn peek(&self, agent: &str) -> Result<Option<ManualWakeRequest>> {
        let map = self.pending.lock().map_err(|err| Error::Ipc(format!("manual wake queue poisoned: {err}")))?;
        Ok(map.get(agent).map(|(reason, source)| ManualWakeRequest { reason: reason.clone(), source: *source }))
    }

    fn remove(&self, agent: &str) -> Result<()> {
        let mut map = self.pending.lock().map_err(|err| Error::Ipc(format!("manual wake queue poisoned: {err}")))?;
        drop(map.remove(agent));
        Ok(())
    }
}

/// When each archon wakes next, as the runner last evaluated it, for `ArchonControl::archonActivity`.
#[derive(Clone, Default)]
pub(crate) struct NextWakes {
    at: Arc<Mutex<BTreeMap<String, u64>>>,
}

impl NextWakes {
    pub(crate) fn hook(&self) -> NextWakeHook {
        let next = self.clone();
        Arc::new(move |archon| Ok(next.lock()?.get(archon).copied()))
    }

    /// Keeps the time at which `outcome` lets `archon` wake, or forgets the last one when `outcome` has none.
    fn record(&self, archon: &str, outcome: Option<&RouteOutcome>) -> Result<()> {
        let at = match outcome {
            Some(RouteOutcome::Slept { next_check_at }) => *next_check_at,
            Some(RouteOutcome::Held { reason, retry_at }) => reason.ends_with_a_wake().then_some(*retry_at),
            Some(RouteOutcome::Dispatched { .. }) | None => None,
        };
        let mut next = self.lock()?;
        match at {
            Some(at) => next.insert(archon.to_owned(), at),
            None => next.remove(archon),
        };
        drop(next);
        Ok(())
    }

    fn lock(&self) -> Result<MutexGuard<'_, BTreeMap<String, u64>>> {
        self.at.lock().map_err(|err| Error::Ipc(format!("next wakes poisoned: {err}")))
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

    /// Returns whether `archon` is in a turn or attached, so that its process must keep running.
    pub(crate) fn is_occupied(&self, archon: &str) -> bool {
        self.runtime.block_on(async { self.pool.lock().await.is_occupied(archon) })
    }

    /// Stops the warm process of `archon` unless it is occupied.
    ///
    /// # Errors
    ///
    /// Returns an error if updating the archon's state in `store` fails.
    pub(crate) fn hibernate(&self, store: &SwarmStore, archon: &str, now_secs: u64) -> Result<ArchonActivity> {
        // Hold the pool from the check to the stop, so no turn or attach starts in between.
        let left = self.runtime.block_on(async {
            let mut pool = self.pool.lock().await;
            if pool.is_occupied(archon) {
                return ArchonActivity::Occupied;
            }
            let _session: Option<String> = pool.hibernate(archon).await;
            ArchonActivity::Resting
        });
        if left == ArchonActivity::Resting {
            reset_matching_agent_state(store, &[archon.to_owned()], ArchonState::WarmIdle, now_secs)?;
        }
        Ok(left)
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
    spec: ArchonSpec,
    prepared: PreparedWake,
    rx: mpsc::Receiver<WakeTurnDelivery>,
}

/// Supervises all configured archons alongside the factory controller without
/// blocking the daemon loop while turns execute.
pub(crate) struct PersistentRunner {
    router: WakeRouter,
    pool_handle: PersistentPoolHandle,
    config_path: Option<PathBuf>,
    sandbox_host: SandboxHost,
    machine_env: Machine,
    manual_wakes: ManualWakeQueue,
    next_wakes: NextWakes,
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
        config_path: Option<PathBuf>,
        sandbox_host: SandboxHost,
        manual_wakes: ManualWakeQueue,
        strata_server: StrataServer,
        shutdown: ShutdownSignal,
    ) -> Result<Self> {
        let machine_env = Machine::from_env()?;
        let tz = TimeZone::system();
        Ok(Self {
            router: WakeRouter::new(tz.clone()),
            pool_handle,
            config_path,
            sandbox_host,
            machine_env,
            manual_wakes,
            next_wakes: NextWakes::default(),
            strata_server,
            shutdown,
            in_flight: BTreeMap::new(),
            tz,
        })
    }

    /// Keeps `next_wakes` current in every pass.
    pub(crate) fn with_next_wakes(mut self, next_wakes: NextWakes) -> Self {
        self.next_wakes = next_wakes;
        self
    }

    /// Runs one non-blocking supervision pass across every configured archon:
    /// settles the turns in progress, ingests board and factory events, and spawns newly eligible turns onto
    /// background tasks. While polling is paused or stopped, it only settles, so no archon wakes.
    ///
    /// # Errors
    ///
    /// Returns an error if shared SQLite persistence or board ingestion fails.
    pub(crate) fn tick(&mut self, services: ArchonServices<'_>, now_secs: u64) -> Result<Vec<(String, RouteOutcome)>> {
        let ArchonServices { config, store, divining, ledger, runtime_state, log: _ } = services;
        let mut outcomes = self.settle_turns(services, now_secs)?;
        if ledger.daemon_polling_state()?.stands_by() {
            return Ok(outcomes);
        }
        let _expired: usize = self.router.expire_stale(store, now_secs)?;

        // Sync before the check for archons, so the last one to leave the config is retired too.
        let specs = sync_archon_registry(store, config, now_secs, &self.tz)?;
        if config.archons.is_empty() {
            return Ok(outcomes);
        }
        ingest_board_events(store, divining, config)?;
        let _factory_queued: usize = ingest_factory_events(store, ledger, config, now_secs)?;

        let current_hour = regina_hour(now_secs);
        for (cfg, spec) in config.archons.iter().zip(&specs) {
            if self.in_flight.contains_key(&spec.name) {
                continue;
            }
            let eval =
                EvalContext { config, agent_cfg: cfg, spec, store, ledger, runtime_state, current_hour, now_secs };
            let evaluated = self.evaluate_and_spawn(eval);
            self.next_wakes.record(&spec.name, evaluated.as_ref().ok().and_then(Option::as_ref))?;
            match evaluated {
                Ok(Some(outcome)) => outcomes.push((spec.name.clone(), outcome)),
                Ok(None) => {}
                Err(err) => {
                    outcomes.push((
                        spec.name.clone(),
                        RouteOutcome::Dispatched {
                            batch_id: String::new(),
                            trigger: TriggerKind::Mailbox,
                            outcome: egregore_swarm_core::BatchOutcome::Failed,
                            error_text: Some(err.to_string()),
                        },
                    ));
                }
            }
        }
        Ok(outcomes)
    }

    /// Reaps dead attaches and completed turns, and stops idle workers and the workers of archons that left the config.
    /// It wakes no archon.
    ///
    /// Logs a turn that cannot be settled and leaves it out of the outcomes.
    ///
    /// # Errors
    ///
    /// Returns an error if updating an archon's state fails.
    pub(crate) fn settle_turns(
        &mut self,
        services: ArchonServices<'_>,
        now_secs: u64,
    ) -> Result<Vec<(String, RouteOutcome)>> {
        self.reap_dead_attaches(services.store, now_secs)?;
        let outcomes = self.reap_completed_turns(services, now_secs);
        self.hibernate_idle_workers(services.store, now_secs)?;
        self.stop_unconfigured_workers(services, now_secs)?;
        Ok(outcomes)
    }

    /// Waits for all currently in-flight background turns to complete and settles them (used by
    /// `egregore daemon run --once`).
    ///
    /// # Errors
    ///
    /// Returns the first error from settling a turn, after it has settled every other turn and logged each failure.
    pub(crate) fn drain_in_flight(
        &mut self,
        services: ArchonServices<'_>,
        now_fn: impl Fn() -> u64,
    ) -> Result<Vec<(String, RouteOutcome)>> {
        let pending = std::mem::take(&mut self.in_flight);
        let mut settled = Vec::with_capacity(pending.len());
        for (name, turn) in pending {
            let now_secs = now_fn();
            let delivery = turn.rx.recv().unwrap_or_else(|_| interrupted_delivery(&turn.prepared));
            let outcome = self.settle_or_log_failure(services, &name, &turn, &delivery, now_secs);
            settled.push(outcome.map(|outcome| (name, outcome)));
        }
        settled.into_iter().collect()
    }

    /// Cleanly hibernates every warm `on_demand` worker on daemon exit.
    pub(crate) fn shutdown(&mut self) {
        self.pool_handle.shutdown();
    }

    fn reap_dead_attaches(&self, store: &SwarmStore, now_secs: u64) -> Result<()> {
        let reaped =
            self.pool_handle.runtime.block_on(async { self.pool_handle.pool.lock().await.reap_dead_attaches() });
        reset_matching_agent_state(store, &reaped, ArchonState::Attached, now_secs)
    }

    fn hibernate_idle_workers(&self, store: &SwarmStore, now_secs: u64) -> Result<()> {
        let hibernated = self
            .pool_handle
            .runtime
            .block_on(async { self.pool_handle.pool.lock().await.hibernate_idle(now_secs).await });
        reset_matching_agent_state(store, &hibernated, ArchonState::WarmIdle, now_secs)
    }

    /// Stops each warm worker whose archon left the config. One in a turn or attached stops on a later pass.
    fn stop_unconfigured_workers(&self, services: ArchonServices<'_>, now_secs: u64) -> Result<()> {
        let configured: BTreeSet<&str> = services.config.archons.iter().map(|archon| archon.name.as_str()).collect();
        let left = self
            .pool_handle
            .runtime
            .block_on(async { self.pool_handle.pool.lock().await.idle_workers_outside(&configured) });
        for archon in left {
            let _activity: ArchonActivity = self.pool_handle.hibernate(services.store, &archon, now_secs)?;
        }
        Ok(())
    }

    fn reap_completed_turns(&mut self, services: ArchonServices<'_>, now_secs: u64) -> Vec<(String, RouteOutcome)> {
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
            if let Ok(outcome) = self.settle_or_log_failure(services, &name, &turn, &delivery, now_secs) {
                outcomes.push((name, outcome));
            }
        }
        outcomes
    }

    fn settle_or_log_failure(
        &mut self,
        services: ArchonServices<'_>,
        name: &str,
        turn: &InFlightTurn,
        delivery: &WakeTurnDelivery,
        now_secs: u64,
    ) -> Result<RouteOutcome> {
        self.settle_completed_turn(services, name, turn, delivery, now_secs)
            .inspect_err(|err| services.log_failure(&format!("settle a turn of archon `{name}`"), err))
    }

    fn settle_completed_turn(
        &mut self,
        services: ArchonServices<'_>,
        name: &str,
        turn: &InFlightTurn,
        delivery: &WakeTurnDelivery,
        now_secs: u64,
    ) -> Result<RouteOutcome> {
        if let Some(harness) = &delivery.harness {
            services.runtime_state.update_allowance(harness, delivery.allowance.clone())?;
        }
        reconcile_board_replies(
            services.store,
            services.divining,
            name,
            &turn.prepared.batch_id,
            turn.prepared.fired_at,
            now_secs,
        )?;
        // A turn that failed keeps its items, which go back to the queue.
        if delivery.outcome == TurnOutcome::Success {
            close_pull_request_items(services.store, name, &turn.prepared.batch_id, now_secs)?;
        }
        let outcome = self.router.settle_prepared(
            services.store,
            &turn.spec,
            &turn.prepared,
            delivery,
            services.runtime_state,
            SettleTiming { now_secs, default_cooldown_end: services.config.default_cooldown_end(now_secs) },
        )?;
        if delivery.outcome == TurnOutcome::RateLimited
            && let Some(harness) = &delivery.harness
        {
            // An archon turn reaches the daemon log as plain text, which stores nothing, so record its limit here, once
            // the batch is settled. A failed write then strands no items, and the turn keeps its outcome.
            let limit = UsageLimitObservation { harness: harness.clone(), resets_at: delivery.rate_limit_resets_at };
            if let Err(err) = services.ledger.record_usage_limit(&limit, now_secs) {
                services.log_failure("record a usage limit", &err);
            }
        }
        Ok(outcome)
    }

    fn evaluate_and_spawn(&mut self, eval: EvalContext<'_>) -> Result<Option<RouteOutcome>> {
        let EvalContext { config, agent_cfg, spec, store, ledger, runtime_state, current_hour, now_secs } = eval;
        let selection = select_persistent_candidate(config, &spec.name, current_hour, runtime_state, now_secs)?;
        let (availability, chosen) = match selection {
            CandidateSelection::Ready(candidate) => ((SlotAvailability::Open, CooldownState::Ready), Some(candidate)),
            CandidateSelection::Blocked(avail) => (avail, None),
        };
        let manual = self.manual_wakes.peek(&spec.name)?;
        let prepared =
            match self.router.prepare_agent(store, spec, availability, chosen.as_ref(), manual.as_ref(), now_secs)? {
                PrepareOutcome::Slept { next_check_at } => {
                    if manual.is_some() {
                        self.manual_wakes.remove(&spec.name)?;
                    }
                    return Ok(Some(RouteOutcome::Slept { next_check_at }));
                }
                PrepareOutcome::Held { reason, retry_at } => {
                    // Keep manual wake requests queued while held so they fire once the hold clears.
                    return Ok(Some(RouteOutcome::Held { reason, retry_at }));
                }
                PrepareOutcome::Ready(prepared) => prepared,
            };

        if manual.is_some() && prepared.plan.trigger == TriggerKind::Manual {
            self.manual_wakes.remove(&spec.name)?;
        }
        let Some(candidate) = chosen else {
            let reason = format!("no [[role_slots]] candidate available for `{}`", spec.name);
            return self.settle_prepare_error(&eval, &prepared, reason).map(Some);
        };
        // Read the worktrees after the wake is claimed, since the daemon records each one before the alarm that wakes for it.
        let worktrees = match ledger.archon_worktrees() {
            Ok(worktrees) => worktrees,
            Err(err) => return self.settle_prepare_error(&eval, &prepared, err.to_string()).map(Some),
        };
        let spawn = match build_worker_spawn_config(
            WorkerSite {
                config,
                config_path: self.config_path.as_deref(),
                host: &self.sandbox_host,
                machine_env: &self.machine_env,
                worktrees: &worktrees,
            },
            agent_cfg,
            spec,
            &candidate,
            prepared.resumed_session_id.as_deref(),
        ) {
            Ok(spawn) => spawn,
            Err(err) => return self.settle_prepare_error(&eval, &prepared, err.to_string()).map(Some),
        };
        self.spawn_prepared_turn(config, spec, &candidate, spawn, *prepared, now_secs);
        Ok(None)
    }

    fn settle_prepare_error(
        &mut self,
        eval: &EvalContext<'_>,
        prepared: &PreparedWake,
        reason: String,
    ) -> Result<RouteOutcome> {
        let delivery = error_delivery(prepared, reason);
        self.router.settle_prepared(
            eval.store,
            eval.spec,
            prepared,
            &delivery,
            eval.runtime_state,
            SettleTiming {
                now_secs: eval.now_secs,
                default_cooldown_end: eval.config.default_cooldown_end(eval.now_secs),
            },
        )
    }

    fn spawn_prepared_turn(
        &mut self,
        config: &DaemonConfig,
        spec: &ArchonSpec,
        candidate: &ArchonModelCandidate,
        spawn: WorkerSpawnConfig,
        prepared: PreparedWake,
        now_secs: u64,
    ) {
        let strata_entry = strata_model_for(&config.strata, &candidate.harness, &candidate.model).cloned();
        let (tx, rx) = mpsc::channel();
        let shutdown = self.shutdown.clone();
        let task_input = BackgroundTurnTask {
            pool: Arc::clone(&self.pool_handle.pool),
            strata_server: self.strata_server.clone(),
            strata_entry,
            spawn,
            envelope: prepared.envelope.clone(),
            harness_name: candidate.harness.clone(),
            model_name: candidate.model.clone(),
            fallback: interrupted_delivery(&prepared),
            now_secs,
        };

        drop(self.pool_handle.runtime.spawn(async move {
            let delivery = execute_background_turn(task_input).await;
            drop(tx.send(delivery));
            shutdown.wake();
        }));

        self.in_flight.insert(spec.name.clone(), InFlightTurn { spec: spec.clone(), prepared, rx });
    }
}

fn reset_matching_agent_state(
    store: &SwarmStore,
    agent_names: &[String],
    expected_state: ArchonState,
    now_secs: u64,
) -> Result<()> {
    for agent_name in agent_names {
        if store.get_agent(agent_name)?.is_some_and(|row| row.state == expected_state) {
            store.set_agent_state(agent_name, ArchonState::Sleeping, None, now_secs)?;
        }
    }
    Ok(())
}

/// What supervising archons reads and writes.
#[derive(Clone, Copy)]
pub(crate) struct ArchonServices<'a> {
    pub(crate) config: &'a DaemonConfig,
    pub(crate) store: &'a SwarmStore,
    pub(crate) divining: &'a DiviningSpecStore,
    pub(crate) ledger: &'a SqliteLedger,
    pub(crate) runtime_state: &'a InMemorySwarmState,
    pub(crate) log: &'a dyn DaemonLog,
}

impl ArchonServices<'_> {
    fn log_failure(&self, call: &str, error: &Error) {
        // A log that cannot record has nowhere left to report to.
        drop(self.log.record(&DaemonEvent::CallFailed { repo: None, call, error }));
    }
}

#[derive(Clone, Copy)]
struct EvalContext<'a> {
    config: &'a DaemonConfig,
    agent_cfg: &'a ArchonConfig,
    spec: &'a ArchonSpec,
    store: &'a SwarmStore,
    runtime_state: &'a dyn SwarmRuntimeState,
    ledger: &'a SqliteLedger,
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
            Ok(Err(err)) => return failed_turn_delivery(harness_name, model_name, fallback, err.to_string()),
            Err(err) => {
                return failed_turn_delivery(
                    harness_name,
                    model_name,
                    fallback,
                    format!("strata readiness task failed: {err}"),
                );
            }
        }
    }

    let checked_out = {
        let mut guard = pool.lock().await;
        guard.checkout_worker(&spawn)
    };
    let checked_out = match checked_out {
        Ok(worker) => worker,
        Err(err) => return failed_turn_delivery(harness_name, model_name, fallback, err.to_string()),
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
            allowance: turn.allowance,
            handoff_captured: turn.handoff_captured,
        },
        Err(err) => failed_turn_delivery(harness_name, model_name, fallback, err.to_string()),
    }
}

fn failed_turn_delivery(
    harness_name: String,
    model_name: String,
    fallback: WakeTurnDelivery,
    error_text: String,
) -> WakeTurnDelivery {
    WakeTurnDelivery {
        harness: Some(harness_name),
        model: Some(model_name),
        outcome: TurnOutcome::Error,
        error_text: Some(error_text),
        ..fallback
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
        allowance: Vec::new(),
        handoff_captured: None,
    }
}

/// How long an archon that no candidate can wake waits before it asks again.
const BLOCKED_RETRY_SECS: u64 = 300;

enum CandidateSelection {
    Ready(ArchonModelCandidate),
    Blocked((SlotAvailability, CooldownState)),
}

/// Selects the first non-cooling launch candidate for `agent_name` at `current_hour`, ensuring
/// availability checks and actual launches always pick the exact same fallback candidate. No candidate is available
/// while agents are at their shared memory limit.
fn select_persistent_candidate(
    config: &DaemonConfig,
    agent_name: &str,
    current_hour: u8,
    runtime_state: &dyn SwarmRuntimeState,
    now_secs: u64,
) -> Result<CandidateSelection> {
    if let Some(since) = runtime_state.memory_limit_since()? {
        // Count from the start of the limit, so that every check in one interval names the same time. The router counts
        // a refused wake again whenever the time changes.
        let elapsed = now_secs.saturating_sub(since);
        let retry_at = now_secs.saturating_add(BLOCKED_RETRY_SECS - elapsed % BLOCKED_RETRY_SECS);
        return Ok(CandidateSelection::Blocked((SlotAvailability::AtMemoryLimit { retry_at }, CooldownState::Ready)));
    }
    let retry_at = now_secs.saturating_add(BLOCKED_RETRY_SECS);
    let candidates = config.archon_candidates(agent_name, current_hour);
    if candidates.is_empty() {
        return Ok(CandidateSelection::Blocked((SlotAvailability::Full { retry_at }, CooldownState::Ready)));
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

/// What a worker's command is built from beside the turn it runs.
#[derive(Clone, Copy)]
struct WorkerSite<'a> {
    config: &'a DaemonConfig,
    config_path: Option<&'a Path>,
    host: &'a SandboxHost,
    machine_env: &'a Machine,
    /// The worktrees of every archon.
    worktrees: &'a [ArchonWorktree],
}

fn build_worker_spawn_config(
    site: WorkerSite<'_>,
    agent_cfg: &ArchonConfig,
    spec: &ArchonSpec,
    candidate: &ArchonModelCandidate,
    active_session_id: Option<&str>,
) -> Result<WorkerSpawnConfig> {
    let WorkerSite { config, config_path, host, machine_env, worktrees } = site;
    let harness = HarnessKind::named(&candidate.harness)
        .ok_or_else(|| Error::Config(format!("unsupported harness `{}`", candidate.harness)))?;
    let identity = agent_identity(config, config_path)?;
    if !agent_cfg.implement_in.is_empty() {
        identity.preflight()?;
    }
    let ArchonLaunch { scope, sandbox: mut argv, folder } = archon_launch(config, agent_cfg, host, worktrees)?;
    let system_prompt = agent_cfg
        .prompt_file
        .as_ref()
        .map(|path| fs::read_to_string(expand_tilde_path(path, &host.home)))
        .transpose()?;
    let agent_env = AgentEnvironment::for_archon(&spec.name, &config.agents);
    // egregore starts an archon's next session itself, so the harness compacts only at the model's window.
    let mut env_spec = to_environment_spec(&agent_env.to_environment_bundle(), Compaction::AtModelWindow);
    let limits = ArchonLimits {
        shares: Shares::of_archon(agent_cfg),
        spec,
        harness,
        context_limit: candidate.context_limit.tokens(),
        projects: &agent_cfg.implement_in,
        open_pull_requests: agent_cfg.open_pull_requests,
    };
    env_spec.limits = agent_limits_context(&host.with_machine_config(config), Some(limits))?;
    let cwd = folder.workspace();
    let stdio_spec = StdioLaunchSpec {
        harness,
        model: candidate.model.clone(),
        effort: candidate.effort.clone(),
        mode: candidate.mode.clone(),
        cwd: cwd.clone(),
        system_prompt,
        environment: env_spec,
        resume_session_id: active_session_id.map(str::to_owned),
        session_dir: Some(folder.sessions()),
        confinement: match spec.network {
            NetworkPolicy::None => StdioConfinement::Offline,
            NetworkPolicy::Host => StdioConfinement::Standard,
        },
    };
    argv.extend(build_stdio_command(&stdio_spec, &identity, machine_env)?);
    // Use twice the harness stall window: the window before a nudge plus the window after it.
    let stall_after =
        Duration::from_secs(config.stall_minutes(&candidate.harness).saturating_mul(2).saturating_mul(60));
    Ok(WorkerSpawnConfig {
        agent_name: spec.name.clone(),
        harness,
        model: candidate.model.clone(),
        scope,
        argv,
        cwd,
        idle_ttl_secs: spec.idle_ttl_secs,
        stall_after,
        context_limit: candidate.context_limit.clone(),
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

/// Converts unread `divining` replies and verdicts on threads authored by configured persistent agents, and the
/// operator's replies that name one with `@`, into deduplicated `archon_mailbox` items.
pub(crate) fn ingest_board_events(
    store: &SwarmStore,
    divining: &DiviningSpecStore,
    config: &DaemonConfig,
) -> Result<usize> {
    let mut queued = 0_usize;
    let replies = divining.with_store(DiviningStore::operator_replies_naming_agents)?;
    let naming: Vec<_> = replies.into_iter().map(|event| (names_in(&event), event)).collect();
    for agent in &config.archons {
        let answers = divining.with_store(|board| board.answers_to(&agent.name, Cursor::START))?;
        let mentions = naming.iter().filter(|(names, _)| names.contains(&agent.name)).map(|(_, event)| event.clone());
        for event in answers.into_iter().chain(mentions) {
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

fn names_in(event: &ThreadEvent) -> BTreeSet<String> {
    match &event.body {
        ThreadEventBody::ReplyPosted(reply) => mentions(&reply.body),
        ThreadEventBody::ThreadPosted(_) | ThreadEventBody::AttachmentResolved(_) => BTreeSet::new(),
    }
}

/// Returns the mailbox item that brings `letter`, a reply of the operator, to `archon`. The item has the dedupe key of
/// [`mailbox_item_from_board_event`], so an archon that the reply also reaches another way gets it once.
pub(crate) fn item_of_letter(archon: &str, letter: &Letter, now_secs: u64) -> NewMailboxItem {
    let thread = &letter.subject;
    NewMailboxItem {
        agent_name: archon.to_owned(),
        source: "divining".to_owned(),
        dedupe_key: letter.id.replace(' ', "-"),
        priority: MailboxPriority::Waking,
        peer_id: None,
        peer_role: Some(PeerRole::Operator),
        thread_id: Some(thread.clone()),
        reply_channel: Some(reply_command(thread)),
        title: format!("Reply on thread {thread}"),
        body: letter.text.clone(),
        payload_json: "{}".to_owned(),
        arrived_at: now_secs,
        next_eligible_at: now_secs,
    }
}

fn reply_command(thread: &str) -> String {
    format!("egregore divine reply {thread} \"<text>\"")
}

fn mailbox_item_from_board_event(agent_name: &str, event: &ThreadEvent) -> Option<NewMailboxItem> {
    let thread_id = event.thread_id.to_string();
    let reply_channel = Some(reply_command(&thread_id));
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
        AuthorRole::Archon | AuthorRole::Aeon => PeerRole::Archon,
        AuthorRole::Servitor => PeerRole::Servitor,
        AuthorRole::Bridge => PeerRole::Bridge,
        AuthorRole::Swarm | AuthorRole::Factory | AuthorRole::System => PeerRole::System,
    }
}

/// Converts new factory state changes (`PR #N merged`, `PR #N closed`, `PR #N opened`, `run ended`)
/// matching each archon's `[archons.<name>.watch.factory]` subscription into
/// deduplicated `archon_mailbox` items.
pub(crate) fn ingest_factory_events(
    store: &SwarmStore,
    ledger: &SqliteLedger,
    config: &DaemonConfig,
    now_secs: u64,
) -> Result<usize> {
    let mut queued = 0_usize;
    for agent in &config.archons {
        let Some(watch) = &agent.watch.factory else {
            continue;
        };
        let reader = format!("archon:{}", agent.name);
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
pub(crate) fn expand_tilde_path(path: &Path, home: &Path) -> PathBuf {
    if let Some(rest) = path.to_str().and_then(|s| s.strip_prefix("~/")) { home.join(rest) } else { path.to_path_buf() }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::ContextLimit;
    use egregore_contracts::SwarmRuntimeState as _;
    use egregore_contracts::ids::BoardId;
    use egregore_divining_domain::{AuthorRole, NewReply, NewThread, Urgency};
    use egregore_factory_ledger::SqliteLedger;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::daemon_log::StructuredDaemonLog;
    use egregore_factory_rules::ports::{
        BoardStore as _, ClosedObservation, DaemonPollingState, IssueId, LedgerStore as _, PullRequestEnding,
        PullRequestObservation, RepoId, StateStore as _,
    };
    use egregore_swarm_core::{
        AgentLifecycle, CooldownState, InMemorySwarmState, MailboxPriority, MailboxStatus, PeerRole, SlotAvailability,
        TriggerKind,
    };
    use egregore_swarm_runtime::sandbox::SandboxHost;
    use egregore_swarm_runtime::shutdown::ShutdownSignal;
    use egregore_swarm_runtime::strata::StrataServer;
    use egregore_swarm_store::{NewWakeBatch, SwarmStore};
    use egregore_test_support::git::TempRepo;

    use super::{
        CandidateSelection, WorkerSite, ingest_board_events, ingest_factory_events, item_of_letter,
        reconcile_board_replies, select_persistent_candidate,
    };
    use crate::divining_adapter::DiviningSpecStore;
    use crate::logged_lines::Lines;

    fn merged(number: u64) -> ClosedObservation {
        let (title, url) = (format!("Title of {number}"), format!("https://github.com/owner/app/pull/{number}"));
        ClosedObservation { number, ending: PullRequestEnding::Merged, title, url, ended_at: 100 }
    }

    #[test]
    fn ingest_board_events_enqueues_new_replies_and_reconciles_when_agent_replies() {
        // Setup
        let cfg = DaemonConfig::parse("[archons.herald]\n").expect("cfg");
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
                    author_role: AuthorRole::Archon,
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
                source: egregore_swarm_core::WakeSource::OtherAgent,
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
                        author_role: AuthorRole::Archon,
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
    fn an_archon_mentioned_through_its_pull_request_on_a_thread_it_started_gets_the_reply_once() {
        // Setup
        let cfg = DaemonConfig::parse("[archons.herald]\n").expect("cfg");
        let store = SwarmStore::open_in_memory().expect("swarm store");
        drop(store.ensure_agent("herald", AgentLifecycle::OnDemand, 100).expect("ensure"));
        let divining = DiviningSpecStore::in_memory();
        let thread = NewThread {
            id: None,
            board_id: BoardId::parse("general").expect("board"),
            author_id: "herald".to_owned(),
            author_role: AuthorRole::Archon,
            title: "Status".to_owned(),
            body: "Opening thread".to_owned(),
            urgency: Urgency::Normal,
            tags: Vec::new(),
            parent_ref: None,
            attachments: Vec::new(),
            created_at: 100,
        };
        let thread = divining.with_store(|board| board.post_thread(&thread)).expect("post").summary.id;
        let reply = NewReply::by_operator(thread.clone(), "@pr-7 rebase this".to_owned(), 200);
        drop(divining.with_store(|board| board.add_reply(&reply)).expect("reply"));
        let mentions = divining.mentions().expect("mentions");

        // Execute
        for mention in &mentions {
            drop(store.enqueue_item(&item_of_letter("herald", &mention.letter, 210)).expect("queue"));
        }
        let from_the_thread = ingest_board_events(&store, &divining, &cfg).expect("ingest");

        // Assert
        let pending = store.list_pending_items("herald").expect("pending");
        assert_eq!(from_the_thread, 0);
        assert!(matches!(pending.as_slice(), [item] if item.thread_id == Some(thread.to_string())), "{pending:?}");
        assert!(pending.iter().all(|item| item.peer_role == Some(PeerRole::Operator)));
        assert!(pending.iter().all(|item| item.body.contains("@pr-7 rebase this")));
        let command = format!("egregore divine reply {thread} \"<text>\"");
        assert!(pending.iter().all(|item| item.reply_channel.as_ref() == Some(&command)), "{pending:?}");
    }

    #[test]
    fn a_mention_wakes_the_archon_once_and_a_name_in_another_agents_reply_does_not() {
        // Setup
        let cfg = DaemonConfig::parse("[archons.herald]\n[archons.scribe]\n").expect("cfg");
        let swarm_store = SwarmStore::open_in_memory().expect("swarm store");
        for archon in ["herald", "scribe"] {
            drop(swarm_store.ensure_agent(archon, AgentLifecycle::OnDemand, 100).expect("ensure"));
        }
        let divining = DiviningSpecStore::in_memory();
        let thread = NewThread {
            id: None,
            board_id: BoardId::parse("general").expect("board"),
            author_id: "herald".to_owned(),
            author_role: AuthorRole::Archon,
            title: "Status".to_owned(),
            body: "Opening thread".to_owned(),
            urgency: Urgency::Normal,
            tags: Vec::new(),
            parent_ref: None,
            attachments: Vec::new(),
            created_at: 100,
        };
        let thread = divining.with_store(|board| board.post_thread(&thread)).expect("post").summary.id;
        let from_servitor = NewReply {
            author_id: "servitor-1".to_owned(),
            author_role: AuthorRole::Servitor,
            ..NewReply::by_operator(thread.clone(), "@scribe read this".to_owned(), 200)
        };
        let from_operator = NewReply::by_operator(thread, "@herald and @scribe, go on".to_owned(), 210);

        // Execute
        drop(divining.with_store(|board| board.add_reply(&from_servitor)).expect("reply"));
        let of_servitor = ingest_board_events(&swarm_store, &divining, &cfg).expect("servitor's");
        drop(divining.with_store(|board| board.add_reply(&from_operator)).expect("reply"));
        let of_operator = ingest_board_events(&swarm_store, &divining, &cfg).expect("operator's");
        let again = ingest_board_events(&swarm_store, &divining, &cfg).expect("again");

        // Assert
        assert_eq!(of_servitor, 1, "only herald, which started the thread, hears the servitor");
        assert_eq!((of_operator, again), (2, 0));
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

[archons.herald]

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
    fn no_candidate_is_ready_while_agents_are_at_their_memory_limit() {
        // Setup
        let cfg = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n[archons.herald]\n")
            .expect("cfg");
        let state = InMemorySwarmState::new();
        let select = |now| select_persistent_candidate(&cfg, "herald", 12, &state, now).expect("select");

        // Execute
        state.set_memory_limit_since(Some(90)).expect("limit");
        let at_limit = [90, 389, 390].map(select);
        state.set_memory_limit_since(None).expect("below");
        let below = select(391);

        // Assert
        let blocked = at_limit.map(|selection| match selection {
            CandidateSelection::Blocked(blocked) => blocked,
            CandidateSelection::Ready(_) => panic!("expected no candidate at the limit"),
        });
        let until = |retry_at| (SlotAvailability::AtMemoryLimit { retry_at }, CooldownState::Ready);
        assert_eq!(blocked, [until(390), until(390), until(690)]);
        assert!(matches!(below, CandidateSelection::Ready(_)));
    }

    #[test]
    fn ingest_factory_events_anchors_at_tail_and_filters_by_repo_and_event_kind() {
        // Setup
        let cfg = DaemonConfig::parse(
            r#"
[archons.watcher]
[archons.watcher.watch.factory]
repos = ["owner/app"]
events = ["pr_merged", "pr_closed"]
priority = "waking"
"#,
        )
        .expect("cfg");
        let swarm_store = SwarmStore::open_in_memory().expect("swarm store");
        drop(swarm_store.ensure_agent("watcher", AgentLifecycle::OnDemand, 100).expect("ensure"));
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let app = RepoId::parse("owner/app").expect("app");
        let other = RepoId::parse("owner/other").expect("other");

        // Record historical PR open+merge before the watcher ever runs.
        drop(
            ledger
                .observe_pull_requests(
                    &app,
                    &[PullRequestObservation {
                        opened_at: None,
                        title: "Load the manifest".to_owned(),
                        number: 1,
                        issue: Some(IssueId::GitHub(10)),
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
        drop(ledger.observe_pull_requests(&app, &[], &[merged(1)], 110).expect("historical merge"));

        // Execute: first call anchors at tail and replays nothing.
        let initial = ingest_factory_events(&swarm_store, &ledger, &cfg, 120).expect("initial");

        // Now open PR 2 in owner/app (unsubscribed event) and PR 3 in owner/other (unsubscribed repo), then merge both.
        drop(
            ledger
                .observe_pull_requests(
                    &app,
                    &[PullRequestObservation {
                        opened_at: None,
                        title: "Load the manifest".to_owned(),
                        number: 2,
                        issue: Some(IssueId::GitHub(20)),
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
                        opened_at: None,
                        title: "Load the manifest".to_owned(),
                        number: 3,
                        issue: Some(IssueId::GitHub(30)),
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
        drop(ledger.observe_pull_requests(&app, &[], &[merged(2)], 210).expect("merge 2"));
        drop(ledger.observe_pull_requests(&other, &[], &[merged(3)], 215).expect("merge 3"));

        let after_merge = ingest_factory_events(&swarm_store, &ledger, &cfg, 220).expect("after merge");
        let after_noop = ingest_factory_events(&swarm_store, &ledger, &cfg, 230).expect("after noop");
        let pending = swarm_store.list_pending_items("watcher").expect("pending");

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

    #[test]
    fn classify_factory_change_and_build_worker_spawn_config_follow_sandbox_and_event_rules() {
        // Setup
        use egregore_factory_rules::persistent::FactoryWatchEventConfig;
        use egregore_factory_rules::ports::{Change, ChangeEntry};
        use egregore_factory_rules::roles::ArchonModelCandidate;
        use egregore_harness_env::environment::Machine;

        let dir = std::env::temp_dir().join(format!("egregore-runner-spawn-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("dir");
        let make_change = |subject: &str, field: &str, old: Option<&str>, new: Option<&str>| Change {
            id: 1,
            at: 100,
            entry: ChangeEntry {
                repo: Some(RepoId::parse("owner/app").expect("repo")),
                subject: subject.to_owned(),
                field: field.to_owned(),
                old: old.map(str::to_owned),
                new: new.map(str::to_owned),
                reason: None,
            },
        };
        let cfg = DaemonConfig::parse(
            r#"
[harnesses.pi]
daytime_slots = 1
nighttime_slots = 1
[archons.ws]
"#,
        )
        .expect("cfg");
        let host = SandboxHost { bwrap: Some(std::path::PathBuf::from("/usr/bin/bwrap")), ..sandbox_host(&dir) };
        let candidate = ArchonModelCandidate {
            harness: "pi".to_owned(),
            model: "local-qwen".to_owned(),
            effort: String::new(),
            mode: None,
            context_limit: ContextLimit::Default,
        };
        let machine = Machine::new(&dir.join("home"), &dir.join("state"));

        // Execute
        let merged = super::classify_factory_change(&make_change("PR 7", "state", Some("open"), Some("merged")));
        let closed = super::classify_factory_change(&make_change("PR 7", "state", Some("open"), Some("closed")));
        let opened = super::classify_factory_change(&make_change("PR 7", "state", None, Some("open")));
        let run_ended = super::classify_factory_change(&make_change("run 3", "outcome", None, Some("passed")));
        let ignored_field = super::classify_factory_change(&make_change("PR 7", "title", None, Some("x")));
        let ignored_subject = super::classify_factory_change(&make_change("Issue 7", "state", None, Some("open")));

        let ws_cfg = cfg.archons.iter().find(|a| a.name == "ws").expect("ws");
        let ws_spec = egregore_swarm_daemon::spec_from_config(ws_cfg);
        let site = WorkerSite { config: &cfg, config_path: None, host: &host, machine_env: &machine, worktrees: &[] };
        let ws_spawn = super::build_worker_spawn_config(site, ws_cfg, &ws_spec, &candidate, None).expect("ws");

        // Assert
        assert_eq!(merged, Some(FactoryWatchEventConfig::PrMerged));
        assert_eq!(closed, Some(FactoryWatchEventConfig::PrClosed));
        assert_eq!(opened, Some(FactoryWatchEventConfig::PrOpened));
        assert_eq!(run_ended, Some(FactoryWatchEventConfig::RunEnded));
        assert_eq!(ignored_field, None);
        assert_eq!(ignored_subject, None);
        assert!(
            ws_spawn.argv.iter().any(|arg| arg == "--session-dir"),
            "an archon configures a persistent session directory"
        );
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn archons_start_in_scopes_with_their_own_shares_only_on_a_host_that_can_limit() {
        use egregore_factory_rules::share::CpuShare;
        use egregore_swarm_runtime::agent_slice::{build_jobs, install_bash_env};
        use egregore_swarm_runtime::worker_pool::WorkerSpawnConfig;

        // Setup
        use egregore_factory_rules::roles::ArchonModelCandidate;
        use egregore_harness_env::environment::Machine;

        let dir = std::env::temp_dir().join(format!("egregore-runner-scope-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let cfg = DaemonConfig::parse(
            "cpu_share = 1.0\n[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\n[archons.boxed]\n\
             cpu_share = 0.05\nmemory_share = 0.25\n[archons.free]\n",
        )
        .expect("cfg");
        let limited = SandboxHost {
            bwrap: Some(std::path::PathBuf::from("/usr/bin/bwrap")),
            systemd_run: Some(std::path::PathBuf::from("/usr/bin/systemd-run")),
            ..sandbox_host(&dir)
        };
        let unlimited = SandboxHost { systemd_run: None, ..limited.clone() };
        let candidate = ArchonModelCandidate {
            harness: "pi".to_owned(),
            model: "local-qwen".to_owned(),
            effort: String::new(),
            mode: None,
            context_limit: ContextLimit::Default,
        };
        let machine = Machine::new(&dir.join("home"), &dir.join("state"));
        let spawn = |name: &str, host: &SandboxHost| {
            let agent = cfg.archons.iter().find(|agent| agent.name == name).expect("archon");
            let spec = egregore_swarm_daemon::spec_from_config(agent);
            let site = WorkerSite { config: &cfg, config_path: None, host, machine_env: &machine, worktrees: &[] };
            super::build_worker_spawn_config(site, agent, &spec, &candidate, None).expect("spawn")
        };

        // Execute
        let boxed = spawn("boxed", &limited);
        let free = spawn("free", &limited);
        let without = [spawn("boxed", &unlimited), spawn("free", &unlimited)];

        // Assert
        let slice = "--slice egregore-agents.slice --unit egregore-archon.";
        let (boxed_scope, free_scope) = (boxed.scope.join(" "), free.scope.join(" "));
        assert!(boxed_scope.contains(&format!("{slice}boxed.")), "{boxed_scope}");
        assert!(boxed_scope.contains("--property MemoryMax=25.00% --property MemoryHigh=100%"), "{boxed_scope}");
        assert!(free_scope.contains(&format!("{slice}free.")), "{free_scope}");
        assert!(!free_scope.contains("Memory") && !free_scope.contains("CPU"), "{free_scope}");
        assert!(without.iter().all(|spawn| spawn.scope.is_empty()), "{without:?}");
        let bash_env = install_bash_env(&dir.join("state")).expect("script").display().to_string();
        assert!(boxed.argv.windows(3).any(|w| w == ["--setenv", "BASH_ENV", &bash_env]), "{:?}", boxed.argv);
        assert!(boxed.argv.windows(3).any(|w| w == ["--setenv", "EGREGORE_ARCHON", "boxed"]), "{:?}", boxed.argv);
        let jobs = |share| build_jobs(CpuShare::new(share).expect("a share")).expect("jobs").to_string();
        let (own_jobs, shared_jobs) = (jobs(0.05), jobs(1.0));
        assert!(boxed.argv.windows(3).any(|w| w == ["--setenv", "CARGO_BUILD_JOBS", &own_jobs]), "{:?}", boxed.argv);
        assert!(free.argv.windows(3).any(|w| w == ["--setenv", "CARGO_BUILD_JOBS", &shared_jobs]), "{:?}", free.argv);
        let unset = |spawn: &WorkerSpawnConfig| !spawn.argv.iter().any(|arg| arg == "CARGO_BUILD_JOBS");
        assert!(without.iter().all(unset), "{without:?}");
        let context = |spawn: &WorkerSpawnConfig| {
            let file = spawn.argv.iter().find(|arg| arg.ends_with("context.md")).expect("a context file");
            std::fs::read_to_string(file).expect("context")
        };
        let boxed_context = context(&boxed);
        assert!(boxed_context.contains("# From Egregore's limits\n\nThe agents"), "{boxed_context}");
        assert!(boxed_context.contains("- Your own scope, within the shared limit: at most "), "{boxed_context}");
        assert!(
            boxed_context.contains("- Wakes by other agents: 20 per day (in the system time zone)."),
            "{boxed_context}"
        );
        let free_context = context(&free);
        assert!(free_context.contains("share one limit") && !free_context.contains("own scope"), "{free_context}");
        let without_context = context(&without[0]);
        assert!(without_context.contains("# From Egregore's limits\n\nYour limits as an archon"), "{without_context}");
        assert!(!without_context.contains("share one limit"), "{without_context}");
        assert!(!without_context.contains("own scope"), "{without_context}");
        drop(std::fs::remove_dir_all(&dir));
    }

    /// Returns a host under `dir` that sandboxes nothing.
    fn sandbox_host(dir: &std::path::Path) -> SandboxHost {
        SandboxHost {
            home: dir.join("home"),
            bwrap: Some(std::path::PathBuf::from("/usr/bin/bwrap")),
            systemd_run: None,
            slice_shares: egregore_swarm_runtime::agent_slice::Shares::default(),
            runtime_dir: Some(dir.join("run")),
            state_dir: dir.join("state"),
            memory_dir: dir.join("memory"),
            broker_socket: dir.join("run/broker/broker.sock"),
            read_only: Vec::new(),
            writable: Vec::new(),
            locked: Vec::new(),
            masked: Vec::new(),
        }
    }

    /// A runner whose archons each have a finished turn to settle, and the services that settle them.
    struct FinishedTurns {
        dir: TempRepo,
        config: DaemonConfig,
        store: SwarmStore,
        divining: DiviningSpecStore,
        ledger: SqliteLedger,
        runtime_state: InMemorySwarmState,
        lines: Lines,
        runner: super::PersistentRunner,
    }

    impl FinishedTurns {
        /// Prepares a wake for each archon of `config` and sends `delivery` as its result.
        fn new(config: &str, delivery: &super::WakeTurnDelivery) -> Self {
            use egregore_swarm_core::ManualWakeRequest;
            use egregore_swarm_daemon::{PrepareOutcome, WakeRouter, sync_archon_registry};
            use jiff::tz::TimeZone;

            let dir = TempRepo::new("finished-turns").expect("dir");
            let config = DaemonConfig::parse(config).expect("cfg");
            let store = SwarmStore::open_in_memory().expect("store");
            let mut runner = super::PersistentRunner::new(
                super::PersistentPoolHandle::new().expect("pool"),
                None,
                sandbox_host(&dir.path),
                super::ManualWakeQueue::default(),
                StrataServer::new(dir.path.clone(), "pi", dir.path.clone(), std::time::Duration::ZERO, || Ok(0)),
                ShutdownSignal::detached(),
            )
            .expect("runner");
            let manual =
                ManualWakeRequest { reason: "manual".to_owned(), source: egregore_swarm_core::WakeSource::Exempt };
            let open = (SlotAvailability::Open, CooldownState::Ready);
            for spec in sync_archon_registry(&store, &config, 1_000, &TimeZone::UTC).expect("sync") {
                let PrepareOutcome::Ready(prepared) = WakeRouter::new(TimeZone::UTC)
                    .prepare_agent(&store, &spec, open, None, Some(&manual), 1_100)
                    .expect("prepare")
                else {
                    panic!("expected a prepared wake");
                };
                let (tx, rx) = std::sync::mpsc::channel();
                tx.send(delivery.clone()).expect("send");
                let turn = super::InFlightTurn { spec: spec.clone(), prepared: *prepared, rx };
                drop(runner.in_flight.insert(spec.name, turn));
            }
            let ledger = SqliteLedger::open(&dir.path.join("ledger.db")).expect("ledger");
            Self {
                dir,
                config,
                store,
                divining: DiviningSpecStore::in_memory(),
                ledger,
                runtime_state: InMemorySwarmState::new(),
                lines: Lines::default(),
                runner,
            }
        }

        /// Points the turn of `archon` at a batch that the store does not have, so that it cannot be settled.
        fn lose_batch(&mut self, archon: &str) {
            self.runner.in_flight.get_mut(archon).expect("turn").prepared.batch_id = "missing".to_owned();
        }

        /// Calls `settle` with the runner and the services that settle its turns.
        fn settle_with<T>(
            &mut self,
            settle: impl FnOnce(&mut super::PersistentRunner, super::ArchonServices<'_>) -> T,
        ) -> T {
            let log = StructuredDaemonLog::new(&self.lines);
            let services = super::ArchonServices {
                config: &self.config,
                store: &self.store,
                divining: &self.divining,
                ledger: &self.ledger,
                runtime_state: &self.runtime_state,
                log: &log,
            };
            settle(&mut self.runner, services)
        }

        fn batch(&self, archon: &str) -> egregore_swarm_core::WakeBatchRecord {
            self.store.recent_batches(archon, 1).expect("batches").remove(0)
        }

        fn logged_line(&self) -> String {
            let lines = self.lines.0.borrow();
            let [line] = lines.as_slice() else { panic!("expected one line in {lines:?}") };
            line.clone()
        }
    }

    fn finished_delivery(outcome: egregore_harness_core::stdio::TurnOutcome) -> super::WakeTurnDelivery {
        super::WakeTurnDelivery {
            session_id: None,
            terminal_address: None,
            harness: Some("claude".to_owned()),
            model: Some("sonnet".to_owned()),
            usage: egregore_harness_core::stdio::TurnUsage::default(),
            context_tokens: 0,
            cost_microusd: 0,
            outcome,
            error_text: None,
            rate_limit_resets_at: None,
            allowance: Vec::new(),
            handoff_captured: None,
        }
    }

    #[test]
    fn an_archon_turn_that_hits_a_limit_stores_the_reset_time() {
        // Setup
        use egregore_factory_ledger::StateReader;
        use egregore_harness_core::stdio::TurnOutcome;

        let delivery = super::WakeTurnDelivery {
            rate_limit_resets_at: Some(1_797_969_600),
            ..finished_delivery(TurnOutcome::RateLimited)
        };
        let mut turns = FinishedTurns::new("[archons.herald]\n", &delivery);

        // Execute
        turns.settle_with(|runner, services| runner.drain_in_flight(services, || 1_200)).expect("drain");

        // Assert
        let limits = StateReader::open(&turns.dir.path.join("ledger.db"))
            .and_then(|state| state.query("SELECT harness, resets_at FROM usage_limits"))
            .expect("usage limits");
        assert_eq!(limits.rows, [["claude", "2026-12-22T20:00:00Z"]]);
        turns.runner.shutdown();
    }

    #[test]
    fn a_turn_that_cannot_be_settled_leaves_the_other_turn_of_the_same_tick_its_outcome() {
        // Setup
        use egregore_harness_core::stdio::TurnOutcome;
        use egregore_swarm_core::BatchOutcome;
        use egregore_swarm_daemon::RouteOutcome;

        let delivery = finished_delivery(TurnOutcome::Success);
        let mut turns = FinishedTurns::new("[archons.gardener]\n[archons.herald]\n", &delivery);
        turns.lose_batch("gardener");

        // Execute
        let first = turns.settle_with(|runner, services| runner.settle_turns(services, 1_200)).expect("first");
        let second = turns.settle_with(|runner, services| runner.settle_turns(services, 1_200)).expect("second");

        // Assert
        assert!(
            matches!(
                first.as_slice(),
                [(archon, RouteOutcome::Dispatched { outcome: BatchOutcome::Completed, .. })] if archon == "herald"
            ),
            "{first:?}"
        );
        assert!(second.is_empty(), "{second:?}");
        let herald = turns.batch("herald");
        assert_eq!((herald.outcome, herald.error_text), (BatchOutcome::Completed, None));
        let line = turns.logged_line();
        assert!(line.contains("archon `gardener`"), "{line}");
        turns.runner.shutdown();
    }

    #[test]
    fn a_turn_that_cannot_be_settled_leaves_the_other_turn_its_outcome_while_the_daemon_ends() {
        // Setup
        use egregore_harness_core::stdio::TurnOutcome;
        use egregore_swarm_core::BatchOutcome;

        let delivery = finished_delivery(TurnOutcome::Success);
        let mut turns = FinishedTurns::new("[archons.gardener]\n[archons.herald]\n", &delivery);
        turns.lose_batch("gardener");

        // Execute
        let drained = turns.settle_with(|runner, services| runner.drain_in_flight(services, || 1_200));

        // Assert
        let error = drained.expect_err("the batch of `gardener` is missing").to_string();
        assert!(error.contains("wake batch `missing` not found"), "{error}");
        let herald = turns.batch("herald");
        assert_eq!((herald.outcome, herald.error_text), (BatchOutcome::Completed, None));
        let line = turns.logged_line();
        assert!(line.contains("archon `gardener`"), "{line}");
        turns.runner.shutdown();
    }

    #[test]
    fn a_turn_keeps_its_outcome_when_its_usage_limit_cannot_be_stored() {
        // Setup
        use egregore_harness_core::stdio::TurnOutcome;
        use egregore_swarm_core::BatchOutcome;
        use egregore_swarm_daemon::RouteOutcome;

        // The swarm store accepts this time, and the ledger cannot write it as a date.
        let delivery = super::WakeTurnDelivery {
            rate_limit_resets_at: Some(i64::MAX.unsigned_abs()),
            ..finished_delivery(TurnOutcome::RateLimited)
        };
        let mut turns = FinishedTurns::new("[archons.herald]\n", &delivery);

        // Execute
        let drained = turns.settle_with(|runner, services| runner.drain_in_flight(services, || 1_200)).expect("drain");

        // Assert
        assert!(
            matches!(
                drained.as_slice(),
                [(archon, RouteOutcome::Dispatched { outcome: BatchOutcome::RateLimited, .. })] if archon == "herald"
            ),
            "{drained:?}"
        );
        assert_eq!(turns.batch("herald").outcome, BatchOutcome::RateLimited);
        let line = turns.logged_line();
        assert!(line.contains("record a usage limit"), "{line}");
        turns.runner.shutdown();
    }

    #[test]
    fn a_tick_readies_no_archon_while_polling_is_paused_or_stopped() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-runner-standby-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("dir");
        let strata = StrataServer::new(dir.clone(), "pi", dir.clone(), std::time::Duration::ZERO, || Ok(0));
        let mut runner = super::PersistentRunner::new(
            super::PersistentPoolHandle::new().expect("pool"),
            None,
            SandboxHost::for_machine().expect("host"),
            super::ManualWakeQueue::default(),
            strata,
            ShutdownSignal::detached(),
        )
        .expect("runner");
        let config = DaemonConfig::parse("[archons.herald]\n").expect("cfg");
        let store = SwarmStore::open_in_memory().expect("store");
        let divining = DiviningSpecStore::open(&dir.join("egregore.db")).expect("specs");
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let runtime_state = InMemorySwarmState::new();
        let lines = Lines::default();
        let services = super::ArchonServices {
            config: &config,
            store: &store,
            divining: &divining,
            ledger: &ledger,
            runtime_state: &runtime_state,
            log: &StructuredDaemonLog::new(&lines),
        };
        let states = [DaemonPollingState::Paused, DaemonPollingState::Stopped, DaemonPollingState::Polling];

        // Execute
        let registered = states.map(|state| {
            ledger.set_daemon_polling_state(state, 100).expect("state");
            drop(runner.tick(services, 100).expect("tick"));
            store.list_agents().expect("agents").len()
        });

        // Assert
        assert_eq!(registered, [0, 0, 1]);
        runner.shutdown();
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn a_turn_that_ends_while_polling_is_paused_is_settled_and_reported() {
        // Setup
        use egregore_harness_core::stdio::TurnOutcome;
        use egregore_swarm_daemon::RouteOutcome;

        let mut turns = FinishedTurns::new("[archons.herald]\n", &finished_delivery(TurnOutcome::Success));
        turns.ledger.set_daemon_polling_state(DaemonPollingState::Paused, 100).expect("pause");

        // Execute
        let outcomes = turns.settle_with(|runner, services| runner.tick(services, 1_200)).expect("tick");

        // Assert
        assert!(matches!(outcomes.as_slice(), [(agent, RouteOutcome::Dispatched { .. })] if agent == "herald"));
        turns.runner.shutdown();
    }

    #[test]
    fn an_archon_with_a_new_worktree_gets_a_new_process_that_resumes_its_session() {
        // Setup
        use egregore_factory_rules::fingerprint::Fingerprint;
        use egregore_factory_rules::ports::ArchonWorktree;
        use egregore_harness_env::environment::Machine;
        use egregore_test_support::git::git_in;

        let dir = std::env::temp_dir().join(format!("egregore-runner-resume-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let worktree = dir.join("state/archons/herald/worktrees/acme__app/fix");
        std::fs::create_dir_all(&worktree).expect("worktree");
        git_in(&dir, &["init", "--quiet", "app"]).expect("git init");
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = {:?}\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\
             [projects.\"acme/moved\"]\npath = {:?}\n\
             [archons.herald]\nimplement_in = [\"acme/app\", \"acme/moved\"]\n",
            dir.join("app"),
            // The checkout of the second project is gone, which must not stop work on the first.
            dir.join("moved")
        ))
        .expect("cfg");
        let store = SwarmStore::open_in_memory().expect("store");
        let specs = egregore_swarm_daemon::sync_archon_registry(&store, &config, 100, &jiff::tz::TimeZone::UTC);
        let spec = specs.expect("sync").remove(0);
        let candidate = config.archon_candidates("herald", 12).remove(0);
        let (host, machine_env) = (sandbox_host(&dir), Machine::new(&dir.join("home"), &dir.join("state")));
        let owned = ArchonWorktree {
            repo: RepoId::parse("acme/app").expect("repo"),
            branch: "fix".to_owned(),
            archon: "herald".to_owned(),
            path: worktree.clone(),
            fingerprint: Fingerprint::parse("fxldr-aaaaaa").expect("fingerprint"),
        };
        let of_another = ArchonWorktree { archon: "gardener".to_owned(), path: dir.join("other"), ..owned.clone() };
        let spawn = |worktrees: &[ArchonWorktree]| {
            let site =
                WorkerSite { config: &config, config_path: None, host: &host, machine_env: &machine_env, worktrees };
            super::build_worker_spawn_config(site, &config.archons[0], &spec, &candidate, Some("sess-1"))
                .expect("spawn")
        };

        // Execute
        let (before, after) = (spawn(&[]).argv, spawn(&[owned, of_another]).argv);

        // Assert
        let path = worktree.display().to_string();
        let mounts = |argv: &[String]| argv.windows(3).any(|w| w == ["--bind", path.as_str(), path.as_str()]);
        assert!(!mounts(&before) && mounts(&after), "{after:?}");
        assert!(!after.iter().any(|arg| *arg == dir.join("other").display().to_string()), "{after:?}");
        for argv in [before, after] {
            assert!(argv.windows(2).any(|w| w == ["--resume", "sess-1"]), "{argv:?}");
        }
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn the_next_wake_of_an_archon_is_known_only_while_a_time_ends_its_sleep() {
        // Setup
        use egregore_swarm_core::HoldReason;
        use egregore_swarm_daemon::RouteOutcome;

        let next_wakes = super::NextWakes::default();
        let hook = next_wakes.hook();
        let outcomes = [
            Some(RouteOutcome::Slept { next_check_at: Some(500) }),
            Some(RouteOutcome::Held { reason: HoldReason::AgentBusy, retry_at: 130 }),
            Some(RouteOutcome::Held { reason: HoldReason::Settling, retry_at: 600 }),
            None,
        ];

        // Execute
        let known = outcomes.map(|outcome| {
            next_wakes.record("herald", outcome.as_ref()).expect("record");
            hook("herald").expect("read")
        });

        // Assert
        assert_eq!(known, [Some(500), None, Some(600), None]);
    }

    #[test]
    fn an_edited_model_or_prompt_gives_the_archon_another_worker_command() {
        // Setup
        use egregore_harness_env::environment::Machine;

        let dir = std::env::temp_dir().join(format!("egregore-runner-edited-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(dir.join("archons")).expect("dir");
        let prompt = dir.join("archons/docs.md");
        let (host, machine_env) = (sandbox_host(&dir), Machine::new(&dir.join("home"), &dir.join("state")));
        std::fs::write(dir.join("config.toml"), "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n")
            .expect("machine config");
        let command = |model: &str, said: &str| {
            std::fs::write(&prompt, said).expect("prompt");
            let file = format!("harness = \"claude\"\nmodel = \"{model}\"\nprompt_file = \"docs.md\"\n");
            std::fs::write(dir.join("archons/docs.toml"), file).expect("archon file");
            let config = DaemonConfig::load(&dir.join("config.toml")).expect("config");
            let store = SwarmStore::open_in_memory().expect("store");
            let specs = egregore_swarm_daemon::sync_archon_registry(&store, &config, 100, &jiff::tz::TimeZone::UTC);
            let candidate = config.archon_candidates("docs", 12).remove(0);
            let site = WorkerSite {
                config: &config,
                config_path: None,
                host: &host,
                machine_env: &machine_env,
                worktrees: &[],
            };
            super::build_worker_spawn_config(site, &config.archons[0], &specs.expect("sync")[0], &candidate, None)
                .expect("spawn")
                .argv
        };

        // Execute
        let [first, same, prompted, remodelled] =
            [("opus", "Tidy."), ("opus", "Tidy."), ("opus", "Write."), ("sonnet", "Write.")]
                .map(|(model, said)| command(model, said));

        // Assert
        assert_eq!(first, same);
        assert_ne!(same, prompted);
        assert_ne!(prompted, remodelled);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn a_wake_that_the_runner_sends_shows_the_context_limit_of_its_candidate() {
        // Setup
        use egregore_harness_env::environment::Machine;
        use egregore_swarm_core::InMemorySwarmState;
        use egregore_swarm_runtime::sandbox::SandboxHost;
        use egregore_swarm_runtime::shutdown::ShutdownSignal;
        use egregore_swarm_runtime::strata::StrataServer;
        use egregore_test_support::write_executable;

        let dir = std::env::temp_dir().join(format!("egregore-runner-prompt-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        // Stands in for `systemd-run`, which starts the harness, and keeps the prompt that the harness would get.
        let launcher = dir.join("fake-systemd-run.sh");
        let received = dir.join("received");
        write_executable(
            &launcher,
            &format!(
                "#!/bin/sh\nIFS= read -r line\nprintf '%s' \"$line\" > '{}'\n\
                 printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"s\",\"result\":\"ok\"}}'\n",
                received.display()
            ),
        )
        .expect("write fake launcher");
        let host = SandboxHost { systemd_run: Some(launcher), ..sandbox_host(&dir) };
        let cfg = DaemonConfig::parse(
            "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ncontext_limit = 250000\n\
             [archons.herald]\n",
        )
        .expect("cfg");
        let manual = super::ManualWakeQueue::default();
        manual.hook(ShutdownSignal::detached())("herald", "check", egregore_swarm_core::WakeSource::Exempt)
            .expect("queue a wake");
        let strata = StrataServer::new(dir.clone(), "pi", dir.clone(), std::time::Duration::ZERO, || Ok(0));
        let pool = super::PersistentPoolHandle::new().expect("pool handle");
        let mut runner =
            super::PersistentRunner::new(pool, None, host, manual, strata, ShutdownSignal::detached()).expect("runner");
        runner.machine_env = Machine::new(&dir.join("home"), &dir.join("state"));
        let store = SwarmStore::open_in_memory().expect("store");
        let divining = DiviningSpecStore::in_memory();
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let lines = Lines::default();
        let services = super::ArchonServices {
            config: &cfg,
            store: &store,
            divining: &divining,
            ledger: &ledger,
            runtime_state: &InMemorySwarmState::new(),
            log: &StructuredDaemonLog::new(&lines),
        };

        // Execute
        runner.tick(services, 1_797_700_000).expect("tick");
        runner.drain_in_flight(services, || 1_797_700_100).expect("drain");
        runner.shutdown();

        // Assert
        let prompt = std::fs::read_to_string(&received).expect("the harness got a prompt");
        assert!(prompt.contains("context_tokens: 0 / 250000"), "{prompt}");
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn the_warm_worker_of_an_archon_that_left_the_config_stops_and_another_stays() {
        // Setup
        use std::time::Duration;

        use egregore_harness_core::HarnessKind;
        use egregore_swarm_runtime::worker_pool::WorkerSpawnConfig;

        let dir = egregore_test_support::temp_socket_dir("runner-left");
        let script = dir.join("fake-claude.sh");
        egregore_test_support::write_executable(
            &script,
            r#"#!/bin/sh
while IFS= read -r _line; do
  printf '{"type":"result","subtype":"success","session_id":"sess","result":"ok","usage":{"input_tokens":5,"output_tokens":5}}\n'
done
"#,
        )
        .expect("write script");
        let store = SwarmStore::open_in_memory().expect("store");
        let pool = super::PersistentPoolHandle::new().expect("pool");
        for archon in ["herald", "scribe"] {
            drop(store.ensure_agent(archon, AgentLifecycle::OnDemand, 100).expect("archon"));
            let spawn = WorkerSpawnConfig {
                agent_name: archon.to_owned(),
                harness: HarnessKind::Claude,
                model: "sonnet".to_owned(),
                scope: Vec::new(),
                argv: vec![script.display().to_string()],
                cwd: dir.clone(),
                idle_ttl_secs: 600,
                stall_after: Duration::from_secs(30),
                context_limit: ContextLimit::Default,
            };
            let turn = pool.runtime.block_on(async { pool.pool.lock().await.run_turn(&spawn, "warm", 100).await });
            drop(turn.expect("warm turn"));
        }
        let mut runner = super::PersistentRunner::new(
            pool.clone(),
            None,
            sandbox_host(&dir),
            super::ManualWakeQueue::default(),
            StrataServer::new(dir.clone(), "pi", dir.clone(), Duration::ZERO, || Ok(0)),
            ShutdownSignal::detached(),
        )
        .expect("runner");
        let lines = Lines::default();
        let services = super::ArchonServices {
            config: &DaemonConfig::parse("[archons.herald]\n").expect("cfg"),
            store: &store,
            divining: &DiviningSpecStore::in_memory(),
            ledger: &SqliteLedger::open_in_memory().expect("ledger"),
            runtime_state: &InMemorySwarmState::new(),
            log: &StructuredDaemonLog::new(&lines),
        };

        // Execute
        let settled = runner.settle_turns(services, 200);
        let warm: Vec<String> = pool.pool.blocking_lock().active_models().into_iter().map(|(name, ..)| name).collect();
        runner.shutdown();

        // Assert
        assert!(settled.is_ok(), "{settled:?}");
        assert_eq!(warm, ["herald"]);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn execute_background_turn_and_drain_in_flight_settle_outcomes_and_shutdown_clears_pool() {
        // Setup
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        use egregore_factory_rules::strata::StrataModel;
        use egregore_harness_core::HarnessKind;
        use egregore_harness_core::stdio::{TurnOutcome, TurnUsage};
        use egregore_swarm_core::{CooldownState, ManualWakeRequest, SlotAvailability};
        use egregore_swarm_daemon::{PrepareOutcome, RouteOutcome, WakeRouter, WakeTurnDelivery, sync_archon_registry};
        use egregore_swarm_runtime::worker_pool::{WarmWorkerPool, WorkerSpawnConfig};
        use egregore_test_support::write_executable;
        use jiff::tz::TimeZone;

        let dir = std::env::temp_dir().join(format!("egregore-runner-exec-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("dir");
        let script = dir.join("fake-claude.sh");
        write_executable(
            &script,
            r#"#!/bin/sh
while IFS= read -r _line; do
  printf '{"type":"system","subtype":"init","session_id":"sess-bg"}\n'
  printf '{"type":"result","subtype":"success","session_id":"sess-bg","result":"ok","usage":{"input_tokens":50,"output_tokens":5}}\n'
done
"#,
        )
        .expect("write script");

        let strata_server = StrataServer::new(dir.clone(), "pi", dir.clone(), Duration::ZERO, || Ok(0));
        let pool = Arc::new(tokio::sync::Mutex::new(WarmWorkerPool::new()));
        let spawn_ok = WorkerSpawnConfig {
            agent_name: "herald".to_owned(),
            harness: HarnessKind::Claude,
            model: "sonnet".to_owned(),
            scope: Vec::new(),
            argv: vec![script.display().to_string()],
            cwd: dir.clone(),
            idle_ttl_secs: 600,
            stall_after: Duration::from_secs(30),
            context_limit: ContextLimit::Default,
        };
        let fallback = WakeTurnDelivery {
            session_id: None,
            terminal_address: None,
            harness: Some("fallback-h".to_owned()),
            model: Some("fallback-m".to_owned()),
            usage: TurnUsage::default(),
            context_tokens: 0,
            cost_microusd: 0,
            outcome: TurnOutcome::Success,
            error_text: None,
            rate_limit_resets_at: None,
            allowance: Vec::new(),
            handoff_captured: None,
        };

        // Execute: cover all four paths of execute_background_turn on a single tokio runtime.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("rt");
        let (ok_delivery, spawn_err_delivery, strata_err_delivery, attached_err_delivery) = rt.block_on(async {
            let ok_delivery = super::execute_background_turn(super::BackgroundTurnTask {
                pool: Arc::clone(&pool),
                strata_server: strata_server.clone(),
                strata_entry: None,
                spawn: spawn_ok.clone(),
                envelope: "hello".to_owned(),
                harness_name: "claude".to_owned(),
                model_name: "sonnet".to_owned(),
                fallback: fallback.clone(),
                now_secs: 100,
            })
            .await;

            let spawn_err_delivery = super::execute_background_turn(super::BackgroundTurnTask {
                pool: Arc::clone(&pool),
                strata_server: strata_server.clone(),
                strata_entry: None,
                spawn: WorkerSpawnConfig {
                    agent_name: "broken".to_owned(),
                    scope: Vec::new(),
                    argv: vec!["/nonexistent/egregore-missing-worker".to_owned()],
                    ..spawn_ok.clone()
                },
                envelope: "hello".to_owned(),
                harness_name: "claude".to_owned(),
                model_name: "sonnet".to_owned(),
                fallback: fallback.clone(),
                now_secs: 110,
            })
            .await;

            let bad_strata = StrataModel {
                model: "local-fail".to_owned(),
                serve: vec!["/nonexistent/egregore-missing-strata".to_owned()],
                base_url: "http://127.0.0.1:1".to_owned(),
                ready_timeout_secs: 1,
                min_free_ram_gib: 0,
                stop: None,
                idle_stop_minutes: 0,
            };
            let strata_err_delivery = super::execute_background_turn(super::BackgroundTurnTask {
                pool: Arc::clone(&pool),
                strata_server: strata_server.clone(),
                strata_entry: Some(bad_strata),
                spawn: spawn_ok.clone(),
                envelope: "hello".to_owned(),
                harness_name: "pi".to_owned(),
                model_name: "local-fail".to_owned(),
                fallback: fallback.clone(),
                now_secs: 120,
            })
            .await;

            drop(pool.lock().await.prepare_attach("herald", Some(1)).await.expect("attach"));
            let attached_err_delivery = super::execute_background_turn(super::BackgroundTurnTask {
                pool: Arc::clone(&pool),
                strata_server: strata_server.clone(),
                strata_entry: None,
                spawn: spawn_ok.clone(),
                envelope: "hello".to_owned(),
                harness_name: "claude".to_owned(),
                model_name: "sonnet".to_owned(),
                fallback: fallback.clone(),
                now_secs: 130,
            })
            .await;
            pool.lock().await.shutdown_all().await;
            (ok_delivery, spawn_err_delivery, strata_err_delivery, attached_err_delivery)
        });

        // Execute: drain_in_flight settles an active turn and shutdown stops the pool runtime cleanly.
        let cfg = DaemonConfig::parse("[archons.herald]\n").expect("cfg");
        let swarm_store = SwarmStore::open_in_memory().expect("store");
        let specs = sync_archon_registry(&swarm_store, &cfg, 1_000, &TimeZone::UTC).expect("sync");
        let mut router = WakeRouter::new(TimeZone::UTC);
        let manual = ManualWakeRequest { reason: "manual".to_owned(), source: egregore_swarm_core::WakeSource::Exempt };
        let PrepareOutcome::Ready(prepared) = router
            .prepare_agent(
                &swarm_store,
                &specs[0],
                (SlotAvailability::Open, CooldownState::Ready),
                None,
                Some(&manual),
                1_100,
            )
            .expect("prepare")
        else {
            panic!("expected prepared wake");
        };
        let pool_handle = super::PersistentPoolHandle::new().expect("pool handle");
        pool_handle.runtime.block_on(async {
            let mut guard = pool_handle.pool.lock().await;
            let _turn = guard.run_turn(&spawn_ok, "warm", 1_100).await.expect("warm turn");
        });
        let active_before_shutdown = pool_handle.active_worker_terminals().len();
        let host = sandbox_host(&dir);
        let mut runner = super::PersistentRunner::new(
            pool_handle.clone(),
            None,
            host,
            super::ManualWakeQueue::default(),
            strata_server,
            ShutdownSignal::detached(),
        )
        .expect("runner");
        let (tx, rx) = mpsc::channel();
        tx.send(ok_delivery.clone()).expect("send");
        runner
            .in_flight
            .insert("herald".to_owned(), super::InFlightTurn { spec: specs[0].clone(), prepared: *prepared, rx });
        let divining = DiviningSpecStore::in_memory();
        let runtime_state = InMemorySwarmState::new();
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let lines = Lines::default();
        let services = super::ArchonServices {
            config: &cfg,
            store: &swarm_store,
            divining: &divining,
            ledger: &ledger,
            runtime_state: &runtime_state,
            log: &StructuredDaemonLog::new(&lines),
        };
        let drained = runner.drain_in_flight(services, || 1_200).expect("drain");
        runner.shutdown();
        let active_after_shutdown = pool_handle.pool.blocking_lock().active_models().len();

        // Execute: hibernate_idle_workers transitions expired WarmIdle archons to Sleeping without touching Attached.
        let hib_store = SwarmStore::open_in_memory().expect("hib store");
        drop(hib_store.ensure_agent("herald", AgentLifecycle::OnDemand, 100).expect("herald"));
        drop(hib_store.ensure_agent("attached", AgentLifecycle::OnDemand, 100).expect("attached"));
        hib_store.set_agent_state("herald", egregore_swarm_core::ArchonState::WarmIdle, Some(100), 100).expect("warm");
        hib_store
            .set_agent_state("attached", egregore_swarm_core::ArchonState::Attached, Some(100), 100)
            .expect("attached");
        let hib_pool = super::PersistentPoolHandle::new().expect("hib pool");
        hib_pool.runtime.block_on(async {
            let mut guard = hib_pool.pool.lock().await;
            let _turn = guard.run_turn(&spawn_ok, "warm", 100).await.expect("hib warm turn");
        });
        let hib_host = sandbox_host(&dir);
        let hib_strata = StrataServer::new(dir.clone(), "pi", dir.clone(), Duration::ZERO, || Ok(0));
        let mut hib_runner = super::PersistentRunner::new(
            hib_pool,
            None,
            hib_host,
            super::ManualWakeQueue::default(),
            hib_strata,
            ShutdownSignal::detached(),
        )
        .expect("hib runner");
        hib_runner.hibernate_idle_workers(&hib_store, 1_000).expect("hibernate");
        super::reset_matching_agent_state(
            &hib_store,
            &["attached".to_owned()],
            egregore_swarm_core::ArchonState::WarmIdle,
            1_000,
        )
        .expect("skip mismatched state");
        let herald_after_hib = hib_store.get_agent("herald").expect("herald").expect("present");
        let attached_after_hib = hib_store.get_agent("attached").expect("attached").expect("present");
        hib_runner.shutdown();

        // Assert
        assert_eq!(ok_delivery.outcome, TurnOutcome::Success);
        assert_eq!(ok_delivery.harness.as_deref(), Some("claude"));
        assert_eq!(ok_delivery.model.as_deref(), Some("sonnet"));
        assert_eq!(spawn_err_delivery.outcome, TurnOutcome::Error);
        assert!(spawn_err_delivery.error_text.is_some());
        assert_eq!(strata_err_delivery.outcome, TurnOutcome::Error);
        assert_eq!(strata_err_delivery.model.as_deref(), Some("local-fail"));
        assert!(strata_err_delivery.error_text.is_some());
        assert_eq!(attached_err_delivery.outcome, TurnOutcome::Error);
        assert_eq!(attached_err_delivery.harness.as_deref(), Some("claude"));
        assert!(attached_err_delivery.error_text.is_some());
        assert_eq!(drained.len(), 1);
        assert!(matches!(drained[0].1, RouteOutcome::Dispatched { .. }));
        assert_eq!(active_before_shutdown, 1);
        assert_eq!(active_after_shutdown, 0, "runner.shutdown() must terminate all warm workers");
        assert_eq!(herald_after_hib.state, egregore_swarm_core::ArchonState::Sleeping);
        assert_eq!(attached_after_hib.state, egregore_swarm_core::ArchonState::Attached);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn manual_wake_queue_preserves_operator_wake_and_held_agent_wake_during_event_turn() {
        use jiff::tz::TimeZone;
        use std::time::Duration;

        // Setup
        let queue = super::ManualWakeQueue::default();
        let hook = queue.hook(egregore_swarm_runtime::shutdown::ShutdownSignal::detached());
        hook("herald", "operator ask", egregore_swarm_core::WakeSource::Exempt).expect("op hook");
        hook("herald", "agent nudge", egregore_swarm_core::WakeSource::OtherAgent).expect("agent hook");
        let preserved = queue.peek("herald").expect("peek").expect("present");
        queue.remove("herald").expect("remove");

        // Now queue an agent manual wake at the daily limit while an event wakes the archon.
        let dir = std::env::temp_dir().join(format!("egregore-runner-manual-hold-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("dir");
        let cfg = DaemonConfig::parse(
            r#"
[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1
stall_minutes = 17

[archons.herald]
agent_wakes_per_day = 1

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
        let now = 1_797_700_000_u64;
        let specs = egregore_swarm_daemon::sync_archon_registry(&store, &cfg, now, &TimeZone::UTC).expect("sync");
        drop(
            store
                .start_batch(&NewWakeBatch {
                    agent_name: "herald".to_owned(),
                    trigger_kind: TriggerKind::Mailbox,
                    source: egregore_swarm_core::WakeSource::OtherAgent,
                    fired_at: now,
                    attempt: 1,
                })
                .expect("used wake"),
        );
        drop(
            store
                .enqueue_item(&egregore_swarm_store::NewMailboxItem {
                    agent_name: "herald".to_owned(),
                    source: "memory".to_owned(),
                    dedupe_key: "evt-1".to_owned(),
                    priority: MailboxPriority::Waking,
                    peer_id: Some("memory".to_owned()),
                    peer_role: Some(egregore_swarm_core::PeerRole::System),
                    thread_id: None,
                    reply_channel: None,
                    title: "oom".to_owned(),
                    body: "stopped".to_owned(),
                    payload_json: "{}".to_owned(),
                    arrived_at: now,
                    next_eligible_at: now,
                })
                .expect("enqueue event"),
        );
        hook("herald", "other archon ask", egregore_swarm_core::WakeSource::OtherAgent).expect("agent manual");
        let pool_handle = super::PersistentPoolHandle::new().expect("pool");
        let host = egregore_swarm_runtime::sandbox::SandboxHost {
            home: dir.join("home"),
            bwrap: Some(std::path::PathBuf::from("/usr/bin/bwrap")),
            systemd_run: None,
            slice_shares: egregore_swarm_runtime::agent_slice::Shares::default(),
            runtime_dir: Some(dir.join("run")),
            state_dir: dir.join("state"),
            memory_dir: dir.join("memory"),
            broker_socket: dir.join("run/broker/broker.sock"),
            read_only: Vec::new(),
            writable: Vec::new(),
            locked: Vec::new(),
            masked: Vec::new(),
        };
        let strata =
            egregore_swarm_runtime::strata::StrataServer::new(dir.clone(), "pi", dir.clone(), Duration::ZERO, || Ok(0));
        let mut runner = super::PersistentRunner::new(
            pool_handle,
            None,
            host.clone(),
            queue.clone(),
            strata,
            egregore_swarm_runtime::shutdown::ShutdownSignal::detached(),
        )
        .expect("runner");
        let state = InMemorySwarmState::new();
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let eval = super::EvalContext {
            config: &cfg,
            agent_cfg: &cfg.archons[0],
            spec: &specs[0],
            store: &store,
            runtime_state: &state,
            ledger: &ledger,
            current_hour: 12,
            now_secs: now + 1_000,
        };
        let machine_env = egregore_harness_env::environment::Machine::new(&dir.join("home"), &dir.join("state"));
        let candidate = cfg.archon_candidates("herald", 12).remove(0);

        // Execute
        let site =
            WorkerSite { config: &cfg, config_path: None, host: &host, machine_env: &machine_env, worktrees: &[] };
        let spawn = super::build_worker_spawn_config(site, &cfg.archons[0], &specs[0], &candidate, None);
        let _outcome = runner.evaluate_and_spawn(eval);
        let still_queued = queue.peek("herald").expect("peek after event");
        runner.shutdown();

        // Assert
        assert_eq!(preserved.reason, "operator ask");
        assert_eq!(preserved.source, egregore_swarm_core::WakeSource::Exempt);
        assert_eq!(still_queued.as_ref().map(|m| m.reason.as_str()), Some("other archon ask"));
        assert_eq!(spawn.expect("spawn").stall_after, Duration::from_secs(17 * 2 * 60));
        drop(std::fs::remove_dir_all(&dir));
    }
}
