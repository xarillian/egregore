//! A daemon that answers `swarm.sock`, `divining.sock`, `factory.sock`, and `keys.sock` with what a test sets. It writes
//! the Cap'n Proto answers itself, because `ui/` may not depend on the crates that serve the real ones.
use capnp::capability::Rc;
use egregore_client::{
    ArchonActivity, ArchonChange, ArchonChangeKind, AttachmentPayload, DaemonPollingState, Dismissal, FlagState,
    GraphSnapshot, HarnessUsage, HeldAction, HeldState, KeyChange, KeyChangeKind, KeyPage, KeyRow, KeySource, KeyState,
    MentionName, MergedPullRequest, MetricsAnswer, MetricsQuery, PasswordManager, PeerRole, PickupChoices, PollingUndo,
    ReactionKind, ReactionTarget, RemindWhen, Reminder, ThreadId, Unlocking, WorkForOperator, WorkIssue, WorkItem,
    WorkReactionKind, WorkReactionUndo, WorkReactions, divining_capnp as dc, factory_capnp as fc, keys_capnp as kc,
    rpc_set_polling_state, swarm_capnp as sc,
};
use egregore_contracts::wire::{
    graph::write_snapshot,
    keys::{write_page, write_unlocking},
    list_len,
    metrics::{read_query, write_answer},
    pickup::write_choices,
    text_str,
    usage::write_usage,
    work::{
        work_reaction_from_wire, write_issue, write_item, write_mention_name, write_merged, write_work_for_operator,
    },
    write_list,
};
use egregore_contracts::xdg::runtime_socket_path;
use egregore_ipc::{
    rpc::{connect_uds, spawn_uds_server},
    uds::PrivateUnixListener,
};
use jiff::tz::TimeZone;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::{sync::oneshot, task::LocalSet};

mod issues;
mod pull_requests;

#[derive(Clone)]
pub(crate) struct FakeThread {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) author_role: dc::AuthorRole,
    pub(crate) parent_ref: String,
    pub(crate) parent_kind: dc::ParentKind,
    pub(crate) replies: Vec<String>,
    pub(crate) attachments: Vec<FakeAttachment>,
    pub(crate) pinned: FlagState,
    /// In seconds since the epoch, or 0.
    pub(crate) dismissed_at: u64,
    pub(crate) reminder: Option<Reminder>,
    /// In seconds since the epoch, or 0.
    pub(crate) last_activity_at: u64,
}

#[derive(Clone)]
pub(crate) struct FakeAttachment {
    pub(crate) id: String,
    pub(crate) payload: AttachmentPayload,
    /// The note of its verdict.
    pub(crate) verdict: Option<String>,
}

impl FakeThread {
    /// Returns an open thread of a servitor with one spec draft, `att-1`.
    pub(crate) fn new(id: &str, title: &str) -> Self {
        let draft = AttachmentPayload::SpecDraft {
            repo: "acme/app".into(),
            issue: "#7".into(),
            episode: 1,
            commit_sha: String::new(),
            spec_path: String::new(),
            spec_id: "spec-1".into(),
            revision: 2,
        };
        Self::attaching(id, title, vec![("att-1", draft)])
    }

    /// Returns an open thread of a servitor with `attachments`, each an id and what it asks.
    pub(crate) fn attaching(id: &str, title: &str, attachments: Vec<(&str, AttachmentPayload)>) -> Self {
        let attachments = attachments
            .into_iter()
            .map(|(id, payload)| FakeAttachment { id: id.into(), payload, verdict: None })
            .collect();
        Self {
            id: id.into(),
            title: title.into(),
            body: String::new(),
            author_role: dc::AuthorRole::Servitor,
            parent_ref: String::new(),
            parent_kind: dc::ParentKind::Unknown,
            replies: Vec::new(),
            attachments,
            pinned: FlagState::Absent,
            dismissed_at: 0,
            reminder: None,
            last_activity_at: 0,
        }
    }

    /// Answers every attachment with `note`, which resolves the thread.
    pub(crate) fn answer(&mut self, note: &str) {
        for attachment in &mut self.attachments {
            attachment.verdict = Some(note.to_owned());
        }
    }

    fn unresolved(&self) -> usize {
        self.attachments.iter().filter(|attachment| attachment.verdict.is_none()).count()
    }

    fn is_open(&self) -> bool {
        self.attachments.is_empty() || self.unresolved() > 0
    }
}

/// One action the fake holds. It drops none when its undo time ends.
///
/// Every read answers with the same `undo_until_ms`, as the daemon does. The undo bar draws a new button for a new one,
/// and a click that is under way then is lost.
#[derive(Clone)]
pub(crate) struct FakeHeld {
    pub(crate) id: u64,
    pub(crate) action: HeldAction,
    pub(crate) state: HeldState,
    pub(crate) reason: String,
    /// In milliseconds since the epoch.
    pub(crate) undo_until_ms: u64,
}

impl FakeHeld {
    const UNDO_MS: u64 = 3_600_000;

    /// Holds `action` with an hour left to undo it.
    pub(crate) fn waiting(id: u64, action: HeldAction) -> Self {
        let undo_until_ms = crate::model::now_ms() + Self::UNDO_MS;
        Self { id, action, state: HeldState::Waiting, reason: String::new(), undo_until_ms }
    }
}

/// The keys the fake holds. It keeps what it is handed, as the real daemon never does, so that a test can compare.
pub(crate) struct FakeKeys {
    pub(crate) page: KeyPage,
    /// The text that opens the vault.
    pub(crate) opens_for: String,
    /// The text of each key saved so far.
    pub(crate) saved: Vec<String>,
    /// What each unlock was handed.
    pub(crate) typed: Vec<String>,
    /// Why the fake refuses to save a key and to skip a password manager, when set.
    pub(crate) refusal: Option<String>,
    /// Why the fake refuses to show its keys, when set.
    pub(crate) unread: Option<String>,
    /// The row before the last change.
    before: Option<KeyRow>,
}

impl FakeKeys {
    pub(crate) fn new(rows: Vec<KeyRow>) -> Self {
        Self {
            page: KeyPage { rows, ..KeyPage::default() },
            opens_for: "sesame".into(),
            saved: Vec::new(),
            typed: Vec::new(),
            refusal: None,
            unread: None,
            before: None,
        }
    }

    pub(crate) fn row(&mut self, name: &str) -> &mut KeyRow {
        self.page.rows.iter_mut().find(|row| row.name == name).unwrap()
    }

    /// Has the key kept at `source`, or nowhere, and lets the window undo it.
    fn change(&mut self, name: &str, kind: KeyChangeKind, source: Option<KeySource>) {
        let row = self.row(name);
        let before = row.clone();
        row.state = match (&source, row.needs.is_empty()) {
            (Some(KeySource::Reference { .. }), false) => KeyState::Locked,
            (None, false) => KeyState::Missing,
            (Some(KeySource::Reference { .. }) | None, true) => KeyState::Unneeded,
            (Some(_), _) => KeyState::Set,
        };
        (row.source, row.unread) = match source {
            Some(KeySource::Reference { .. }) => (None, source),
            source => (source, None),
        };
        self.before = Some(before);
        let id = self.page.change.as_ref().map_or(1, |change| change.id + 1);
        let undo_until_ms = crate::model::now_ms() + 60_000;
        self.page.change = Some(KeyChange { id, name: name.into(), kind, undo_until_ms });
    }
}

/// Whether the fake answers a call.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Answering {
    #[default]
    Answered,
    Hung,
}

pub(crate) type AnswerMetrics = Box<dyn Fn(&MetricsQuery) -> Result<MetricsAnswer, String> + Send>;

#[derive(Default)]
pub(crate) struct Answers {
    pub(crate) thread_reads: Answering,
    /// Whether the fake answers a call that holds an action.
    pub(crate) holds: Answering,
    pub(crate) polling: DaemonPollingState,
    pub(crate) polling_undo: Option<PollingUndo>,
    /// How long a change of the daemon can be undone, in milliseconds, or an hour when unset.
    pub(crate) polling_undo_ms: Option<u64>,
    pub(crate) archons: Vec<ArchonActivity>,
    /// The changes of archons that can be undone, each with an hour left.
    pub(crate) archon_changes: Vec<ArchonChange>,
    pub(crate) stopping: u32,
    pub(crate) stopped: u32,
    pub(crate) threads: Vec<FakeThread>,
    pub(crate) score: f64,
    /// The issues the factory answers with, or `None` while it has not read its projects.
    pub(crate) issues: Option<Vec<WorkIssue>>,
    /// The whole items the factory answers with. Any other issue has only what `issues` holds.
    pub(crate) items: Vec<WorkItem>,
    pub(crate) graphs: Vec<GraphSnapshot>,
    pub(crate) mention_names: Vec<MentionName>,
    pub(crate) usage: Vec<HarnessUsage>,
    /// What the factory answers each metrics query with in turn. It never answers a query past the last, unless
    /// `answer_metrics` does.
    pub(crate) metrics: VecDeque<Result<MetricsAnswer, String>>,
    /// Answers each query that `metrics` has no answer for, by what the query asks.
    pub(crate) answer_metrics: Option<AnswerMetrics>,
    /// What the open issues of every project offer a filter, or `None` for a tracker that gives no answer.
    pub(crate) pickup_choices: Option<PickupChoices>,
    /// What the factory answers each count of a filter with in turn. It never answers a count past the last.
    pub(crate) passing_pickup: VecDeque<Result<u32, String>>,
    /// Newest first.
    pub(crate) merged: Vec<MergedPullRequest>,
    /// What waits for the operator, or `None` while the factory has not read its projects.
    pub(crate) for_operator: Option<Vec<WorkForOperator>>,
    pub(crate) issue_control: issues::FakeIssueControl,
    pub(crate) pull_request_control: pull_requests::FakePullRequestControl,
    /// The address of the terminal that opens for each archon.
    pub(crate) terminals: HashMap<String, String>,
    /// The text of each spec by id. Any other spec reads `# Spec`.
    pub(crate) specs: HashMap<String, String>,
    /// Each change of the daemon and each call on the board and the factory so far, such as `ranked_feed`,
    /// `get_thread thr-1`, `get_spec spec-1`, `change_polling Paused`, `undo_polling 1`, `archon_activity`, `wake_archon triage`,
    /// `open_terminal triage`, `message_archon triage Hello`, `dismiss_mail triage item-1`, `undo_archon_change 1`, `swarm_snapshot`, `undo 1`,
    /// `remove_reaction thr-1 Pin`, `remove_reminder thr-1`, `engage thr-1 ThreadOpened`, `work`,
    /// `item acme/app#4`, `graph acme/app`, `merged 14`, `for_operator`, `mention_names`, `react_to_work issue:acme/app#4 1 Pin`,
    /// `undo_work_reaction 1`, `remove_work_reaction issue:acme/app#4 Pin`, `usage`, `start_issue acme/app#4 triage slots`,
    /// `change_issue Pause acme/app#4`, `bring_back_removed acme/app`, `undo_issue_change 1`, `send_issue_change_again 1`,
    /// `issue_changes`, `approve_pull_request pr-12 1`, `send_back_pull_request pr-12 1`, `undo_pull_request_change 1`,
    /// `send_pull_request_change_again 1`, `pull_request_changes`, `outside_queue the store`, `metrics SELECT 1 since None project None`, `pickup_choices acme/app`, or
    /// `count_passing acme/app {"labels":["agent"]}`. A `hold` shows its action as JSON.
    pub(crate) asked: Vec<String>,
    /// When each engagement took place, in seconds since the epoch.
    pub(crate) engaged_at: Vec<u64>,
    pub(crate) held: Vec<FakeHeld>,
    /// The keys, or `None` for a daemon that does not serve them.
    pub(crate) keys: Option<FakeKeys>,
    /// Why the fake refuses to hold anything, when set.
    pub(crate) refusal: Option<String>,
    /// Why the fake refuses to show a thread or a graph, when set.
    pub(crate) unread: Option<String>,
}

impl Answers {
    pub(crate) fn thread(&mut self, id: &str) -> &mut FakeThread {
        self.threads.iter_mut().find(|thread| thread.id == id).unwrap()
    }

    /// Applies the held reply or verdict `id`, as the daemon does when its undo time ends.
    pub(crate) fn apply(&mut self, id: u64) {
        let index = self.held.iter().position(|held| held.id == id).unwrap();
        match self.held.remove(index).action {
            HeldAction::Reply { thread_id, body, .. } => self.thread(thread_id.as_str()).replies.push(body),
            HeldAction::Verdict { attachment_id, note, .. } | HeldAction::Revision { attachment_id, note, .. } => {
                let mut attachments = self.threads.iter_mut().flat_map(|thread| &mut thread.attachments);
                attachments.find(|attachment| attachment.id == attachment_id.as_str()).unwrap().verdict = Some(note);
            }
            HeldAction::Reaction { .. } | HeldAction::Reminder { .. } => {}
        }
    }

    /// Adds or takes back the pin, dismissal, or reminder that `action` sets.
    fn react(&mut self, action: &HeldAction, set: FlagState) {
        if let HeldAction::Reminder { thread_id, when } = action {
            self.thread(thread_id.as_str()).reminder = set.is_present().then(|| reminder(*when));
        }
        let HeldAction::Reaction { target: ReactionTarget::Thread(id), reaction } = action else { return };
        let Some(thread) = self.threads.iter_mut().find(|thread| thread.id == id.as_str()) else { return };
        match reaction {
            ReactionKind::Pin => thread.pinned = set,
            ReactionKind::Dismiss if set.is_present() => thread.dismissed_at = crate::model::now_ms() / 1000,
            ReactionKind::Dismiss => thread.dismissed_at = 0,
            _ => {}
        }
    }

    fn work_reactions(&mut self) -> impl Iterator<Item = (&str, &mut WorkReactions)> {
        self.for_operator.iter_mut().flatten().map(|work| (&*work.id, &mut work.reactions))
    }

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
                let keys = server.clone();
                let has_keys = server.0.lock().unwrap().keys.is_some();
                let _keys = has_keys.then(|| {
                    spawn_uds_server(listener("keys"), move || {
                        capnp_rpc::new_client::<kc::key_desk::Client, _>(keys.clone()).client
                    })
                });
                let swarm = server.clone();
                let _swarm = spawn_uds_server(listener("swarm"), move || {
                    capnp_rpc::new_client::<sc::swarm_service::Client, _>(swarm.clone()).client
                });
                let divining = server.clone();
                let _divining = spawn_uds_server(listener("divining"), move || {
                    capnp_rpc::new_client::<dc::divining_service::Client, _>(divining.clone()).client
                });
                let _factory = spawn_uds_server(listener("factory"), move || {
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
        self.0.lock().unwrap().threads.iter().filter(|thread| thread.is_open()).cloned().collect()
    }
}

impl sc::swarm_service::Server for Server {
    async fn archon_control(
        self: Rc<Self>,
        _params: sc::swarm_service::ArchonControlParams,
        mut results: sc::swarm_service::ArchonControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(self.client());
        Ok(())
    }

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

impl Answers {
    /// Holds a change of the archon `agent`, and returns its id.
    fn change_archon(&mut self, kind: ArchonChangeKind, agent: String) -> u64 {
        let id = self.archon_changes.last().map_or(1, |change| change.id + 1);
        let undo_ms = 3_600_000;
        let undo_until_ms = crate::model::now_ms() + undo_ms;
        self.archon_changes.push(ArchonChange { id, kind, agent, undo_until_ms, undo_ms });
        id
    }
}

impl sc::archon_control::Server for Server {
    async fn archon_activity(
        self: Rc<Self>,
        _params: sc::archon_control::ArchonActivityParams,
        mut results: sc::archon_control::ArchonActivityResults,
    ) -> capnp::Result<()> {
        let mut answers = self.0.lock().unwrap();
        answers.asked.push("archon_activity".into());
        let mut found = results.get();
        write_list(found.reborrow().init_archons(list_len(answers.archons.len())), &answers.archons, write_archon);
        let changes = &answers.archon_changes;
        write_list(found.init_changes(list_len(changes.len())), changes, write_archon_change);
        Ok(())
    }

    async fn wake_archon(
        self: Rc<Self>,
        params: sc::archon_control::WakeArchonParams,
        mut results: sc::archon_control::WakeArchonResults,
    ) -> capnp::Result<()> {
        let agent = text_str(params.get()?.get_agent()?)?.to_owned();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("wake_archon {agent}"));
        if answers.archon_changes.iter().any(|change| change.kind == ArchonChangeKind::Wake && change.agent == agent) {
            return Ok(());
        }
        results.get().set_changed(true);
        results.get().set_id(answers.change_archon(ArchonChangeKind::Wake, agent));
        Ok(())
    }

    async fn open_terminal(
        self: Rc<Self>,
        params: sc::archon_control::OpenTerminalParams,
        mut results: sc::archon_control::OpenTerminalResults,
    ) -> capnp::Result<()> {
        let agent = text_str(params.get()?.get_agent()?)?.to_owned();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("open_terminal {agent}"));
        let address = answers.terminals.get(&agent).ok_or_else(|| refused("The config has no such archon."))?;
        results.get().set_address(address.as_str());
        Ok(())
    }

    async fn message_archon(
        self: Rc<Self>,
        params: sc::archon_control::MessageArchonParams,
        mut results: sc::archon_control::MessageArchonResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let agent = text_str(params.get_agent()?)?.to_owned();
        let mut answers = self.0.lock().unwrap();
        if let Some(refusal) = answers.refusal.clone() {
            answers.asked.push("refused_message".into());
            return Err(refused(&refusal));
        }
        answers.asked.push(format!("message_archon {agent} {}", text_str(params.get_text()?)?));
        results.get().set_id(answers.change_archon(ArchonChangeKind::Message, agent));
        Ok(())
    }

    async fn dismiss_mail(
        self: Rc<Self>,
        params: sc::archon_control::DismissMailParams,
        mut results: sc::archon_control::DismissMailResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let agent = text_str(params.get_agent()?)?.to_owned();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("dismiss_mail {agent} {}", text_str(params.get_item_id()?)?));
        results.get().set_id(answers.change_archon(ArchonChangeKind::Dismiss, agent));
        Ok(())
    }

    async fn undo_archon_change(
        self: Rc<Self>,
        params: sc::archon_control::UndoArchonChangeParams,
        _results: sc::archon_control::UndoArchonChangeResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_id();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("undo_archon_change {id}"));
        let held = answers.archon_changes.iter().position(|change| change.id == id);
        answers.archon_changes.remove(held.ok_or_else(|| refused("This can no longer be undone."))?);
        Ok(())
    }
}

fn write_archon(mut out: sc::archon_activity::Builder<'_>, archon: &ArchonActivity) {
    out.set_name(archon.name.as_str());
    out.set_state(archon.state.as_str());
    if let Some(at) = archon.next_wake_at {
        out.set_has_next_wake_at(true);
        out.set_next_wake_at(at);
    }
    write_list(out.reborrow().init_mail(list_len(archon.mail.len())), &archon.mail, |mut out, item| {
        out.set_id(item.id.as_str());
        out.set_title(item.title.as_str());
        out.set_body(item.body.as_str());
        out.set_from_role(item.from_role.map_or("", PeerRole::as_str));
        out.set_from_id(item.from_id.as_deref().unwrap_or(""));
        out.set_source(item.source.as_str());
        out.set_arrived_at(item.arrived_at);
    });
    write_list(out.init_wakes(list_len(archon.wakes.len())), &archon.wakes, |mut out, wake| {
        out.set_fired_at(wake.fired_at);
        out.set_trigger(wake.trigger.as_str());
        out.set_outcome(wake.outcome.as_str());
        out.set_tokens(wake.tokens);
    });
}

fn write_archon_change(mut out: sc::archon_change::Builder<'_>, change: &ArchonChange) {
    out.set_id(change.id);
    out.set_kind(match change.kind {
        ArchonChangeKind::Wake => sc::ArchonChangeKind::Wake,
        ArchonChangeKind::Message => sc::ArchonChangeKind::Message,
        ArchonChangeKind::Dismiss => sc::ArchonChangeKind::Dismiss,
    });
    out.set_agent(change.agent.as_str());
    out.set_undo_until_ms(change.undo_until_ms);
    out.set_undo_ms(change.undo_ms);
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

impl Server {
    fn with_keys<T>(&self, op: impl FnOnce(&mut FakeKeys) -> T) -> T {
        op(self.0.lock().unwrap().keys.as_mut().unwrap())
    }
}

impl kc::key_desk::Server for Server {
    async fn page(
        self: Rc<Self>,
        _params: kc::key_desk::PageParams,
        mut results: kc::key_desk::PageResults,
    ) -> capnp::Result<()> {
        self.with_keys(|keys| {
            if let Some(reason) = &keys.unread {
                return Err(refused(reason));
            }
            write_page(results.get().init_page(), &keys.page);
            Ok(())
        })
    }

    async fn save(
        self: Rc<Self>,
        params: kc::key_desk::SaveParams,
        _results: kc::key_desk::SaveResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let (name, text) = (params.get_name()?.to_string()?, params.get_text()?.to_string()?);
        self.with_keys(|keys| {
            if let Some(reason) = &keys.refusal {
                return Err(refused(reason));
            }
            let source = match text.strip_prefix("bw://") {
                Some(_) => KeySource::Reference { manager: PasswordManager::Bitwarden, text: text.clone() },
                None => KeySource::Keyring,
            };
            keys.change(&name, KeyChangeKind::Saved, Some(source));
            keys.saved.push(text);
            Ok(())
        })
    }

    async fn remove(
        self: Rc<Self>,
        params: kc::key_desk::RemoveParams,
        _results: kc::key_desk::RemoveResults,
    ) -> capnp::Result<()> {
        let name = params.get()?.get_name()?.to_string()?;
        self.with_keys(|keys| keys.change(&name, KeyChangeKind::Removed, None));
        Ok(())
    }

    async fn undo(
        self: Rc<Self>,
        _params: kc::key_desk::UndoParams,
        _results: kc::key_desk::UndoResults,
    ) -> capnp::Result<()> {
        self.with_keys(|keys| {
            let before = keys.before.take().unwrap();
            let name = before.name.clone();
            *keys.row(&name) = before;
            keys.page.change = None;
        });
        Ok(())
    }

    async fn unlock(
        self: Rc<Self>,
        params: kc::key_desk::UnlockParams,
        mut results: kc::key_desk::UnlockResults,
    ) -> capnp::Result<()> {
        let typed = params.get()?.get_password()?.to_string()?;
        let unlocking = self.with_keys(|keys| {
            let opens = typed == keys.opens_for;
            keys.typed.push(typed);
            if !opens {
                return Unlocking::Refused;
            }
            keys.page.request = None;
            for row in keys.page.rows.iter_mut().filter(|row| row.state == KeyState::Locked) {
                row.state = KeyState::Set;
                row.source = row.unread.take();
            }
            Unlocking::Unlocked
        });
        write_unlocking(results.get(), &unlocking);
        Ok(())
    }

    async fn skip(
        self: Rc<Self>,
        _params: kc::key_desk::SkipParams,
        _results: kc::key_desk::SkipResults,
    ) -> capnp::Result<()> {
        self.with_keys(|keys| {
            if let Some(reason) = &keys.refusal {
                return Err(refused(reason));
            }
            keys.page.request = None;
            Ok(())
        })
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
            ranked.set_pinned(thread.pinned.is_present());
            ranked.set_dismissed_at(thread.dismissed_at);
            let mut reminder = ranked.reborrow().init_reminder();
            match thread.reminder {
                None => reminder.set_none(()),
                Some(Reminder { due_at: Some(at) }) => reminder.set_due_at(at),
                Some(Reminder { due_at: None }) => reminder.set_when_something_changes(()),
            }
        }
        Ok(())
    }

    async fn get_thread(
        self: Rc<Self>,
        params: dc::board_reader::GetThreadParams,
        mut results: dc::board_reader::GetThreadResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_thread_id()?.get_value()?.to_string()?;
        let (found, reads, unread) = {
            let mut answers = self.0.lock().unwrap();
            answers.asked.push(format!("get_thread {id}"));
            let found = answers.threads.iter().find(|thread| thread.id == id).cloned();
            (found, answers.thread_reads, answers.unread.clone())
        };
        if reads == Answering::Hung {
            std::future::pending::<()>().await;
        }
        if let Some(unread) = unread {
            return Err(refused(&unread));
        }
        let thread = found.ok_or_else(|| capnp::Error::failed(format!("no thread {id}")))?;
        write_detail(results.get().init_thread(), &thread)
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
            HeldAction::Reaction { .. } | HeldAction::Reminder { .. } => HeldState::Applied,
            HeldAction::Reply { .. } | HeldAction::Verdict { .. } | HeldAction::Revision { .. } => HeldState::Waiting,
        };
        let id = answers.held.last().map_or(1, |held| held.id + 1);
        answers.react(&action, FlagState::Present);
        answers.held.push(FakeHeld { state, ..FakeHeld::waiting(id, action) });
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
        let held = answers.held.iter().position(|held| held.id == id);
        let undone = answers.held.remove(held.ok_or_else(|| refused("This can no longer be undone."))?);
        answers.react(&undone.action, FlagState::Absent);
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
        params: dc::feed_viewer::GetSpecParams,
        mut results: dc::feed_viewer::GetSpecResults,
    ) -> capnp::Result<()> {
        let id = text_str(params.get()?.get_spec_id()?)?.to_owned();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("get_spec {id}"));
        let mut found = results.get();
        found.set_found(true);
        let mut spec = found.init_spec();
        spec.set_body(answers.specs.get(&id).map_or("# Spec", String::as_str));
        spec.set_id(id);
        Ok(())
    }

    async fn remove_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::RemoveReactionParams,
        _results: dc::feed_viewer::RemoveReactionResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let id = text_str(params.get_thread_id()?.get_value()?)?.to_owned();
        let kind = params.get_kind()?;
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("remove_reaction {id} {kind:?}"));
        let reaction = match kind {
            dc::ReactionKind::Pin => ReactionKind::Pin,
            dc::ReactionKind::Dismiss => ReactionKind::Dismiss,
            _ => return Err(refused("the fake removes a pin or a dismissal")),
        };
        let thread_id = ThreadId::parse(&id).map_err(|error| capnp::Error::failed(error.to_string()))?;
        let removed = HeldAction::Reaction { target: ReactionTarget::Thread(thread_id), reaction };
        answers.held.retain(|held| held.action != removed);
        answers.react(&removed, FlagState::Absent);
        Ok(())
    }

    async fn react_to_work(
        self: Rc<Self>,
        params: dc::feed_viewer::ReactToWorkParams,
        mut results: dc::feed_viewer::ReactToWorkResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let (work, revision) = (text_str(params.get_work()?)?, text_str(params.get_revision()?)?);
        let kind = work_reaction_from_wire(params.get_kind()?);
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("react_to_work {work} {revision} {kind:?}"));
        let id = answers.asked.iter().filter(|asked| asked.starts_with("react_to_work")).count();
        let id = u64::try_from(id).unwrap();
        let undo_ms = 3_600_000;
        let undo = WorkReactionUndo { id, kind, undo_until_ms: crate::model::now_ms() + undo_ms, undo_ms };
        for (_, reactions) in answers.work_reactions().filter(|(id, _)| *id == work) {
            set_work_reaction(reactions, kind, FlagState::Present);
            reactions.undo = Some(undo);
        }
        results.get().set_id(id);
        Ok(())
    }

    async fn undo_work_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::UndoWorkReactionParams,
        _results: dc::feed_viewer::UndoWorkReactionResults,
    ) -> capnp::Result<()> {
        let id = params.get()?.get_id();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("undo_work_reaction {id}"));
        let undone = answers.work_reactions().find_map(|(_, reactions)| {
            let undo = reactions.undo.take_if(|undo| undo.id == id)?;
            Some((reactions, undo.kind))
        });
        let (reactions, kind) = undone.ok_or_else(|| refused("This can no longer be undone."))?;
        set_work_reaction(reactions, kind, FlagState::Absent);
        Ok(())
    }

    async fn remove_work_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::RemoveWorkReactionParams,
        _results: dc::feed_viewer::RemoveWorkReactionResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let work = text_str(params.get_work()?)?;
        let kind = work_reaction_from_wire(params.get_kind()?);
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("remove_work_reaction {work} {kind:?}"));
        for (_, reactions) in answers.work_reactions().filter(|(id, _)| *id == work) {
            set_work_reaction(reactions, kind, FlagState::Absent);
            reactions.undo.take_if(|undo| undo.kind == kind);
        }
        Ok(())
    }

    async fn remove_reminder(
        self: Rc<Self>,
        params: dc::feed_viewer::RemoveReminderParams,
        _results: dc::feed_viewer::RemoveReminderResults,
    ) -> capnp::Result<()> {
        let id = text_str(params.get()?.get_thread_id()?.get_value()?)?.to_owned();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("remove_reminder {id}"));
        answers
            .held
            .retain(|held| !matches!(&held.action, HeldAction::Reminder { thread_id, .. } if thread_id.as_str() == id));
        answers.thread(&id).reminder = None;
        Ok(())
    }

    async fn record_engagement(
        self: Rc<Self>,
        params: dc::feed_viewer::RecordEngagementParams,
        _results: dc::feed_viewer::RecordEngagementResults,
    ) -> capnp::Result<()> {
        let mut answers = self.0.lock().unwrap();
        for event in params.get()?.get_events()? {
            let thread = text_str(event.get_thread_id()?)?;
            answers.asked.push(format!("engage {thread} {:?}", event.get_kind()?));
            answers.engaged_at.push(event.get_created_at());
        }
        Ok(())
    }
}

fn set_work_reaction(reactions: &mut WorkReactions, kind: WorkReactionKind, set: FlagState) {
    match kind {
        WorkReactionKind::Pin => reactions.pinned = set.is_present(),
        WorkReactionKind::Dismiss => {
            reactions.dismissal = if set.is_present() { Dismissal::Standing } else { Dismissal::None };
        }
    }
}

/// Returns the reminder that `when` sets now.
fn reminder(when: RemindWhen) -> Reminder {
    let now = crate::model::now_ms() / 1000;
    Reminder { due_at: when.due_at(now, &TimeZone::system()).unwrap() }
}

/// Returns what a daemon answers when it refuses for `reason`.
fn refused(reason: &str) -> capnp::Error {
    capnp::Error::failed(egregore_contracts::Error::Validation(reason.to_owned()).to_string())
}

/// Returns whether `action` is on `thread`.
fn is_on(action: &HeldAction, thread: &FakeThread) -> bool {
    match action {
        HeldAction::Reply { thread_id, .. } | HeldAction::Reminder { thread_id, .. } => thread_id.as_str() == thread.id,
        HeldAction::Reaction { target: ReactionTarget::Thread(id), .. } => id.as_str() == thread.id,
        HeldAction::Reaction { target: ReactionTarget::Message(_), .. } => false,
        HeldAction::Verdict { attachment_id, .. } | HeldAction::Revision { attachment_id, .. } => {
            thread.attachments.iter().any(|attachment| attachment.id == attachment_id.as_str())
        }
    }
}

/// Writes `held` as an answer on its thread, or on the first of `threads` when it is on none, with an undo time of 8
/// seconds.
fn write_held(mut answer: dc::held_answer::Builder<'_>, held: &FakeHeld, threads: &[FakeThread]) -> capnp::Result<()> {
    let thread = threads.iter().find(|thread| is_on(&held.action, thread)).or(threads.first());
    let thread = thread.ok_or_else(|| capnp::Error::failed("no thread".into()))?;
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
    answer.set_undo_until_ms(held.undo_until_ms);
    answer.set_undo_ms(FakeHeld::UNDO_MS);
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

    async fn metrics_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::MetricsViewerParams,
        mut results: fc::factory_service::MetricsViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(self.client());
        Ok(())
    }

    async fn issue_control(
        self: Rc<Self>,
        _params: fc::factory_service::IssueControlParams,
        mut results: fc::factory_service::IssueControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(self.client());
        Ok(())
    }

    async fn pull_request_control(
        self: Rc<Self>,
        _params: fc::factory_service::PullRequestControlParams,
        mut results: fc::factory_service::PullRequestControlResults,
    ) -> capnp::Result<()> {
        results.get().set_control(self.client());
        Ok(())
    }

    async fn pickup_viewer(
        self: Rc<Self>,
        _params: fc::factory_service::PickupViewerParams,
        mut results: fc::factory_service::PickupViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(self.client());
        Ok(())
    }
}

impl fc::pickup_viewer::Server for Server {
    async fn choices(
        self: Rc<Self>,
        params: fc::pickup_viewer::ChoicesParams,
        mut results: fc::pickup_viewer::ChoicesResults,
    ) -> capnp::Result<()> {
        let project = params.get()?.get_project()?.to_string()?;
        let choices = {
            let mut answers = self.0.lock().unwrap();
            answers.asked.push(format!("pickup_choices {project}"));
            answers.pickup_choices.clone()
        };
        write_choices(results.get().init_choices(), &choices.ok_or_else(|| refused("the tracker is away"))?);
        Ok(())
    }

    async fn count_passing(
        self: Rc<Self>,
        params: fc::pickup_viewer::CountPassingParams,
        mut results: fc::pickup_viewer::CountPassingResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let (project, pickup) = (params.get_project()?.to_string()?, params.get_pickup()?.to_string()?);
        let passing = {
            let mut answers = self.0.lock().unwrap();
            answers.asked.push(format!("count_passing {project} {pickup}"));
            answers.passing_pickup.pop_front()
        };
        let Some(passing) = passing else { return std::future::pending().await };
        results.get().set_issues(passing.map_err(|reason| refused(&reason))?);
        Ok(())
    }
}

impl fc::metrics_viewer::Server for Server {
    async fn query(
        self: Rc<Self>,
        params: fc::metrics_viewer::QueryParams,
        mut results: fc::metrics_viewer::QueryResults,
    ) -> capnp::Result<()> {
        let query = read_query(params.get()?.get_query()?)?;
        let answer = {
            let mut answers = self.0.lock().unwrap();
            answers.asked.push(format!("metrics {} since {:?} project {:?}", query.sql, query.since, query.project));
            answers.metrics.pop_front().or_else(|| answers.answer_metrics.as_ref().map(|answer| answer(&query)))
        };
        let Some(answer) = answer else { return std::future::pending().await };
        write_answer(results.get().init_answer(), &answer.map_err(|reason| refused(&reason))?);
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
        if let Some(unread) = &answers.unread {
            return Err(refused(unread));
        }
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
        answers.issues.clone().ok_or_else(not_read)
    }
}

fn not_read() -> capnp::Error {
    capnp::Error::failed("the daemon has not read its projects yet".into())
}

/// Returns the item of an issue that nothing else is known about.
pub(crate) fn bare_item(issue: WorkIssue) -> WorkItem {
    WorkItem {
        issue,
        pull_request: None,
        agents: Vec::new(),
        spec: None,
        questions: Vec::new(),
        history: Vec::new(),
        steps: Vec::new(),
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
        let whole = self.0.lock().unwrap().items.iter().find(|item| item.issue.id == id).cloned();
        if let Some(item) = whole.or_else(|| issues.into_iter().find(|issue| issue.id == id).map(bare_item)) {
            let mut found = results.get();
            found.set_found(true);
            write_item(found.init_item(), &item);
        }
        Ok(())
    }

    async fn merged(
        self: Rc<Self>,
        params: fc::work_viewer::MergedParams,
        mut results: fc::work_viewer::MergedResults,
    ) -> capnp::Result<()> {
        let count = params.get()?.get_limit();
        let mut answers = self.0.lock().unwrap();
        answers.asked.push(format!("merged {count}"));
        let merged = &answers.merged[..answers.merged.len().min(usize::try_from(count).unwrap())];
        write_list(results.get().init_pull_requests(list_len(merged.len())), merged, write_merged);
        Ok(())
    }

    async fn mention_names(
        self: Rc<Self>,
        _params: fc::work_viewer::MentionNamesParams,
        mut results: fc::work_viewer::MentionNamesResults,
    ) -> capnp::Result<()> {
        let mut answers = self.0.lock().unwrap();
        answers.asked.push("mention_names".into());
        let names = &answers.mention_names;
        write_list(results.get().init_names(list_len(names.len())), names, write_mention_name);
        Ok(())
    }

    async fn for_operator(
        self: Rc<Self>,
        _params: fc::work_viewer::ForOperatorParams,
        mut results: fc::work_viewer::ForOperatorResults,
    ) -> capnp::Result<()> {
        let mut answers = self.0.lock().unwrap();
        answers.asked.push("for_operator".into());
        let work = answers.for_operator.as_ref().ok_or_else(not_read)?;
        write_list(results.get().init_work(list_len(work.len())), work, write_work_for_operator);
        Ok(())
    }
}

fn write_summary(mut summary: dc::thread_summary::Builder<'_>, thread: &FakeThread) {
    summary.reborrow().init_id().set_value(thread.id.as_str());
    summary.reborrow().init_board_id().set_value("egregore");
    summary.set_author_id("servitor-1");
    summary.set_author_role(thread.author_role);
    summary.set_title(thread.title.as_str());
    summary.set_body(thread.body.as_str());
    summary.set_parent_ref(thread.parent_ref.as_str());
    summary.set_parent_kind(thread.parent_kind);
    summary.set_last_activity_at(thread.last_activity_at);
    summary.set_unresolved_attachments(u32::try_from(thread.unresolved()).unwrap());
    summary.set_reply_count(u32::try_from(thread.replies.len()).unwrap());
    summary.set_status(if thread.is_open() { dc::ThreadStatus::Open } else { dc::ThreadStatus::Resolved });
}

/// Writes `thread` with its replies and attachments.
fn write_detail(mut detail: dc::thread_detail::Builder<'_>, thread: &FakeThread) -> capnp::Result<()> {
    write_summary(detail.reborrow().init_summary(), thread);
    let mut messages = detail.reborrow().init_messages(u32::try_from(thread.replies.len()).unwrap());
    for (index, reply) in (0..).zip(&thread.replies) {
        let mut message = messages.reborrow().get(index);
        message.reborrow().init_id().set_value(format!("msg-{index}").as_str());
        message.reborrow().init_thread_id().set_value(thread.id.as_str());
        message.set_author_role(dc::AuthorRole::Operator);
        message.set_body(reply.as_str());
    }
    let mut attachments = detail.init_attachments(u32::try_from(thread.attachments.len()).unwrap());
    for (index, attachment) in (0..).zip(&thread.attachments) {
        let payload_json = attachment.payload.to_json().map_err(|error| capnp::Error::failed(error.to_string()))?;
        let mut attached = attachments.reborrow().get(index);
        attached.set_id(attachment.id.as_str());
        attached.reborrow().init_thread_id().set_value(thread.id.as_str());
        attached.set_payload_json(payload_json);
        attached.set_kind(match attachment.payload {
            AttachmentPayload::FileRequest { .. } => dc::AttachmentKind::FileRequest,
            AttachmentPayload::SpecDraft { .. } => dc::AttachmentKind::SpecDraft,
            AttachmentPayload::Poll { .. } => dc::AttachmentKind::Poll,
            AttachmentPayload::Note { .. } => dc::AttachmentKind::Note,
        });
        match &attachment.verdict {
            None => attached.init_verdict().set_none(()),
            Some(note) => {
                let mut verdict = attached.init_verdict().init_resolved();
                verdict.set_attachment_id(attachment.id.as_str());
                verdict.set_actor_id("operator");
                verdict.set_actor_role(dc::AuthorRole::Operator);
                verdict.set_note(note.as_str());
            }
        }
    }
    Ok(())
}
