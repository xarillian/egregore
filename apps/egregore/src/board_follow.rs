//! Follows the board's thread events for one of the daemon's consumers, resuming from its checkpoint after a restart.

use std::sync::Arc;

use egregore_contracts::TerminalInfo;
use egregore_divining_domain::ThreadEvent;
use egregore_divining_server::{
    StoreHandle, ThreadScope, rpc_ack_events, rpc_subscribe_since, thread_subscription_client,
};
use egregore_factory_rules::error::{Error, Result};
use egregore_swarm_server::TerminalLister;
use tokio::sync::{mpsc, oneshot};

/// Hands `handle` each thread event after `consumer`'s checkpoint, then each live one, and moves the checkpoint past
/// every event it handled, until `stop` fires or the board stops publishing.
pub(crate) async fn follow_thread_events(
    store: &StoreHandle,
    consumer: &str,
    mut stop: oneshot::Receiver<()>,
    handle: impl AsyncFn(&ThreadEvent),
) -> Result<()> {
    let subscription = thread_subscription_client(store.clone(), ThreadScope::All);
    let cursor = store.subscription_checkpoint(consumer.to_owned()).await?;
    let (events, mut received) = mpsc::unbounded_channel();
    rpc_subscribe_since(&subscription, cursor, events).await?;
    loop {
        tokio::select! {
            _ = &mut stop => return Ok(()),
            event = received.recv() => {
                let Some(event) = event else { return Ok(()) };
                handle(&event).await;
                rpc_ack_events(&subscription, consumer, event.seq).await?;
            }
        }
    }
}

/// Lists Herdr's terminals on a blocking thread, since `hc` blocks.
pub(crate) async fn list_terminals(list: &TerminalLister) -> Result<Vec<TerminalInfo>> {
    let list = Arc::clone(list);
    tokio::task::spawn_blocking(move || list()).await.map_err(|err| Error::Config(err.to_string()))?
}
