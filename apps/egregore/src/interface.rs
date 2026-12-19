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
use egregore_contracts::ids::{BoardId, ThreadId};
use egregore_contracts::operator_name;
use egregore_contracts::xdg::runtime_socket_path;
use egregore_contracts::{LogBlock, StructuredLog, swarm_capnp as sc};
use egregore_divining_domain::{
    AttachmentId, AttachmentPayload, AuthorRole, EngagementKind, FileChange, NewEngagementEvent, NewReply, NewVerdict,
    ReactionKind, ReactionTarget, ThreadDetail, ThreadFilter, ThreadStatus, Urgency, VerdictKind,
};
use egregore_divining_rank::RankedThread;
use egregore_divining_server::{
    StoreHandle, attention_log_reader_client, rank_weight_proposer_client, rpc_get_spec, rpc_get_thread,
    rpc_ranked_feed, rpc_record_engagement, rpc_reply, rpc_revise_spec, rpc_set_reaction, rpc_submit_verdict,
    spawn_divining_uds_server,
};
use egregore_divining_store::DiviningStore;
use egregore_factory_graph::{GraphRegistry, rpc_all_graph_snapshots, spawn_factory_uds_server};
use egregore_factory_rules::aeon::InterfaceMode;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, StructuredDaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_interface::{
    Agents, BoardAttachment, BoardAttachmentKind, BoardEngagement, BoardFeedItem, BoardMessage, BoardReaction,
    BoardRequestedFile, BoardStatus, BoardThreadDetail, BoardUrgency, BoardVerdict, Command, EngagementEventKind,
    Interface, LogLine, ModeChoice, Operator, ResolvedVerdict, Settings, Snapshot, Update,
};
use egregore_ipc::rpc::connect_uds;
use egregore_swarm_runtime::daemon_log::{LogHub, StructuredLogWriter};
use egregore_swarm_runtime::herdr::BoardSockets;
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_server::{
    SwarmHandle, decode_log_record, rpc_request_shutdown, rpc_set_polling_state, rpc_subscribe_logs,
    rpc_swarm_snapshot, spawn_swarm_uds_server,
};
use tokio::sync::oneshot;
use tokio::task::LocalSet;

use crate::agent_sockets::{self, serve_agent_sockets};
use crate::approvals::ApprovalWriter;
use crate::board_relay::BoardRelay;
use crate::credentials::{hold_secrets, unlock_prompts};
use crate::operator_bridge::{BridgeThread, OperatorBridge};
use crate::wiring::now_epoch_secs;

/// How often the feed snapshots the ranked board, swarm counts, and dependency graphs.
const FEED_EVERY: Duration = Duration::from_secs(2);
/// How often the daemon runs `oneironautics` dreaming against the in-process `divining` handle.
const DREAM_EVERY: Duration = Duration::from_secs(300);
/// How often the daemon prunes the attention log.
const PRUNE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long high-frequency attention rows (impressions, skips, and dwell samples) are kept.
const ATTENTION_RETENTION_SECS: u64 = 30 * 24 * 60 * 60;

/// Socket paths hosted by [`DaemonRpcHost`].
#[derive(Debug, Clone)]
pub(crate) struct RpcSockets {
    pub(crate) divining: PathBuf,
    pub(crate) swarm: PathBuf,
    pub(crate) factory: PathBuf,
}

/// Single `tokio` current-thread + `LocalSet` host serving `divining.sock`, `swarm.sock`, `factory.sock`,
/// and optionally `oneironautics.sock` plus the periodic dreaming loop.
pub(crate) struct DaemonRpcHost {
    sockets: RpcSockets,
    stop: Option<oneshot::Sender<()>>,
    join: Option<thread::JoinHandle<()>>,
    board_sockets: BoardSockets,
    _bridge: Option<BridgeThread>,
}

impl DaemonRpcHost {
    /// Starts the pillar RPC servers on one shared `LocalSet` thread.
    ///
    /// # Errors
    ///
    /// Returns database, config, or I/O errors if any store or socket cannot be started.
    pub(crate) fn start(
        db_path: &Path,
        memory_db: Option<&Path>,
        bridge: OperatorBridge,
        swarm_handle: SwarmHandle,
        graph_registry: GraphRegistry,
        log: &Arc<FaceLog>,
    ) -> Result<Self> {
        let oneironautics_sock = match memory_db {
            Some(_) => Some(runtime_socket_path("oneironautics").map_err(|err| Error::Config(err.to_string()))?),
            None => None,
        };
        let sockets = RpcSockets {
            divining: runtime_socket_path("divining").map_err(|err| Error::Config(err.to_string()))?,
            swarm: runtime_socket_path("swarm").map_err(|err| Error::Config(err.to_string()))?,
            factory: runtime_socket_path("factory").map_err(|err| Error::Config(err.to_string()))?,
        };
        let store = DiviningStore::open(db_path).map_err(|err| Error::Database(err.to_string()))?;
        let divining_handle = StoreHandle::spawn(store);
        let bridge = BridgeThread::start(bridge, divining_handle.clone(), Arc::clone(log))?;
        let prune_log = Arc::clone(log);
        let sockets_log = Arc::clone(log);
        let (board_sockets, mint_requests) = agent_sockets::channel();
        let list_terminals = Arc::clone(&swarm_handle.list_terminals);
        let approval_parts = {
            let log: Arc<dyn DaemonLog + Send + Sync> = Arc::<FaceLog>::clone(log);
            (Arc::clone(&swarm_handle.list_terminals), log)
        };
        let relay_parts = swarm_handle.send_terminal.clone().map(|send| {
            let log: Arc<dyn DaemonLog + Send + Sync> = Arc::<FaceLog>::clone(log);
            (Arc::clone(&swarm_handle.list_terminals), send, log)
        });
        let memory_db_owned = memory_db.map(Path::to_path_buf);
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let socks = sockets.clone();
        let join = thread::Builder::new()
            .name("egregore-rpc".to_owned())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(rt) => rt,
                    Err(err) => {
                        drop(ready_tx.send(Err(Error::Config(format!("failed to start rpc runtime: {err}")))));
                        return;
                    }
                };
                let local = LocalSet::new();
                local.block_on(&rt, async move {
                    let dream_handle = divining_handle.clone();
                    let prune_task = tokio::task::spawn_local(prune_attention(divining_handle.clone(), prune_log));
                    let (relay_stop, relay_stopped) = oneshot::channel::<()>();
                    let relay_task = relay_parts.map(|(list, send, log)| {
                        let relay = BoardRelay::new(divining_handle.clone(), list, send, log);
                        tokio::task::spawn_local(relay.run(relay_stopped))
                    });
                    let (approvals_stop, approvals_stopped) = oneshot::channel::<()>();
                    let (approval_terminals, approval_log) = approval_parts;
                    let writer = ApprovalWriter::new(divining_handle.clone(), approval_terminals, approval_log);
                    let approvals_task = tokio::task::spawn_local(writer.run(approvals_stopped));
                    let (sockets_stop, sockets_stopped) = oneshot::channel::<()>();
                    let sockets_task = tokio::task::spawn_local(serve_agent_sockets(
                        divining_handle.clone(),
                        list_terminals,
                        mint_requests,
                        sockets_stopped,
                        sockets_log,
                    ));
                    let divining_srv = match spawn_divining_uds_server(&socks.divining, divining_handle) {
                        Ok(srv) => srv,
                        Err(err) => {
                            drop(ready_tx.send(Err(Error::Config(err.to_string()))));
                            return;
                        }
                    };
                    let swarm_srv = match spawn_swarm_uds_server(&socks.swarm, swarm_handle) {
                        Ok(srv) => srv,
                        Err(err) => {
                            drop(ready_tx.send(Err(Error::Config(err.to_string()))));
                            divining_srv.shutdown().await;
                            return;
                        }
                    };
                    let factory_srv = match spawn_factory_uds_server(&socks.factory, graph_registry) {
                        Ok(srv) => srv,
                        Err(err) => {
                            drop(ready_tx.send(Err(Error::Config(err.to_string()))));
                            swarm_srv.shutdown().await;
                            divining_srv.shutdown().await;
                            return;
                        }
                    };
                    let mut oneironautics_srv = None;
                    let mut dream_task = None;
                    if let (Some(mem_path), Some(mem_sock)) = (memory_db_owned, oneironautics_sock) {
                        match oneironautics::server::MemoryHandle::spawn(
                            &mem_path,
                            Box::new(oneironautics::mask::BetterleaksMasker::new()),
                        )
                        .and_then(|handle| oneironautics::server::spawn_oneironautics_uds_server(&mem_sock, handle))
                        {
                            Ok(srv) => {
                                oneironautics_srv = Some(srv);
                                let reader = attention_log_reader_client(dream_handle.clone());
                                let proposer = rank_weight_proposer_client(dream_handle);
                                dream_task = Some(tokio::task::spawn_local(async move {
                                    let start = tokio::time::Instant::now() + DREAM_EVERY;
                                    let mut tick = tokio::time::interval_at(start, DREAM_EVERY);
                                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                                    loop {
                                        tick.tick().await;
                                        let opts = oneironautics::dream::DreamOptions::for_epoch(now_epoch_secs());
                                        drop(
                                            oneironautics::dream::run_dream_cycle(&mem_path, &reader, &proposer, &opts)
                                                .await,
                                        );
                                    }
                                }));
                            }
                            Err(err) => {
                                drop(
                                    ready_tx.send(Err(Error::Config(format!("failed to start oneironautics: {err}")))),
                                );
                                factory_srv.shutdown().await;
                                swarm_srv.shutdown().await;
                                divining_srv.shutdown().await;
                                return;
                            }
                        }
                    }
                    drop(ready_tx.send(Ok(())));
                    // A dropped sender also means stop.
                    drop(stop_rx.await);
                    prune_task.abort();
                    if sockets_stop.send(()).is_err() {
                        // The socket task ended on its own.
                    }
                    drop(sockets_task.await);
                    if relay_stop.send(()).is_err() {
                        // The relay ended on its own and logged why.
                    }
                    if let Some(relay_task) = relay_task {
                        drop(relay_task.await);
                    }
                    if approvals_stop.send(()).is_err() {
                        // The writer ended on its own and logged why.
                    }
                    drop(approvals_task.await);
                    if let Some(task) = dream_task {
                        task.abort();
                        drop(task.await);
                    }
                    if let Some(srv) = oneironautics_srv {
                        srv.shutdown().await;
                    }
                    factory_srv.shutdown().await;
                    swarm_srv.shutdown().await;
                    divining_srv.shutdown().await;
                });
            })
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

/// Prunes old high-frequency attention rows once a day on the store's worker thread.
async fn prune_attention(store: StoreHandle, log: Arc<FaceLog>) {
    let mut tick = tokio::time::interval(PRUNE_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let cutoff = now_epoch_secs().saturating_sub(ATTENTION_RETENTION_SECS);
        if let Err(error) = store.prune_high_frequency_attention(cutoff).await {
            // A log that cannot record has nowhere left to report to.
            drop(log.record(&DaemonEvent::CallFailed { repo: None, call: "prune the attention log", error: &error }));
        }
    }
}

/// Runs `f` against the daemon serving `socket_path`, or returns `None` when no daemon accepts the connection.
///
/// # Errors
///
/// Returns the error `f` returns once connected, or [`Error::Config`] if the client runtime cannot start.
pub(crate) fn with_live_daemon<C, T, F, Fut>(socket_path: &Path, f: F) -> Result<Option<T>>
where
    C: capnp::capability::FromClientHook,
    F: FnOnce(C) -> Fut,
    Fut: std::future::Future<Output = egregore_contracts::error::Result<T>>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| Error::Config(format!("tokio runtime failed: {err}")))?;
    let local = LocalSet::new();
    local.block_on(&rt, async move {
        let Ok((service, task)) = connect_uds::<C>(socket_path).await else {
            return Ok(None);
        };
        let out = f(service).await;
        task.abort();
        drop(task.await);
        out.map(Some)
    })
}

fn with_rpc_client<C, T, F, Fut>(socket_path: &Path, f: F) -> std::result::Result<T, String>
where
    C: capnp::capability::FromClientHook,
    F: FnOnce(C) -> Fut,
    Fut: std::future::Future<Output = egregore_contracts::error::Result<T>>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("tokio runtime failed: {err}"))?;
    let local = LocalSet::new();
    let sock = socket_path.to_path_buf();
    local
        .block_on(&rt, async move {
            let (service, task) = connect_uds::<C>(&sock).await?;
            let out = f(service).await;
            task.abort();
            drop(task.await);
            out
        })
        .map_err(|err| err.to_string())
}

/// Where the daemon shows its startup and its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Face {
    /// Plain lines in the terminal, as `egregore daemon run` prints them.
    Console,
    /// The full-screen interface, with the aeon beside it.
    Interface,
}

/// Reports each startup step: in the interface and `daemon.log`, or only its warnings on the console.
#[derive(Debug)]
pub(crate) enum Steps<'a> {
    Console,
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
            return Ok(Self::Console);
        };
        let mode = match daemon_cfg.aeon.as_ref().map(|aeon| aeon.interface_mode).unwrap_or_default() {
            InterfaceMode::Auto => ModeChoice::Auto,
            InterfaceMode::Day => ModeChoice::Day,
            InterfaceMode::Night => ModeChoice::Night,
        };
        Ok(Self::Interface(Box::new(Interface::enter(&Settings { mode })?), log))
    }

    pub(crate) fn begin(&mut self, label: &str, doing: &str) -> Result<()> {
        match self {
            Self::Console => Ok(()),
            Self::Interface(ui, _) => Ok(ui.begin_step(label, doing)?),
        }
    }

    /// Shows startup step `label` as finished, and records it in `daemon.log`.
    pub(crate) fn finish(&mut self, label: &str, text: &str) -> Result<()> {
        match self {
            Self::Console => Ok(()),
            Self::Interface(ui, log) => {
                log.record(&DaemonEvent::StartupStep { step: label, outcome: text })?;
                Ok(ui.finish_step(label, text)?)
            }
        }
    }

    /// Shows a startup warning: on its own line in the interface and in `daemon.log`, or on stderr.
    pub(crate) fn warn(&mut self, text: &str) -> Result<()> {
        match self {
            Self::Console => Ok(writeln!(io::stderr().lock(), "warning: {text}")?),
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
            Self::Console => Ok(writeln!(io::stderr().lock(), "{label}: {text}")?),
            Self::Interface(ui, log) => {
                log.record(&DaemonEvent::StartupWarning { warning: &format!("{label}: {text}") })?;
                Ok(ui.warn(label, text)?)
            }
        }
    }

    pub(crate) fn name_aeon(&mut self, terminal: &str) {
        if let Self::Interface(ui, _) = self {
            ui.name_aeon(terminal);
        }
    }

    /// Reads the secrets. The interface hands the terminal back meanwhile when a password manager will ask on it.
    pub(crate) fn read_secrets(&mut self) -> Result<Vec<String>> {
        let Self::Interface(ui, _) = self else {
            return hold_secrets();
        };
        let prompts = unlock_prompts()?;
        if prompts.is_empty() {
            return hold_secrets();
        }
        ui.suspended(&prompts.join("\r\n"), hold_secrets)?
    }

    /// Returns the interface once startup is over, for the thread that runs it.
    pub(crate) fn into_interface(self) -> Option<Box<Interface>> {
        match self {
            Self::Console => None,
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

    fn path(&self) -> Option<&Path> {
        self.structured().path()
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
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return;
    };
    let local = LocalSet::new();
    let sock = swarm_socket.to_path_buf();
    let tx = updates.clone();
    local.block_on(&rt, async move {
        let Ok((service, task)) = connect_uds::<sc::swarm_service::Client>(&sock).await else {
            return;
        };
        let sink: sc::log_sink::Client = capnp_rpc::new_client(UiLogSink { tx, seen: RefCell::new(after_seq) });
        if rpc_subscribe_logs(&service, after_seq, sink).await.is_ok() {
            while !shutdown.requested() {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
        drop(service);
        task.abort();
        drop(task.await);
    });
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
            if rec.block == LogBlock::PassEnd {
                drop(self.tx.send(Update::NextPass(rec.next_pass.clone())));
            }
            drop(self.tx.send(Update::Log(LogLine::from_record(&rec))));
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
            Ok((snap, aeon, graphs)) => {
                last_failure = None;
                if !aeon.is_empty() {
                    drop(updates.send(Update::Aeon(aeon)));
                }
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
) -> std::result::Result<(Snapshot, String, Vec<egregore_contracts::graph::GraphSnapshot>), String> {
    let now = now_epoch_secs();
    let ranked = with_rpc_client::<egregore_contracts::divining_capnp::divining_service::Client, _, _, _>(
        &paths.sockets.divining,
        |service| async move { rpc_ranked_feed(&service, None, ThreadFilter::OpenOnly, now).await },
    )?;
    let swarm = with_rpc_client::<sc::swarm_service::Client, _, _, _>(&paths.sockets.swarm, |service| async move {
        rpc_swarm_snapshot(&service).await
    })?;
    let graphs = with_rpc_client::<egregore_contracts::factory_capnp::factory_service::Client, _, _, _>(
        &paths.sockets.factory,
        |service| async move { rpc_all_graph_snapshots(&service).await },
    )?;
    let feed = ranked.iter().map(to_board_feed_item).collect();
    let snap = Snapshot {
        feed,
        agents: Agents::from_counts(&swarm.agents),
        polling: swarm.polling,
        now,
        time: clock.local_time(now),
    };
    Ok((snap, swarm.agents.aeon, graphs))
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
        let spec = with_rpc_client::<egregore_contracts::divining_capnp::divining_service::Client, _, _, _>(
            &self.paths.sockets.divining,
            |service| async move { rpc_get_spec(&service, spec_id).await },
        )?
        .ok_or_else(|| format!("spec `{spec_id}` was not found in egregore.db"))?;
        let draft = env::temp_dir().join(format!("egregore-spec-{}.md", issue.trim_start_matches('#')));
        fs::write(&draft, format!("{}\n", spec.body.trim()))
            .map_err(|err| format!("could not write {}: {err}", draft.display()))?;
        let editor = env::var("EDITOR").ok().filter(|e| !e.is_empty()).unwrap_or_else(|| "vi".to_owned());
        let status =
            Process::new(&editor).arg(&draft).status().map_err(|err| format!("{editor} did not start: {err}"))?;
        if !status.success() {
            return Err(format!("{editor} exited without saving, so the spec revision was cancelled"));
        }
        let revised = fs::read_to_string(&draft).map_err(|err| format!("could not read {}: {err}", draft.display()))?;
        let att_id = AttachmentId::parse(attachment_id).map_err(|err| err.to_string())?;
        with_rpc_client::<egregore_contracts::divining_capnp::divining_service::Client, _, _, _>(
            &self.paths.sockets.divining,
            |service| async move {
                rpc_revise_spec(
                    &service,
                    &att_id,
                    &operator_name(),
                    AuthorRole::Operator,
                    &revised,
                    "",
                    now_epoch_secs(),
                )
                .await
            },
        )?;
        Ok(())
    }
}

impl Operator for CliOperator {
    fn config(&self) -> std::result::Result<String, String> {
        let path = match &self.paths.config {
            Some(path) => path.clone(),
            None => DaemonConfig::default_path().map_err(|err| err.to_string())?,
        };
        fs::read_to_string(&path).map_err(|err| format!("{} could not be read: {err}", path.display()))
    }

    fn perform(&self, command: &Command) -> std::result::Result<(), String> {
        match command {
            Command::SetPolling(state) => {
                let target = *state;
                with_rpc_client::<sc::swarm_service::Client, _, _, _>(&self.paths.sockets.swarm, |service| async move {
                    rpc_set_polling_state(&service, target, now_epoch_secs()).await
                })
            }
            Command::ReadConfig => self.config().map(drop),
            Command::OpenThread { thread_id } => {
                let tid = ThreadId::parse(thread_id).map_err(|err| err.to_string())?;
                let detail = with_rpc_client::<egregore_contracts::divining_capnp::divining_service::Client, _, _, _>(
                    &self.paths.sockets.divining,
                    |service| async move { rpc_get_thread(&service, &tid).await },
                )?;
                drop(self.updates.send(Update::ThreadLoaded(to_board_thread_detail(&detail))));
                Ok(())
            }
            Command::ReplyThread { thread_id, body } => {
                let tid = ThreadId::parse(thread_id).map_err(|err| err.to_string())?;
                let reply = NewReply {
                    id: None,
                    thread_id: tid.clone(),
                    parent_message_id: None,
                    author_id: operator_name(),
                    author_role: AuthorRole::Operator,
                    body: body.clone(),
                    created_at: now_epoch_secs(),
                };
                with_rpc_client::<egregore_contracts::divining_capnp::divining_service::Client, _, _, _>(
                    &self.paths.sockets.divining,
                    |service| async move { rpc_reply(&service, &reply).await },
                )?;
                let refreshed = with_rpc_client::<egregore_contracts::divining_capnp::divining_service::Client, _, _, _>(
                    &self.paths.sockets.divining,
                    |service| async move { rpc_get_thread(&service, &tid).await },
                )?;
                drop(self.updates.send(Update::ThreadLoaded(to_board_thread_detail(&refreshed))));
                Ok(())
            }
            Command::SubmitVerdict { attachment_id, verdict, choice, note } => {
                let att_id = AttachmentId::parse(attachment_id).map_err(|err| err.to_string())?;
                let payload = NewVerdict {
                    attachment_id: att_id,
                    actor_id: operator_name(),
                    actor_role: AuthorRole::Operator,
                    verdict: from_board_verdict(*verdict),
                    choice: choice.clone(),
                    note: note.clone(),
                    message_id: None,
                    resolved_at: now_epoch_secs(),
                };
                with_rpc_client::<egregore_contracts::divining_capnp::divining_service::Client, _, _, _>(
                    &self.paths.sockets.divining,
                    |service| async move { rpc_submit_verdict(&service, &payload).await },
                )?;
                Ok(())
            }
            Command::ReviseSpec { attachment_id, spec_id, issue } => self.revise_spec(attachment_id, spec_id, issue),
            Command::ReactThread { thread_id, reaction } => {
                let tid = ThreadId::parse(thread_id).map_err(|err| err.to_string())?;
                let kind = match reaction {
                    BoardReaction::Upvote => ReactionKind::Upvote,
                    BoardReaction::Dismiss => ReactionKind::Dismiss,
                    BoardReaction::Snooze => ReactionKind::Snooze,
                };
                let target = ReactionTarget::Thread(tid);
                with_rpc_client::<egregore_contracts::divining_capnp::divining_service::Client, _, _, _>(
                    &self.paths.sockets.divining,
                    |service| async move {
                        rpc_set_reaction(&service, &target, &operator_name(), kind, now_epoch_secs()).await
                    },
                )
            }
            Command::RecordEngagement(events) => {
                let converted: Vec<NewEngagementEvent> = events.iter().map(to_new_engagement).collect();
                with_rpc_client::<egregore_contracts::divining_capnp::divining_service::Client, _, _, _>(
                    &self.paths.sockets.divining,
                    |service| async move { rpc_record_engagement(&service, &converted).await },
                )
                .map(drop)
            }
            Command::Stop => {
                with_rpc_client::<sc::swarm_service::Client, _, _, _>(&self.paths.sockets.swarm, |service| async move {
                    rpc_request_shutdown(&service).await
                })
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
        messages: d
            .messages
            .iter()
            .map(|m| BoardMessage {
                id: m.id.to_string(),
                parent_message_id: m.parent_message_id.as_ref().map(ToString::to_string),
                author_id: m.author_id.clone(),
                body: m.body.clone(),
                created_at: m.created_at,
            })
            .collect(),
        attachments: d
            .attachments
            .iter()
            .filter_map(|att| {
                let payload = match att.decode_payload().ok()? {
                    AttachmentPayload::FileRequest { files } => BoardAttachmentKind::FileRequest {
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
        EngagementEventKind::ThreadSnoozed => EngagementKind::ThreadSnoozed,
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
