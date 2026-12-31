//! Connects the daemon to its interface over Cap'n Proto RPC: hosts `divining.sock`, `swarm.sock`, and `factory.sock`
//! on one dedicated `LocalSet` thread, streams logs via `LogStream::subscribe`, snapshots the board/swarm/graphs via
//! `FeedViewer`, `SwarmObserver`, and `GraphViewer`, and routes operator actions via `FeedViewer` and `DaemonControl`.

use std::cell::RefCell;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use capnp::capability::Rc;
use egregore_client::{
    SwarmSnapshot, decode_log_record, rpc_all_graph_snapshots, rpc_get_spec, rpc_get_thread, rpc_hold,
    rpc_list_archons, rpc_ranked_feed, rpc_record_engagement, rpc_reply, rpc_request_shutdown, rpc_revise_spec,
    rpc_set_polling_state, rpc_set_reaction, rpc_submit_verdict, rpc_subscribe_logs, rpc_swarm_snapshot,
};
use egregore_contracts::ids::{BoardId, ThreadId};
use egregore_contracts::operator_name;
use egregore_contracts::xdg::{agent_swarm_socket_path, runtime_socket_path};
use egregore_contracts::{LogBlock, StructuredLog, divining_capnp as dc, factory_capnp as fc, swarm_capnp as sc};
use egregore_divining_domain::{
    AttachmentId, AttachmentPayload, AuthorRole, EngagementKind, FileChange, HeldAction, NewEngagementEvent, NewReply,
    NewVerdict, ReactionKind, ReactionTarget, RemindWhen, ThreadDetail, ThreadFilter, ThreadStatus, Urgency,
    VerdictKind,
};
use egregore_divining_rank::RankedThread;
use egregore_divining_server::{HeldAnswers, HeldFailure, StoreHandle, spawn_divining_uds_server};
use egregore_divining_store::DiviningStore;
use egregore_factory_graph::{CallerViewers, GraphRegistry, spawn_factory_uds_server};
use egregore_factory_rules::aeon::InterfaceMode;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, StructuredDaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_workflows::work_registry::WorkRegistry;
use egregore_interface::{
    Agents, BoardAttachment, BoardAttachmentKind, BoardEngagement, BoardFeedItem, BoardMessage, BoardReaction,
    BoardRemindWhen, BoardRequestedFile, BoardSpeaker, BoardStatus, BoardThreadDetail, BoardUrgency, BoardVerdict,
    Command, EngagementEventKind, Interface, LastPass, LogLine, ModeChoice, Operator, ResolvedVerdict, Settings,
    Snapshot, Update, UsageLimit, UsageLimits,
};
use egregore_ipc::rpc::UdsServerHandle;
use egregore_swarm_runtime::daemon_log::{LogHub, StructuredLogWriter};
use egregore_swarm_runtime::herdr::BoardSockets;
use egregore_swarm_runtime::sandbox::SandboxHost;
use egregore_swarm_runtime::secrets::Terminal;
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_server::{AgentSwarmIdentity, SwarmHandle, spawn_agent_swarm_uds_server, spawn_swarm_uds_server};
use jiff::tz::TimeZone;
use oneironautics::log::default_db_path;
use oneironautics::usage::RoleOutput;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, LocalSet};

use crate::agent_sockets::{self, AgentServices, MintRequest, serve_agent_sockets};
use crate::approvals::ApprovalWriter;
use crate::credentials::unlock_question;
use crate::held_secrets::HeldSecrets;
use crate::issue_control::{IssueControl, IssueControlSources, IssueStates, PausedAgents};
use crate::issue_desk::IssueDesks;
use crate::key_desk::KeyDesk;
use crate::live_machine::Live;
use crate::metrics_viewer::{MetricsSources, metrics_viewer_client};
use crate::needed_secrets::SecretNeed;
use crate::operator_bridge::{BridgeThread, OperatorBridge};
use crate::operator_login::OperatorLogins;
use crate::pickup_viewer::{PickupSources, pickup_viewer_client};
use crate::pull_request_control::{PullRequestControl, PullRequestControlSources};
use crate::rpc::{call, call_if_live};
use crate::snag_desk::SnagDesks;
use crate::usage_viewer::{UsageSources, usage_viewer_client};
use crate::wiring::{daemon_config_path, now_epoch_secs};
use crate::work_viewer::{WorkSources, work_viewer_client};
use crate::worktree_desk::WorktreeDesks;

/// How often the feed snapshots the ranked board, swarm counts, and dependency graphs.
const FEED_EVERY: Duration = Duration::from_secs(2);
/// How often the daemon asks the store to learn feed weights. The store runs at most one pass a day.
const CHECK_LEARNING_EVERY: Duration = Duration::from_secs(60 * 60);
/// How often the daemon prunes the attention log.
const PRUNE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// How far ahead a time has to be before the interface shows its date.
const DAY_SECS: u64 = 24 * 60 * 60;

/// Socket paths hosted by [`DaemonRpcHost`].
#[derive(Debug, Clone)]
pub(crate) struct RpcSockets {
    pub(crate) divining: PathBuf,
    pub(crate) swarm: PathBuf,
    pub(crate) aeon_swarm: PathBuf,
    pub(crate) factory: PathBuf,
}

impl RpcSockets {
    fn in_runtime_dir() -> Result<Self> {
        Ok(Self {
            divining: runtime_socket_path("divining")?,
            swarm: runtime_socket_path("swarm")?,
            aeon_swarm: agent_swarm_socket_path("aeon")?,
            factory: runtime_socket_path("factory")?,
        })
    }

    fn ask_divining<T>(&self, op: impl AsyncFnOnce(dc::divining_service::Client) -> Result<T>) -> Answer<T> {
        call(&self.divining, op).map_err(|err| err.to_string())
    }

    fn ask_swarm<T>(&self, op: impl AsyncFnOnce(sc::swarm_service::Client) -> Result<T>) -> Answer<T> {
        call(&self.swarm, op).map_err(|err| err.to_string())
    }

    fn ask_factory<T>(&self, op: impl AsyncFnOnce(fc::factory_service::Client) -> Result<T>) -> Answer<T> {
        call(&self.factory, op).map_err(|err| err.to_string())
    }
}

/// A subsystem's answer to the interface, or why it could not give one, as the interface shows it.
type Answer<T> = std::result::Result<T, String>;

/// What the daemon last read, for the viewers that `factory.sock` hands out.
pub(crate) struct FactoryReadings {
    pub(crate) graphs: GraphRegistry,
    pub(crate) work: WorkRegistry,
    /// What each role wrote in the last week.
    pub(crate) output: Live<Vec<RoleOutput>>,
}

/// What the operator's actions reach outside the daemon: the trackers of the projects, the agents of paused issues, and
/// the forges as the operator.
pub(crate) struct OperatorReach {
    pub(crate) issue_states: IssueStates,
    pub(crate) agents: PausedAgents,
    pub(crate) logins: OperatorLogins,
}

/// Single `tokio` current-thread + `LocalSet` host serving `divining.sock`, `swarm.sock`, and `factory.sock`,
/// plus the board's timed work.
pub(crate) struct DaemonRpcHost {
    sockets: RpcSockets,
    stop: Option<oneshot::Sender<()>>,
    join: Option<thread::JoinHandle<()>>,
    board_sockets: BoardSockets,
    _bridge: BridgeThread,
}

impl DaemonRpcHost {
    /// Starts the subsystem RPC servers and the daemon's board workers on one shared `LocalSet` thread.
    ///
    /// # Errors
    ///
    /// Returns database, config, or I/O errors if any store or socket cannot be started.
    pub(crate) fn start(
        db_path: &Path,
        issue_config: Live<DaemonConfig>,
        bridge: Live<Option<OperatorBridge>>,
        swarm: SwarmHandle,
        readings: FactoryReadings,
        OperatorReach { issue_states, agents, logins }: OperatorReach,
        log: &Arc<FaceLog>,
    ) -> Result<Self> {
        let sockets = RpcSockets::in_runtime_dir()?;
        let divining = StoreHandle::spawn(DiviningStore::open(db_path)?);
        let bridge = BridgeThread::start(bridge, divining.clone(), Arc::clone(log))?;
        let (board_sockets, mint_requests) = agent_sockets::channel();
        let desks = Arc::new(IssueDesks::new(
            db_path.to_path_buf(),
            issue_config.clone(),
            Arc::clone(&swarm.list_terminals),
            Arc::<FaceLog>::clone(log),
        ));
        let worktrees = Arc::new(WorktreeDesks::for_machine(db_path.to_path_buf(), issue_config.clone())?);
        let snags = Arc::new(SnagDesks::new(
            db_path.to_path_buf(),
            issue_config.clone(),
            Arc::clone(&swarm.list_terminals),
            Arc::<FaceLog>::clone(log),
        ));
        let FactoryReadings { graphs, work, output } = readings;
        let issues = IssueControlSources {
            registry: work.clone(),
            swarm: swarm.clone(),
            db_path: db_path.to_path_buf(),
            issue_states,
            agents,
        };
        let pull_requests = PullRequestControlSources {
            registry: work.clone(),
            swarm: swarm.clone(),
            db_path: db_path.to_path_buf(),
            logins,
        };
        let usage = UsageSources { config: issue_config.clone(), state: swarm.state.clone(), output };
        let home = SandboxHost::for_machine()?.home;
        let work = WorkSources {
            registry: work,
            state: swarm.state.clone(),
            divining: divining.clone(),
            db_path: db_path.to_path_buf(),
            config: issue_config.clone(),
            home: home.clone(),
        };
        let metrics = MetricsSources {
            divining: divining.clone(),
            db_path: db_path.to_path_buf(),
            memory_path: default_db_path().map_err(|err| Error::Config(err.to_string()))?,
            config: issue_config.clone(),
            home,
            zone: TimeZone::system(),
        };
        let pickup = PickupSources::new(issue_config.clone(), db_path.to_path_buf());
        let host = RpcThread {
            sockets: sockets.clone(),
            divining,
            desks,
            worktrees,
            snags,
            config: issue_config,
            swarm,
            graphs,
            work,
            usage,
            metrics,
            issues,
            pull_requests,
            pickup,
            mint_requests,
            log: Arc::clone(log),
        };
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let join = thread::Builder::new()
            .name("egregore-rpc".to_owned())
            .spawn(move || host.run(&ready_tx, stop_rx))
            .map_err(|err| Error::Config(format!("failed to spawn rpc thread: {err}")))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self { sockets, stop: Some(stop_tx), join: Some(join), board_sockets, _bridge: bridge }),
            Ok(Err(err)) => Err(err),
            Err(err) => Err(Error::Config(format!("rpc thread exited before ready: {err}"))),
        }
    }

    pub(crate) fn sockets(&self) -> &RpcSockets {
        &self.sockets
    }

    /// Returns the minter that gives each launched agent its own `divining` socket.
    pub(crate) fn board_sockets(&self) -> BoardSockets {
        self.board_sockets.clone()
    }
}

impl Drop for DaemonRpcHost {
    fn drop(&mut self) {
        if let Some(tx) = self.stop.take()
            && tx.send(()).is_err()
        {
            // Receiver already stopped.
        }
        if let Some(join) = self.join.take() {
            drop(join.join());
        }
    }
}

/// What the RPC thread hosts: the subsystem sockets and the daemon's board workers.
struct RpcThread {
    sockets: RpcSockets,
    divining: StoreHandle,
    desks: Arc<IssueDesks>,
    worktrees: Arc<WorktreeDesks>,
    snags: Arc<SnagDesks>,
    config: Live<DaemonConfig>,
    swarm: SwarmHandle,
    graphs: GraphRegistry,
    work: WorkSources,
    usage: UsageSources,
    metrics: MetricsSources,
    issues: IssueControlSources,
    pull_requests: PullRequestControlSources,
    pickup: PickupSources,
    mint_requests: UnboundedReceiver<MintRequest>,
    log: Arc<FaceLog>,
}

impl RpcThread {
    /// Serves until `stop` fires, first telling `ready` whether every socket bound. A dropped stop sender also means
    /// stop.
    fn run(self, ready: &std::sync::mpsc::Sender<Result<()>>, stop: oneshot::Receiver<()>) {
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(err) => {
                drop(ready.send(Err(Error::Config(format!("failed to start rpc runtime: {err}")))));
                return;
            }
        };
        LocalSet::new().block_on(&rt, async move {
            let held = held_answers(self.divining.clone(), self.config.clone(), Arc::clone(&self.log));
            let issues = IssueControl::new(self.issues);
            let pull_requests = PullRequestControl::new(self.pull_requests);
            let services = AgentServices {
                store: self.divining.clone(),
                desks: self.desks,
                worktrees: self.worktrees,
                snags: self.snags,
                config: self.config,
                state: self.swarm.state.clone(),
            };
            let workers = Workers::spawn(services, &self.swarm, self.mint_requests, &self.log);
            let mut servers = Servers::default();
            let viewers = CallerViewers {
                work: work_viewer_client(self.work),
                usage: usage_viewer_client(self.usage),
                metrics: metrics_viewer_client(self.metrics),
                issues: issues.client(),
                pull_requests: pull_requests.client(),
                pickup: pickup_viewer_client(self.pickup),
            };
            let factory = (self.graphs, viewers);
            let bound = servers.bind(&self.sockets, self.divining, held.clone(), self.swarm, factory);
            if bound.is_ok() {
                // The bound `divining.sock` shows that no other daemon runs, so what waits is left by one that is gone.
                held.open().await;
                issues.open().await;
                pull_requests.open().await;
                drop(ready.send(Ok(())));
                drop(stop.await);
                // Apply the answers before the workers stop, so that a slow one does not delay them.
                held.finish().await;
                issues.finish().await;
                pull_requests.finish().await;
            }
            workers.stop().await;
            servers.shutdown().await;
            // Report a failed start only now: the caller exits on it, which would cut this shutdown short.
            if let Err(err) = bound {
                drop(ready.send(Err(err)));
            }
        });
    }
}

/// Returns the board answers this daemon holds, each for the `undo_secs` in force when it arrives.
fn held_answers(store: StoreHandle, config: Live<DaemonConfig>, log: Arc<FaceLog>) -> HeldAnswers {
    let undo_time = move || config.current().undo_secs.as_duration();
    HeldAnswers::new(store, undo_time, move |failure| {
        let event = match failure {
            HeldFailure::NotApplied { thread_id, reason } => {
                DaemonEvent::AnswerNotApplied { thread: thread_id.as_str(), reason }
            }
            HeldFailure::Store(error) => DaemonEvent::CallFailed { repo: None, call: "hold a board answer", error },
        };
        // A log that cannot record has nowhere left to report to.
        drop(log.record(&event));
    })
}

/// The subsystem sockets the RPC thread serves. They shut down in the reverse of the order they were bound.
#[derive(Default)]
struct Servers(Vec<UdsServerHandle>);

impl Servers {
    /// Binds each subsystem's socket in turn, stopping at the first that fails. The ones bound before it stay held for
    /// [`Servers::shutdown`].
    fn bind(
        &mut self,
        sockets: &RpcSockets,
        divining: StoreHandle,
        held: HeldAnswers,
        swarm: SwarmHandle,
        (graphs, viewers): (GraphRegistry, CallerViewers),
    ) -> Result<()> {
        self.0.push(spawn_divining_uds_server(&sockets.divining, divining, held)?);
        self.0.push(spawn_swarm_uds_server(&sockets.swarm, swarm.clone())?);
        self.0.push(spawn_agent_swarm_uds_server(&sockets.aeon_swarm, swarm, AgentSwarmIdentity::aeon())?);
        self.0.push(spawn_factory_uds_server(&sockets.factory, graphs, viewers)?);
        Ok(())
    }

    async fn shutdown(self) {
        for server in self.0.into_iter().rev() {
            server.shutdown().await;
        }
    }
}

/// The daemon's background work beside the subsystem sockets.
#[derive(Default)]
struct Workers {
    /// Tasks told to stop, so they can finish the work in hand.
    stoppable: Vec<(oneshot::Sender<()>, JoinHandle<()>)>,
    /// Timed loops with nothing in hand worth finishing.
    abortable: Vec<JoinHandle<()>>,
}

impl Workers {
    fn spawn(
        services: AgentServices,
        swarm: &SwarmHandle,
        mint_requests: UnboundedReceiver<MintRequest>,
        log: &Arc<FaceLog>,
    ) -> Self {
        let daemon_log: Arc<dyn DaemonLog + Send + Sync> = Arc::<FaceLog>::clone(log);
        let terminals = &swarm.list_terminals;
        let divining = services.store.clone();
        let worktrees = Arc::clone(&services.worktrees);
        let mut workers = Self::default();
        workers.abortable.push(tokio::task::spawn_local(prune_attention(divining.clone(), Arc::clone(log))));
        workers.abortable.push(tokio::task::spawn_local(learn_from_attention(divining.clone(), Arc::clone(log))));
        workers.spawn_stoppable(|stopped| {
            serve_agent_sockets(services, swarm.clone(), mint_requests, stopped, Arc::clone(log))
        });
        workers.abortable.push(tokio::task::spawn_local(deliver_news(
            divining.clone(),
            swarm.clone(),
            Arc::clone(&daemon_log),
        )));
        let writer =
            ApprovalWriter::new(divining, Arc::clone(terminals), Arc::new(move || worktrees.recorded()), daemon_log);
        workers.spawn_stoppable(|stopped| writer.run(stopped));
        workers
    }

    fn spawn_stoppable<F: Future<Output = ()> + 'static>(&mut self, task: impl FnOnce(oneshot::Receiver<()>) -> F) {
        let (stop, stopped) = oneshot::channel();
        self.stoppable.push((stop, tokio::task::spawn_local(task(stopped))));
    }

    async fn stop(self) {
        for task in &self.abortable {
            task.abort();
        }
        for (stop, task) in self.stoppable {
            if stop.send(()).is_err() {
                // The task ended on its own and logged why.
            }
            drop(task.await);
        }
        for task in self.abortable {
            drop(task.await);
        }
    }
}

/// Starts a pass whenever someone asks, answers, or rules on the board, so agents hear of it now and not at the next
/// interval.
async fn deliver_news(divining: StoreHandle, swarm: SwarmHandle, log: Arc<dyn DaemonLog + Send + Sync>) {
    loop {
        divining.news().await;
        if let Err(error) = swarm.request_pass() {
            // A log that cannot record has nowhere left to report to.
            drop(log.record(&DaemonEvent::CallFailed {
                repo: None,
                call: "start a pass for board news",
                error: &error,
            }));
        }
    }
}

/// Learns feed weights from the operator's attention whenever a pass is due, checking at startup and then every
/// [`CHECK_LEARNING_EVERY`].
async fn learn_from_attention(store: StoreHandle, log: Arc<FaceLog>) {
    // Do not sleep for a whole day. The timer stops while the machine sleeps, and a restart resets it.
    let mut tick = tokio::time::interval(CHECK_LEARNING_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if let Err(error) = store.learn_from_attention(now_epoch_secs()).await {
            // A log that cannot record has nowhere left to report to.
            drop(log.record(&DaemonEvent::CallFailed { repo: None, call: "learn from attention", error: &error }));
        }
    }
}

/// Prunes old high-frequency attention rows once a day on the store's worker thread.
async fn prune_attention(store: StoreHandle, log: Arc<FaceLog>) {
    let mut tick = tokio::time::interval(PRUNE_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if let Err(error) = store.prune_high_frequency_attention(now_epoch_secs()).await {
            // A log that cannot record has nowhere left to report to.
            drop(log.record(&DaemonEvent::CallFailed { repo: None, call: "prune the attention log", error: &error }));
        }
    }
}

/// Where the daemon shows its startup and its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Face {
    /// Plain lines in the terminal, as `egregore daemon run` prints them.
    Console,
    /// The full-screen interface, with the aeon beside it.
    Interface,
}

/// Who answers when a password manager has to be unlocked during the start.
pub(crate) enum Unlocker<'a> {
    /// egregore's window, which the daemon runs in.
    Window(&'a KeyDesk),
    /// The operator at this terminal, if it is one.
    Terminal,
}

/// Returns the day or night choice `[interface] interface_mode` makes.
pub(crate) fn mode_choice(daemon_cfg: &DaemonConfig) -> ModeChoice {
    match daemon_cfg.interface.interface_mode {
        InterfaceMode::Auto => ModeChoice::Auto,
        InterfaceMode::Day => ModeChoice::Day,
        InterfaceMode::Night => ModeChoice::Night,
    }
}

/// Reports each startup step: in the interface and `daemon.log`, or only its warnings on the console.
#[derive(Debug)]
pub(crate) enum Steps<'a> {
    Console(&'a FaceLog),
    Interface(Box<Interface>, &'a FaceLog),
}

impl<'a> Steps<'a> {
    /// Takes over the terminal for the interface, or leaves the console as it is.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the interface cannot take the terminal.
    pub(crate) fn open(log: &'a FaceLog, daemon_cfg: &DaemonConfig) -> Result<Self> {
        let FaceLog::Interface(_) = log else {
            return Ok(Self::Console(log));
        };
        let settings = Settings { mode: mode_choice(daemon_cfg) };
        Ok(Self::Interface(Box::new(Interface::enter(&settings)?), log))
    }

    pub(crate) fn begin(&mut self, label: &str, doing: &str) -> Result<()> {
        match self {
            Self::Console(_) => Ok(()),
            Self::Interface(ui, _) => Ok(ui.begin_step(label, doing)?),
        }
    }

    /// Shows startup step `label` as finished, and records it in `daemon.log`.
    pub(crate) fn finish(&mut self, label: &str, text: &str) -> Result<()> {
        match self {
            Self::Console(_) => Ok(()),
            Self::Interface(ui, log) => {
                log.record(&DaemonEvent::StartupStep { step: label, outcome: text })?;
                Ok(ui.finish_step(label, text)?)
            }
        }
    }

    /// Shows a startup warning: on its own line in the interface and in `daemon.log`, or on stderr.
    pub(crate) fn warn(&mut self, text: &str) -> Result<()> {
        match self {
            Self::Console(_) => Ok(writeln!(io::stderr().lock(), "warning: {text}")?),
            Self::Interface(ui, log) => {
                log.record(&DaemonEvent::StartupWarning { warning: text })?;
                Ok(ui.warn("warning", text)?)
            }
        }
    }

    /// Shows a startup problem that stops part of the factory under its own `label`: in the interface and in
    /// `daemon.log`, or on stderr.
    pub(crate) fn alarm(&mut self, label: &str, text: &str) -> Result<()> {
        match self {
            Self::Console(_) => Ok(writeln!(io::stderr().lock(), "{label}: {text}")?),
            Self::Interface(ui, log) => {
                log.record(&DaemonEvent::StartupWarning { warning: &format!("{label}: {text}") })?;
                Ok(ui.warn(label, text)?)
            }
        }
    }

    /// Shows a problem as [`Self::alarm`] does, and records it in `daemon.log` from the console too, where a daemon
    /// without a terminal keeps it.
    pub(crate) fn alarm_on_record(&mut self, label: &str, text: &str) -> Result<()> {
        match self {
            Self::Console(log) => log.record(&DaemonEvent::StartupWarning { warning: &format!("{label}: {text}") }),
            Self::Interface(..) => self.alarm(label, text),
        }
    }

    pub(crate) fn name_aeon(&mut self, terminal: &str) {
        if let Self::Interface(ui, _) = self {
            ui.name_aeon(terminal);
        }
    }

    /// Reads what `needs` name into `secrets`, having `unlocker` answer before a password manager starts. Returns a
    /// warning for each password manager that failed. A stop that `shutdown` carries ends the question.
    pub(crate) fn read_secrets(
        &mut self,
        secrets: &HeldSecrets,
        needs: &[SecretNeed],
        unlocker: &Unlocker<'_>,
        shutdown: &ShutdownSignal,
    ) -> Result<Vec<String>> {
        let terminal = match unlocker {
            Unlocker::Window(desk) => {
                self.unlock_in_window(secrets, needs, desk, shutdown)?;
                Terminal::Absent
            }
            Unlocker::Terminal => Terminal::Stdin(shutdown.clone()),
        };
        if shutdown.requested() {
            return Ok(Vec::new());
        }
        let read = || secrets.read(needs, terminal, |locked| unlock_question(locked, needs));
        match self {
            // The interface hands the terminal back for the question.
            Self::Interface(ui, _) if !secrets.locked(needs).is_empty() => Ok(ui.suspended("Reading secrets.", read)?),
            Self::Console(_) | Self::Interface(..) => Ok(read()),
        }
    }

    /// Has the window ask for each password manager that has to be unlocked, one after the other.
    fn unlock_in_window(
        &mut self,
        secrets: &HeldSecrets,
        needs: &[SecretNeed],
        desk: &KeyDesk,
        shutdown: &ShutdownSignal,
    ) -> Result<()> {
        for locked in secrets.locked(needs) {
            let manager = locked.manager.as_str();
            self.begin(manager, "waiting for you to unlock it or skip it in the window")?;
            desk.ask_in_window(locked.manager, shutdown);
            if shutdown.requested() {
                return Ok(());
            }
            let is_locked = locked.secrets.iter().any(|secret| secrets.why_unread(*secret).is_some());
            self.finish(manager, if is_locked { "stayed locked" } else { "unlocked" })?;
        }
        Ok(())
    }

    /// Returns the interface once startup is over, for the thread that runs it.
    pub(crate) fn into_interface(self) -> Option<Box<Interface>> {
        match self {
            Self::Console(_) => None,
            Self::Interface(ui, _) => Some(ui),
        }
    }
}

/// The daemon log on the console or routed into the shared [`LogHub`] for `LogStream` RPC subscribers.
#[derive(Debug)]
pub(crate) enum FaceLog {
    Console(StructuredLogWriter<io::Stdout>),
    Interface(StructuredLogWriter<io::Sink>),
}

impl FaceLog {
    /// Opens `daemon.log` for `face`, publishing every emitted record into `hub`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the log's directory cannot be created.
    pub(crate) fn open(face: Face, hub: Arc<LogHub>) -> Result<Self> {
        let path = egregore_swarm_runtime::daemon_log::default_path()?;
        Ok(match face {
            Face::Console => Self::Console(StructuredLogWriter::stdout(path)?.with_hub(hub)),
            Face::Interface => Self::Interface(StructuredLogWriter::new(io::sink(), path)?.with_hub(hub)),
        })
    }

    pub(crate) fn structured(&self) -> &dyn StructuredLog {
        match self {
            Self::Console(w) => w,
            Self::Interface(w) => w,
        }
    }
}

impl StructuredLog for FaceLog {
    fn emit(&self, record: &egregore_contracts::LogRecord) -> Result<()> {
        self.structured().emit(record)
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.structured().local_time(epoch_secs)
    }

    fn path(&self) -> Option<&Path> {
        self.structured().path()
    }
}

impl DaemonLog for FaceLog {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        StructuredDaemonLog::new(self.structured()).record(event)
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.structured().local_time(epoch_secs)
    }
}

/// The daemon loop's error stream: stderr on the console, or warnings in the interface's log.
#[derive(Debug)]
pub(crate) enum LoopErrors {
    Console(io::Stderr),
    Interface(Box<InterfaceErrors>),
}

impl Write for LoopErrors {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Console(out) => out.write(bytes),
            Self::Interface(out) => out.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Console(out) => out.flush(),
            Self::Interface(out) => out.flush(),
        }
    }
}

/// The daemon loop's error stream while the interface runs: each line it writes becomes a warning in the log.
#[derive(Debug)]
pub(crate) struct InterfaceErrors {
    lines: Sender<Update>,
    clock: StructuredLogWriter<io::Sink>,
    pending: Vec<u8>,
}

impl InterfaceErrors {
    pub(crate) fn new(lines: Sender<Update>) -> Self {
        Self { lines, clock: StructuredLogWriter::console_only(io::sink()), pending: Vec::new() }
    }
}

impl Write for InterfaceErrors {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(bytes);
        while let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            let text = String::from_utf8_lossy(&line).trim().to_owned();
            if !text.is_empty() {
                let time = self.clock.local_time(now_epoch_secs());
                drop(self.lines.send(Update::Log(LogLine::warning("daemon", &text, &time))));
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Paths used by the RPC-backed feed and operator.
#[derive(Debug, Clone)]
pub(crate) struct Paths {
    pub(crate) config: Option<PathBuf>,
    pub(crate) sockets: RpcSockets,
}

/// Subscribes to `swarm.sock` `LogStream` and forwards live [`egregore_contracts::LogRecord`]s into the TUI update channel.
pub(crate) fn subscribe_logs(swarm_socket: &Path, after_seq: u64, updates: &Sender<Update>, shutdown: &ShutdownSignal) {
    let tx = updates.clone();
    let streamed = call_if_live(swarm_socket, async move |service: sc::swarm_service::Client| {
        let sink: sc::log_sink::Client = capnp_rpc::new_client(UiLogSink { tx, seen: RefCell::new(after_seq) });
        rpc_subscribe_logs(&service, after_seq, sink).await?;
        while !shutdown.requested() {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        Ok(())
    });
    // The interface runs on without live log lines, so a stream that cannot start ends quietly.
    drop(streamed);
}

struct UiLogSink {
    tx: Sender<Update>,
    seen: RefCell<u64>,
}

impl sc::log_sink::Server for UiLogSink {
    async fn on_record(
        self: Rc<Self>,
        params: sc::log_sink::OnRecordParams,
        mut results: sc::log_sink::OnRecordResults,
    ) -> capnp::Result<()> {
        let rec = decode_log_record(params.get()?.get_record()?).map_err(|e| capnp::Error::failed(e.to_string()))?;
        let seq = rec.seq;
        if seq > *self.seen.borrow() {
            *self.seen.borrow_mut() = seq;
            let update = match rec.block {
                LogBlock::None => Some(Update::Log(LogLine::from_record(&rec))),
                LogBlock::PassStart => None,
                LogBlock::PassEnd => Some(Update::PassEnded(LastPass {
                    ended: rec.timestamp.clone(),
                    next: rec.next_pass.clone(),
                    queue: rec.sentences.clone(),
                })),
            };
            if let Some(update) = update {
                drop(self.tx.send(update));
            }
        }
        results.get().init_ack().set_acked_seq(seq);
        Ok(())
    }
}

/// Sends a snapshot of the ranked `divining` board, live swarm counts, and factory dependency graphs every two seconds
/// strictly over Cap'n Proto RPC (zero direct SQLite or Herdr access).
pub(crate) fn feed(paths: &Paths, updates: &Sender<Update>, shutdown: &ShutdownSignal) {
    let clock = StructuredLogWriter::console_only(io::sink());
    let mut last_failure = None;
    while !shutdown.requested() {
        match snapshot(paths, &clock) {
            Ok((snap, graphs)) => {
                last_failure = None;
                drop(updates.send(Update::Graphs(graphs)));
                drop(updates.send(Update::Snapshot(snap)));
            }
            Err(failure) if last_failure.as_ref() != Some(&failure) => {
                let time = clock.local_time(now_epoch_secs());
                drop(updates.send(Update::Log(LogLine::warning("feed", &failure, &time))));
                last_failure = Some(failure);
            }
            Err(_) => {}
        }
        shutdown.sleep(FEED_EVERY);
    }
}

fn snapshot(
    paths: &Paths,
    clock: &StructuredLogWriter<io::Sink>,
) -> std::result::Result<(Snapshot, Vec<egregore_contracts::graph::GraphSnapshot>), String> {
    let now = now_epoch_secs();
    let ranked = paths
        .sockets
        .ask_divining(|service| async move { rpc_ranked_feed(&service, None, ThreadFilter::OpenOnly, now).await })?;
    let swarm = paths.sockets.ask_swarm(|service| async move { rpc_swarm_snapshot(&service).await })?;
    let archons = paths.sockets.ask_swarm(|service| async move { rpc_list_archons(&service).await })?;
    let graphs = paths.sockets.ask_factory(|service| async move { rpc_all_graph_snapshots(&service).await })?;
    let feed = ranked.iter().filter(|thread| thread.reminder.is_none()).map(to_board_feed_item).collect();
    let mut agents = Agents::from_counts(&swarm.agents);
    agents.archons_total = archons.len();
    agents.archons_active = archons.iter().filter(|row| matches!(row.state.as_str(), "starting" | "working")).count();
    let snap = Snapshot {
        feed,
        agents,
        polling: swarm.polling,
        limits: usage_limits(&swarm, &|epoch_secs| clock.local_time(epoch_secs)),
        now,
        time: clock.local_time(now),
    };
    Ok((snap, graphs))
}

/// Lists the usage limits in `swarm` by name: harnesses, then models as `harness/model`, then the aeon.
fn usage_limits(swarm: &SwarmSnapshot, local_time: &dyn Fn(u64) -> String) -> UsageLimits {
    let shown = |until| short_time(swarm.now_epoch_secs, until, local_time);
    let cooling = swarm.cooldowns.iter().map(|cooldown| UsageLimit {
        name: match &cooldown.model {
            Some(model) => format!("{}/{model}", cooldown.harness),
            None => cooldown.harness.clone(),
        },
        until: shown(cooldown.until),
    });
    let aeon = swarm.aeon_limit_until.map(|until| UsageLimit { name: "aeon".to_owned(), until: shown(until) });
    UsageLimits { no_agents_until: swarm.no_agents_until.map(shown), reached: cooling.chain(aeon).collect() }
}

/// Returns `at` as local `HH:MM`, with its date in front when it is a day or more after `now`.
fn short_time(now: u64, at: u64, local_time: &dyn Fn(u64) -> String) -> String {
    let full = local_time(at);
    let time = egregore_interface::clock(&full);
    match full.split_once('T') {
        Some((date, _)) if at.saturating_sub(now) >= DAY_SECS => format!("{date} {time}"),
        _ => time.to_owned(),
    }
}

/// Carries out the operator's commands from the interface strictly over `divining` and `swarm` Cap'n Proto RPC.
pub(crate) struct CliOperator {
    paths: Paths,
    updates: Sender<Update>,
}

impl CliOperator {
    pub(crate) fn new(paths: Paths, updates: Sender<Update>) -> Self {
        Self { paths, updates }
    }

    fn revise_spec(&self, attachment_id: &str, spec_id: &str, issue: &str) -> std::result::Result<(), String> {
        let spec = self
            .paths
            .sockets
            .ask_divining(|service| async move { rpc_get_spec(&service, spec_id).await })?
            .ok_or_else(|| format!("spec `{spec_id}` was not found in egregore.db"))?;
        let draft = env::temp_dir().join(format!("egregore-spec-{}.md", issue.trim_start_matches('#')));
        let editor = env::var("EDITOR").ok().filter(|e| !e.is_empty()).unwrap_or_else(|| "vi".to_owned());
        let revised = edit_spec(&editor, &draft, &spec.body)?;
        let att_id = AttachmentId::parse(attachment_id).map_err(|err| err.to_string())?;
        self.paths.sockets.ask_divining(|service| async move {
            rpc_revise_spec(&service, &att_id, &operator_name(), AuthorRole::Operator, &revised, "", now_epoch_secs())
                .await
        })?;
        Ok(())
    }
}

/// Opens `body` in `editor` as the file `draft` and returns the text the operator saved.
///
/// # Errors
///
/// Returns why there is no revision to approve: the editor failed, or the operator left the text as it was.
fn edit_spec(editor: &str, draft: &Path, body: &str) -> std::result::Result<String, String> {
    let offered = format!("{}\n", body.trim());
    fs::write(draft, &offered).map_err(|err| format!("could not write {}: {err}", draft.display()))?;
    let status = Process::new(editor).arg(draft).status().map_err(|err| format!("{editor} did not start: {err}"))?;
    if !status.success() {
        return Err(format!("{editor} exited without saving, so the spec revision was cancelled"));
    }
    let revised = fs::read_to_string(draft).map_err(|err| format!("could not read {}: {err}", draft.display()))?;
    if revised.trim() == offered.trim() {
        return Err("the spec was not changed, so it was not approved. Press y to approve it as it is".to_owned());
    }
    Ok(revised)
}

impl Operator for CliOperator {
    fn config(&self) -> std::result::Result<String, String> {
        let path = daemon_config_path(self.paths.config.as_deref()).map_err(|err| err.to_string())?;
        fs::read_to_string(&path).map_err(|err| format!("{} could not be read: {err}", path.display()))
    }

    fn perform(&self, command: &Command) -> std::result::Result<(), String> {
        match command {
            Command::SetPolling(state) => {
                let target = *state;
                self.paths
                    .sockets
                    .ask_swarm(|service| async move { rpc_set_polling_state(&service, target, now_epoch_secs()).await })
            }
            Command::ReadConfig => self.config().map(drop),
            Command::OpenThread { thread_id } => {
                let tid = ThreadId::parse(thread_id).map_err(|err| err.to_string())?;
                let detail =
                    self.paths.sockets.ask_divining(|service| async move { rpc_get_thread(&service, &tid).await })?;
                drop(self.updates.send(Update::ThreadLoaded(to_board_thread_detail(&detail))));
                Ok(())
            }
            Command::ReplyThread { thread_id, body } => {
                let tid = ThreadId::parse(thread_id).map_err(|err| err.to_string())?;
                let reply = NewReply::by_operator(tid.clone(), body.clone(), now_epoch_secs());
                self.paths.sockets.ask_divining(|service| async move { rpc_reply(&service, &reply).await })?;
                let refreshed =
                    self.paths.sockets.ask_divining(|service| async move { rpc_get_thread(&service, &tid).await })?;
                drop(self.updates.send(Update::ThreadLoaded(to_board_thread_detail(&refreshed))));
                Ok(())
            }
            Command::SubmitVerdict { attachment_id, verdict, choice, note } => {
                let att_id = AttachmentId::parse(attachment_id).map_err(|err| err.to_string())?;
                let payload = NewVerdict {
                    choice: choice.clone(),
                    note: note.clone(),
                    ..NewVerdict::by_operator(att_id, from_board_verdict(*verdict), now_epoch_secs())
                };
                self.paths
                    .sockets
                    .ask_divining(|service| async move { rpc_submit_verdict(&service, &payload).await })?;
                Ok(())
            }
            Command::ReviseSpec { attachment_id, spec_id, issue } => self.revise_spec(attachment_id, spec_id, issue),
            Command::ReactThread { thread_id, reaction } => {
                let tid = ThreadId::parse(thread_id).map_err(|err| err.to_string())?;
                let kind = match reaction {
                    BoardReaction::Upvote => ReactionKind::Upvote,
                    BoardReaction::Dismiss => ReactionKind::Dismiss,
                };
                let target = ReactionTarget::Thread(tid);
                self.paths.sockets.ask_divining(|service| async move {
                    rpc_set_reaction(&service, &target, &operator_name(), kind, now_epoch_secs()).await
                })
            }
            Command::RemindThread { thread_id, when } => {
                let action = HeldAction::Reminder {
                    thread_id: ThreadId::parse(thread_id).map_err(|err| err.to_string())?,
                    when: match when {
                        BoardRemindWhen::InAnHour => RemindWhen::InAnHour,
                        BoardRemindWhen::TomorrowMorning => RemindWhen::TomorrowMorning,
                        BoardRemindWhen::WhenSomethingChanges => RemindWhen::WhenSomethingChanges,
                    },
                };
                self.paths.sockets.ask_divining(|service| async move { rpc_hold(&service, &action).await }).map(drop)
            }
            Command::RecordEngagement(events) => {
                let converted: Vec<NewEngagementEvent> = events.iter().map(to_new_engagement).collect();
                self.paths
                    .sockets
                    .ask_divining(|service| async move { rpc_record_engagement(&service, &converted).await })
                    .map(drop)
            }
            Command::Quit => {
                self.paths.sockets.ask_swarm(|service| async move { rpc_request_shutdown(&service).await })
            }
        }
    }
}

fn to_board_feed_item(r: &RankedThread) -> BoardFeedItem {
    BoardFeedItem {
        id: r.summary.id.to_string(),
        board_id: r.summary.board_id.to_string(),
        author_id: r.summary.author_id.clone(),
        title: r.summary.title.clone(),
        status: to_board_status(r.summary.status),
        urgency: to_board_urgency(r.summary.urgency),
        reply_count: r.summary.reply_count,
        unresolved_attachments: r.summary.unresolved_attachments,
        tags: r.summary.tags.clone(),
        last_activity_at: r.summary.last_activity_at,
        score: r.score,
        read_at: r.read_at.unwrap_or(0),
    }
}

fn to_board_thread_detail(d: &ThreadDetail) -> BoardThreadDetail {
    BoardThreadDetail {
        id: d.summary.id.to_string(),
        board_id: d.summary.board_id.to_string(),
        author_id: d.summary.author_id.clone(),
        title: d.summary.title.clone(),
        body: d.summary.body.clone(),
        status: to_board_status(d.summary.status),
        urgency: to_board_urgency(d.summary.urgency),
        tags: d.summary.tags.clone(),
        last_activity_at: d.summary.last_activity_at,
        messages: d
            .messages
            .iter()
            .map(|m| BoardMessage {
                id: m.id.to_string(),
                parent_message_id: m.parent_message_id.as_ref().map(ToString::to_string),
                author_id: m.author_id.clone(),
                speaker: if m.author_role == AuthorRole::Operator {
                    BoardSpeaker::Operator
                } else {
                    BoardSpeaker::Agent
                },
                body: m.body.clone(),
                created_at: m.created_at,
            })
            .collect(),
        attachments: d
            .attachments
            .iter()
            .filter_map(|att| {
                let payload = match att.decode_payload().ok()? {
                    AttachmentPayload::FileRequest { files, .. } => BoardAttachmentKind::FileRequest {
                        files: files
                            .into_iter()
                            .map(|f| BoardRequestedFile {
                                diff: f.change.as_ref().map(FileChange::diff),
                                path: f.path,
                                reason: f.reason,
                            })
                            .collect(),
                    },
                    AttachmentPayload::SpecDraft { repo, issue, episode, spec_id, revision, commit_sha, .. } => {
                        BoardAttachmentKind::SpecDraft {
                            spec_id,
                            repo,
                            issue,
                            episode,
                            revision,
                            commit_sha,
                            body: String::new(),
                        }
                    }
                    AttachmentPayload::Poll { question, why_now, options, recommendation } => {
                        BoardAttachmentKind::Poll { question, why_now, options, recommendation }
                    }
                    AttachmentPayload::Note { text, context } => BoardAttachmentKind::Note { text, context },
                };
                let verdict = att.verdict.as_ref().map(|v| ResolvedVerdict {
                    actor_id: v.actor_id.clone(),
                    verdict: to_board_verdict(v.verdict),
                    choice: v.choice.clone(),
                    note: v.note.clone(),
                    resolved_at: v.resolved_at,
                });
                Some(BoardAttachment { id: att.id.to_string(), payload, verdict })
            })
            .collect(),
    }
}

const fn to_board_status(status: ThreadStatus) -> BoardStatus {
    match status {
        ThreadStatus::Open => BoardStatus::Open,
        ThreadStatus::Resolved => BoardStatus::Resolved,
        ThreadStatus::Archived => BoardStatus::Archived,
    }
}

const fn to_board_urgency(urgency: Urgency) -> BoardUrgency {
    match urgency {
        Urgency::Normal => BoardUrgency::Normal,
        Urgency::Blocking => BoardUrgency::Blocking,
        Urgency::Urgent => BoardUrgency::Urgent,
    }
}

const fn to_board_verdict(verdict: VerdictKind) -> BoardVerdict {
    match verdict {
        VerdictKind::Approve => BoardVerdict::Approve,
        VerdictKind::Refuse => BoardVerdict::Refuse,
        VerdictKind::Revise => BoardVerdict::Revise,
        VerdictKind::Choice => BoardVerdict::Choice,
        VerdictKind::Ack => BoardVerdict::Ack,
    }
}

const fn from_board_verdict(verdict: BoardVerdict) -> VerdictKind {
    match verdict {
        BoardVerdict::Approve => VerdictKind::Approve,
        BoardVerdict::Refuse => VerdictKind::Refuse,
        BoardVerdict::Revise => VerdictKind::Revise,
        BoardVerdict::Choice => VerdictKind::Choice,
        BoardVerdict::Ack => VerdictKind::Ack,
    }
}

fn to_new_engagement(ev: &BoardEngagement) -> NewEngagementEvent {
    let kind = match ev.kind {
        EngagementEventKind::FeedImpression => EngagementKind::FeedImpression,
        EngagementEventKind::ScrollSkip => EngagementKind::ScrollSkip,
        EngagementEventKind::DwellSample => EngagementKind::DwellSample,
        EngagementEventKind::ThreadOpened => EngagementKind::ThreadOpened,
        EngagementEventKind::ReplySent => EngagementKind::ReplySent,
        EngagementEventKind::ReactionSet => EngagementKind::ReactionSet,
        EngagementEventKind::ThreadDismissed => EngagementKind::ThreadDismissed,
        EngagementEventKind::ReminderSet => EngagementKind::ReminderSet,
    };
    NewEngagementEvent {
        kind,
        thread_id: ev.thread_id.as_deref().and_then(|s| ThreadId::parse(s).ok()),
        board_id: ev.board_id.as_deref().and_then(|s| BoardId::parse(s).ok()),
        dwell_ms: ev.dwell_ms,
        metadata_json: "{}".to_owned(),
        created_at: ev.created_at,
    }
}

#[cfg(test)]
mod tests {
    use egregore_client::SwarmSnapshot;
    use egregore_contracts::{AgentCounts, Cooldown, DaemonPollingState};
    use egregore_interface::{UsageLimit, UsageLimits};

    use egregore_test_support::{temp_socket_dir, write_executable};

    use super::{DAY_SECS, edit_spec, usage_limits};

    const NOW: u64 = 1_000;

    #[test]
    fn a_spec_left_as_it_was_in_the_editor_is_not_a_revision() {
        // Setup
        let dir = temp_socket_dir("edit-spec");
        let editor = dir.join("editor");
        write_executable(&editor, "#!/bin/sh\necho '2. Added.' >> \"$1\"\n").expect("editor");
        let (draft, body) = (dir.join("spec.md"), "1. Add `--flag`.");

        // Execute
        let left = edit_spec("true", &draft, body);
        let failed = edit_spec("false", &draft, body);
        let edited = edit_spec(&editor.display().to_string(), &draft, body);

        // Assert
        assert!(left.is_err_and(|why| why.contains("was not changed, so it was not approved")));
        assert!(failed.is_err_and(|why| why.contains("the spec revision was cancelled")));
        assert_eq!(edited.as_deref(), Ok("1. Add `--flag`.\n2. Added.\n"));
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn usage_limits_name_the_harness_the_model_and_the_aeon_with_their_local_times() {
        // Setup
        let cooldown = |model: Option<&str>, until| Cooldown {
            harness: "claude".to_owned(),
            model: model.map(str::to_owned),
            until,
        };
        let swarm = SwarmSnapshot {
            polling: DaemonPollingState::Polling,
            agents: AgentCounts::default(),
            terminals: Vec::new(),
            now_epoch_secs: NOW,
            cooldowns: vec![cooldown(None, NOW + DAY_SECS - 1), cooldown(Some("fable"), NOW + DAY_SECS)],
            no_agents_until: Some(NOW + 1),
            aeon_limit_until: Some(NOW + 2),
            memory_limit_since: None,
        };
        let local_time = |at: u64| match at - NOW {
            1 => "2026-12-22T22:20:00-06:00".to_owned(),
            2 => "2026-12-22T22:30:00-06:00".to_owned(),
            DAY_SECS => "2026-12-23T21:00:00-06:00".to_owned(),
            _ => "2026-12-23T20:59:59-06:00".to_owned(),
        };

        // Execute
        let limits = usage_limits(&swarm, &local_time);

        // Assert
        let limit = |name: &str, until: &str| UsageLimit { name: name.to_owned(), until: until.to_owned() };
        assert_eq!(
            limits,
            UsageLimits {
                no_agents_until: Some("22:20".to_owned()),
                reached: vec![
                    limit("claude", "20:59"),
                    limit("claude/fable", "2026-12-23 21:00"),
                    limit("aeon", "22:30"),
                ],
            }
        );
    }
}
