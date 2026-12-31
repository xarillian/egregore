//! Hosts the daemon's sockets and the timed work of its board on one thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use egregore_contracts::xdg::{agent_swarm_socket_path, runtime_socket_path};
use egregore_divining_server::{HeldAnswers, HeldFailure, StoreHandle, spawn_divining_uds_server};
use egregore_divining_store::DiviningStore;
use egregore_factory_graph::{CallerViewers, GraphRegistry, spawn_factory_uds_server};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_workflows::work_registry::WorkRegistry;
use egregore_ipc::rpc::UdsServerHandle;
use egregore_swarm_runtime::herdr::BoardSockets;
use egregore_swarm_runtime::sandbox::SandboxHost;
use egregore_swarm_server::{AgentSwarmIdentity, SwarmHandle, spawn_agent_swarm_uds_server, spawn_swarm_uds_server};
use jiff::tz::TimeZone;
use oneironautics::log::default_db_path;
use oneironautics::usage::RoleOutput;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, LocalSet};

use crate::agent_sockets::{self, AgentServices, MintRequest, serve_agent_sockets};
use crate::approvals::ApprovalWriter;
use crate::issue_control::{IssueControl, IssueControlSources, IssueStates, PausedAgents};
use crate::issue_desk::IssueDesks;
use crate::live_machine::Live;
use crate::metrics_viewer::{MetricsSources, metrics_viewer_client};
use crate::operator_bridge::{BridgeThread, OperatorBridge};
use crate::operator_login::OperatorLogins;
use crate::pull_request_control::{PullRequestControl, PullRequestControlSources};
use crate::queue_viewer::{QueueSources, queue_viewer_client};
use crate::served_log::ServedLog;
use crate::snag_desk::SnagDesks;
use crate::usage_viewer::{UsageSources, usage_viewer_client};
use crate::wiring::now_epoch_secs;
use crate::work_viewer::{WorkSources, work_viewer_client};
use crate::worktree_desk::WorktreeDesks;

/// How often the daemon asks the store to learn feed weights. The store runs at most one pass a day.
const CHECK_LEARNING_EVERY: Duration = Duration::from_secs(60 * 60);
/// How often the daemon prunes the attention log.
const PRUNE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// Socket paths hosted by [`DaemonRpcHost`].
#[derive(Debug, Clone)]
struct RpcSockets {
    divining: PathBuf,
    swarm: PathBuf,
    aeon_swarm: PathBuf,
    factory: PathBuf,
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
}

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
        log: &Arc<ServedLog>,
    ) -> Result<Self> {
        let sockets = RpcSockets::in_runtime_dir()?;
        let divining = StoreHandle::spawn(DiviningStore::open(db_path)?);
        let bridge = BridgeThread::start(bridge, divining.clone(), Arc::clone(log))?;
        let (board_sockets, mint_requests) = agent_sockets::channel();
        let desks = Arc::new(IssueDesks::new(
            db_path.to_path_buf(),
            issue_config.clone(),
            Arc::clone(&swarm.list_terminals),
            Arc::<ServedLog>::clone(log),
        ));
        let worktrees = Arc::new(WorktreeDesks::for_machine(db_path.to_path_buf(), issue_config.clone())?);
        let snags = Arc::new(SnagDesks::new(
            db_path.to_path_buf(),
            issue_config.clone(),
            Arc::clone(&swarm.list_terminals),
            Arc::<ServedLog>::clone(log),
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
        let queue = QueueSources::new(issue_config.clone(), db_path.to_path_buf());
        let host = RpcThread {
            sockets,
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
            queue,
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
            Ok(Ok(())) => Ok(Self { stop: Some(stop_tx), join: Some(join), board_sockets, _bridge: bridge }),
            Ok(Err(err)) => Err(err),
            Err(err) => Err(Error::Config(format!("rpc thread exited before ready: {err}"))),
        }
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
    queue: QueueSources,
    mint_requests: UnboundedReceiver<MintRequest>,
    log: Arc<ServedLog>,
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
                queue: queue_viewer_client(self.queue),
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
fn held_answers(store: StoreHandle, config: Live<DaemonConfig>, log: Arc<ServedLog>) -> HeldAnswers {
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
        log: &Arc<ServedLog>,
    ) -> Self {
        let daemon_log: Arc<dyn DaemonLog + Send + Sync> = Arc::<ServedLog>::clone(log);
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
async fn learn_from_attention(store: StoreHandle, log: Arc<ServedLog>) {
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
async fn prune_attention(store: StoreHandle, log: Arc<ServedLog>) {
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
