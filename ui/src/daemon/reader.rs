//! The thread that reads the daemon's sockets and sends it what mods ask. A Cap'n Proto client cannot move between
//! threads, so this one holds the clients and sends the window each answer that differs from the one before.
use super::{
    Failure, Key, Update,
    actions::{
        Action, Answered, BoardAction, DaemonAction, PickupQuestion, Queued, WorkRequest, ask_about_pickup,
        change_board, change_daemon, change_work, open_terminal, perform_actions, query_metrics,
    },
    json,
};
use crate::{
    model::now_ms,
    mods::{self, Request},
};
use capnp::capability::FromClientHook;
use egregore_client::{
    AgentCounts, AttachmentPayload, DaemonPollingState, Error, HeldAnswer, HeldState, IssueChangeState,
    MergedPullRequest, MetricsQuery, PullRequestChangeState, RecentIssueChange, RecentPullRequestChange, Result,
    ThreadDetail, ThreadFilter, ThreadId, WorkForOperator, divining_capnp as dc, factory_capnp as fc,
    rpc_archon_activity, rpc_get_spec, rpc_get_thread, rpc_graph_snapshot, rpc_issue_changes, rpc_mention_names,
    rpc_merged_pull_requests, rpc_polling_undo, rpc_pull_request_changes, rpc_ranked_feed, rpc_swarm_snapshot,
    rpc_usage, rpc_waiting_answers, rpc_work, rpc_work_for_operator, rpc_work_item, swarm_capnp as sc,
};
use egregore_contracts::metrics::QUERY_TIME_LIMIT;
use egregore_contracts::pickup::PICKUP_TIME_LIMIT;
use egregore_contracts::xdg::runtime_socket_path;
use egregore_contracts::{FORGE_REQUEST_TIMEOUT, OPEN_TERMINAL_TIMEOUT};
use egregore_ipc::rpc::{RpcTask, connect_uds};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    io::ErrorKind,
    rc::Rc,
    time::Duration,
};
use tokio::{
    sync::{Notify, mpsc, watch},
    task::LocalSet,
};

/// What the window tells the thread.
pub(super) struct Reader {
    /// What loaded mods have read.
    pub(super) wanted: watch::Sender<BTreeSet<Key>>,
    board_actions: mpsc::UnboundedSender<Queued<BoardAction>>,
    daemon_actions: mpsc::UnboundedSender<Queued<DaemonAction>>,
    terminal_opens: mpsc::UnboundedSender<Queued<String>>,
    metrics_queries: mpsc::UnboundedSender<Queued<MetricsQuery>>,
    work_requests: mpsc::UnboundedSender<Queued<WorkRequest>>,
    tracker_requests: mpsc::UnboundedSender<Queued<WorkRequest>>,
    pickup_questions: mpsc::UnboundedSender<Queued<PickupQuestion>>,
}

impl Reader {
    pub(super) fn queue(&self, action: Action, answer: Answered) -> std::result::Result<(), String> {
        let sent = match action {
            Action::Board(action) => self.board_actions.send((action, answer)).is_ok(),
            Action::Daemon(action) => self.daemon_actions.send((action, answer)).is_ok(),
            Action::OpenTerminal(archon) => self.terminal_opens.send((archon, answer)).is_ok(),
            Action::Metrics(query) => self.metrics_queries.send((query, answer)).is_ok(),
            Action::Work(request) => {
                let queue = if request.may_ask_tracker() { &self.tracker_requests } else { &self.work_requests };
                queue.send((request, answer)).is_ok()
            }
            Action::Pickup(question) => self.pickup_questions.send((question, answer)).is_ok(),
        };
        // Only a thread that ended takes no action.
        if sent { Ok(()) } else { Err("The daemon cannot be read.".to_owned()) }
    }
}

#[cfg(test)]
pub(crate) mod rounds;
#[cfg(test)]
mod tests;

const READ_EVERY: Duration = Duration::from_secs(2);
/// How long past the end of an undo time the daemon has applied what it held.
const APPLIED_WITHIN: Duration = Duration::from_millis(100);
const ANSWER_WITHIN: Duration = Duration::from_secs(5);
/// The daemon stops a query at [`QUERY_TIME_LIMIT`] and says so, which the window has to wait for.
const METRICS_ANSWER_WITHIN: Duration = QUERY_TIME_LIMIT.saturating_add(ANSWER_WITHIN);
/// The daemon gives up on a tracker at [`PICKUP_TIME_LIMIT`] and says so.
const PICKUP_ANSWER_WITHIN: Duration = PICKUP_TIME_LIMIT.saturating_add(ANSWER_WITHIN);
/// The daemon gives up on a terminal at [`OPEN_TERMINAL_TIMEOUT`] and says so.
const TERMINAL_ANSWER_WITHIN: Duration = OPEN_TERMINAL_TIMEOUT.saturating_add(ANSWER_WITHIN);

/// The daemon gives up on a tracker at [`FORGE_REQUEST_TIMEOUT`] and says so.
const TRACKER_ANSWER_WITHIN: Duration = FORGE_REQUEST_TIMEOUT.saturating_add(ANSWER_WITHIN);

/// Starts the thread, which runs until the returned senders are dropped.
pub(super) fn start() -> std::result::Result<Reader, String> {
    let cannot = |error: std::io::Error| format!("The daemon cannot be read: {error}");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(cannot)?;
    let (wanted, wants) = watch::channel(BTreeSet::new());
    let (board_actions, for_board) = mpsc::unbounded_channel();
    let (daemon_actions, for_daemon) = mpsc::unbounded_channel();
    let (terminal_opens, for_terminals) = mpsc::unbounded_channel();
    let (metrics_queries, for_metrics) = mpsc::unbounded_channel();
    let (work_requests, for_work) = mpsc::unbounded_channel();
    let (tracker_requests, for_tracker) = mpsc::unbounded_channel();
    let (pickup_questions, for_pickup) = mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("egregore-ui-daemon".into())
        .spawn(move || {
            LocalSet::new().block_on(&runtime, async {
                let [board_changed, factory_changed, daemon_changed] = [(); 3].map(|()| Rc::new(Notify::new()));
                let on_board_action = |action: &BoardAction| {
                    board_changed.notify_one();
                    if action.reacts_to_work() {
                        factory_changed.notify_one();
                    }
                };
                let on_daemon_action = |_: &DaemonAction| daemon_changed.notify_one();
                let terminals = Socket::answering_within("swarm", TERMINAL_ANSWER_WITHIN);
                // The window hears of a new terminal from Herdr.
                let on_open_terminal = |_: &String| {};
                let metrics = Socket::answering_within("factory", METRICS_ANSWER_WITHIN);
                // A query changes nothing that the window reads again.
                let on_metrics_action = |_: &MetricsQuery| {};
                let tracker = Socket::answering_within("factory", TRACKER_ANSWER_WITHIN);
                let on_work_request = |request: &WorkRequest| {
                    if request.changes_work() {
                        factory_changed.notify_one();
                    }
                };
                let pickup = Socket::answering_within("factory", PICKUP_ANSWER_WITHIN);
                let on_pickup_question = |_: &PickupQuestion| {};
                tokio::select! {
                    () = read_state(wants.clone(), Rc::clone(&daemon_changed)) => {}
                    () = read_board(wants.clone(), Rc::clone(&board_changed)) => {}
                    () = read_factory(wants, Rc::clone(&factory_changed)) => {}
                    () = perform_actions(Socket::new("divining"), change_board, for_board, on_board_action) => {}
                    () = perform_actions(Socket::new("swarm"), change_daemon, for_daemon, on_daemon_action) => {}
                    () = perform_actions(terminals, open_terminal, for_terminals, on_open_terminal) => {}
                    () = perform_actions(metrics, query_metrics, for_metrics, on_metrics_action) => {}
                    () = perform_actions(Socket::new("factory"), change_work, for_work, on_work_request) => {}
                    () = perform_actions(tracker, change_work, for_tracker, on_work_request) => {}
                    () = perform_actions(pickup, ask_about_pickup, for_pickup, on_pickup_question) => {}
                }
            });
        })
        .map_err(cannot)?;
    Ok(Reader {
        wanted,
        board_actions,
        daemon_actions,
        terminal_opens,
        metrics_queries,
        pickup_questions,
        work_requests,
        tracker_requests,
    })
}

/// Reads the daemon's state and its archons, each while a mod wants to know. It reads again after [`READ_EVERY`], when an
/// undo time ends, when more is wanted, or after an action.
async fn read_state(mut wanted: watch::Receiver<BTreeSet<Key>>, performed: Rc<Notify>) {
    let mut daemon = StateReader::default();
    loop {
        let Ok(keys) = wanted.wait_for(|keys| of_the_swarm(keys).next().is_some()).await.map(|keys| keys.clone())
        else {
            return;
        };
        let mut undo_ends = Vec::new();
        if keys.contains(&Key::State) {
            undo_ends.extend(daemon.read_polling().await);
        }
        if keys.contains(&Key::Archons) {
            undo_ends.extend(daemon.read_archons().await);
        }
        tokio::select! {
            more = wanted.wait_for(|now| of_the_swarm(now).any(|key| !keys.contains(key))) => if more.is_err() {
                return;
            },
            () = performed.notified() => {}
            () = rest("swarm", until_next_round(undo_ends, now_ms())) => {}
        }
    }
}

/// Returns those of `keys` that `swarm.sock` answers.
fn of_the_swarm(keys: &BTreeSet<Key>) -> impl Iterator<Item = &Key> {
    keys.iter().filter(|key| matches!(key, Key::State | Key::Archons))
}

struct StateReader {
    swarm: Socket<sc::swarm_service::Client>,
    sent: Sent,
    agents: AgentCounts,
}

impl Default for StateReader {
    fn default() -> Self {
        Self { swarm: Socket::new("swarm"), sent: Sent::default(), agents: AgentCounts::default() }
    }
}

impl StateReader {
    /// Publishes the polling state with its counts of agents, and returns when the undo time of its last change ends.
    async fn read_polling(&mut self) -> Option<u64> {
        let read = self.swarm.call(async |client| rpc_polling_undo(&client).await).await;
        let (polling, undo) = match read {
            Ok(read) => read,
            Err(failure) => {
                self.sent.publish(Key::State, Err(failure));
                return None;
            }
        };
        let state = |agents: &AgentCounts| json::daemon_state(polling, agents, undo.as_ref());
        let stopped = polling == DaemonPollingState::Stopped;
        if !stopped {
            self.agents = AgentCounts::default();
        }
        // Publish the state before the counts, which take the daemon a listing of every terminal.
        self.sent.publish(Key::State, Ok(state(&self.agents)));
        if stopped {
            let counted = self.swarm.call(async |client| rpc_swarm_snapshot(&client).await).await;
            // Keep the last counts without an answer. The next read of the state reports a daemon that is gone.
            if let Ok(snapshot) = counted {
                self.agents = snapshot.agents;
                self.sent.publish(Key::State, Ok(state(&self.agents)));
            }
        }
        undo.map(|undo| undo.undo_until_ms)
    }

    /// Publishes the archons, and returns when the undo time of each change of them ends.
    async fn read_archons(&mut self) -> Vec<u64> {
        let read = self.swarm.call(async |client| rpc_archon_activity(&client).await).await;
        let ends = read.iter().flat_map(|(_, changes)| changes).map(|change| change.undo_until_ms).collect();
        self.sent.publish(Key::Archons, read.map(|(archons, changes)| json::archons(&archons, &changes)));
        ends
    }
}

/// Reads what is wanted of the daemon's board. It reads again after [`READ_EVERY`], when an undo time ends, when more is
/// wanted, or after an action.
async fn read_board(mut wanted: watch::Receiver<BTreeSet<Key>>, performed: Rc<Notify>) {
    let mut board = Socket::<dc::divining_service::Client>::new("divining");
    let mut sent = Sent::default();
    // The text of each spec read so far, by spec id. A stored spec never changes.
    let mut specs = HashMap::new();
    loop {
        let keys = wanted.borrow_and_update().clone();
        let mut next_round = READ_EVERY;
        // After a read with no answer, the reads left in the round would each wait for one in vain.
        let mut silent = None;
        for key in &keys {
            let read = match (&silent, key) {
                (
                    _,
                    Key::State
                    | Key::Archons
                    | Key::Work
                    | Key::WorkItem(_)
                    | Key::Graph(_)
                    | Key::Merged(_)
                    | Key::ForOperator
                    | Key::IssueChanges
                    | Key::PullRequestChanges
                    | Key::MentionNames
                    | Key::Usage,
                ) => {
                    continue;
                }
                (Some(failure), _) => Err(Failure::clone(failure)),
                (None, Key::Waiting) => {
                    let held = board.call(async |client| rpc_waiting_answers(&client).await).await;
                    next_round = held.as_ref().map_or(READ_EVERY, |held| until_next_round(undo_ends(held), now_ms()));
                    held.map(|held| json::waiting_answers(&held))
                }
                (None, Key::Inbox) => board.call(async |client| ranked_feed(&client).await).await,
                (None, Key::Thread(id)) => read_thread(&mut board, id, &mut specs).await,
            };
            silent = unanswered(&read);
            sent.publish(key.clone(), read);
        }
        // The daemon that answers next may keep another database, with other specs under these ids.
        if silent.is_some() {
            specs.clear();
        }
        tokio::select! {
            changed = wanted.changed() => if changed.is_err() {
                return;
            },
            () = performed.notified() => {}
            () = rest("divining", next_round) => {}
        }
    }
}

/// Reads what is wanted of the factory. It reads again after [`READ_EVERY`], when the undo time of a reaction to work or
/// of a change of an issue or a pull request ends, when more is wanted, or after an action on either. It has a socket of its own, so a slow factory does not
/// delay the Inbox, and it connects only once something is wanted.
async fn read_factory(mut wanted: watch::Receiver<BTreeSet<Key>>, performed: Rc<Notify>) {
    let mut factory = Socket::<fc::factory_service::Client>::new("factory");
    let mut sent = Sent::default();
    loop {
        let keys = wanted.borrow_and_update().clone();
        let mut undo_ends = Vec::new();
        let mut silent = None;
        let most_merged = keys.iter().filter_map(Key::merged_count).max().unwrap_or(0);
        let mut newest_merged = None;
        for key in keys {
            let read = match (&key, &silent) {
                (Key::State | Key::Archons | Key::Waiting | Key::Inbox | Key::Thread(_), _) => continue,
                (_, Some(failure)) => Err(Failure::clone(failure)),
                (Key::Work, None) => factory.call(async |client| work(&client).await).await,
                (Key::WorkItem(id), None) => factory.call(async |client| work_item(&client, id).await).await,
                (Key::Graph(project), None) => factory.call(async |client| graph(&client, project).await).await,
                (Key::Merged(count), None) => read_merged(&mut factory, &mut newest_merged, most_merged, *count).await,
                (Key::ForOperator, None) => {
                    let work = factory.call(async |client| rpc_work_for_operator(&client).await).await;
                    undo_ends.extend(work.iter().flat_map(|work| reaction_ends(work)));
                    work.map(|work| json::for_operator(&work))
                }
                (Key::IssueChanges, None) => {
                    let changes = factory.call(async |client| rpc_issue_changes(&client).await).await;
                    undo_ends.extend(changes.iter().flat_map(|changes| change_ends(changes)));
                    changes.map(|changes| json::issue_changes(&changes))
                }
                (Key::PullRequestChanges, None) => {
                    let changes = factory.call(async |client| rpc_pull_request_changes(&client).await).await;
                    undo_ends.extend(changes.iter().flat_map(|changes| waiting_ends(changes)));
                    changes.map(|changes| json::pull_request_changes(&changes))
                }
                (Key::MentionNames, None) => factory.call(async |client| mention_names(&client).await).await,
                (Key::Usage, None) => factory.call(async |client| usage(&client).await).await,
            };
            silent = unanswered(&read);
            sent.publish(key, read);
        }
        tokio::select! {
            changed = wanted.changed() => if changed.is_err() {
                return;
            },
            () = performed.notified() => {}
            () = rest("factory", until_next_round(undo_ends, now_ms())) => {}
        }
    }
}

async fn work(client: &fc::factory_service::Client) -> Result<Value> {
    Ok(json::work(&rpc_work(client).await?))
}

async fn work_item(client: &fc::factory_service::Client, id: &str) -> Result<Value> {
    Ok(rpc_work_item(client, id).await?.as_ref().map_or(Value::Null, json::work_item))
}

async fn graph(client: &fc::factory_service::Client, project: &str) -> Result<Value> {
    Ok(rpc_graph_snapshot(client, project).await?.as_ref().map_or(Value::Null, json::graph))
}

/// Returns the first `count` of the newest merged pull requests. The first call of a round reads the `most` that any key
/// wants into `newest`, and the others take their part of it.
async fn read_merged(
    factory: &mut Socket<fc::factory_service::Client>,
    newest: &mut Option<Vec<MergedPullRequest>>,
    most: u32,
    count: u32,
) -> std::result::Result<Value, Failure> {
    if newest.is_none() {
        *newest = Some(factory.call(async |client| rpc_merged_pull_requests(&client, most).await).await?);
    }
    let count = usize::try_from(count).unwrap_or(usize::MAX);
    Ok(json::merged(newest.iter().flatten().take(count)))
}

async fn mention_names(client: &fc::factory_service::Client) -> Result<Value> {
    Ok(json::mention_names(&rpc_mention_names(client).await?))
}

async fn usage(client: &fc::factory_service::Client) -> Result<Value> {
    Ok(json::usage(&rpc_usage(client).await?))
}

/// Returns when the undo time of each answer that has one ends, in milliseconds since the epoch.
fn undo_ends(held: &[HeldAnswer]) -> impl Iterator<Item = u64> {
    held.iter().filter(|held| held.state != HeldState::NotApplied).map(|held| held.undo_until_ms)
}

/// Returns when the undo time of each reaction to `work` ends, in milliseconds since the epoch.
fn reaction_ends(work: &[WorkForOperator]) -> impl Iterator<Item = u64> {
    work.iter().filter_map(|work| work.reactions.undo.map(|undo| undo.undo_until_ms))
}

/// Returns when the undo time of each of `changes` that has one ends, in milliseconds since the epoch.
fn change_ends(changes: &[RecentIssueChange]) -> impl Iterator<Item = u64> {
    changes.iter().filter(|change| change.state != IssueChangeState::NotApplied).map(|change| change.undo_until_ms)
}

/// Returns when the undo time of each of `changes` that waits ends, in milliseconds since the epoch.
fn waiting_ends(changes: &[RecentPullRequestChange]) -> impl Iterator<Item = u64> {
    changes.iter().filter(|change| change.state == PullRequestChangeState::Waiting).map(|change| change.undo_until_ms)
}

/// Waits between two rounds of the reader of `_service`. A test can end the wait.
async fn rest(_service: &'static str, wait: Duration) {
    let time_up = tokio::time::sleep(wait);
    #[cfg(test)]
    let time_up = rounds::or_sooner(_service, time_up);
    time_up.await;
}

/// Returns [`READ_EVERY`], or less when an undo time ends sooner. `undo_ends` are milliseconds since the epoch.
fn until_next_round(undo_ends: impl IntoIterator<Item = u64>, now_ms: u64) -> Duration {
    undo_ends
        .into_iter()
        .map(|end| Duration::from_millis(end.saturating_sub(now_ms)) + APPLIED_WITHIN)
        // One past its time waits for the daemon's machine to catch up, as after a sleep.
        .filter(|left| *left > APPLIED_WITHIN)
        .fold(READ_EVERY, Duration::min)
}

/// Returns why `read` got no answer from the daemon.
fn unanswered(read: &std::result::Result<Value, Failure>) -> Option<Failure> {
    match read {
        Err(failure @ Failure::Unanswered(_)) => Some(failure.clone()),
        Ok(_) | Err(Failure::Refused(_)) => None,
    }
}

async fn ranked_feed(client: &dc::divining_service::Client) -> Result<Value> {
    let feed = rpc_ranked_feed(client, None, ThreadFilter::OpenOnly, now_ms() / 1000).await?;
    Ok(json::inbox(&feed))
}

async fn read_thread(
    board: &mut Socket<dc::divining_service::Client>,
    id: &str,
    specs: &mut HashMap<String, String>,
) -> std::result::Result<Value, Failure> {
    let id = ThreadId::parse(id).map_err(|error| Failure::Refused(error.to_string()))?;
    board
        .call(async |client| {
            let detail = rpc_get_thread(&client, &id).await?;
            fetch_specs(&client, &detail, specs).await?;
            json::thread(&detail, specs)
        })
        .await
}

/// Adds to `specs` the stored text of each spec that `detail` attaches and `specs` lacks.
async fn fetch_specs(
    client: &dc::divining_service::Client,
    detail: &ThreadDetail,
    specs: &mut HashMap<String, String>,
) -> Result<()> {
    for attachment in &detail.attachments {
        let AttachmentPayload::SpecDraft { spec_id, .. } = attachment.decode_payload()? else { continue };
        if spec_id.is_empty() || specs.contains_key(&spec_id) {
            continue;
        }
        if let Some(spec) = rpc_get_spec(client, &spec_id).await? {
            specs.insert(spec_id, spec.body);
        }
    }
    Ok(())
}

/// The last read of each key that went to the window.
#[derive(Default)]
struct Sent(HashMap<Key, std::result::Result<Value, Failure>>);

impl Sent {
    fn publish(&mut self, key: Key, read: std::result::Result<Value, Failure>) {
        if self.0.get(&key) == Some(&read) {
            return;
        }
        self.0.insert(key.clone(), read.clone());
        mods::request(Request::DaemonRead(Update { key, read }));
    }
}

/// One of the daemon's sockets, connected at the first call and again after the connection closes.
pub(crate) struct Socket<C> {
    service: &'static str,
    answer_within: Duration,
    connection: Option<(C, RpcTask)>,
}

impl<C: FromClientHook + Clone> Socket<C> {
    pub(crate) fn new(service: &'static str) -> Self {
        Self::answering_within(service, ANSWER_WITHIN)
    }

    fn answering_within(service: &'static str, answer_within: Duration) -> Self {
        Self { service, answer_within, connection: None }
    }

    /// Runs `call` on the socket's client, waiting at most `answer_within`.
    pub(super) async fn call<T>(&mut self, call: impl AsyncFnOnce(C) -> Result<T>) -> std::result::Result<T, Failure> {
        self.call_within(self.answer_within, call).await
    }

    /// Runs `call` on the socket's client, waiting at most `time`.
    pub(crate) async fn call_within<T>(
        &mut self,
        time: Duration,
        call: impl AsyncFnOnce(C) -> Result<T>,
    ) -> std::result::Result<T, Failure> {
        let answered = tokio::time::timeout(time, async {
            let client = self.client().await?;
            call(client).await.map_err(|error| self.failure(error))
        })
        .await;
        answered.unwrap_or_else(|_elapsed| {
            self.disconnect();
            let seconds = time.as_secs();
            Err(Failure::Unanswered(format!("The daemon did not answer within {seconds} seconds.")))
        })
    }

    fn disconnect(&mut self) {
        // Abort the task: dropping its handle would leave it running, and the socket open.
        if let Some((_, task)) = self.connection.take() {
            task.abort();
        }
    }

    async fn client(&mut self) -> std::result::Result<C, Failure> {
        if let Some((client, task)) = &self.connection
            && !task.is_finished()
        {
            return Ok(client.clone());
        }
        let path = runtime_socket_path(self.service).map_err(|error| Failure::Unanswered(error.to_string()))?;
        let (client, task) = connect_uds::<C>(&path).await.map_err(|error| Failure::Unanswered(unreached(&error)))?;
        self.connection = Some((client.clone(), task));
        Ok(client)
    }

    /// Tells an error the daemon answered with from a connection that closed under the call.
    fn failure(&mut self, error: Error) -> Failure {
        if !matches!(error, Error::Disconnected(_)) {
            return Failure::Refused(error.to_string());
        }
        self.disconnect();
        Failure::Unanswered(NOT_RUNNING.to_owned())
    }
}

pub(crate) const NOT_RUNNING: &str = "The daemon is not running.";

fn unreached(error: &Error) -> String {
    match error {
        Error::Io(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            NOT_RUNNING.to_owned()
        }
        error => format!("The daemon cannot be reached: {error}"),
    }
}
