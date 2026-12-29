//! The thread that reads the daemon's sockets. A Cap'n Proto client cannot move between threads, so this one holds the
//! clients and sends the window each answer that differs from the one before.
use super::{Failure, Key, Update, json};
use crate::{
    model::now_ms,
    mods::{self, Request},
};
use capnp::capability::FromClientHook;
use egregore_client::{
    AttachmentPayload, Error, Result, ThreadDetail, ThreadFilter, ThreadId, divining_capnp as dc, factory_capnp as fc,
    rpc_get_spec, rpc_get_thread, rpc_graph_snapshot, rpc_polling_state, rpc_ranked_feed, rpc_work, rpc_work_item,
    swarm_capnp as sc,
};
use egregore_contracts::xdg::runtime_socket_path;
use egregore_ipc::rpc::{RpcTask, connect_uds};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    io::ErrorKind,
    ops::ControlFlow,
    time::Duration,
};
use tokio::{sync::watch, task::LocalSet};

/// The keys that loaded mods have read of those the daemon is read for only on request.
pub(super) type Wanted = watch::Sender<BTreeSet<Key>>;

const READ_EVERY: Duration = Duration::from_secs(2);
const ANSWER_WITHIN: Duration = Duration::from_secs(5);

/// Starts the thread, which runs until the returned sender is dropped.
pub(super) fn start() -> std::result::Result<Wanted, String> {
    let cannot = |error: std::io::Error| format!("The daemon cannot be read: {error}");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(cannot)?;
    let (wanted, wants) = watch::channel(BTreeSet::new());
    let factory_wants = wanted.subscribe();
    std::thread::Builder::new()
        .name("egregore-ui-daemon".into())
        .spawn(move || {
            LocalSet::new().block_on(&runtime, async {
                tokio::select! {
                    () = read_state() => {}
                    () = read_board(wants) => {}
                    () = read_factory(factory_wants) => {}
                }
            });
        })
        .map_err(cannot)?;
    Ok(wanted)
}

/// Reads whether the daemon polls, again and again.
async fn read_state() {
    let mut swarm = Socket::<sc::swarm_service::Client>::new("swarm");
    let mut sent = Sent::default();
    loop {
        let state = swarm.read(async |client| rpc_polling_state(&client).await).await;
        sent.publish(Key::State, state.map(json::polling));
        tokio::time::sleep(READ_EVERY).await;
    }
}

/// Reads the ranked feed and each wanted thread, again after [`READ_EVERY`] or when the wanted threads change.
async fn read_board(mut wanted: watch::Receiver<BTreeSet<Key>>) {
    let mut board = Socket::<dc::divining_service::Client>::new("divining");
    let mut sent = Sent::default();
    // The text of each spec read so far, by spec id. A stored spec never changes.
    let mut specs = HashMap::new();
    loop {
        let keys = wanted.borrow_and_update().clone();
        let feed = board.read(async |client| ranked_feed(&client).await).await;
        // After a read with no answer, the reads left in the round would each wait for one in vain.
        let mut silent = unanswered(&feed);
        sent.publish(Key::Inbox, feed);
        for key in keys {
            let Key::Thread(id) = key else { continue };
            let read = match &silent {
                Some(failure) => Err(failure.clone()),
                None => read_thread(&mut board, &id, &mut specs).await,
            };
            silent = unanswered(&read);
            sent.publish(Key::Thread(id), read);
        }
        // The daemon that answers next may keep another database, with other specs under these ids.
        if silent.is_some() {
            specs.clear();
        }
        if let ControlFlow::Break(()) = next_round(&mut wanted).await {
            return;
        }
    }
}

/// Waits [`READ_EVERY`], or until the asked keys change. Breaks once nothing asks any more.
async fn next_round(wanted: &mut watch::Receiver<BTreeSet<Key>>) -> ControlFlow<()> {
    tokio::select! {
        changed = wanted.changed() => if changed.is_err() {
            return ControlFlow::Break(());
        },
        () = tokio::time::sleep(READ_EVERY) => {}
    }
    ControlFlow::Continue(())
}

/// Reads the work and graphs that loaded mods ask for, again after [`READ_EVERY`] or when the asked keys change. It
/// has a socket of its own, so a slow factory does not delay the Inbox, and it connects only once something is asked.
async fn read_factory(mut wanted: watch::Receiver<BTreeSet<Key>>) {
    let mut factory = Socket::<fc::factory_service::Client>::new("factory");
    let mut sent = Sent::default();
    loop {
        let keys = wanted.borrow_and_update().clone();
        let mut silent = None;
        for key in keys {
            let read = match (&key, &silent) {
                (Key::State | Key::Inbox | Key::Thread(_), _) => continue,
                (_, Some(failure)) => Err(Failure::clone(failure)),
                (Key::Work, None) => factory.read(async |client| work(&client).await).await,
                (Key::WorkItem(id), None) => factory.read(async |client| work_item(&client, id).await).await,
                (Key::Graph(project), None) => factory.read(async |client| graph(&client, project).await).await,
            };
            silent = unanswered(&read);
            sent.publish(key, read);
        }
        if let ControlFlow::Break(()) = next_round(&mut wanted).await {
            return;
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
        .read(async |client| {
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

/// One of the daemon's sockets, connected at the first read and again after the connection closes.
struct Socket<C> {
    service: &'static str,
    connection: Option<(C, RpcTask)>,
}

impl<C: FromClientHook + Clone> Socket<C> {
    fn new(service: &'static str) -> Self {
        Self { service, connection: None }
    }

    /// Runs `call` on the socket's client, waiting at most [`ANSWER_WITHIN`].
    async fn read<T>(&mut self, call: impl AsyncFnOnce(C) -> Result<T>) -> std::result::Result<T, Failure> {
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
