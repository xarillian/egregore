//! A daemon that answers `swarm.sock`, `divining.sock`, and `factory.sock` with what a test sets. It writes the Cap'n
//! Proto answers itself, because `ui/` may not depend on the crates that serve the real ones.
use capnp::capability::Rc;
use egregore_client::{
    DaemonPollingState, GraphSnapshot, HarnessUsage, HeldAction, HeldState, PollingUndo, WorkIssue, WorkItem,
    divining_capnp as dc, factory_capnp as fc, rpc_set_polling_state, swarm_capnp as sc,
};
use egregore_contracts::wire::{
    graph::write_snapshot,
    list_len, text_str,
    usage::write_usage,
    work::{write_issue, write_item},
    write_list,
};
use egregore_contracts::xdg::runtime_socket_path;
use egregore_ipc::{
    rpc::{connect_uds, spawn_uds_server},
    uds::PrivateUnixListener,
};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::{sync::oneshot, task::LocalSet};

#[derive(Clone)]
pub(crate) struct FakeThread {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) replies: Vec<String>,
    /// The note of the verdict on its spec draft, which also resolves the thread.
    pub(crate) answer: Option<String>,
}

impl FakeThread {
    pub(crate) fn new(id: &str, title: &str) -> Self {
        Self { id: id.into(), title: title.into(), replies: Vec::new(), answer: None }
    }
}

/// One action the fake holds. It drops none when its undo time ends.
#[derive(Clone)]
pub(crate) struct FakeHeld {
    pub(crate) id: u64,
    pub(crate) action: HeldAction,
    pub(crate) state: HeldState,
    pub(crate) reason: String,
}

/// Whether the fake answers a call.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Answering {
    #[default]
    Answered,
    Hung,
}

#[derive(Default)]
pub(crate) struct Answers {
    pub(crate) thread_reads: Answering,
    /// Whether the fake answers a call that holds an action.
    pub(crate) holds: Answering,
    pub(crate) polling: DaemonPollingState,
    pub(crate) polling_undo: Option<PollingUndo>,
    /// How long a change of the daemon can be undone, in milliseconds, or an hour when unset.
    pub(crate) polling_undo_ms: Option<u64>,
    pub(crate) stopping: u32,
    pub(crate) stopped: u32,
    pub(crate) threads: Vec<FakeThread>,
    pub(crate) score: f64,
    /// The issues the factory answers with, or `None` while it has not read its projects.
    pub(crate) issues: Option<Vec<WorkIssue>>,
    pub(crate) graphs: Vec<GraphSnapshot>,
    pub(crate) usage: Vec<HarnessUsage>,
    /// Each change of the daemon and each call on the board and the factory so far, such as `ranked_feed`,
    /// `get_thread thr-1`, `get_spec spec-1`, `change_polling Paused`, `undo_polling 1`, `swarm_snapshot`, `undo 1`,
    /// `work`, `item acme/app#4`, `graph acme/app`, or `usage`. A `hold` shows its action as JSON.
    pub(crate) asked: Vec<String>,
    pub(crate) held: Vec<FakeHeld>,
    /// Why the fake refuses to hold anything, when set.
    pub(crate) refusal: Option<String>,
}

impl Answers {
    /// Ends the undo time of a change of the daemon that is past it, as the real daemon's timer does.
    fn end_undo_time(&mut self) {
        let ended = self.polling_undo.take_if(|undo| undo.undo_until_ms <= crate::model::now_ms());
        if ended.is_some_and(|undo| undo.waits()) {
            self.polling = DaemonPollingState::Polling;
        }
    }
}

/// Serves the sockets on a thread of its own while started.
#[derive(Default)]
pub(crate) struct FakeDaemon {
    answers: Arc<Mutex<Answers>>,
    serving: Option<(oneshot::Sender<()>, std::thread::JoinHandle<()>)>,
}

impl FakeDaemon {
    pub(crate) fn answers(&self) -> MutexGuard<'_, Answers> {
        self.answers.lock().unwrap()
    }

    pub(crate) fn start(&mut self) {
        let (stop, stopped) = oneshot::channel();
        let (listening, listens) = std::sync::mpsc::channel();
        let server = Server(self.answers.clone());
        let thread = std::thread::spawn(move || {
            block_on(async {
                let swarm = server.clone();
                let _swarm = spawn_uds_server(listener("swarm"), move |_| {
                    capnp_rpc::new_client::<sc::swarm_service::Client, _>(swarm.clone()).client
                });
                let divining = server.clone();
                let _divining = spawn_uds_server(listener("divining"), move |_| {
                    capnp_rpc::new_client::<dc::divining_service::Client, _>(divining.clone()).client
                });
                let _factory = spawn_uds_server(listener("factory"), move |_| {
                    capnp_rpc::new_client::<fc::factory_service::Client, _>(server.clone()).client
                });
                listening.send(()).unwrap();
                // A test that ends without `stop` drops the sender, which also ends the serving.
                stopped.await.ok();
            });
        });
        listens.recv().unwrap();
        self.serving = Some((stop, thread));
    }

    /// Stops serving, which removes the sockets and closes every connection.
    pub(crate) fn stop(&mut self) {
        let (stop, thread) = self.serving.take().unwrap();
        stop.send(()).unwrap();
        thread.join().unwrap();
    }
}

/// Pauses or resumes the daemon through its socket, as another client would.
pub(crate) fn set_polling_state(state: DaemonPollingState) {
    block_on(async {
        let path = runtime_socket_path("swarm").unwrap();
        let (client, _task) = connect_uds::<sc::swarm_service::Client>(&path).await.unwrap();
        rpc_set_polling_state(&client, state, 0).await.unwrap();
    });
}

/// Runs `future` on a current-thread runtime, and drops every task it spawned.
fn block_on(future: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    LocalSet::new().block_on(&runtime, future);
}

fn listener(service: &str) -> PrivateUnixListener {
    PrivateUnixListener::bind(&runtime_socket_path(service).unwrap()).unwrap()
}

#[derive(Clone)]
struct Server(Arc<Mutex<Answers>>);

impl Server {
    fn client<C: capnp::capability::FromServer<Self>>(&self) -> C {
        capnp_rpc::new_client(self.clone())
    }

    fn open_threads(&self) -> Vec<FakeThread> {
        self.0.lock().unwrap().threads.iter().filter(|thread| thread.answer.is_none()).cloned().collect()
    }
}

impl sc::swarm_service::Server for Server {
    async fn daemon_control(
        self: Rc<Self>,
        _params: sc::swarm_service::DaemonControlParams,
        mut results: sc::swarm_service::DaemonControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(self.client());
        Ok(())
    }

    async fn observer(
        self: Rc<Self>,
        _params: sc::swarm_service::ObserverParams,
        mut results: sc::swarm_service::ObserverResults,
    ) -> capnp::Result<()> {
        results.get().set_observer(self.client());
        Ok(())
    }
}

impl sc::swarm_observer::Server for Server {
    async fn snapshot(
        self: Rc<Self>,
        _params: sc::swarm_observer::SnapshotParams,
        mut results: sc::swarm_observer::SnapshotResults,
    ) -> capnp::Result<()> {
        let mut answers = self.0.lock().unwrap();
        answers.asked.push("swarm_snapshot".into());
        let mut agents = results.get().init_snapshot().init_agents();
        agents.set_stopping(answers.stopping);
        agents.set_stopped(answers.stopped);
        Ok(())
    }
}

fn to_wire(state: DaemonPollingState) -> sc::PollingState {
    match state {
        DaemonPollingState::Polling => sc::PollingState::Polling,
        DaemonPollingState::Paused => sc::PollingState::Paused,
        DaemonPollingState::Stopped => sc::PollingState::Stopped,
    }
}

fn from_wire(state: sc::PollingState) -> DaemonPollingState {
    match state {
        sc::PollingState::Polling => DaemonPollingState::Polling,
        sc::PollingState::Paused => DaemonPollingState::Paused,
        sc::PollingState::Stopped => DaemonPollingState::Stopped,
    }
}

impl sc::daemon_control::Server for Server {
    async fn polling_state(
        self: Rc<Self>,
        _params: sc::daemon_control::PollingStateParams,
        mut results: sc::daemon_control::PollingStateResults,
    ) -> capnp::Result<()> {
        let mut answers = self.0.lock().unwrap();
        answers.end_undo_time();
        results.get().set_state(to_wire(answers.polling));
        Ok(())
    }

    async fn set_polling_state(
        self: Rc<Self>,
        params: sc::daemon_control::SetPollingStateParams,
        _results: sc::daemon_control::SetPollingStateResults,
    ) -> capnp::Result<()> {
        let mut answers = self.0.lock().unwrap();
        answers.polling = from_wire(params.get()?.get_state()?);
        answers.polling_undo = None;
        Ok(())
    }

    async fn change_polling(
        self: Rc<Self>,
        params: sc::daemon_control::ChangePollingParams,
        mut results: sc::daemon_control::ChangePollingResults,
    ) -> capnp::Result<()> {
        let to = from_wire(params.get()?.get_state()?);
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("change_polling {to:?}"));
        if answers.polling == to {
            answers.polling_undo.take_if(|undo| undo.waits());
            return Ok(());
        }
        if to == DaemonPollingState::Polling && answers.polling_undo.is_some_and(|undo| undo.waits()) {
            return Ok(());
        }
        let id = answers.asked.iter().filter(|asked| asked.starts_with("change_polling")).count();
        let id = u64::try_from(id).unwrap();
        let undo_ms = answers.polling_undo_ms.unwrap_or(3_600_000);
        let undo_until_ms = crate::model::now_ms() + undo_ms;
        let undo = PollingUndo { id, from: answers.polling, to, undo_until_ms, undo_ms };
        answers.polling_undo = Some(undo);
        if !undo.waits() {
            answers.polling = to;
        }
        results.get().set_changed(true);
        results.get().set_id(id);
        Ok(())
    }

    async fn undo_polling(
        self: Rc<Self>,
        params: sc::daemon_control::UndoPollingParams,
        _results: sc::daemon_control::UndoPollingResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_id();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("undo_polling {id}"));
        let undo = answers.polling_undo.take_if(|undo| undo.id == id);
        answers.polling = undo.ok_or_else(|| refused("This can no longer be undone."))?.from;
        Ok(())
    }

    async fn polling_undo(
        self: Rc<Self>,
        _params: sc::daemon_control::PollingUndoParams,
        mut results: sc::daemon_control::PollingUndoResults,
    ) -> capnp::Result<()> {
        let mut answers = self.0.lock().unwrap();
        answers.end_undo_time();
        let mut found = results.get();
        found.set_state(to_wire(answers.polling));
        if let Some(undo) = answers.polling_undo {
            found.set_found(true);
            let mut out = found.init_undo();
            out.set_id(undo.id);
            out.set_from(to_wire(undo.from));
            out.set_to(to_wire(undo.to));
            out.set_undo_until_ms(undo.undo_until_ms);
            out.set_undo_ms(undo.undo_ms);
        }
        Ok(())
    }
}

impl dc::divining_service::Server for Server {
    async fn board_reader(
        self: Rc<Self>,
        _params: dc::divining_service::BoardReaderParams,
        mut results: dc::divining_service::BoardReaderResults,
    ) -> capnp::Result<()> {
        results.get().set_reader(self.client());
        Ok(())
    }

    async fn feed_viewer(
        self: Rc<Self>,
        _params: dc::divining_service::FeedViewerParams,
        mut results: dc::divining_service::FeedViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(self.client());
        Ok(())
    }
}

impl dc::board_reader::Server for Server {
    async fn ranked_feed(
        self: Rc<Self>,
        _params: dc::board_reader::RankedFeedParams,
        mut results: dc::board_reader::RankedFeedResults,
    ) -> capnp::Result<()> {
        let threads = self.open_threads();
        let score = {
            let mut answers = self.0.lock().unwrap();
            answers.asked.push("ranked_feed".into());
            answers.score
        };
        let mut list = results.get().init_threads(u32::try_from(threads.len()).unwrap());
        for (index, thread) in (0..).zip(&threads) {
            let mut ranked = list.reborrow().get(index);
            write_summary(ranked.reborrow().init_summary(), thread);
            ranked.set_score(score);
        }
        Ok(())
    }

    async fn get_thread(
        self: Rc<Self>,
        params: dc::board_reader::GetThreadParams,
        mut results: dc::board_reader::GetThreadResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_thread_id()?.get_value()?.to_string()?;
        let (found, reads) = {
            let mut answers = self.0.lock().unwrap();
            answers.asked.push(format!("get_thread {id}"));
            (answers.threads.iter().find(|thread| thread.id == id).cloned(), answers.thread_reads)
        };
        if reads == Answering::Hung {
            std::future::pending::<()>().await;
        }
        let thread = found.ok_or_else(|| capnp::Error::failed(format!("no thread {id}")))?;
        write_detail(results.get().init_thread(), &thread);
        Ok(())
    }
}

impl dc::feed_viewer::Server for Server {
    async fn hold(
        self: Rc<Self>,
        params: dc::feed_viewer::HoldParams,
        mut results: dc::feed_viewer::HoldResults,
    ) -> capnp::Result<()> {
        let json = params.get()?.get_action_json()?.to_string()?;
        let holds = {
            let mut answers = self.0.lock().unwrap();
            answers.asked.push(format!("hold {json}"));
            answers.holds
        };
        if holds == Answering::Hung {
            std::future::pending::<()>().await;
        }
        let mut answers = self.0.lock().unwrap();
        if let Some(refusal) = &answers.refusal {
            return Err(refused(refusal));
        }
        let action = HeldAction::from_json(&json).map_err(|error| capnp::Error::failed(error.to_string()))?;
        let state = match action {
            HeldAction::Reaction { .. } => HeldState::Applied,
            HeldAction::Reply { .. } | HeldAction::Verdict { .. } | HeldAction::Revision { .. } => HeldState::Waiting,
        };
        let id = answers.held.last().map_or(1, |held| held.id + 1);
        answers.held.push(FakeHeld { id, action, state, reason: String::new() });
        results.get().set_id(id);
        Ok(())
    }

    async fn undo(
        self: Rc<Self>,
        params: dc::feed_viewer::UndoParams,
        _results: dc::feed_viewer::UndoResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_id();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("undo {id}"));
        let before = answers.held.len();
        answers.held.retain(|held| held.id != id);
        if answers.held.len() == before {
            return Err(refused("This can no longer be undone."));
        }
        Ok(())
    }

    async fn send_again(
        self: Rc<Self>,
        params: dc::feed_viewer::SendAgainParams,
        _results: dc::feed_viewer::SendAgainResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_id();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("send_again {id}"));
        for held in answers.held.iter_mut().filter(|held| held.id == id) {
            held.state = HeldState::Waiting;
            held.reason = String::new();
        }
        Ok(())
    }

    async fn waiting_answers(
        self: Rc<Self>,
        _params: dc::feed_viewer::WaitingAnswersParams,
        mut results: dc::feed_viewer::WaitingAnswersResults,
    ) -> capnp::Result<()> {
        let answers = self.0.lock().unwrap();
        let mut list = results.get().init_answers(u32::try_from(answers.held.len()).unwrap());
        for (index, held) in (0..).zip(&answers.held) {
            write_held(list.reborrow().get(index), held, &answers.threads)?;
        }
        Ok(())
    }

    async fn get_spec(
        self: Rc<Self>,
        _params: dc::feed_viewer::GetSpecParams,
        mut results: dc::feed_viewer::GetSpecResults,
    ) -> capnp::Result<()> {
        self.0.lock().unwrap().asked.push("get_spec spec-1".into());
        let mut found = results.get();
        found.set_found(true);
        let mut spec = found.init_spec();
        spec.set_id("spec-1");
        spec.set_body("# Spec");
        Ok(())
    }
}

/// Returns what a daemon answers when it refuses for `reason`.
fn refused(reason: &str) -> capnp::Error {
    capnp::Error::failed(egregore_contracts::Error::Validation(reason.to_owned()).to_string())
}

/// Writes `held` as an answer on the first of `threads`, with an undo time of 8 seconds that ends in an hour.
fn write_held(mut answer: dc::held_answer::Builder<'_>, held: &FakeHeld, threads: &[FakeThread]) -> capnp::Result<()> {
    let thread = threads.first().ok_or_else(|| capnp::Error::failed("no thread".into()))?;
    answer.set_id(held.id);
    answer.reborrow().init_thread_id().set_value(thread.id.as_str());
    answer.set_thread_title(thread.title.as_str());
    answer.set_action_json(held.action.to_json().map_err(|error| capnp::Error::failed(error.to_string()))?);
    answer.set_state(match held.state {
        HeldState::Waiting => dc::HeldState::Waiting,
        HeldState::Applied => dc::HeldState::Applied,
        HeldState::NotApplied => dc::HeldState::NotApplied,
    });
    answer.set_reason(held.reason.as_str());
    answer.set_undo_until_ms(crate::model::now_ms() + 3_600_000);
    answer.set_undo_ms(8000);
    Ok(())
}

impl fc::factory_service::Server for Server {
    async fn graph_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::GraphViewerParams,
        mut results: fc::factory_service::GraphViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(self.client());
        Ok(())
    }

    async fn work_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::WorkViewerParams,
        mut results: fc::factory_service::WorkViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(self.client());
        Ok(())
    }

    async fn usage_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::UsageViewerParams,
        mut results: fc::factory_service::UsageViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(self.client());
        Ok(())
    }
}

impl fc::usage_viewer::Server for Server {
    async fn usage(
        self: Rc<Self>,
        _params: fc::usage_viewer::UsageParams,
        mut results: fc::usage_viewer::UsageResults,
    ) -> capnp::Result<()> {
        let mut answers = self.0.lock().unwrap();
        answers.asked.push("usage".into());
        write_list(results.get().init_harnesses(list_len(answers.usage.len())), &answers.usage, write_usage);
        Ok(())
    }
}

impl fc::graph_viewer::Server for Server {
    async fn snapshot(
        self: Rc<Self>,
        params: fc::graph_viewer::SnapshotParams,
        mut results: fc::graph_viewer::SnapshotResults,
    ) -> capnp::Result<()> {
        let project = text_str(params.get()?.get_project()?)?.to_owned();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("graph {project}"));
        if let Some(graph) = answers.graphs.iter().find(|graph| graph.project == project) {
            let mut found = results.get();
            found.set_found(true);
            write_snapshot(found.init_snapshot(), graph);
        }
        Ok(())
    }
}

impl Server {
    /// Notes `read` and returns the issues, as a factory that has read its projects does.
    fn issues(&self, read: String) -> capnp::Result<Vec<WorkIssue>> {
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(read);
        let not_read = || capnp::Error::failed("the daemon has not read its projects yet".into());
        answers.issues.clone().ok_or_else(not_read)
    }
}

impl fc::work_viewer::Server for Server {
    async fn work(
        self: Rc<Self>,
        _params: fc::work_viewer::WorkParams,
        mut results: fc::work_viewer::WorkResults,
    ) -> capnp::Result<()> {
        let issues = self.issues("work".into())?;
        write_list(results.get().init_issues(list_len(issues.len())), &issues, write_issue);
        Ok(())
    }

    async fn item(
        self: Rc<Self>,
        params: fc::work_viewer::ItemParams,
        mut results: fc::work_viewer::ItemResults,
    ) -> capnp::Result<()> {
        let id = text_str(params.get()?.get_id()?)?.to_owned();
        let issues = self.issues(format!("item {id}"))?;
        if let Some(issue) = issues.into_iter().find(|issue| issue.id == id) {
            let item = WorkItem {
                issue,
                pull_request: None,
                agents: Vec::new(),
                spec: None,
                questions: Vec::new(),
                history: Vec::new(),
            };
            let mut found = results.get();
            found.set_found(true);
            write_item(found.init_item(), &item);
        }
        Ok(())
    }
}

fn write_summary(mut summary: dc::thread_summary::Builder<'_>, thread: &FakeThread) {
    summary.reborrow().init_id().set_value(thread.id.as_str());
    summary.reborrow().init_board_id().set_value("egregore");
    summary.set_author_id("servitor-1");
    summary.set_title(thread.title.as_str());
    summary.set_reply_count(u32::try_from(thread.replies.len()).unwrap());
    summary.set_status(match thread.answer {
        None => dc::ThreadStatus::Open,
        Some(_) => dc::ThreadStatus::Resolved,
    });
}

/// Writes `thread` with its replies and one spec draft.
fn write_detail(mut detail: dc::thread_detail::Builder<'_>, thread: &FakeThread) {
    write_summary(detail.reborrow().init_summary(), thread);
    let mut messages = detail.reborrow().init_messages(u32::try_from(thread.replies.len()).unwrap());
    for (index, reply) in (0..).zip(&thread.replies) {
        let mut message = messages.reborrow().get(index);
        message.reborrow().init_id().set_value(format!("msg-{index}").as_str());
        message.reborrow().init_thread_id().set_value(thread.id.as_str());
        message.set_body(reply.as_str());
    }
    let mut draft = detail.init_attachments(1).get(0);
    draft.set_id("att-1");
    draft.reborrow().init_thread_id().set_value(thread.id.as_str());
    draft.set_kind(dc::AttachmentKind::SpecDraft);
    draft.set_payload_json(
        r##"{"kind":"spec_draft","repo":"acme/app","issue":"#7","episode":1,"spec_id":"spec-1","revision":2}"##,
    );
    match &thread.answer {
        None => draft.init_verdict().set_none(()),
        Some(note) => {
            let mut verdict = draft.init_verdict().init_resolved();
            verdict.set_attachment_id("att-1");
            verdict.set_actor_id("operator");
            verdict.set_actor_role(dc::AuthorRole::Operator);
            verdict.set_note(note.as_str());
        }
    }
}
