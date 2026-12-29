//! The thread that reads the daemon's sockets and sends it what mods ask. A Cap'n Proto client cannot move between
//! threads, so this one holds the clients and sends the window each answer that differs from the one before.
use super::{
    Failure, Key, Update,
    actions::{Queued, perform_actions},
    json,
};
use crate::{
    model::now_ms,
    mods::{self, Request},
};
use capnp::capability::FromClientHook;
use egregore_client::{
    AttachmentPayload, Error, HeldAnswer, HeldState, Result, ThreadDetail, ThreadFilter, ThreadId,
    divining_capnp as dc, factory_capnp as fc, rpc_get_spec, rpc_get_thread, rpc_graph_snapshot, rpc_polling_state,
    rpc_ranked_feed, rpc_usage, rpc_waiting_answers, rpc_work, rpc_work_item, swarm_capnp as sc,
};
use egregore_contracts::xdg::runtime_socket_path;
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
    pub(super) actions: mpsc::UnboundedSender<Queued>,
}

const READ_EVERY: Duration = Duration::from_secs(2);
/// How long past the end of an undo time the daemon has applied the answer.
const APPLIED_WITHIN: Duration = Duration::from_millis(100);
const ANSWER_WITHIN: Duration = Duration::from_secs(5);

/// Starts the thread, which runs until the returned senders are dropped.
pub(super) fn start() -> std::result::Result<Reader, String> {
    let cannot = |error: std::io::Error| format!("The daemon cannot be read: {error}");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(cannot)?;
    let (wanted, wants) = watch::channel(BTreeSet::new());
    let (actions, queued) = mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("egregore-ui-daemon".into())
        .spawn(move || {
            LocalSet::new().block_on(&runtime, async {
                let performed = Rc::new(Notify::new());
                tokio::select! {
                    () = read_state(wants.clone()) => {}
                    () = read_board(wants.clone(), Rc::clone(&performed)) => {}
                    () = read_factory(wants) => {}
                    () = perform_actions(queued, performed) => {}
                }
            });
        })
        .map_err(cannot)?;
    Ok(Reader { wanted, actions })
}

/// Reads whether the daemon polls, again and again, while a mod wants to know.
async fn read_state(mut wanted: watch::Receiver<BTreeSet<Key>>) {
    let mut swarm = Socket::<sc::swarm_service::Client>::new("swarm");
    let mut sent = Sent::default();
    loop {
        if wanted.wait_for(|keys| keys.contains(&Key::State)).await.is_err() {
            return;
        }
        let state = swarm.call(async |client| rpc_polling_state(&client).await).await;
        sent.publish(Key::State, state.map(json::polling));
        tokio::time::sleep(READ_EVERY).await;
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
                (_, Key::State | Key::Work | Key::WorkItem(_) | Key::Graph(_) | Key::Usage) => continue,
                (Some(failure), _) => Err(Failure::clone(failure)),
                (None, Key::Waiting) => {
                    let held = board.call(async |client| rpc_waiting_answers(&client).await).await;
                    next_round = held.as_ref().map_or(READ_EVERY, |held| until_next_round(held, now_ms()));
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
            () = tokio::time::sleep(next_round) => {}
        }
    }
}

/// Reads what is wanted of the factory, again after [`READ_EVERY`] or when more is wanted. It has a socket of its own,
/// so a slow factory does not delay the Inbox, and it connects only once something is wanted.
async fn read_factory(mut wanted: watch::Receiver<BTreeSet<Key>>) {
    let mut factory = Socket::<fc::factory_service::Client>::new("factory");
    let mut sent = Sent::default();
    loop {
        let keys = wanted.borrow_and_update().clone();
        let mut silent = None;
        for key in keys {
            let read = match (&key, &silent) {
                (Key::State | Key::Waiting | Key::Inbox | Key::Thread(_), _) => continue,
                (_, Some(failure)) => Err(Failure::clone(failure)),
                (Key::Work, None) => factory.call(async |client| work(&client).await).await,
                (Key::WorkItem(id), None) => factory.call(async |client| work_item(&client, id).await).await,
                (Key::Graph(project), None) => factory.call(async |client| graph(&client, project).await).await,
                (Key::Usage, None) => factory.call(async |client| usage(&client).await).await,
            };
            silent = unanswered(&read);
            sent.publish(key, read);
        }
        tokio::select! {
            changed = wanted.changed() => if changed.is_err() {
                return;
            },
            () = tokio::time::sleep(READ_EVERY) => {}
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

async fn usage(client: &fc::factory_service::Client) -> Result<Value> {
    Ok(json::usage(&rpc_usage(client).await?))
}

/// Returns [`READ_EVERY`], or less when the daemon drops something it holds sooner.
fn until_next_round(held: &[HeldAnswer], now_ms: u64) -> Duration {
    held.iter()
        .filter(|held| held.state != HeldState::NotApplied)
        .map(|held| Duration::from_millis(held.undo_until_ms.saturating_sub(now_ms)) + APPLIED_WITHIN)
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
pub(super) struct Socket<C> {
    service: &'static str,
    connection: Option<(C, RpcTask)>,
}

impl<C: FromClientHook + Clone> Socket<C> {
    pub(super) fn new(service: &'static str) -> Self {
        Self { service, connection: None }
    }

    /// Runs `call` on the socket's client, waiting at most [`ANSWER_WITHIN`].
    pub(super) async fn call<T>(&mut self, call: impl AsyncFnOnce(C) -> Result<T>) -> std::result::Result<T, Failure> {
        let answered = tokio::time::timeout(ANSWER_WITHIN, async {
            let client = self.client().await?;
            call(client).await.map_err(|error| self.failure(error))
        })
        .await;
        answered.unwrap_or_else(|_elapsed| {
            self.disconnect();
            let seconds = ANSWER_WITHIN.as_secs();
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

const NOT_RUNNING: &str = "The daemon is not running.";

fn unreached(error: &Error) -> String {
    match error {
        Error::Io(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            NOT_RUNNING.to_owned()
        }
        error => format!("The daemon cannot be reached: {error}"),
    }
}
