//! Connects the daemon to its interface: the log that feeds it, the in-process `divining` RPC host and UDS socket,
//! the feed that snapshots the ranked board via `FeedViewer`, and the operator that carries out actions over RPC.

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use egregore_contracts::ids::{BoardId, ThreadId};
use egregore_contracts::xdg::runtime_socket_path;
use egregore_divining_bridge::{
    DiscordBridge, ParsedBridgeReply, TrackedLink, match_inbound_message, parse_reply_for_attachment,
};
use egregore_divining_domain::{
    AttachmentId, AttachmentPayload, AuthorRole, EngagementKind, NewEngagementEvent, NewReply, NewVerdict,
    ReactionKind, ReactionTarget, ThreadDetail, ThreadFilter, ThreadStatus, Urgency, VerdictKind,
};
use egregore_divining_rank::RankedThread;
use egregore_divining_server::{
    StoreHandle, rpc_get_spec, rpc_get_thread, rpc_ranked_feed, rpc_record_engagement, rpc_reply, rpc_revise_spec,
    rpc_set_reaction, rpc_submit_verdict, spawn_divining_uds_server,
};
use egregore_divining_store::DiviningStore;
use egregore_domain::aeon::InterfaceMode;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{DaemonLog, HarnessLauncher as _, LedgerStore as _};
use egregore_interface::{
    Agents, BoardAttachment, BoardAttachmentKind, BoardEngagement, BoardFeedItem, BoardMessage, BoardReaction,
    BoardRequestedFile, BoardStatus, BoardThreadDetail, BoardUrgency, BoardVerdict, Command, EngagementEventKind,
    Interface, LogLine, ModeChoice, Operator, ResolvedVerdict, Settings, Snapshot, Update,
};
use egregore_ipc::rpc::connect_uds;
use egregore_ledger::SqliteLedger;
use egregore_runtime::daemon_log::DaemonLogWriter;
use egregore_runtime::herdr::HerdrAdapter;
use egregore_runtime::shutdown::ShutdownSignal;
use tokio::sync::oneshot;
use tokio::task::LocalSet;

use crate::credentials::{hold_secrets, unlock_prompts};
use crate::wiring::{now_epoch_secs, open_ledger};

/// How often the feed snapshots the ranked board and swarm counts.
const FEED_EVERY: Duration = Duration::from_secs(2);

/// Background `tokio` single-thread + `LocalSet` hosting the `divining` Cap'n Proto RPC UDS server.
pub(crate) struct DiviningHost {
    socket_path: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    join: Option<thread::JoinHandle<()>>,
}

impl DiviningHost {
    /// Starts `divining` backed by `egregore.db` at `db_path` and listens on `$XDG_RUNTIME_DIR/egregore/divining.sock`.
    /// When `discord` is provided, also polls Discord DM replies periodically against `external_links`/`bridge_cursors`.
    ///
    /// # Errors
    ///
    /// Returns database, config, or I/O errors if the store or socket cannot be started.
    pub(crate) fn start(db_path: &Path, discord: Option<DiscordBridge>) -> Result<Self> {
        let socket_path = runtime_socket_path("divining").map_err(|err| Error::Config(err.to_string()))?;
        let store = DiviningStore::open(db_path).map_err(|err| Error::Database(err.to_string()))?;
        let handle = StoreHandle::spawn(store);
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let sock_for_thread = socket_path.clone();
        let db_for_bridge = db_path.to_path_buf();
        let join = thread::Builder::new()
            .name("divining-rpc".to_owned())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(rt) => rt,
                    Err(err) => {
                        drop(ready_tx.send(Err(Error::Config(format!("failed to start divining runtime: {err}")))));
                        return;
                    }
                };
                let local = LocalSet::new();
                local.block_on(&rt, async move {
                    let server = match spawn_divining_uds_server(&sock_for_thread, handle) {
                        Ok(server) => {
                            drop(ready_tx.send(Ok(())));
                            server
                        }
                        Err(err) => {
                            drop(ready_tx.send(Err(Error::Config(err.to_string()))));
                            return;
                        }
                    };
                    if let Some(bridge) = discord {
                        let mut tick = tokio::time::interval(Duration::from_secs(60));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        loop {
                            tokio::select! {
                                _ = &mut stop_rx => break,
                                _ = tick.tick() => {
                                    drop(poll_discord_bridge_once(&db_for_bridge, &bridge, now_epoch_secs()));
                                }
                            }
                        }
                    } else {
                        drop(stop_rx.await);
                    }
                    server.shutdown().await;
                });
            })
            .map_err(|err| Error::Config(format!("failed to spawn divining rpc thread: {err}")))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self { socket_path, stop: Some(stop_tx), join: Some(join) }),
            Ok(Err(err)) => Err(err),
            Err(err) => Err(Error::Config(format!("divining rpc thread exited before ready: {err}"))),
        }
    }

    pub(crate) fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

impl Drop for DiviningHost {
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

fn poll_discord_bridge_once(db_path: &Path, bridge: &DiscordBridge, now: u64) -> Result<()> {
    let store = DiviningStore::open(db_path).map_err(|err| Error::Database(err.to_string()))?;
    let links = store.list_external_links("discord").map_err(|err| Error::Database(err.to_string()))?;
    if links.is_empty() {
        return Ok(());
    }
    let mut by_channel: std::collections::BTreeMap<String, Vec<TrackedLink>> = std::collections::BTreeMap::new();
    for link in links {
        by_channel
            .entry(link.external_channel_id)
            .or_default()
            .push(TrackedLink { thread_id: link.thread_id, external_message_id: link.external_message_id });
    }
    for (channel_id, tracked) in by_channel {
        let cursor = store.bridge_cursor("discord", &channel_id).map_err(|err| Error::Database(err.to_string()))?;
        let Ok(messages) = bridge.read_replies(&channel_id, cursor.as_deref()) else {
            continue;
        };
        let mut latest = cursor;
        for msg in messages {
            latest = Some(msg.message_id.clone());
            if msg.author_id != bridge.expected_author_id() || msg.content.trim().is_empty() {
                continue;
            }
            let Some((thread_id, text)) =
                match_inbound_message(msg.reply_to_message_id.as_deref(), &msg.content, &tracked)
            else {
                continue;
            };
            let Ok(Some(detail)) = store.get_thread(&thread_id) else {
                continue;
            };
            let unresolved = detail.attachments.iter().find(|a| a.verdict.is_none());
            if let Some(att) = unresolved
                && let Ok(payload) = att.decode_payload()
            {
                match parse_reply_for_attachment(&payload, &text) {
                    ParsedBridgeReply::Verdict { verdict, choice, note } => {
                        drop(store.submit_verdict(&NewVerdict {
                            attachment_id: att.id.clone(),
                            actor_id: "maintainer".to_owned(),
                            actor_role: AuthorRole::Maintainer,
                            verdict,
                            choice,
                            note,
                            message_id: None,
                            resolved_at: now,
                        }));
                        continue;
                    }
                    ParsedBridgeReply::Reply { body } => {
                        drop(store.add_reply(&NewReply {
                            id: None,
                            thread_id,
                            parent_message_id: None,
                            author_id: "maintainer".to_owned(),
                            author_role: AuthorRole::Maintainer,
                            body,
                            created_at: now,
                        }));
                        continue;
                    }
                }
            }
            drop(store.add_reply(&NewReply {
                id: None,
                thread_id,
                parent_message_id: None,
                author_id: "maintainer".to_owned(),
                author_role: AuthorRole::Maintainer,
                body: text,
                created_at: now,
            }));
        }
        if let Some(new_cursor) = latest {
            drop(store.set_bridge_cursor("discord", &channel_id, &new_cursor));
        }
    }
    Ok(())
}

fn with_divining_client<T, F, Fut>(socket_path: &Path, f: F) -> std::result::Result<T, String>
where
    F: FnOnce(egregore_contracts::divining_capnp::divining_service::Client) -> Fut,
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
            let (service, task) =
                connect_uds::<egregore_contracts::divining_capnp::divining_service::Client>(&sock).await?;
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
    Interface(Box<Interface>, &'a InterfaceLog),
}

impl<'a> Steps<'a> {
    /// Takes over the terminal for the interface, or leaves the console as it is.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the interface cannot take the terminal.
    pub(crate) fn open(log: &'a FaceLog, daemon_cfg: &DaemonConfig) -> Result<Self> {
        let FaceLog::Interface(log) = log else {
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
                log.write_down(&DaemonEvent::StartupStep { step: label, outcome: text })?;
                Ok(ui.finish_step(label, text)?)
            }
        }
    }

    /// Shows a startup warning: on its own line in the interface and in `daemon.log`, or on stderr.
    pub(crate) fn warn(&mut self, text: &str) -> Result<()> {
        match self {
            Self::Console => Ok(writeln!(io::stderr().lock(), "warning: {text}")?),
            Self::Interface(ui, log) => {
                log.write_down(&DaemonEvent::StartupWarning { warning: text })?;
                Ok(ui.warn("warning", text)?)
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

/// The daemon log on the console, or in the interface.
#[derive(Debug)]
pub(crate) enum FaceLog {
    Console(DaemonLogWriter<io::Stdout>),
    Interface(InterfaceLog),
}

impl FaceLog {
    /// Opens `daemon.log` for `face`. The interface's lines go through `lines`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the log's directory cannot be created.
    pub(crate) fn open(face: Face, lines: Sender<Update>) -> Result<Self> {
        let path = egregore_runtime::daemon_log::default_path()?;
        Ok(match face {
            Face::Console => Self::Console(DaemonLogWriter::stdout(path)?),
            Face::Interface => Self::Interface(InterfaceLog::new(path, lines)?),
        })
    }

    /// Returns the log the daemon loop records to.
    pub(crate) fn inner(&self) -> &dyn DaemonLog {
        match self {
            Self::Console(log) => log,
            Self::Interface(log) => log,
        }
    }
}

impl DaemonLog for FaceLog {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        self.inner().record(event)
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.inner().local_time(epoch_secs)
    }

    fn path(&self) -> Option<&Path> {
        self.inner().path()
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

/// The daemon log while the interface runs: each event goes to `daemon.log` and, as a line, to the interface.
#[derive(Debug)]
pub(crate) struct InterfaceLog {
    file: DaemonLogWriter<io::Sink>,
    lines: Sender<Update>,
}

impl InterfaceLog {
    /// Opens `daemon.log` at `path` and sends each event's line through `lines`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the log's directory cannot be created.
    pub(crate) fn new(path: PathBuf, lines: Sender<Update>) -> Result<Self> {
        Ok(Self { file: DaemonLogWriter::new(io::sink(), path)?, lines })
    }

    fn write_down(&self, event: &DaemonEvent<'_>) -> Result<()> {
        self.file.record(event)
    }

    fn send(&self, update: Update) {
        drop(self.lines.send(update));
    }
}

impl DaemonLog for InterfaceLog {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        self.file.record(event)?;
        let sentences = event.sentences(&|secs| self.file.local_time(secs));
        let time = self.file.local_time(now_epoch_secs());
        self.send(Update::Log(LogLine::of_event(event, &sentences, &time)));
        if let DaemonEvent::PassFinished { next_pass_at, .. } | DaemonEvent::PassFailed { next_pass_at, .. } = event {
            self.send(Update::NextPass(next_pass_at.map(|secs| self.file.local_time(secs))));
        }
        Ok(())
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.file.local_time(epoch_secs)
    }

    fn path(&self) -> Option<&Path> {
        self.file.path()
    }
}

/// The daemon loop's error stream while the interface runs: each line it writes becomes a warning in the log.
#[derive(Debug)]
pub(crate) struct InterfaceErrors {
    lines: Sender<Update>,
    clock: DaemonLogWriter<io::Sink>,
    pending: Vec<u8>,
}

impl InterfaceErrors {
    pub(crate) fn new(lines: Sender<Update>) -> Self {
        Self { lines, clock: DaemonLogWriter::console_only(io::sink()), pending: Vec::new() }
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

/// Paths used by the feed and the operator.
#[derive(Debug, Clone)]
pub(crate) struct Paths {
    pub(crate) config: Option<PathBuf>,
    pub(crate) ledger: Option<PathBuf>,
    pub(crate) socket: PathBuf,
}

/// Sends a snapshot of the ranked `divining` board, active agents, and polling state every two seconds.
pub(crate) fn feed(paths: &Paths, updates: &Sender<Update>, shutdown: &ShutdownSignal) {
    let clock = DaemonLogWriter::console_only(io::sink());
    let herdr = HerdrAdapter::default();
    let mut last_failure = None;
    while !shutdown.requested() {
        match snapshot(paths, &herdr, &clock) {
            Ok(snapshot) => {
                last_failure = None;
                drop(updates.send(Update::Snapshot(snapshot)));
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
    herdr: &HerdrAdapter,
    clock: &DaemonLogWriter<io::Sink>,
) -> std::result::Result<Snapshot, String> {
    let now = now_epoch_secs();
    let ranked = with_divining_client(&paths.socket, |service| async move {
        rpc_ranked_feed(&service, None, ThreadFilter::OpenOnly, now).await
    })?;
    let feed = ranked.iter().map(to_board_feed_item).collect();
    let terminals = herdr.list_terminals().map_err(|err| err.to_string())?;
    let ledger = open_ledger(paths.ledger.as_deref()).map_err(|err| err.to_string())?;
    let polling = ledger.daemon_polling_state().map_err(|err| err.to_string())?;
    Ok(Snapshot { feed, agents: Agents::count(&terminals), polling, now, time: clock.local_time(now) })
}

/// Carries out the maintainer's commands from the interface over `divining` RPC (`FeedViewer`).
pub(crate) struct CliOperator {
    paths: Paths,
    ledger: SqliteLedger,
    updates: Sender<Update>,
}

impl CliOperator {
    /// Opens the operator's ledger connection and keeps the `divining` RPC socket path and update channel.
    ///
    /// # Errors
    ///
    /// Returns ledger errors.
    pub(crate) fn new(paths: Paths, updates: Sender<Update>) -> Result<Self> {
        let ledger = open_ledger(paths.ledger.as_deref())?;
        Ok(Self { paths, ledger, updates })
    }

    fn revise_spec(&self, attachment_id: &str, spec_id: &str, issue: &str) -> std::result::Result<(), String> {
        let spec =
            with_divining_client(&self.paths.socket, |service| async move { rpc_get_spec(&service, spec_id).await })?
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
        with_divining_client(&self.paths.socket, |service| async move {
            rpc_revise_spec(&service, &att_id, "maintainer", AuthorRole::Maintainer, &revised, "", now_epoch_secs())
                .await
        })?;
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
                self.ledger.set_daemon_polling_state(*state, now_epoch_secs()).map_err(|err| err.to_string())
            }
            Command::ReadConfig => self.config().map(drop),
            Command::OpenThread { thread_id } => {
                let tid = ThreadId::parse(thread_id).map_err(|err| err.to_string())?;
                let detail =
                    with_divining_client(
                        &self.paths.socket,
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
                    author_id: "maintainer".to_owned(),
                    author_role: AuthorRole::Maintainer,
                    body: body.clone(),
                    created_at: now_epoch_secs(),
                };
                with_divining_client(&self.paths.socket, |service| async move { rpc_reply(&service, &reply).await })?;
                let refreshed =
                    with_divining_client(
                        &self.paths.socket,
                        |service| async move { rpc_get_thread(&service, &tid).await },
                    )?;
                drop(self.updates.send(Update::ThreadLoaded(to_board_thread_detail(&refreshed))));
                Ok(())
            }
            Command::SubmitVerdict { attachment_id, verdict, choice, note } => {
                let att_id = AttachmentId::parse(attachment_id).map_err(|err| err.to_string())?;
                let payload = NewVerdict {
                    attachment_id: att_id,
                    actor_id: "maintainer".to_owned(),
                    actor_role: AuthorRole::Maintainer,
                    verdict: from_board_verdict(*verdict),
                    choice: choice.clone(),
                    note: note.clone(),
                    message_id: None,
                    resolved_at: now_epoch_secs(),
                };
                with_divining_client(&self.paths.socket, |service| async move {
                    rpc_submit_verdict(&service, &payload).await
                })?;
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
                with_divining_client(&self.paths.socket, |service| async move {
                    rpc_set_reaction(&service, &target, "maintainer", kind, now_epoch_secs()).await
                })
            }
            Command::RecordEngagement(events) => {
                let converted: Vec<NewEngagementEvent> = events.iter().map(to_new_engagement).collect();
                with_divining_client(&self.paths.socket, |service| async move {
                    rpc_record_engagement(&service, &converted).await
                })
                .map(drop)
            }
            Command::Stop => Ok(()),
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
        last_activity_at: r.summary.last_activity_at,
        score: r.score,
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
                            .map(|f| BoardRequestedFile { path: f.path, reason: f.reason })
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
