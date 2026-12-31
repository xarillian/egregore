//! Wakes an archon, sends it a message, or dismisses its mail for the operator, so that each can be undone. A dismissal
//! applies at once. A wake and a message reach the archon when the undo time ends, and a daemon that ends drops a wake
//! that waits.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use egregore_contracts::error::{Error, Result, too_late_to_undo};
use egregore_contracts::time::{as_ms, now_ms};
use egregore_swarm_core::{ArchonAct, MailboxPriority, PeerRole, RpcEnqueueOutcome, RpcMailboxItemRequest, WakeSource};

use crate::handle::SwarmHandle;
use crate::persistent::ArchonSwarmBackend;

const WAKE_REASON: &str = "The operator asked for this wake.";
const DISMISS_REASON: &str = "dismissed by the operator";
const MESSAGE_TITLE: &str = "Message from the operator";

/// Runs on a `LocalSet`, whose task ends the undo time.
pub(crate) struct ArchonChanges {
    pub(crate) handle: SwarmHandle,
    pub(crate) backend: Arc<dyn ArchonSwarmBackend>,
}

/// The undo time of one change.
#[derive(Clone, Copy)]
struct Undo {
    time: Duration,
    ms: u64,
    until_ms: u64,
}

impl Undo {
    fn starting_at(now_ms: u64, time: Duration) -> Self {
        let ms = as_ms(time);
        Self { time, ms, until_ms: now_ms.saturating_add(ms) }
    }

    /// Returns the first whole second, since the epoch, at which the undo time is over.
    const fn over_at_secs(self) -> u64 {
        self.until_ms.div_ceil(1_000)
    }
}

impl ArchonChanges {
    /// Wakes `agent` when the undo time ends, and returns the id that undoes it. Returns `None` while such a wake waits.
    pub(crate) async fn wake(self, agent: String) -> Result<Option<u64>> {
        let (backend, asked) = (Arc::clone(&self.backend), agent.clone());
        off_thread(move || backend.require_archon(&asked)).await?;
        let undo = self.undo();
        self.keep(&agent, ArchonAct::Wake, undo)
    }

    /// Queues `text` for `agent`, which gets it when the undo time ends, and returns the id that undoes it.
    pub(crate) async fn message(self, agent: String, text: String) -> Result<u64> {
        if text.trim().is_empty() {
            return Err(Error::Validation("A message needs text.".to_owned()));
        }
        let undo = self.undo();
        let backend = Arc::clone(&self.backend);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
        let message = RpcMailboxItemRequest {
            agent_name: agent.clone(),
            source: "operator".to_owned(),
            // Two messages can come within one millisecond.
            dedupe_key: now.as_nanos().to_string(),
            priority: MailboxPriority::Waking,
            peer_id: None,
            peer_role: Some(PeerRole::Operator),
            thread_id: None,
            reply_channel: None,
            title: MESSAGE_TITLE.to_owned(),
            body: text,
            payload_json: "{}".to_owned(),
            arrived_at: now.as_secs(),
        };
        let queue = move || {
            backend.require_archon(&message.agent_name)?;
            backend.enqueue_at(&message, undo.over_at_secs())
        };
        let (outcome, item) = off_thread(queue).await?;
        match outcome {
            RpcEnqueueOutcome::Queued => self.keep_new(&agent, ArchonAct::Message { item }, undo),
            RpcEnqueueOutcome::UnknownAgent => Err(Error::Validation(format!("There is no archon `{agent}`."))),
            RpcEnqueueOutcome::Deduplicated => Err(Error::Validation("This message was already sent.".to_owned())),
        }
    }

    /// Dismisses the pending `item` of `agent` at once, and returns the id that undoes it.
    pub(crate) async fn dismiss(self, agent: String, item: String) -> Result<u64> {
        let (backend, now) = (Arc::clone(&self.backend), now_ms() / 1_000);
        let (from, dismissed) = (agent.clone(), item.clone());
        if !off_thread(move || backend.dismiss_pending(&from, &dismissed, DISMISS_REASON, now)).await? {
            return Err(Error::Validation("This message is no longer waiting.".to_owned()));
        }
        let undo = self.undo();
        self.keep_new(&agent, ArchonAct::Dismiss { item }, undo)
    }

    /// Undoes the change `id`.
    pub(crate) async fn undo_change(self, id: u64) -> Result<()> {
        let (change, act) = self.handle.state.take_archon_change(id)?.ok_or_else(too_late_to_undo)?;
        let backend = self.backend;
        let undone = match act {
            ArchonAct::Wake => true,
            ArchonAct::Message { item } => {
                // Without the message, its dismissal has nothing to undo.
                self.handle.state.drop_archon_dismissal(&item)?;
                let now = now_ms() / 1_000;
                off_thread(move || backend.delete_held(&change.agent, &item, now)).await?
            }
            ArchonAct::Dismiss { item } => off_thread(move || backend.reopen(&change.agent, &item)).await?,
        };
        if undone { Ok(()) } else { Err(too_late_to_undo()) }
    }

    fn undo(&self) -> Undo {
        Undo::starting_at(now_ms(), (self.handle.undo_time)())
    }

    fn keep_new(self, agent: &str, act: ArchonAct, undo: Undo) -> Result<u64> {
        self.keep(agent, act, undo)?.ok_or_else(too_late_to_undo)
    }

    fn keep(self, agent: &str, act: ArchonAct, undo: Undo) -> Result<Option<u64>> {
        let id = self.handle.state.add_archon_change(agent, act, undo.until_ms, undo.ms)?;
        if let Some(id) = id {
            drop(tokio::task::spawn_local(self.end_after(id, undo)));
        }
        Ok(id)
    }

    async fn end_after(self, id: u64, undo: Undo) {
        tokio::time::sleep(undo.time).await;
        let log_failure = Arc::clone(&self.handle.log_failure);
        if let Err(error) = self.end_undo_time(id, undo).await {
            log_failure("deliver to an archon", &error);
        }
    }

    async fn end_undo_time(self, id: u64, undo: Undo) -> Result<()> {
        let Some((change, act)) = self.handle.state.take_archon_change(id)? else {
            return Ok(());
        };
        match act {
            ArchonAct::Wake => {
                let backend = self.backend;
                off_thread(move || backend.trigger_wake(&change.agent, WAKE_REASON, WakeSource::Exempt)).await
            }
            ArchonAct::Message { .. } => {
                // The mailbox counts whole seconds, so wait until the message is due.
                let due_ms = undo.over_at_secs().saturating_mul(1_000);
                tokio::time::sleep(Duration::from_millis(due_ms.saturating_sub(now_ms()))).await;
                (self.handle.wake_due_archons)()
            }
            ArchonAct::Dismiss { .. } => Ok(()),
        }
    }
}

/// Runs `call` on the blocking pool, so a slow database or Herdr call does not stall every other RPC on this thread.
pub(crate) async fn off_thread<T: Send + 'static>(call: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(call).await.map_err(|err| Error::Ipc(err.to_string()))?
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use egregore_client::{
        rpc_archon_activity, rpc_dismiss_mail, rpc_message_archon, rpc_undo_archon_change, rpc_wake_archon,
    };
    use egregore_contracts::swarm_capnp as sc;
    use egregore_contracts::time::{as_ms, now_ms};
    use egregore_contracts::{Error, Result};
    use egregore_ipc::rpc::connect_uds;
    use egregore_swarm_core::{
        AgentLifecycle, ArchonChangeKind, MailboxItem, MailboxPriority, PeerRole, SwarmCapability, SwarmGrants,
        WakeSource,
    };
    use egregore_swarm_store::{EnqueueResult, NewMailboxItem, SwarmStore};
    use egregore_test_support::{TempDatabase, temp_socket_dir};
    use tokio::task::LocalSet;

    use super::{MESSAGE_TITLE, WAKE_REASON};
    use crate::{
        AgentSwarmIdentity, SwarmHandle, SwarmStoreBackend, spawn_agent_swarm_uds_server, spawn_swarm_uds_server,
    };

    /// Long enough to act before it ends, however busy the machine is.
    const UNDO_TIME: Duration = Duration::from_millis(900);
    const NEVER: Duration = Duration::from_secs(3600);

    /// A daemon with the archon `herald`, and what its hooks heard.
    struct Daemon {
        handle: SwarmHandle,
        database: TempDatabase,
        woken: Arc<Mutex<Vec<(String, String, WakeSource)>>>,
        /// How often the daemon was asked to look whether an archon is due.
        looks: Arc<AtomicUsize>,
    }

    impl Daemon {
        fn new(undo_time: Duration) -> Self {
            let database = TempDatabase::new("archon-changes").expect("database");
            let store = SwarmStore::open(&database).expect("store");
            drop(store.ensure_agent("herald", AgentLifecycle::OnDemand, 100).expect("archon"));
            drop(store.ensure_agent("aeon", AgentLifecycle::Resident, 100).expect("aeon"));
            let woken = Arc::new(Mutex::new(Vec::new()));
            let heard = Arc::clone(&woken);
            let backend = SwarmStoreBackend::new(store)
                .with_wake_hook(Arc::new(move |archon, reason, source| {
                    let mut heard = heard.lock().map_err(|err| Error::Ipc(err.to_string()))?;
                    heard.push((archon.to_owned(), reason.to_owned(), source));
                    drop(heard);
                    Ok(())
                }))
                .with_next_wake_hook(Arc::new(|_| Ok(Some(500))));
            let looks = Arc::new(AtomicUsize::new(0));
            let asked = Arc::clone(&looks);
            let handle = SwarmHandle {
                persistent: Some(Arc::new(backend)),
                undo_time: Arc::new(move || undo_time),
                wake_due_archons: Arc::new(move || {
                    asked.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
                ..SwarmHandle::idle()
            };
            Self { handle, database, woken, looks }
        }

        fn store(&self) -> SwarmStore {
            SwarmStore::open(&self.database).expect("store")
        }

        fn mail(&self) -> Vec<MailboxItem> {
            self.store().list_pending_items("herald").expect("mail")
        }

        /// Queues an event for `herald` and returns its id.
        fn queue(&self, key: &str) -> String {
            let queued = self.store().enqueue_item(&NewMailboxItem {
                agent_name: "herald".to_owned(),
                source: "sensor".to_owned(),
                dedupe_key: key.to_owned(),
                priority: MailboxPriority::Waking,
                peer_id: None,
                peer_role: None,
                thread_id: None,
                reply_channel: None,
                title: "CI failed".to_owned(),
                body: "On main.".to_owned(),
                payload_json: "{}".to_owned(),
                arrived_at: 50,
                next_eligible_at: 50,
            });
            match queued.expect("queue") {
                EnqueueResult::Queued { item_id } | EnqueueResult::Deduplicated { item_id } => item_id,
            }
        }

        /// Serves the operator on a socket, and returns what `drive` does with a client of it.
        async fn serve<T>(&self, drive: impl AsyncFnOnce(sc::swarm_service::Client) -> T) -> T {
            self.serve_as(None, drive).await
        }

        async fn serve_as<T>(
            &self,
            identity: Option<AgentSwarmIdentity>,
            drive: impl AsyncFnOnce(sc::swarm_service::Client) -> T,
        ) -> T {
            let dir = temp_socket_dir("archons");
            let socket = dir.join("swarm.sock");
            let driven = LocalSet::new()
                .run_until(async {
                    let handle = self.handle.clone();
                    let server = match identity {
                        Some(identity) => spawn_agent_swarm_uds_server(&socket, handle, identity),
                        None => spawn_swarm_uds_server(&socket, handle),
                    };
                    let server = server.expect("server");
                    let (service, task) = connect_uds::<sc::swarm_service::Client>(&socket).await.expect("connect");
                    let driven = drive(service).await;
                    task.abort();
                    drop(task.await);
                    server.shutdown().await;
                    driven
                })
                .await;
            drop(std::fs::remove_dir_all(&dir));
            driven
        }
    }

    /// Waits until the undo time is over and a message is due, which is at a whole second.
    async fn after_undo_time() {
        tokio::time::sleep(UNDO_TIME + Duration::from_millis(1_400)).await;
    }

    fn assert_too_late(undone: Result<()>) {
        let refusal = undone.expect_err("too late").to_string();
        assert!(refusal.contains("This can no longer be undone."), "{refusal}");
    }

    #[tokio::test]
    async fn a_message_waits_for_its_undo_time_and_then_wakes_the_archon() {
        // Setup
        let daemon = Daemon::new(UNDO_TIME);
        let sent_at = now_ms();

        // Execute
        let (changes, looks) = daemon
            .serve(async |service| {
                let id = rpc_message_archon(&service, "herald", "Look at CI.").await.expect("message");
                let changes = rpc_archon_activity(&service).await.expect("activity").1;
                assert_eq!(changes.iter().map(|change| change.id).collect::<Vec<_>>(), [id]);
                let early = daemon.looks.load(Ordering::SeqCst);
                after_undo_time().await;
                assert_too_late(rpc_undo_archon_change(&service, id).await);
                (changes, [early, daemon.looks.load(Ordering::SeqCst)])
            })
            .await;

        // Assert
        let undo_ends = changes[0].undo_until_ms;
        assert!(undo_ends >= sent_at + as_ms(UNDO_TIME), "{undo_ends}");
        assert_eq!((changes[0].kind, changes[0].undo_ms), (ArchonChangeKind::Message, 900));
        assert_eq!(looks, [0, 1]);
        assert!(!daemon.handle.state.pass_requested().expect("passes"), "no project is read for a message");
        let mail = daemon.mail();
        assert_eq!((mail.len(), mail[0].title.as_str(), mail[0].body.as_str()), (1, MESSAGE_TITLE, "Look at CI."));
        assert_eq!((mail[0].peer_role, mail[0].priority), (Some(PeerRole::Operator), MailboxPriority::Waking));
        assert!(mail[0].next_eligible_at * 1_000 >= undo_ends, "{}", mail[0].next_eligible_at);
        assert!(mail[0].next_eligible_at <= now_ms() / 1_000);
    }

    #[tokio::test]
    async fn an_undone_message_is_never_delivered() {
        // Setup
        let daemon = Daemon::new(UNDO_TIME);

        // Execute
        let left = daemon
            .serve(async |service| {
                let id = rpc_message_archon(&service, "herald", "Look at CI.").await.expect("message");
                rpc_undo_archon_change(&service, id).await.expect("undo");
                rpc_archon_activity(&service).await.expect("activity")
            })
            .await;

        // Assert
        assert_eq!((left.0[0].mail.len(), left.1.len()), (0, 0));
        assert_eq!(daemon.mail(), []);
    }

    #[tokio::test]
    async fn the_same_message_can_be_sent_twice_and_a_blank_one_or_one_to_nobody_is_refused() {
        // Setup
        let daemon = Daemon::new(NEVER);

        // Execute
        let refusals = daemon
            .serve(async |service| {
                rpc_message_archon(&service, "herald", "Again.").await.expect("first");
                rpc_message_archon(&service, "herald", "Again.").await.expect("second");
                let blank = rpc_message_archon(&service, "herald", " \n").await;
                let nobody = rpc_message_archon(&service, "ghost", "Hello?").await;
                [blank, nobody].map(|refused| refused.expect_err("refused").to_string())
            })
            .await;

        // Assert
        assert_eq!(daemon.mail().len(), 2);
        assert!(refusals[0].contains("A message needs text."), "{refusals:?}");
        assert!(refusals[1].contains("There is no archon `ghost`."), "{refusals:?}");
    }

    #[tokio::test]
    async fn a_second_wake_while_one_waits_changes_nothing() {
        // Setup
        let daemon = Daemon::new(UNDO_TIME);

        // Execute
        let (first, second, early, unknown) = daemon
            .serve(async |service| {
                let first = rpc_wake_archon(&service, "herald").await.expect("wake");
                let second = rpc_wake_archon(&service, "herald").await.expect("wake again");
                let unknown = [rpc_wake_archon(&service, "ghost").await, rpc_wake_archon(&service, "aeon").await];
                let early = daemon.woken.lock().expect("woken").len();
                after_undo_time().await;
                (first, second, early, unknown)
            })
            .await;

        // Assert
        assert!(first.is_some() && unknown.iter().all(Result::is_err), "{first:?} {unknown:?}");
        assert_eq!((second, early), (None, 0));
        let woken = daemon.woken.lock().expect("woken");
        assert_eq!(*woken, [("herald".to_owned(), WAKE_REASON.to_owned(), WakeSource::Exempt)]);
    }

    #[tokio::test]
    async fn an_undone_message_stays_away_after_the_operator_also_dismissed_it() {
        // Setup
        let daemon = Daemon::new(NEVER);

        // Execute
        let (undone, changes) = daemon
            .serve(async |service| {
                let id = rpc_message_archon(&service, "herald", "Look at CI.").await.expect("message");
                let item = daemon.mail()[0].id.clone();
                rpc_dismiss_mail(&service, "herald", &item).await.expect("dismiss");
                let undone = rpc_undo_archon_change(&service, id).await;
                (undone, rpc_archon_activity(&service).await.expect("activity").1)
            })
            .await;

        // Assert
        undone.expect("undo");
        assert_eq!((changes.len(), daemon.mail().len()), (0, 0));
    }

    #[tokio::test]
    async fn an_undone_wake_does_not_wake_the_archon() {
        // Setup
        let daemon = Daemon::new(UNDO_TIME);

        // Execute
        daemon
            .serve(async |service| {
                let id = rpc_wake_archon(&service, "herald").await.expect("wake").expect("changed");
                rpc_undo_archon_change(&service, id).await.expect("undo");
                after_undo_time().await;
            })
            .await;

        // Assert
        assert_eq!(*daemon.woken.lock().expect("woken"), []);
    }

    #[tokio::test]
    async fn an_undone_dismissal_makes_the_item_pending_again_and_leaves_no_ledger_entry() {
        // Setup
        let daemon = Daemon::new(NEVER);
        let item = daemon.queue("ci");
        let before = daemon.mail();

        // Execute
        let dismissed = daemon
            .serve(async |service| {
                let id = rpc_dismiss_mail(&service, "herald", &item).await.expect("dismiss");
                let dismissed = (daemon.mail().len(), recorded(&daemon));
                rpc_undo_archon_change(&service, id).await.expect("undo");
                assert_too_late(rpc_undo_archon_change(&service, id).await);
                dismissed
            })
            .await;

        // Assert
        assert_eq!(dismissed, (0, vec![("mailbox_dismissed".to_owned(), item)]));
        assert_eq!((daemon.mail(), recorded(&daemon)), (before, Vec::new()));
    }

    fn recorded(daemon: &Daemon) -> Vec<(String, String)> {
        let actions = daemon.store().list_recent_actions("herald", 10).expect("ledger");
        actions.into_iter().map(|entry| (entry.action_kind, entry.target_ref)).collect()
    }

    #[tokio::test]
    async fn mail_that_a_turn_is_reading_cannot_be_dismissed() {
        // Setup
        let daemon = Daemon::new(NEVER);
        let item = daemon.queue("ci");
        let claimed = daemon.store().claim_items_for_batch(std::slice::from_ref(&item), "batch-1").expect("claim");

        // Execute
        let refused =
            daemon.serve(async |service| rpc_dismiss_mail(&service, "herald", &item).await.expect_err("in use")).await;

        // Assert
        assert_eq!(claimed, 1);
        assert!(refused.to_string().contains("This message is no longer waiting."), "{refused}");
        assert_eq!(recorded(&daemon), []);
    }

    #[tokio::test]
    async fn the_activity_lists_each_archon_without_the_aeon_and_its_newest_mail_first() {
        // Setup
        let daemon = Daemon::new(NEVER);
        let (first, second) = (daemon.queue("first"), daemon.queue("second"));

        // Execute
        let (archons, _) = daemon.serve(async |service| rpc_archon_activity(&service).await.expect("activity")).await;

        // Assert
        let [herald] = &archons[..] else { panic!("{archons:?}") };
        assert_eq!(herald.name, "herald");
        assert_eq!(herald.next_wake_at, Some(500));
        assert_eq!(herald.mail.iter().map(|item| &item.id).collect::<Vec<_>>(), [&second, &first]);
    }

    #[tokio::test]
    async fn an_archon_cannot_read_activity_or_act_as_the_operator() {
        // Setup
        let daemon = Daemon::new(NEVER);
        let item = daemon.queue("ci");
        let one_each = SwarmCapability::ALL.map(|capability| SwarmGrants::from_capabilities([capability]));
        let grants = one_each.into_iter().chain([SwarmGrants::empty(), SwarmGrants::aeon()]);

        for grants in grants {
            // Execute
            let identity = AgentSwarmIdentity::archon("herald".to_owned(), grants.clone());
            let refusals = daemon
                .serve_as(Some(identity), async |service| {
                    [
                        rpc_archon_activity(&service).await.map(drop),
                        rpc_wake_archon(&service, "herald").await.map(drop),
                        rpc_message_archon(&service, "herald", "Hello").await.map(drop),
                        rpc_dismiss_mail(&service, "herald", &item).await.map(drop),
                        rpc_undo_archon_change(&service, 1).await,
                    ]
                })
                .await;

            // Assert
            for refused in refusals {
                let refusal = refused.expect_err("refused").to_string();
                assert!(refusal.contains("cannot act as the operator"), "{grants:?}: {refusal}");
            }
        }
        assert_eq!(daemon.mail().len(), 1);
    }
}
