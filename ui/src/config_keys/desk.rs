//! The thread that calls the daemon's `keys.sock`. The daemon makes every change, and no answer holds a key's value.
use crate::daemon::{Failure, NOT_RUNNING, Socket, rejection};
use egregore_client::{
    KeyPage, Password, PasswordManager, Result, Unlocking, keys_capnp::key_desk, rpc_key_page, rpc_remove_key,
    rpc_save_key, rpc_skip_unlock, rpc_undo_key, rpc_unlock,
};
use std::time::Duration;
use tokio::{sync::mpsc, task::LocalSet};

const READ_EVERY: Duration = Duration::from_secs(2);
/// How soon a daemon that starts in this window can ask for a password.
const LOOK_EVERY: Duration = Duration::from_millis(500);
const ANSWER_WITHIN: Duration = Duration::from_secs(5);
/// Longer than the 60 seconds that the daemon gives a password manager or the keyring.
const CHANGE_WITHIN: Duration = Duration::from_secs(90);

/// What the operator has the daemon do.
#[derive(Debug)]
pub(super) enum Order {
    Save { name: String, typed: Password },
    Remove { name: String },
    Undo { id: u64, name: String },
    Unlock { manager: PasswordManager, typed: Password },
    Skip { manager: PasswordManager },
}

/// How an order ended.
#[derive(Debug)]
pub(super) enum Done {
    Saved(String),
    /// A removal or an undo.
    Changed,
    Refused {
        name: String,
        reason: String,
    },
    Unlock(Unlocking),
    Skipped,
}

/// What the window reads: the keys, or why there are none.
pub(super) type Read = std::result::Result<KeyPage, Failure>;

/// The keys after an order, or after a change from elsewhere.
pub(super) struct Update {
    pub(super) read: Read,
    pub(super) done: Option<Done>,
}

pub(super) fn not_running() -> Failure {
    Failure::Unanswered(NOT_RUNNING.to_owned())
}

/// Starts the thread, which runs until the returned sender is dropped.
pub(super) fn start() -> std::io::Result<(mpsc::UnboundedSender<Order>, async_channel::Receiver<Update>)> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let (orders, for_desk) = mpsc::unbounded_channel();
    let (for_window, updates) = async_channel::unbounded();
    std::thread::Builder::new().name("egregore-ui-keys".into()).spawn(move || {
        LocalSet::new().block_on(&runtime, serve(for_desk, for_window));
    })?;
    Ok((orders, updates))
}

/// Performs each order, and reads the keys after it and every [`READ_EVERY`].
async fn serve(mut orders: mpsc::UnboundedReceiver<Order>, updates: async_channel::Sender<Update>) {
    let mut desk = Socket::<key_desk::Client>::new("keys");
    let mut last: Read = Err(not_running());
    let mut next_read = Duration::ZERO;
    loop {
        let done = match tokio::time::timeout(next_read, orders.recv()).await {
            Ok(Some(order)) => Some(perform(&mut desk, order).await),
            Ok(None) => return,
            Err(_elapsed) => None,
        };
        let read = desk.call_within(ANSWER_WITHIN, async |desk| rpc_key_page(&desk).await).await;
        next_read = if read.is_ok() { READ_EVERY } else { LOOK_EVERY };
        if done.is_none() && read == last {
            continue;
        }
        last = read.clone();
        if updates.send(Update { read, done }).await.is_err() {
            return;
        }
    }
}

async fn perform(desk: &mut Socket<key_desk::Client>, order: Order) -> Done {
    match order {
        Order::Save { name, typed } => {
            let saved = change(desk, async |desk| rpc_save_key(&desk, &name, typed.expose()).await).await;
            match saved {
                Ok(()) => Done::Saved(name),
                Err(reason) => Done::Refused { name, reason },
            }
        }
        Order::Remove { name } => {
            let removed = change(desk, async |desk| rpc_remove_key(&desk, &name).await).await;
            changed(name, removed)
        }
        Order::Undo { id, name } => changed(name, change(desk, async |desk| rpc_undo_key(&desk, id).await).await),
        Order::Unlock { manager, typed } => {
            let unlocked = change(desk, async |desk| rpc_unlock(&desk, manager, &typed).await).await;
            Done::Unlock(unlocked.unwrap_or_else(Unlocking::Failed))
        }
        Order::Skip { manager } => match change(desk, async |desk| rpc_skip_unlock(&desk, manager).await).await {
            Ok(()) => Done::Skipped,
            Err(reason) => Done::Unlock(Unlocking::Failed(reason)),
        },
    }
}

async fn change<T>(
    desk: &mut Socket<key_desk::Client>,
    call: impl AsyncFnOnce(key_desk::Client) -> Result<T>,
) -> std::result::Result<T, String> {
    desk.call_within(CHANGE_WITHIN, call).await.map_err(rejection)
}

fn changed(name: String, result: std::result::Result<(), String>) -> Done {
    match result {
        Ok(()) => Done::Changed,
        Err(reason) => Done::Refused { name, reason },
    }
}
