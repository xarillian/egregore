//! Cap'n Proto RPC server and typed client helpers for `oneironautics.capnp`.

use std::path::Path;
use std::thread;

use capnp::capability::Rc;
use egregore_contracts::oneironautics_capnp as oc;
use egregore_ipc::rpc::{UdsServerHandle, spawn_uds_server};
use egregore_ipc::uds::PrivateUnixListener;
use rusqlite::Connection;
use tokio::sync::{mpsc, oneshot};

use crate::dream::{DreamRun, list_salience_signals, recent_dream_runs};
use crate::error::{Error, Result};
use crate::log::{Note, PinnedNote, WriteNoteInput, forget_note, note_of, open_log, pin_note, pinned_in, write_note};
use crate::mask::Masker;
use crate::recall::{RoleUsage, SessionContext, SessionSummary, list_sessions, session_contexts, usage_by_role};
use crate::salience::SalienceSignal;

const WORKER_QUEUE_CAPACITY: usize = 64;

/// Cloneable async handle dispatching `memory.db` work to a dedicated OS thread.
#[derive(Debug, Clone)]
pub struct MemoryHandle {
    tx: mpsc::Sender<MemoryCommand>,
}

enum MemoryCommand {
    ListSessions {
        project: Option<String>,
        since: Option<String>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<SessionSummary>>>,
    },
    ReadNote {
        note_id: i64,
        reply: oneshot::Sender<Result<Option<Note>>>,
    },
    PinnedNotes {
        project: String,
        now_iso: String,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<PinnedNote>>>,
    },
    SalienceSignals {
        dimension: Option<String>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<SalienceSignal>>>,
    },
    RecentDreamRuns {
        limit: usize,
        reply: oneshot::Sender<Result<Vec<DreamRun>>>,
    },
    WriteNote {
        project: String,
        note: String,
        sources: Vec<i64>,
        supersedes_id: Option<i64>,
        session_id: Option<String>,
        at: String,
        reply: oneshot::Sender<Result<Note>>,
    },
    PinNote {
        note_id: i64,
        pinned_at: String,
        expires_at: Option<String>,
        now_iso: String,
        reply: oneshot::Sender<Result<Note>>,
    },
    ForgetNote {
        note_id: i64,
        reply: oneshot::Sender<Result<bool>>,
    },
    UsageByRole {
        project: Option<String>,
        reply: oneshot::Sender<Result<Vec<RoleUsage>>>,
    },
    SessionContexts {
        project: Option<String>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<SessionContext>>>,
    },
}

impl MemoryHandle {
    /// Opens `db_path` upfront and spawns a dedicated worker thread owning the SQLite connection
    /// and fail-closed `masker`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] or [`Error::Sqlite`] if `memory.db` cannot be opened or upgraded.
    pub fn spawn(db_path: &Path, masker: Box<dyn Masker + Send>) -> Result<Self> {
        let mut conn = open_log(db_path)?;
        let (tx, mut rx) = mpsc::channel::<MemoryCommand>(WORKER_QUEUE_CAPACITY);
        drop(thread::Builder::new().name("oneironautics-store".to_owned()).spawn(move || {
            while let Some(cmd) = rx.blocking_recv() {
                dispatch(&mut conn, masker.as_ref(), cmd);
            }
        }));
        Ok(Self { tx })
    }

    async fn call<T>(&self, build: impl FnOnce(oneshot::Sender<Result<T>>) -> MemoryCommand) -> Result<T> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(build(reply_tx))
            .await
            .map_err(|err| Error::Ipc(format!("oneironautics store worker stopped: {err}")))?;
        reply_rx.await.map_err(|err| Error::Ipc(format!("oneironautics store worker dropped reply: {err}")))?
    }
}

fn dispatch(conn: &mut Connection, masker: &dyn Masker, cmd: MemoryCommand) {
    match cmd {
        MemoryCommand::ListSessions { project, since, limit, reply } => {
            drop(reply.send(list_sessions(conn, project.as_deref(), since.as_deref(), limit)));
        }
        MemoryCommand::ReadNote { note_id, reply } => {
            drop(reply.send(note_of(conn, note_id)));
        }
        MemoryCommand::PinnedNotes { project, now_iso, limit, reply } => {
            drop(reply.send(pinned_in(conn, &project, &now_iso, limit)));
        }
        MemoryCommand::SalienceSignals { dimension, limit, reply } => {
            drop(reply.send(list_salience_signals(conn, dimension.as_deref(), limit)));
        }
        MemoryCommand::RecentDreamRuns { limit, reply } => {
            drop(reply.send(recent_dream_runs(conn, limit)));
        }
        MemoryCommand::WriteNote { project, note, sources, supersedes_id, session_id, at, reply } => {
            let outcome = write_note(
                conn,
                masker,
                &WriteNoteInput {
                    project: &project,
                    note: &note,
                    sources: &sources,
                    supersedes_id,
                    session_id: session_id.as_deref(),
                    at: &at,
                },
            )
            .and_then(|written| {
                note_of(conn, written.id)?.ok_or_else(|| Error::Validation("written note missing".to_owned()))
            });
            drop(reply.send(outcome));
        }
        MemoryCommand::PinNote { note_id, pinned_at, expires_at, now_iso, reply } => {
            drop(reply.send(pin_note(conn, note_id, &pinned_at, expires_at.as_deref(), &now_iso)));
        }
        MemoryCommand::ForgetNote { note_id, reply } => {
            drop(reply.send(forget_note(conn, note_id)));
        }
        MemoryCommand::UsageByRole { project, reply } => {
            drop(reply.send(usage_by_role(conn, project.as_deref())));
        }
        MemoryCommand::SessionContexts { project, limit, reply } => {
            drop(reply.send(session_contexts(conn, project.as_deref(), limit)));
        }
    }
}

/// Builds a `OneironauticsService` capability backed by `handle`.
#[must_use]
pub fn service_client(handle: MemoryHandle) -> oc::oneironautics_service::Client {
    capnp_rpc::new_client(OneironauticsServiceServer { handle })
}

/// Builds a read-only `MemoryReader` capability backed by `handle`.
#[must_use]
pub fn memory_reader_client(handle: MemoryHandle) -> oc::memory_reader::Client {
    capnp_rpc::new_client(MemoryReaderServer { handle })
}

/// Builds a `NoteWriter` capability backed by `handle`.
#[must_use]
pub fn note_writer_client(handle: MemoryHandle) -> oc::note_writer::Client {
    capnp_rpc::new_client(NoteWriterServer { handle })
}

/// Builds a read-only `TokenUsageReader` capability backed by `handle`.
#[must_use]
pub fn token_usage_reader_client(handle: MemoryHandle) -> oc::token_usage_reader::Client {
    capnp_rpc::new_client(TokenUsageReaderServer { handle })
}

/// Binds an owner-only Unix domain socket at `socket_path` serving `OneironauticsService`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if binding the private listener fails.
pub fn spawn_oneironautics_uds_server(socket_path: &Path, handle: MemoryHandle) -> Result<UdsServerHandle> {
    let listener = PrivateUnixListener::bind(socket_path)?;
    Ok(spawn_uds_server(listener, move |_peer| service_client(handle.clone()).client))
}

struct OneironauticsServiceServer {
    handle: MemoryHandle,
}

impl oc::oneironautics_service::Server for OneironauticsServiceServer {
    async fn memory_reader(
        self: Rc<Self>,
        _params: oc::oneironautics_service::MemoryReaderParams,
        mut results: oc::oneironautics_service::MemoryReaderResults,
    ) -> capnp::Result<()> {
        results.get().set_reader(memory_reader_client(self.handle.clone()));
        Ok(())
    }

    async fn note_writer(
        self: Rc<Self>,
        _params: oc::oneironautics_service::NoteWriterParams,
        mut results: oc::oneironautics_service::NoteWriterResults,
    ) -> capnp::Result<()> {
        results.get().set_writer(note_writer_client(self.handle.clone()));
        Ok(())
    }

    async fn token_usage_reader(
        self: Rc<Self>,
        _params: oc::oneironautics_service::TokenUsageReaderParams,
        mut results: oc::oneironautics_service::TokenUsageReaderResults,
    ) -> capnp::Result<()> {
        results.get().set_reader(token_usage_reader_client(self.handle.clone()));
        Ok(())
    }
}

struct MemoryReaderServer {
    handle: MemoryHandle,
}

impl oc::memory_reader::Server for MemoryReaderServer {
    async fn list_sessions(
        self: Rc<Self>,
        params: oc::memory_reader::ListSessionsParams,
        mut results: oc::memory_reader::ListSessionsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let project = opt_text(p.get_project()?)?;
        let since = opt_text(p.get_since()?)?;
        let limit = usize::try_from(p.get_limit()).unwrap_or(usize::MAX);
        let sessions = self.handle.call(|reply| MemoryCommand::ListSessions { project, since, limit, reply }).await?;
        let mut out = results.get().init_sessions(list_len(sessions.len()));
        for (i, s) in (0_u32..).zip(&sessions) {
            write_session(out.reborrow().get(i), s);
        }
        Ok(())
    }

    async fn read_note(
        self: Rc<Self>,
        params: oc::memory_reader::ReadNoteParams,
        mut results: oc::memory_reader::ReadNoteResults,
    ) -> capnp::Result<()> {
        let note_id = params.get()?.get_note_id();
        match self.handle.call(|reply| MemoryCommand::ReadNote { note_id, reply }).await? {
            Some(note) => {
                let mut res = results.get();
                res.set_found(true);
                write_note_record(res.init_note(), &note);
            }
            None => results.get().set_found(false),
        }
        Ok(())
    }

    async fn pinned_notes(
        self: Rc<Self>,
        params: oc::memory_reader::PinnedNotesParams,
        mut results: oc::memory_reader::PinnedNotesResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let project = p.get_project()?.to_str()?.to_owned();
        let now_iso = p.get_now_iso()?.to_str()?.to_owned();
        let limit = usize::try_from(p.get_limit()).unwrap_or(usize::MAX);
        let notes = self.handle.call(|reply| MemoryCommand::PinnedNotes { project, now_iso, limit, reply }).await?;
        let mut out = results.get().init_notes(list_len(notes.len()));
        for (i, n) in (0_u32..).zip(&notes) {
            write_pinned_note(out.reborrow().get(i), n);
        }
        Ok(())
    }

    async fn salience_signals(
        self: Rc<Self>,
        params: oc::memory_reader::SalienceSignalsParams,
        mut results: oc::memory_reader::SalienceSignalsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let dimension = opt_text(p.get_dimension()?)?;
        let limit = usize::try_from(p.get_limit()).unwrap_or(usize::MAX);
        let signals = self.handle.call(|reply| MemoryCommand::SalienceSignals { dimension, limit, reply }).await?;
        let mut out = results.get().init_signals(list_len(signals.len()));
        for (i, s) in (0_u32..).zip(&signals) {
            write_salience_signal(out.reborrow().get(i), s);
        }
        Ok(())
    }

    async fn recent_dream_runs(
        self: Rc<Self>,
        params: oc::memory_reader::RecentDreamRunsParams,
        mut results: oc::memory_reader::RecentDreamRunsResults,
    ) -> capnp::Result<()> {
        let limit = usize::try_from(params.get()?.get_limit()).unwrap_or(usize::MAX);
        let runs = self.handle.call(|reply| MemoryCommand::RecentDreamRuns { limit, reply }).await?;
        let mut out = results.get().init_runs(list_len(runs.len()));
        for (i, r) in (0_u32..).zip(&runs) {
            write_dream_run(out.reborrow().get(i), r);
        }
        Ok(())
    }
}

struct NoteWriterServer {
    handle: MemoryHandle,
}

impl oc::note_writer::Server for NoteWriterServer {
    async fn write_note(
        self: Rc<Self>,
        params: oc::note_writer::WriteNoteParams,
        mut results: oc::note_writer::WriteNoteResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let project = p.get_project()?.to_str()?.to_owned();
        let note = p.get_note()?.to_str()?.to_owned();
        let sources = p.get_sources()?.iter().collect();
        let supersedes_id = p.get_has_supersedes_id().then_some(p.get_supersedes_id());
        let session_id = opt_text(p.get_session_id()?)?;
        let at = p.get_at()?.to_str()?.to_owned();
        let saved = self
            .handle
            .call(|reply| MemoryCommand::WriteNote { project, note, sources, supersedes_id, session_id, at, reply })
            .await?;
        write_note_record(results.get().init_written(), &saved);
        Ok(())
    }

    async fn pin_note(
        self: Rc<Self>,
        params: oc::note_writer::PinNoteParams,
        mut results: oc::note_writer::PinNoteResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let note_id = p.get_note_id();
        let pinned_at = p.get_pinned_at()?.to_str()?.to_owned();
        let expires_at = if p.get_has_expires_at() { Some(p.get_expires_at()?.to_str()?.to_owned()) } else { None };
        let now_iso = p.get_now_iso()?.to_str()?.to_owned();
        let pinned =
            self.handle.call(|reply| MemoryCommand::PinNote { note_id, pinned_at, expires_at, now_iso, reply }).await?;
        write_note_record(results.get().init_note(), &pinned);
        Ok(())
    }

    async fn forget_note(
        self: Rc<Self>,
        params: oc::note_writer::ForgetNoteParams,
        mut results: oc::note_writer::ForgetNoteResults,
    ) -> capnp::Result<()> {
        let note_id = params.get()?.get_note_id();
        let forgot = self.handle.call(|reply| MemoryCommand::ForgetNote { note_id, reply }).await?;
        results.get().set_forgot(forgot);
        Ok(())
    }
}

struct TokenUsageReaderServer {
    handle: MemoryHandle,
}

impl oc::token_usage_reader::Server for TokenUsageReaderServer {
    async fn usage_by_role(
        self: Rc<Self>,
        params: oc::token_usage_reader::UsageByRoleParams,
        mut results: oc::token_usage_reader::UsageByRoleResults,
    ) -> capnp::Result<()> {
        let project = opt_text(params.get()?.get_project()?)?;
        let rows = self.handle.call(|reply| MemoryCommand::UsageByRole { project, reply }).await?;
        let mut out = results.get().init_rows(list_len(rows.len()));
        for (i, r) in (0_u32..).zip(&rows) {
            write_role_usage(out.reborrow().get(i), r);
        }
        Ok(())
    }

    async fn session_contexts(
        self: Rc<Self>,
        params: oc::token_usage_reader::SessionContextsParams,
        mut results: oc::token_usage_reader::SessionContextsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let project = opt_text(p.get_project()?)?;
        let limit = usize::try_from(p.get_limit()).unwrap_or(usize::MAX);
        let rows = self.handle.call(|reply| MemoryCommand::SessionContexts { project, limit, reply }).await?;
        let mut out = results.get().init_rows(list_len(rows.len()));
        for (i, r) in (0_u32..).zip(&rows) {
            write_session_context(out.reborrow().get(i), r);
        }
        Ok(())
    }
}

/// Calls `MemoryReader::listSessions` on `service`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the RPC fails.
pub async fn rpc_list_sessions(
    service: &oc::oneironautics_service::Client,
    project: Option<&str>,
    since: Option<&str>,
    limit: u32,
) -> Result<Vec<SessionSummary>> {
    let reader = service.memory_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.list_sessions_request();
    req.get().set_project(project.unwrap_or(""));
    req.get().set_since(since.unwrap_or(""));
    req.get().set_limit(limit);
    let resp = req.send().promise.await?;
    resp.get()?.get_sessions()?.iter().map(read_session).collect()
}

/// Calls `MemoryReader::readNote` on `service`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the RPC fails.
pub async fn rpc_read_note(service: &oc::oneironautics_service::Client, note_id: i64) -> Result<Option<Note>> {
    let reader = service.memory_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.read_note_request();
    req.get().set_note_id(note_id);
    let resp = req.send().promise.await?;
    let res = resp.get()?;
    if res.get_found() { Ok(Some(read_note_record(res.get_note()?)?)) } else { Ok(None) }
}

/// Calls `MemoryReader::pinnedNotes` on `service`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the RPC fails.
pub async fn rpc_pinned_notes(
    service: &oc::oneironautics_service::Client,
    project: &str,
    now_iso: &str,
    limit: u32,
) -> Result<Vec<PinnedNote>> {
    let reader = service.memory_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.pinned_notes_request();
    req.get().set_project(project);
    req.get().set_now_iso(now_iso);
    req.get().set_limit(limit);
    let resp = req.send().promise.await?;
    resp.get()?.get_notes()?.iter().map(read_pinned_note).collect()
}

/// Calls `MemoryReader::salienceSignals` on `service`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the RPC fails.
pub async fn rpc_salience_signals(
    service: &oc::oneironautics_service::Client,
    dimension: Option<&str>,
    limit: u32,
) -> Result<Vec<SalienceSignal>> {
    let reader = service.memory_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.salience_signals_request();
    req.get().set_dimension(dimension.unwrap_or(""));
    req.get().set_limit(limit);
    let resp = req.send().promise.await?;
    resp.get()?.get_signals()?.iter().map(read_salience_signal).collect()
}

/// Calls `MemoryReader::recentDreamRuns` on `service`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the RPC fails.
pub async fn rpc_recent_dream_runs(service: &oc::oneironautics_service::Client, limit: u32) -> Result<Vec<DreamRun>> {
    let reader = service.memory_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.recent_dream_runs_request();
    req.get().set_limit(limit);
    let resp = req.send().promise.await?;
    resp.get()?.get_runs()?.iter().map(read_dream_run).collect()
}

/// Calls `NoteWriter::writeNote` on `service`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the RPC fails.
pub async fn rpc_write_note(service: &oc::oneironautics_service::Client, input: &WriteNoteInput<'_>) -> Result<Note> {
    let writer = service.note_writer_request().send().promise.await?.get()?.get_writer()?;
    let mut req = writer.write_note_request();
    let mut params = req.get();
    params.set_project(input.project);
    params.set_note(input.note);
    let mut sources = params.reborrow().init_sources(list_len(input.sources.len()));
    for (i, &id) in (0_u32..).zip(input.sources) {
        sources.set(i, id);
    }
    params.set_has_supersedes_id(input.supersedes_id.is_some());
    params.set_supersedes_id(input.supersedes_id.unwrap_or(0));
    params.set_session_id(input.session_id.unwrap_or(""));
    params.set_at(input.at);
    let resp = req.send().promise.await?;
    read_note_record(resp.get()?.get_written()?)
}

/// Calls `NoteWriter::pinNote` on `service`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the RPC fails.
pub async fn rpc_pin_note(
    service: &oc::oneironautics_service::Client,
    note_id: i64,
    pinned_at: &str,
    expires_at: Option<&str>,
    now_iso: &str,
) -> Result<Note> {
    let writer = service.note_writer_request().send().promise.await?.get()?.get_writer()?;
    let mut req = writer.pin_note_request();
    req.get().set_note_id(note_id);
    req.get().set_pinned_at(pinned_at);
    req.get().set_has_expires_at(expires_at.is_some());
    req.get().set_expires_at(expires_at.unwrap_or(""));
    req.get().set_now_iso(now_iso);
    let resp = req.send().promise.await?;
    read_note_record(resp.get()?.get_note()?)
}

/// Calls `NoteWriter::forgetNote` on `service`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the RPC fails.
pub async fn rpc_forget_note(service: &oc::oneironautics_service::Client, note_id: i64) -> Result<bool> {
    let writer = service.note_writer_request().send().promise.await?.get()?.get_writer()?;
    let mut req = writer.forget_note_request();
    req.get().set_note_id(note_id);
    let resp = req.send().promise.await?;
    Ok(resp.get()?.get_forgot())
}

/// Calls `TokenUsageReader::usageByRole` on `service`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the RPC fails.
pub async fn rpc_usage_by_role(
    service: &oc::oneironautics_service::Client,
    project: Option<&str>,
) -> Result<Vec<RoleUsage>> {
    let reader = service.token_usage_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.usage_by_role_request();
    req.get().set_project(project.unwrap_or(""));
    let resp = req.send().promise.await?;
    resp.get()?.get_rows()?.iter().map(read_role_usage).collect()
}

/// Calls `TokenUsageReader::sessionContexts` on `service`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the RPC fails.
pub async fn rpc_session_contexts(
    service: &oc::oneironautics_service::Client,
    project: Option<&str>,
    limit: u32,
) -> Result<Vec<SessionContext>> {
    let reader = service.token_usage_reader_request().send().promise.await?.get()?.get_reader()?;
    let mut req = reader.session_contexts_request();
    req.get().set_project(project.unwrap_or(""));
    req.get().set_limit(limit);
    let resp = req.send().promise.await?;
    resp.get()?.get_rows()?.iter().map(read_session_context).collect()
}

/// Returns `len` as a Cap'n Proto list length. A list cannot hold more than `u32::MAX` entries, so longer input is cut.
fn list_len(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// Returns the text of an optional record field, or `None` when the record's `has` flag marks it absent.
fn present(field: Option<capnp::Result<capnp::text::Reader<'_>>>) -> Result<Option<String>> {
    field.map(|text| Ok(text?.to_str()?.to_owned())).transpose()
}

fn opt_text(reader: capnp::text::Reader<'_>) -> capnp::Result<Option<String>> {
    let text = reader.to_str()?;
    Ok((!text.trim().is_empty()).then(|| text.to_owned()))
}

fn write_session(mut b: oc::session_record::Builder<'_>, s: &SessionSummary) {
    b.set_id(&s.id);
    b.set_harness(&s.harness);
    b.set_project(&s.project);
    b.set_has_title(s.title.is_some());
    b.set_title(s.title.as_deref().unwrap_or(""));
    b.set_has_parent_session_id(s.parent_session_id.is_some());
    b.set_parent_session_id(s.parent_session_id.as_deref().unwrap_or(""));
    b.set_has_started_at(s.started_at.is_some());
    b.set_started_at(s.started_at.as_deref().unwrap_or(""));
    b.set_has_ended_at(s.ended_at.is_some());
    b.set_ended_at(s.ended_at.as_deref().unwrap_or(""));
    b.set_events(s.events);
    b.set_has_first_prompt(s.first_prompt.is_some());
    b.set_first_prompt(s.first_prompt.as_deref().unwrap_or(""));
}

fn read_session(r: oc::session_record::Reader<'_>) -> Result<SessionSummary> {
    Ok(SessionSummary {
        id: r.get_id()?.to_str()?.to_owned(),
        harness: r.get_harness()?.to_str()?.to_owned(),
        project: r.get_project()?.to_str()?.to_owned(),
        title: present(r.get_has_title().then(|| r.get_title()))?,
        parent_session_id: present(r.get_has_parent_session_id().then(|| r.get_parent_session_id()))?,
        started_at: present(r.get_has_started_at().then(|| r.get_started_at()))?,
        ended_at: present(r.get_has_ended_at().then(|| r.get_ended_at()))?,
        events: r.get_events(),
        first_prompt: present(r.get_has_first_prompt().then(|| r.get_first_prompt()))?,
    })
}

fn write_note_record(mut b: oc::note_record::Builder<'_>, n: &Note) {
    b.set_id(n.id);
    b.set_project(&n.project);
    b.set_note(&n.note);
    b.set_written_at(&n.written_at);
    b.set_has_superseded_by(n.superseded_by.is_some());
    b.set_superseded_by(n.superseded_by.unwrap_or(0));
    let mut sources = b.init_sources(list_len(n.sources.len()));
    for (i, &id) in (0_u32..).zip(&n.sources) {
        sources.set(i, id);
    }
}

fn read_note_record(r: oc::note_record::Reader<'_>) -> Result<Note> {
    let sources = r.get_sources()?.iter().collect();
    Ok(Note {
        id: r.get_id(),
        project: r.get_project()?.to_str()?.to_owned(),
        note: r.get_note()?.to_str()?.to_owned(),
        written_at: r.get_written_at()?.to_str()?.to_owned(),
        superseded_by: r.get_has_superseded_by().then_some(r.get_superseded_by()),
        sources,
    })
}

fn write_pinned_note(mut b: oc::pinned_note_record::Builder<'_>, n: &PinnedNote) {
    b.set_id(n.id);
    b.set_project(&n.project);
    b.set_note(&n.note);
    b.set_written_at(&n.written_at);
    b.set_pinned_at(&n.pinned_at);
    b.set_has_expires_at(n.expires_at.is_some());
    b.set_expires_at(n.expires_at.as_deref().unwrap_or(""));
    let mut sources = b.init_sources(list_len(n.sources.len()));
    for (i, &id) in (0_u32..).zip(&n.sources) {
        sources.set(i, id);
    }
}

fn read_pinned_note(r: oc::pinned_note_record::Reader<'_>) -> Result<PinnedNote> {
    let sources = r.get_sources()?.iter().collect();
    Ok(PinnedNote {
        id: r.get_id(),
        project: r.get_project()?.to_str()?.to_owned(),
        note: r.get_note()?.to_str()?.to_owned(),
        written_at: r.get_written_at()?.to_str()?.to_owned(),
        sources,
        pinned_at: r.get_pinned_at()?.to_str()?.to_owned(),
        expires_at: present(r.get_has_expires_at().then(|| r.get_expires_at()))?,
    })
}

fn write_salience_signal(mut b: oc::salience_signal_record::Builder<'_>, s: &SalienceSignal) {
    b.set_dimension(&s.dimension);
    b.set_target(&s.target);
    b.set_opens(s.opens);
    b.set_replies(s.replies);
    b.set_reactions(s.reactions);
    b.set_skips(s.skips);
    b.set_dismissals(s.dismissals);
    b.set_snoozes(s.snoozes);
    b.set_dwell_ms(s.dwell_ms);
    b.set_impressions(s.impressions);
    b.set_score(s.score);
    b.set_updated_at(&s.updated_at);
}

fn read_salience_signal(r: oc::salience_signal_record::Reader<'_>) -> Result<SalienceSignal> {
    Ok(SalienceSignal {
        dimension: r.get_dimension()?.to_str()?.to_owned(),
        target: r.get_target()?.to_str()?.to_owned(),
        opens: r.get_opens(),
        replies: r.get_replies(),
        reactions: r.get_reactions(),
        skips: r.get_skips(),
        dismissals: r.get_dismissals(),
        snoozes: r.get_snoozes(),
        dwell_ms: r.get_dwell_ms(),
        impressions: r.get_impressions(),
        score: r.get_score(),
        updated_at: r.get_updated_at()?.to_str()?.to_owned(),
    })
}

fn write_dream_run(mut b: oc::dream_run_record::Builder<'_>, r: &DreamRun) {
    b.set_id(r.id);
    b.set_ran_at(&r.ran_at);
    b.set_from_seq(r.from_seq);
    b.set_to_seq(r.to_seq);
    b.set_events_ingested(r.events_ingested);
    b.set_has_proposal_id(r.proposal_id.is_some());
    b.set_proposal_id(r.proposal_id.as_deref().unwrap_or(""));
    b.set_has_rationale(r.rationale.is_some());
    b.set_rationale(r.rationale.as_deref().unwrap_or(""));
}

fn read_dream_run(r: oc::dream_run_record::Reader<'_>) -> Result<DreamRun> {
    Ok(DreamRun {
        id: r.get_id(),
        ran_at: r.get_ran_at()?.to_str()?.to_owned(),
        from_seq: r.get_from_seq(),
        to_seq: r.get_to_seq(),
        events_ingested: r.get_events_ingested(),
        proposal_id: present(r.get_has_proposal_id().then(|| r.get_proposal_id()))?,
        rationale: present(r.get_has_rationale().then(|| r.get_rationale()))?,
    })
}

fn write_role_usage(mut b: oc::role_usage_record::Builder<'_>, r: &RoleUsage) {
    b.set_project(&r.project);
    b.set_role(&r.role);
    b.set_harness(&r.harness);
    b.set_model(&r.model);
    b.set_requests(r.requests);
    b.set_input_tokens(r.input_tokens);
    b.set_cache_read_tokens(r.cache_read_tokens);
    b.set_cache_write_tokens(r.cache_write_tokens);
    b.set_output_tokens(r.output_tokens);
}

fn read_role_usage(r: oc::role_usage_record::Reader<'_>) -> Result<RoleUsage> {
    Ok(RoleUsage {
        project: r.get_project()?.to_str()?.to_owned(),
        role: r.get_role()?.to_str()?.to_owned(),
        harness: r.get_harness()?.to_str()?.to_owned(),
        model: r.get_model()?.to_str()?.to_owned(),
        requests: r.get_requests(),
        input_tokens: r.get_input_tokens(),
        cache_read_tokens: r.get_cache_read_tokens(),
        cache_write_tokens: r.get_cache_write_tokens(),
        output_tokens: r.get_output_tokens(),
    })
}

fn write_session_context(mut b: oc::session_context_record::Builder<'_>, r: &SessionContext) {
    b.set_session_id(&r.session_id);
    b.set_project(&r.project);
    b.set_role(&r.role);
    b.set_harness(&r.harness);
    b.set_requests(r.requests);
    b.set_has_first_context(r.first_context.is_some());
    b.set_first_context(r.first_context.unwrap_or(0));
    b.set_max_context(r.max_context);
}

fn read_session_context(r: oc::session_context_record::Reader<'_>) -> Result<SessionContext> {
    Ok(SessionContext {
        session_id: r.get_session_id()?.to_str()?.to_owned(),
        project: r.get_project()?.to_str()?.to_owned(),
        role: r.get_role()?.to_str()?.to_owned(),
        harness: r.get_harness()?.to_str()?.to_owned(),
        requests: r.get_requests(),
        first_context: r.get_has_first_context().then_some(r.get_first_context()),
        max_context: r.get_max_context(),
    })
}
