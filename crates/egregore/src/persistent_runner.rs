//! Wakes the configured archons, each in a Herdr terminal of its own: ingests `divining` replies and verdicts and factory
//! events into `archon_mailbox`, routes wakes through [`WakeRouter`], sends each one to the archon's terminal, and settles it
//! once its turn there is over.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use egregore_contracts::ids::{Cursor, Seq, ThreadId};
use egregore_contracts::{Cooldown, Error, HarnessLauncher as _, Result, SwarmRuntimeState, archon_in};
use egregore_divining_domain::{AuthorRole, ThreadEvent, ThreadEventBody, mentions};
use egregore_divining_store::DiviningStore;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::persistent::{
    ArchonConfig, FactoryWatchConfig, FactoryWatchEventConfig, FactoryWatchPriorityConfig,
};
use egregore_factory_rules::ports::{
    ArchonActivity, ArchonWorktree, Change, DaemonPollingState, LedgerStore as _, Letter, StateStore as _,
    UsageLimitObservation,
};
use egregore_factory_rules::roles::ArchonModelCandidate;
use egregore_factory_rules::strata::strata_model_for;
use egregore_factory_workflows::time::regina_hour;
use egregore_harness_adapters::transcript::activity::requests_since;
use egregore_harness_env::environment::Machine as HarnessMachine;
use egregore_swarm_core::{
    ArchonSpec, ArchonState, BatchOutcome, CooldownState, HoldReason, InMemorySwarmState, ItemClosure, MailboxPriority,
    MailboxStatus, ManualWakeRequest, PeerRole, ReportedSession, SlotAvailability, TriggerKind, TurnOutcome, TurnUsage,
    WakeBatchRecord, WakeSource, WakeStart,
};
use egregore_swarm_daemon::{
    PrepareOutcome, RouteOutcome, SettleTiming, WakeRouter, WakeTurnDelivery, spec_from_config, sync_archon_registry,
};
use egregore_swarm_runtime::herdr::{ArchonTerminal, HerdrAdapter, Sent};
use egregore_swarm_runtime::sandbox::SandboxHost;
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_server::{NextWakeHook, WakeTriggerHook};
use egregore_swarm_store::{NewMailboxItem, SessionBinding, SwarmStore};
use jiff::tz::TimeZone;

use crate::archon_mailbox::close_pull_request_items;
use crate::archon_session::{
    LaunchSite, SessionLaunch, TurnProgress, WakeClaims, WatchedTurn, close_terminal_at_rest, draft_in, takes_a_wake,
    wake_text,
};
use crate::archon_watch::{ArchonRequest, ask};
use crate::divining_adapter::DiviningSpecStore;
use crate::live_machine::{Live, Machine};
use crate::local_models::LocalModels;
use crate::repeated_failure::record_new_failure;

/// How long a wake waits for the operator to finish a draft before the archon's thread turns to the other archons.
const SEND_PATIENCE: Duration = Duration::from_secs(20);

/// How often an archon whose terminal takes no wake is looked at again.
const TERMINAL_RETRY_SECS: u64 = 60;

/// Pending manual wake requests queued via `PersistentAgentControl::triggerWake`.
#[derive(Clone, Default)]
pub(crate) struct ManualWakeQueue {
    pending: Arc<Mutex<BTreeMap<String, (String, WakeSource)>>>,
}

impl ManualWakeQueue {
    /// Returns a [`WakeTriggerHook`] that enqueues manual wakes and has the archons' thread look at them at once.
    pub(crate) fn hook(&self, requests: Sender<ArchonRequest>) -> WakeTriggerHook {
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
            ask(&requests, ArchonRequest::Wake)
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

/// A claimed wake that has not reached the archon's terminal, because the operator types there or the server of its model
/// starts.
#[derive(Debug)]
struct UnsentWake {
    batch: WakeBatchRecord,
    candidate: ArchonModelCandidate,
    envelope: String,
}

/// Where the runner starts archons.
pub(crate) struct ArchonSite {
    /// Holds the Herdr adapter of the machine config in force.
    pub(crate) machine: Live<Machine>,
    pub(crate) config_path: Option<PathBuf>,
    pub(crate) sandbox_host: SandboxHost,
    pub(crate) machine_env: HarnessMachine,
    pub(crate) local_models: LocalModels,
    pub(crate) claims: WakeClaims,
}

/// Supervises all configured archons without waiting for their turns.
pub(crate) struct PersistentRunner {
    router: WakeRouter,
    site: ArchonSite,
    manual_wakes: ManualWakeQueue,
    next_wakes: NextWakes,
    shutdown: ShutdownSignal,
    tz: TimeZone,
    /// The configured archons, and those that left the config while a wake ran.
    specs: Vec<ArchonSpec>,
    /// By archon.
    unsent: BTreeMap<String, UnsentWake>,
    /// When the runner first looked at the archons.
    watched_since: Option<u64>,
    /// The configured archons when no other archon had a terminal any more.
    tidied_for: Option<BTreeSet<String>>,
    /// The newest event of the board, and the configured archons, when the board was last read for their mail.
    board_read: Option<(Seq, BTreeSet<String>)>,
    /// The last hold of each archon that its caller learned of.
    held: BTreeMap<String, (HoldReason, u64)>,
    /// The last failure logged for each call.
    failing: BTreeMap<String, Option<String>>,
}

impl PersistentRunner {
    pub(crate) fn new(
        site: ArchonSite,
        manual_wakes: ManualWakeQueue,
        next_wakes: NextWakes,
        shutdown: ShutdownSignal,
    ) -> Self {
        let tz = TimeZone::system();
        Self {
            router: WakeRouter::new(tz.clone()),
            site,
            manual_wakes,
            next_wakes,
            shutdown,
            tz,
            specs: Vec::new(),
            unsent: BTreeMap::new(),
            watched_since: None,
            tidied_for: None,
            board_read: None,
            held: BTreeMap::new(),
            failing: BTreeMap::new(),
        }
    }

    /// Settles the wakes whose turns are over and, unless the daemon is stopped, wakes the archons that are due. A paused
    /// daemon goes on waking them.
    ///
    /// # Errors
    ///
    /// Returns an error if shared SQLite persistence or board ingestion fails.
    pub(crate) fn tick(&mut self, services: ArchonServices<'_>, now_secs: u64) -> Result<Vec<(String, RouteOutcome)>> {
        let mut outcomes = self.settle_wakes(services, now_secs)?;
        if services.ledger.daemon_polling_state()? != DaemonPollingState::Stopped {
            outcomes.extend(self.wake_archons(services, now_secs)?);
        }
        Ok(outcomes)
    }

    /// Settles every wake whose turn is over. It wakes no archon.
    ///
    /// Logs a wake that cannot be settled and leaves it out of the outcomes.
    ///
    /// # Errors
    ///
    /// Returns an error if the registry of archons cannot be updated.
    pub(crate) fn settle_wakes(
        &mut self,
        services: ArchonServices<'_>,
        now_secs: u64,
    ) -> Result<Vec<(String, RouteOutcome)>> {
        self.watched_since.get_or_insert(now_secs);
        if self.specs.is_empty() {
            self.sync_specs(services, now_secs)?;
        }
        let mut outcomes = Vec::new();
        for spec in self.specs.clone() {
            let settled = self.settle_wake_of(services, &spec, now_secs);
            let settled = self.logged(services, &format!("settle a wake of archon `{}`", spec.name), settled);
            outcomes.extend(settled.flatten().map(|outcome| (spec.name, outcome)));
        }
        Ok(outcomes)
    }

    /// Wakes each configured archon that is due. An archon's failure is logged once, and does not hold up the others.
    fn wake_archons(&mut self, services: ArchonServices<'_>, now_secs: u64) -> Result<Vec<(String, RouteOutcome)>> {
        let ArchonServices { config, store, ledger, .. } = services;
        let _expired: usize = self.router.expire_stale(store, now_secs)?;
        self.sync_specs(services, now_secs)?;
        let closed = self.close_retired_terminals(services);
        let _closed: Option<()> = self.logged(services, "close the terminals of archons that left the config", closed);
        if config.archons.is_empty() {
            return Ok(Vec::new());
        }
        self.collect_board_mail(services)?;
        let _queued: usize = ingest_factory_events(store, ledger, config, now_secs)?;

        let mut outcomes = Vec::new();
        for archon in &config.archons {
            // Claim no wake that this daemon can no longer send. The next daemon would find it failed.
            if self.shutdown.requested() {
                break;
            }
            let routed = self.wake_archon(services, archon, now_secs);
            let routed = self.logged(services, &format!("wake archon `{}`", archon.name), routed).flatten();
            self.next_wakes.record(&archon.name, routed.as_ref())?;
            outcomes.extend(
                routed.filter(|outcome| self.is_news(&archon.name, outcome)).map(|it| (archon.name.clone(), it)),
            );
        }
        Ok(outcomes)
    }

    /// Returns whether a claimed wake waits for the server of its model.
    pub(crate) fn waits_for_a_model(&self) -> bool {
        !self.unsent.is_empty() && self.site.local_models.is_starting()
    }

    /// Brings the registry in line with the config. An archon that left it is among `specs` until its wake is settled.
    fn sync_specs(&mut self, services: ArchonServices<'_>, now_secs: u64) -> Result<()> {
        let ArchonServices { config, store, .. } = services;
        let mut specs = sync_archon_registry(store, config, now_secs, &self.tz)?;
        self.unsent.retain(|archon, _| specs.iter().any(|spec| spec.name == *archon));
        let configured = archon_names(config);
        specs.extend(store.archons_in_a_wake()?.difference(&configured).map(|left| ArchonSpec::retired(left)));
        self.specs = specs;
        Ok(())
    }

    /// Queues what the board holds for the configured archons, when either changed since the last time.
    fn collect_board_mail(&mut self, services: ArchonServices<'_>) -> Result<()> {
        let ArchonServices { config, store, divining, .. } = services;
        let read = Some((divining.with_store(DiviningStore::latest_event_seq)?, archon_names(config)));
        if self.board_read != read {
            let _queued: usize = ingest_board_events(store, divining, config)?;
            self.board_read = read;
        }
        Ok(())
    }

    /// Closes the terminal of each archon that left the config, once its wake is settled and nobody uses the terminal.
    fn close_retired_terminals(&mut self, services: ArchonServices<'_>) -> Result<()> {
        let configured = archon_names(services.config);
        if self.tidied_for.as_ref() == Some(&configured) {
            return Ok(());
        }
        let machine = self.site.machine.current();
        let herdr = &machine.herdr;
        let mut all_closed = true;
        for terminal in herdr.list_terminals()? {
            let Some(archon) = archon_in(&terminal).filter(|archon| !configured.contains(*archon)) else {
                continue;
            };
            all_closed &= close_terminal_at_rest(services.store, herdr, archon)? == ArchonActivity::Resting;
        }
        self.tidied_for = all_closed.then_some(configured);
        Ok(())
    }

    /// Wakes `archon` if it is due and its terminal can take the wake. Returns `None` when a wake is on its way.
    fn wake_archon(
        &mut self,
        services: ArchonServices<'_>,
        archon: &ArchonConfig,
        now_secs: u64,
    ) -> Result<Option<RouteOutcome>> {
        let ArchonServices { config, store, runtime_state, .. } = services;
        let name = &archon.name;
        let spec = spec_from_config(archon);
        // The operator can start another session in the terminal, and the archon goes on with that one.
        store_newest_session(store, runtime_state, name, now_secs)?;
        if let Some(unsent) = self.unsent.remove(name) {
            return self.deliver(services, archon, unsent, now_secs);
        }
        let hour = regina_hour(now_secs);
        let (availability, chosen) = match select_persistent_candidate(config, name, hour, runtime_state, now_secs)? {
            CandidateSelection::Ready(candidate) => (self.terminal_availability(name, now_secs)?, Some(candidate)),
            CandidateSelection::Blocked(availability) => (availability, None),
        };
        let manual = self.manual_wakes.peek(name)?;
        let claiming = self.site.claims.hold()?;
        let prepared =
            self.router.prepare_agent(store, &spec, availability, chosen.as_ref(), manual.as_ref(), now_secs)?;
        drop(claiming);
        let prepared = match prepared {
            PrepareOutcome::Slept { next_check_at } => {
                if manual.is_some() {
                    self.manual_wakes.remove(name)?;
                }
                return Ok(Some(RouteOutcome::Slept { next_check_at }));
            }
            PrepareOutcome::Held { reason, retry_at } => {
                // Keep manual wake requests queued while held so they fire once the hold clears.
                return Ok(Some(RouteOutcome::Held { reason, retry_at }));
            }
            PrepareOutcome::Ready(prepared) => prepared,
        };
        if manual.is_some() && prepared.batch.trigger_kind == TriggerKind::Manual {
            self.manual_wakes.remove(name)?;
        }
        let Some(candidate) = chosen else {
            let why = format!("no [[role_slots]] candidate available for `{name}`");
            return self.settle_unsent(services, &spec, &prepared.batch, why, now_secs).map(Some);
        };
        let wake = UnsentWake { batch: prepared.batch, candidate, envelope: prepared.envelope };
        self.deliver(services, archon, wake, now_secs)
    }

    fn terminal_availability(&self, archon: &str, now_secs: u64) -> Result<(SlotAvailability, CooldownState)> {
        let machine = self.site.machine.current();
        let live = machine.herdr.live_archon_terminal(archon)?;
        let availability = if live.is_none_or(|terminal| takes_a_wake(&machine.herdr, &terminal)) {
            SlotAvailability::Open
        } else {
            SlotAvailability::TerminalInUse { retry_at: now_secs.saturating_add(TERMINAL_RETRY_SECS) }
        };
        Ok((availability, CooldownState::Ready))
    }

    /// Sends `wake` to the archon's terminal, or keeps it for the next time when the operator types there.
    fn deliver(
        &mut self,
        services: ArchonServices<'_>,
        archon: &ArchonConfig,
        wake: UnsentWake,
        now_secs: u64,
    ) -> Result<Option<RouteOutcome>> {
        match self.send(services, archon, &wake, now_secs) {
            Ok(Sent::Delivered) => Ok(None),
            Ok(Sent::StillWaiting) => {
                self.unsent.insert(archon.name.clone(), wake);
                Ok(None)
            }
            Err(err) => {
                let spec = spec_from_config(archon);
                self.settle_unsent(services, &spec, &wake.batch, err.to_string(), now_secs).map(Some)
            }
        }
    }

    /// Types `wake` into the archon's terminal, or starts the terminal with it when none is live or the live one was started
    /// with other settings. Records the start of the wake first, so that a daemon that dies here leaves none that the next
    /// one sends again.
    fn send(
        &mut self,
        services: ArchonServices<'_>,
        archon: &ArchonConfig,
        wake: &UnsentWake,
        now_secs: u64,
    ) -> Result<Sent> {
        let ArchonServices { store, runtime_state, .. } = services;
        let UnsentWake { batch, candidate, envelope } = wake;
        let machine = self.site.machine.current();
        let herdr = &machine.herdr;
        let live = herdr.live_archon_terminal(&archon.name)?;
        if live.as_ref().is_some_and(|terminal| !takes_a_wake(herdr, terminal))
            || !self.serves_model_of(candidate, services.config)?
        {
            return Ok(Sent::StillWaiting);
        }
        // The daemon records each worktree before the alarm that wakes for it, and the wake is claimed by now.
        let worktrees = services.ledger.archon_worktrees()?;
        let launch = SessionLaunch::new(self.launch_site(services.config, &worktrees), archon, candidate)?;
        let text = wake_text(launch.folder(), envelope)?;
        if let Some(terminal) = live.filter(|terminal| terminal.was_started_as(&launch.hash)) {
            let cost_microusd = counted_cost(store, runtime_state, &archon.name)?;
            store.record_wake_start(&batch.batch_id, Some(WakeStart { turns: terminal.turns, cost_microusd }))?;
            let started = Instant::now();
            let keep_waiting = || started.elapsed() < SEND_PATIENCE && !self.shutdown.requested();
            match herdr.send_while(&terminal.address, &text, keep_waiting) {
                Ok(Sent::StillWaiting) => {
                    store.record_wake_start(&batch.batch_id, None)?;
                    return Ok(Sent::StillWaiting);
                }
                // The operator closed the terminal in between.
                Err(Error::TerminalGone(_)) => {}
                delivered_or_failed => return delivered_or_failed,
            }
        }
        store.record_wake_start(&batch.batch_id, Some(WakeStart::default()))?;
        let stored = store.get_agent(&archon.name)?;
        let resumed = stored.as_ref().and_then(|stored| stored.session_on(&candidate.harness));
        self.start(services, archon, &launch, Some(&text), resumed, now_secs)?;
        Ok(Sent::Delivered)
    }

    /// Starts the archon's terminal in place of an earlier one, and returns its address.
    fn start(
        &self,
        services: ArchonServices<'_>,
        archon: &ArchonConfig,
        launch: &SessionLaunch<'_>,
        wake: Option<&str>,
        resumed: Option<&str>,
        now_secs: u64,
    ) -> Result<String> {
        let machine = self.site.machine.current();
        if let Some(earlier) = machine.herdr.archon_terminal(&archon.name)? {
            machine.herdr.kill_and_remove(&earlier.address)?;
        }
        // Clear the dead terminal's reported session and process cost so the new terminal never inherits them.
        services.runtime_state.forget_sessions(&archon.name)?;
        let address = launch.start(&machine.herdr, wake, resumed)?;
        let binding = SessionBinding {
            terminal_address: Some(address.clone()),
            session_id: resumed.map(str::to_owned),
            harness: Some(launch.candidate().harness.clone()),
            model: Some(launch.candidate().model.clone()),
            updated_at: now_secs,
        };
        services.store.update_session(&archon.name, &binding)?;
        Ok(address)
    }

    /// Returns the address of the terminal of `archon`. Without a live one, it starts one that resumes the archon's session
    /// and waits. Returns `None` while the server of the archon's model starts, or while the wake of a closed terminal is
    /// not settled. The caller asks again.
    ///
    /// # Errors
    ///
    /// Returns an error when the config has no such archon or no model for it, or its terminal does not start.
    pub(crate) fn open_terminal(
        &mut self,
        services: ArchonServices<'_>,
        archon: &str,
        now_secs: u64,
    ) -> Result<Option<String>> {
        let ArchonServices { config, store, runtime_state, .. } = services;
        let configured = config.archons.iter().find(|configured| configured.name == archon);
        let configured = configured.ok_or_else(|| Error::Validation(format!("the config has no archon `{archon}`")))?;
        if let Some(live) = self.site.machine.current().herdr.live_archon_terminal(archon)? {
            return Ok(Some(live.address));
        }
        // A new terminal would hide that the one of this wake closed.
        if running_wake(store, archon)?.is_some_and(|batch| batch.start.is_some()) {
            return Ok(None);
        }
        let hour = regina_hour(now_secs);
        let candidate = match select_persistent_candidate(config, archon, hour, runtime_state, now_secs)? {
            CandidateSelection::Ready(candidate) => Some(candidate),
            // The operator can read an archon whose harness cools down.
            CandidateSelection::Blocked(_) => config.archon_candidates(archon, hour).into_iter().next(),
        };
        let candidate =
            candidate.ok_or_else(|| Error::Config(format!("no [[role_slots]] candidate available for `{archon}`")))?;
        if !self.serves_model_of(&candidate, config)? {
            return Ok(None);
        }
        let stored = store.ensure_agent(archon, spec_from_config(configured).lifecycle, now_secs)?;
        let worktrees = services.ledger.archon_worktrees()?;
        let launch = SessionLaunch::new(self.launch_site(config, &worktrees), configured, &candidate)?;
        self.start(services, configured, &launch, None, stored.session_on(&candidate.harness), now_secs).map(Some)
    }

    fn launch_site<'a>(&'a self, config: &'a DaemonConfig, worktrees: &'a [ArchonWorktree]) -> LaunchSite<'a> {
        let ArchonSite { config_path, sandbox_host, machine_env, .. } = &self.site;
        LaunchSite { config, config_path: config_path.as_deref(), host: sandbox_host, machine_env, worktrees }
    }

    /// Returns whether the model of `candidate` can answer. Only one on a local server may have to start first.
    fn serves_model_of(&mut self, candidate: &ArchonModelCandidate, config: &DaemonConfig) -> Result<bool> {
        let entry = strata_model_for(&config.strata, &candidate.harness, &candidate.model);
        entry.map_or(Ok(true), |entry| self.site.local_models.is_ready(entry))
    }

    /// Settles the running wake of `spec` if its turn is over.
    fn settle_wake_of(
        &self,
        services: ArchonServices<'_>,
        spec: &ArchonSpec,
        now_secs: u64,
    ) -> Result<Option<RouteOutcome>> {
        let ArchonServices { store, .. } = services;
        let Some(batch) = running_wake(store, &spec.name)? else {
            if store.get_agent(&spec.name)?.is_some_and(|agent| agent.state.is_busy()) {
                store.set_agent_state(&spec.name, ArchonState::Sleeping, None, now_secs)?;
            }
            return Ok(None);
        };
        if self.unsent.contains_key(&spec.name) {
            return Ok(None);
        }
        let Some(start) = batch.start else {
            let why = "the wake did not reach the archon's terminal".to_owned();
            return self.settle_unsent(services, spec, &batch, why, now_secs).map(Some);
        };
        let delivery = self.finished_turn(services, &batch, start, now_secs)?;
        delivery.map(|delivery| self.settle(services, spec, &batch, &delivery, now_secs)).transpose()
    }

    /// Returns how the turn of `batch` went, or `None` while it runs. Closes the terminal when the archon cannot go on in it.
    fn finished_turn(
        &self,
        services: ArchonServices<'_>,
        batch: &WakeBatchRecord,
        start: WakeStart,
        now_secs: u64,
    ) -> Result<Option<WakeTurnDelivery>> {
        let ArchonServices { config, store, runtime_state, .. } = services;
        let archon = &batch.agent_name;
        let machine = self.site.machine.current();
        let herdr = &machine.herdr;
        let terminal = herdr.archon_terminal(archon)?;
        let stored = store.get_agent(archon)?;
        let harness = terminal.as_ref().and_then(ArchonTerminal::harness).map(str::to_owned);
        let harness = harness.or_else(|| stored.as_ref()?.session_harness.clone());
        // Twice the stall time of the harness: the time before a nudge and the time after it.
        let stall_minutes = harness.as_deref().map_or(0, |name| config.stall_minutes(name)).saturating_mul(2);
        let turn = WatchedTurn {
            terminal: terminal.as_ref(),
            fired_at: batch.fired_at,
            start,
            last_entry: runtime_state.agent_readings()?.last_entries.get(archon).copied(),
            watched_since: self.watched_since.unwrap_or(now_secs),
            stall_secs: stall_minutes.saturating_mul(60),
        };
        let progress = turn.progress(now_secs);
        let live = terminal.as_ref().filter(|terminal| terminal.is_live());
        let (mut outcome, mut error_text) = match &progress {
            TurnProgress::Running => return Ok(None),
            TurnProgress::Ended => (TurnOutcome::Success, None),
            // Closing the terminal would lose what the operator types there.
            TurnProgress::Stalled { .. }
                if live.and_then(|terminal| draft_in(herdr, terminal)).is_some_and(|draft| !draft.is_empty()) =>
            {
                return Ok(None);
            }
            TurnProgress::Failed { why } | TurnProgress::Stalled { why } => {
                (TurnOutcome::Error, Some(with_last_line(why, herdr, terminal.as_ref())))
            }
        };
        let limit = live.and_then(|terminal| herdr.archon_usage_limit(terminal));
        if let Some(limit) = &limit {
            (outcome, error_text) = (TurnOutcome::RateLimited, Some(limit.notice.clone()));
        }
        let session = runtime_state.newest_own_session(archon)?;
        let (usage, context_tokens) =
            session.as_ref().map(|session| turn_usage(services, session, batch)).unwrap_or_default();
        let session_works = turn.session_works();
        let stored_session = stored.as_ref().and_then(|agent| agent.active_session_id.clone());
        let session_id = session.map(|session| session.session_id).or(stored_session);
        let counted = runtime_state.session_cost(archon)?;
        let delivery = WakeTurnDelivery {
            session_id: session_id.filter(|_| session_works),
            terminal_address: live.map(|terminal| terminal.address.clone()),
            harness,
            model: terminal.as_ref().and_then(ArchonTerminal::model).map(str::to_owned),
            usage,
            context_tokens: context_tokens.unwrap_or_else(|| stored.map_or(0, |agent| agent.last_context_tokens)),
            cost_microusd: counted.map_or(0, |counted| start.cost_until(counted)),
            outcome,
            error_text,
            rate_limit_resets_at: limit.and_then(|limit| limit.resets_at),
        };
        // Leave no terminal that would take the retry and do nothing with it.
        let is_stuck = matches!(progress, TurnProgress::Stalled { .. }) || !session_works;
        if delivery.outcome == TurnOutcome::Error
            && is_stuck
            && let Some(terminal) = live
        {
            herdr.kill_and_remove(&terminal.address)?;
        }
        Ok(Some(delivery))
    }

    /// Settles a wake that never reached the archon as failed. The archon keeps its session.
    fn settle_unsent(
        &self,
        services: ArchonServices<'_>,
        spec: &ArchonSpec,
        batch: &WakeBatchRecord,
        why: String,
        now_secs: u64,
    ) -> Result<RouteOutcome> {
        let stored = services.store.ensure_agent(&spec.name, spec.lifecycle, now_secs)?;
        let delivery = WakeTurnDelivery {
            session_id: stored.active_session_id,
            terminal_address: stored.terminal_address,
            harness: stored.session_harness,
            model: stored.session_model,
            usage: TurnUsage::default(),
            context_tokens: stored.last_context_tokens,
            cost_microusd: 0,
            outcome: TurnOutcome::Error,
            error_text: Some(why),
            rate_limit_resets_at: None,
        };
        self.settle(services, spec, batch, &delivery, now_secs)
    }

    fn settle(
        &self,
        services: ArchonServices<'_>,
        spec: &ArchonSpec,
        batch: &WakeBatchRecord,
        delivery: &WakeTurnDelivery,
        now_secs: u64,
    ) -> Result<RouteOutcome> {
        let ArchonServices { config, store, divining, ledger, runtime_state, .. } = services;
        reconcile_board_replies(store, divining, &spec.name, &batch.batch_id, batch.fired_at, now_secs)?;
        // A turn that failed keeps its items, which go back to the queue.
        if delivery.outcome == TurnOutcome::Success {
            close_pull_request_items(store, &spec.name, &batch.batch_id, now_secs)?;
        }
        let timing = SettleTiming { now_secs, default_cooldown_end: config.default_cooldown_end(now_secs) };
        let outcome = self.router.settle_wake(store, spec, batch, delivery, runtime_state, timing)?;
        if delivery.outcome == TurnOutcome::RateLimited
            && let Some(harness) = &delivery.harness
        {
            // An archon turn reaches the daemon log as plain text, which stores nothing, so record its limit here, once
            // the batch is settled. A failed write then strands no items, and the turn keeps its outcome.
            let limit = UsageLimitObservation { harness: harness.clone(), resets_at: delivery.rate_limit_resets_at };
            if let Err(err) = ledger.record_usage_limit(&limit, now_secs) {
                services.log_failure("record a usage limit", &err);
            }
        }
        Ok(outcome)
    }

    /// Returns whether `outcome` says something new about `archon`. The same hold comes back every time the runner looks.
    fn is_news(&mut self, archon: &str, outcome: &RouteOutcome) -> bool {
        match outcome {
            RouteOutcome::Held { reason, retry_at } => {
                self.held.insert(archon.to_owned(), (*reason, *retry_at)) != Some((*reason, *retry_at))
            }
            RouteOutcome::Slept { .. } | RouteOutcome::Dispatched { .. } => {
                self.held.remove(archon);
                true
            }
        }
    }

    /// Returns the value of `outcome`, or logs why `call` failed unless the last failure of the same call was the same.
    fn logged<T>(&mut self, services: ArchonServices<'_>, call: &str, outcome: Result<T>) -> Option<T> {
        record_new_failure(services.log, call, &outcome, self.failing.entry(call.to_owned()).or_default());
        outcome.ok()
    }
}

/// Returns the wake of `archon` whose turn is not settled yet. An archon has at most one.
fn running_wake(store: &SwarmStore, archon: &str) -> Result<Option<WakeBatchRecord>> {
    Ok(store.recent_batches(archon, 1)?.pop().filter(|batch| batch.outcome == BatchOutcome::Running))
}

fn archon_names(config: &DaemonConfig) -> BTreeSet<String> {
    config.archons.iter().map(|archon| archon.name.clone()).collect()
}

/// Stores the session that `archon` last reported as the one that its next terminal resumes.
fn store_newest_session(store: &SwarmStore, state: &InMemorySwarmState, archon: &str, now_secs: u64) -> Result<()> {
    let (Some(session), Some(stored)) = (state.newest_own_session(archon)?, store.get_agent(archon)?) else {
        return Ok(());
    };
    if stored.active_session_id.as_ref() == Some(&session.session_id) {
        return Ok(());
    }
    store.update_session(
        archon,
        &SessionBinding {
            terminal_address: stored.terminal_address,
            session_id: Some(session.session_id),
            harness: Some(session.harness.as_str().to_owned()),
            model: stored.session_model,
            updated_at: now_secs,
        },
    )
}

/// Returns what the session of `archon` has cost by now. A daemon that just started has heard no count yet, so it takes the
/// one at the end of the last wake.
fn counted_cost(store: &SwarmStore, state: &InMemorySwarmState, archon: &str) -> Result<u64> {
    if let Some(counted) = state.session_cost(archon)? {
        return Ok(counted);
    }
    let last = store.recent_batches(archon, 2)?.into_iter().find_map(|batch| Some((batch.start?, batch.cost_microusd)));
    Ok(last.map_or(0, |(start, cost)| start.cost_microusd.saturating_add(cost)))
}

/// Returns the tokens of the turn of `batch` in `session`, and how many are in its context after the turn. The second is
/// `None` when the turn asked the model for nothing.
fn turn_usage(
    services: ArchonServices<'_>,
    session: &ReportedSession,
    batch: &WakeBatchRecord,
) -> (TurnUsage, Option<u64>) {
    let requests = requests_since(session.harness, &session.transcript, batch.fired_at).unwrap_or_else(|err| {
        services.log_failure(&format!("read the transcript of archon `{}`", batch.agent_name), &Error::Io(err));
        Vec::new()
    });
    let usage = requests.iter().fold(TurnUsage::default(), |sum, request| TurnUsage {
        input_tokens: sum.input_tokens + request.input_tokens + request.cache_write_tokens,
        cache_read_tokens: sum.cache_read_tokens + request.cache_read_tokens,
        output_tokens: sum.output_tokens + request.output_tokens,
    });
    let context =
        requests.first().map(|it| it.input_tokens + it.cache_write_tokens + it.cache_read_tokens + it.output_tokens);
    (usage, context)
}

/// Returns `why` with the last line that `terminal` shows, which often holds the harness's own reason.
fn with_last_line(why: &str, herdr: &HerdrAdapter, terminal: Option<&ArchonTerminal>) -> String {
    match terminal.and_then(|terminal| herdr.last_line(&terminal.address)) {
        Some(line) => format!("{why}. Its screen ends with: {line}"),
        None => why.to_owned(),
    }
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
        let retry_at = next_check(since, now_secs);
        return Ok(CandidateSelection::Blocked((SlotAvailability::AtMemoryLimit { retry_at }, CooldownState::Ready)));
    }
    let retry_at = next_check(0, now_secs);
    let candidates = config.archon_candidates(agent_name, current_hour);
    if candidates.is_empty() {
        return Ok(CandidateSelection::Blocked((SlotAvailability::Full { retry_at }, CooldownState::Ready)));
    }
    let cooldowns = runtime_state.cooldowns(now_secs)?;
    let mut first_cooling = None;
    for candidate in candidates {
        // A cooldown of the whole harness comes first in the list.
        let cooling = cooldowns.iter().find(|cooldown| {
            cooldown.harness == candidate.harness
                && cooldown.model.as_ref().is_none_or(|model| *model == candidate.model)
        });
        let Some(&Cooldown { until, ref model, .. }) = cooling else {
            return Ok(CandidateSelection::Ready(candidate));
        };
        first_cooling.get_or_insert(match model {
            None => CooldownState::HarnessCooling { until },
            Some(_) => CooldownState::ModelCooling { until },
        });
    }
    Ok(CandidateSelection::Blocked((SlotAvailability::Open, first_cooling.unwrap_or(CooldownState::Ready))))
}

/// Returns when a blocked archon asks again, in steps of [`BLOCKED_RETRY_SECS`] from `since`. Every check in one step
/// names the same time, because the router counts a refused wake again whenever the time changes.
const fn next_check(since: u64, now_secs: u64) -> u64 {
    let elapsed = now_secs.saturating_sub(since);
    now_secs.saturating_add(BLOCKED_RETRY_SECS - elapsed % BLOCKED_RETRY_SECS)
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

#[cfg(test)]
mod tests;
