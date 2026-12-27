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
/// every event it handled, until `stop` fires.
///
/// # Errors
///
/// Returns the first error from `handle`, leaving the checkpoint before that event, so the next follow hands it over
/// again. Returns an error too when the board cannot be read or stops publishing, or the checkpoint cannot move.
pub(crate) async fn follow_thread_events(
    store: &StoreHandle,
    consumer: &str,
    stop: &mut oneshot::Receiver<()>,
    handle: impl AsyncFn(&ThreadEvent) -> Result<()>,
) -> Result<()> {
    let subscription = thread_subscription_client(store.clone(), ThreadScope::All);
    let cursor = store.subscription_checkpoint(consumer.to_owned()).await?;
    let (events, mut received) = mpsc::unbounded_channel();
    rpc_subscribe_since(&subscription, cursor, events).await?;
    loop {
        tokio::select! {
            _ = &mut *stop => return Ok(()),
            event = received.recv() => {
                let event = event.ok_or_else(|| Error::Ipc("the board stopped publishing events".to_owned()))?;
                handle(&event).await?;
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

/// Finds the terminal of the running agent named `agent`.
pub(crate) fn terminal_of<'a>(terminals: &'a [TerminalInfo], agent: &str) -> Result<&'a TerminalInfo> {
    terminals
        .iter()
        .find(|terminal| terminal.name.as_deref() == Some(agent))
        .ok_or_else(|| Error::Config(format!("{agent} is no longer running")))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use egregore_divining_domain::{AuthorRole, BoardId, NewThread, ThreadEvent, Urgency};
    use egregore_divining_server::StoreHandle;
    use egregore_divining_store::DiviningStore;
    use egregore_factory_rules::error::{Error, Result};
    use tokio::sync::oneshot;
    use tokio::task::LocalSet;

    use super::follow_thread_events;

    fn thread() -> NewThread {
        NewThread {
            tags: Vec::new(),
            id: None,
            board_id: BoardId::parse("general").expect("board id"),
            author_id: "ldthmrgp".to_owned(),
            author_role: AuthorRole::Servitor,
            title: "Bump ureq?".to_owned(),
            body: String::new(),
            urgency: Urgency::Normal,
            parent_ref: None,
            attachments: Vec::new(),
            created_at: 100,
        }
    }

    #[tokio::test]
    async fn an_event_the_handler_fails_on_is_handed_over_again_by_the_next_follow() {
        // Setup
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let (_running, mut stop) = oneshot::channel();
        let seen = RefCell::new(Vec::new());
        let fail = async |event: &ThreadEvent| -> Result<()> {
            seen.borrow_mut().push(event.seq);
            Err(Error::Config("the store is busy".to_owned()))
        };

        // Execute
        let (first, second, before, after) = LocalSet::new()
            .run_until(async {
                store.post_thread(thread()).await.expect("post");
                let before = store.subscription_checkpoint("test".to_owned()).await.expect("checkpoint");
                let first = follow_thread_events(&store, "test", &mut stop, fail).await;
                let second = follow_thread_events(&store, "test", &mut stop, fail).await;
                (first, second, before, store.subscription_checkpoint("test".to_owned()).await.expect("checkpoint"))
            })
            .await;

        // Assert
        assert!(first.is_err() && second.is_err());
        let seen = seen.into_inner();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen.first(), seen.last(), "the same event both times");
        assert_eq!(after, before, "the checkpoint stays before the failed event");
    }
}
