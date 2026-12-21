//! Wakes an agent when someone answers a board thread it started. `swarm` subscribes to `divining` for replies
//! and verdicts and delivers each one to the asking terminal with `hc send`, so `divining` never touches Herdr. An
//! agent's own socket grants no `BoardReader`, so the message carries the whole reply or verdict.
//!
//! Each terminal has its own queue. Herdr holds a send while the terminal has an unsent draft, for up to a minute,
//! so one shared queue let one person typing in one pane hold up every agent's wake-ups.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egregore_divining_domain::ThreadEvent;
use egregore_divining_server::StoreHandle;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_swarm_server::{SendHook, TerminalLister};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::agent_sockets::live_agents;
use crate::board_events::{Said, concerned, reason};
use crate::board_follow::{follow_thread_events, list_terminals};

/// The `subscription_checkpoints` consumer whose watermark records the last thread event handled.
const CONSUMER: &str = "swarm";

/// How long the relay waits, once stopped, for wake-ups already queued before it drops them.
const DRAIN_FOR: Duration = Duration::from_secs(2);

/// Delivers board replies and verdicts to the agents waiting on them.
pub(crate) struct BoardRelay {
    store: StoreHandle,
    list_terminals: TerminalLister,
    courier: Arc<Courier>,
    /// One queue per terminal, each emptied in order by its own task.
    queues: Mutex<BTreeMap<String, Queue>>,
}

/// Sends wake-ups and logs how each went.
struct Courier {
    send: SendHook,
    log: Arc<dyn DaemonLog + Send + Sync>,
}

/// The wake-ups waiting for one terminal and the task delivering them.
struct Queue {
    waiting: mpsc::UnboundedSender<(String, WakeUp)>,
    task: JoinHandle<()>,
}

/// One message bound for an agent's terminal.
struct WakeUp {
    /// The agent's board name.
    agent: String,
    /// The terminal `hc send` addresses.
    terminal: String,
    about: String,
    text: String,
}

impl BoardRelay {
    pub(crate) fn new(
        store: StoreHandle,
        list_terminals: TerminalLister,
        send: SendHook,
        log: Arc<dyn DaemonLog + Send + Sync>,
    ) -> Self {
        Self { store, list_terminals, courier: Arc::new(Courier { send, log }), queues: Mutex::default() }
    }

    /// Relays events from the last checkpoint on, then live ones, until `stop` fires.
    pub(crate) async fn run(self, mut stop: oneshot::Receiver<()>) {
        let deliver = async |event: &ThreadEvent| {
            self.deliver(event).await;
            Ok(())
        };
        if let Err(err) = follow_thread_events(&self.store, CONSUMER, &mut stop, deliver).await {
            self.report("relay board replies to agents", &err);
        }
        self.drain().await;
    }

    /// Queues `event` for every agent it concerns. A failed send is logged, not retried, so a gone terminal does not
    /// stall later events.
    async fn deliver(&self, event: &ThreadEvent) {
        match self.wake_ups(event).await {
            Ok(wake_ups) => {
                for wake_up in wake_ups {
                    self.queue(event.thread_id.to_string(), wake_up);
                }
            }
            Err(err) => self.report("read a board event for agents", &err),
        }
    }

    /// Hands `wake_up` to its terminal's queue, starting the queue's task for a terminal not seen before.
    fn queue(&self, thread: String, wake_up: WakeUp) {
        let Ok(mut queues) = self.queues.lock() else {
            return self.report("queue a board wake-up", &Error::Config("the relay's queues are poisoned".to_owned()));
        };
        let terminal = wake_up.terminal.clone();
        let queue = queues.entry(terminal).or_insert_with(|| self.start_queue());
        if let Err(mpsc::error::SendError((_, wake_up))) = queue.waiting.send((thread, wake_up)) {
            let error = Error::Config(format!("the queue for {} has stopped", wake_up.terminal));
            self.report("queue a board wake-up", &error);
        }
    }

    fn start_queue(&self) -> Queue {
        let (waiting, mut received) = mpsc::unbounded_channel::<(String, WakeUp)>();
        let courier = Arc::clone(&self.courier);
        let task = tokio::spawn(async move {
            while let Some((thread, wake_up)) = received.recv().await {
                courier.send(&thread, wake_up).await;
            }
        });
        Queue { waiting, task }
    }

    /// Closes every queue and waits up to `DRAIN_FOR` for what they hold, then drops the rest.
    async fn drain(&self) {
        let queues = match self.queues.lock() {
            Ok(mut queues) => std::mem::take(&mut *queues),
            Err(_) => return,
        };
        let deadline = tokio::time::Instant::now() + DRAIN_FOR;
        for (_, Queue { waiting, mut task }) in queues {
            drop(waiting);
            if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
                task.abort();
            }
        }
    }

    async fn live_agents(&self) -> Result<BTreeMap<String, String>> {
        Ok(live_agents(&list_terminals(&self.list_terminals).await?))
    }

    fn report(&self, call: &str, error: &Error) {
        self.courier.report(call, error);
    }
}

impl Courier {
    async fn send(&self, thread: &str, wake_up: WakeUp) {
        let send = Arc::clone(&self.send);
        let (terminal, text) = (wake_up.terminal, wake_up.text);
        let sent = tokio::task::spawn_blocking(move || send(&terminal, &text))
            .await
            .unwrap_or_else(|err| Err(Error::Config(err.to_string())));
        let (agent, about) = (wake_up.agent.as_str(), wake_up.about.as_str());
        let recorded = match &sent {
            Ok(()) => self.log.record(&DaemonEvent::BoardEventRelayed { agent, thread, about }),
            Err(error) => self.log.record(&DaemonEvent::BoardEventUndelivered { agent, thread, about, error }),
        };
        // A log that cannot record has nowhere left to report to.
        drop(recorded);
    }

    fn report(&self, call: &str, error: &Error) {
        // A log that cannot record has nowhere left to report to.
        drop(self.log.record(&DaemonEvent::CallFailed { repo: None, call, error }));
    }
}

impl BoardRelay {
    /// Returns a message for each live agent `event` concerns: the agent that started the thread and every agent the
    /// event mentions as `@name`, except the one who wrote it.
    async fn wake_ups(&self, event: &ThreadEvent) -> Result<Vec<WakeUp>> {
        let Some(thread) = self.store.get_thread_summary(event.thread_id.clone()).await? else {
            return Ok(Vec::new());
        };
        let said = Said::of(&event.body);
        let concerned = concerned(&said, &thread);
        if concerned.is_empty() {
            return Ok(Vec::new());
        }
        let live = self.live_agents().await?;
        Ok(concerned
            .into_iter()
            .filter_map(|agent| {
                let terminal = live.get(&agent)?.clone();
                let text = said.text(&thread, reason(&agent, &thread));
                Some(WakeUp { about: said.about(), text, agent, terminal })
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use egregore_contracts::{AEON_ROLE_LABEL, AEON_ROLE_VALUE, HARNESS_LABEL, TerminalActivity, TerminalInfo};
    use egregore_divining_domain::{
        AttachmentPayload, AuthorRole, BoardId, Cursor, NewAttachment, NewReply, NewThread, NewVerdict, RequestedFile,
        Seq, ThreadDetail, Urgency, VerdictKind,
    };
    use egregore_divining_server::StoreHandle;
    use egregore_divining_store::DiviningStore;
    use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
    use egregore_factory_rules::error::{Error, Result};
    use egregore_swarm_server::{SendHook, TerminalLister};
    use tokio::sync::oneshot;
    use tokio::task::LocalSet;

    use super::{BoardRelay, CONSUMER};

    type Sent = Arc<Mutex<Vec<(String, String)>>>;

    #[derive(Default)]
    struct RecordingLog {
        lines: Mutex<Vec<String>>,
    }

    impl DaemonLog for RecordingLog {
        fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
            let mut lines = self.lines.lock().map_err(|err| Error::Config(err.to_string()))?;
            lines.push(event.describe(&|secs| secs.to_string()));
            Ok(())
        }

        fn local_time(&self, epoch_secs: u64) -> String {
            epoch_secs.to_string()
        }

        fn path(&self) -> Option<&Path> {
            None
        }
    }

    fn live_agent(name: &str) -> TerminalInfo {
        TerminalInfo {
            address: "t9".to_owned(),
            name: Some(name.to_owned()),
            cwd: PathBuf::from("/wt"),
            status_state: "idle".to_owned(),
            labels: BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]),
            activity: TerminalActivity::default(),
        }
    }

    async fn post(store: &StoreHandle, author: &str, title: &str) -> ThreadDetail {
        store
            .post_thread(NewThread {
                tags: Vec::new(),
                id: None,
                board_id: BoardId::parse("general").expect("board id"),
                author_id: author.to_owned(),
                author_role: AuthorRole::Servitor,
                title: title.to_owned(),
                body: "Context".to_owned(),
                urgency: Urgency::Normal,
                parent_ref: None,
                attachments: vec![NewAttachment {
                    id: None,
                    payload: AttachmentPayload::FileRequest {
                        files: vec![RequestedFile {
                            path: "Cargo.toml".to_owned(),
                            reason: "bump".to_owned(),
                            change: None,
                        }],
                    },
                }],
                created_at: 100,
            })
            .await
            .expect("post thread")
    }

    async fn reply(store: &StoreHandle, thread: &ThreadDetail, author: &str, body: &str) -> Seq {
        let new_reply = NewReply {
            id: None,
            thread_id: thread.summary.id.clone(),
            parent_message_id: None,
            author_id: author.to_owned(),
            author_role: AuthorRole::Operator,
            body: body.to_owned(),
            created_at: 200,
        };
        store.add_reply(new_reply).await.expect("reply").1
    }

    /// Runs a relay over `store` until it has handled every event up to `last`, and returns what it sent and logged.
    async fn relay_until(
        store: &StoreHandle,
        send: SendHook,
        sent: &Sent,
        last: Seq,
    ) -> (Vec<(String, String)>, Vec<String>) {
        relay_with(store, vec![live_agent("ldthmrgp")], send, sent, last).await
    }

    /// Runs a relay as `relay_until` does, with `terminals` live.
    async fn relay_with(
        store: &StoreHandle,
        terminals: Vec<TerminalInfo>,
        send: SendHook,
        sent: &Sent,
        last: Seq,
    ) -> (Vec<(String, String)>, Vec<String>) {
        let log = Arc::new(RecordingLog::default());
        let shared_log: Arc<dyn DaemonLog + Send + Sync> = Arc::<RecordingLog>::clone(&log);
        let relay = BoardRelay::new(store.clone(), Arc::new(move || Ok(terminals.clone())), send, shared_log);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::task::spawn_local(relay.run(stopped));
        for _ in 0..200 {
            if store.subscription_checkpoint(CONSUMER.to_owned()).await.expect("checkpoint") == Cursor::after(last) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.send(()).expect("relay still running");
        task.await.expect("relay task");
        let lines = log.lines.lock().expect("log lock").clone();
        (sent.lock().expect("sent lock").clone(), lines)
    }

    fn recording_send(sent: &Sent) -> SendHook {
        let sent = Arc::clone(sent);
        Arc::new(move |agent, text| {
            sent.lock().expect("sent lock").push((agent.to_owned(), text.to_owned()));
            Ok(())
        })
    }

    #[tokio::test]
    async fn an_agent_hears_new_answers_on_its_own_threads_and_nothing_else() {
        // Setup
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let sent: Sent = Arc::default();
        let local = LocalSet::new();

        // Execute
        let (thread, sent, lines) = local
            .run_until(async {
                let asked = post(&store, "ldthmrgp", "Bump ureq?").await;
                let other = post(&store, "cli", "Rename the crate?").await;
                let heard_before = reply(&store, &asked, "operator", "Old news").await;
                store.ack_verdicts(CONSUMER.to_owned(), heard_before, 0).await.expect("ack");
                reply(&store, &asked, "operator", "Yes, bump it").await;
                reply(&store, &asked, "ldthmrgp", "On it").await;
                reply(&store, &other, "operator", "No").await;
                let approval = NewVerdict {
                    attachment_id: asked.attachments[0].id.clone(),
                    actor_id: "operator".to_owned(),
                    actor_role: AuthorRole::Operator,
                    verdict: VerdictKind::Approve,
                    choice: None,
                    note: "Go ahead".to_owned(),
                    message_id: None,
                    resolved_at: 300,
                };
                store.submit_verdict(approval).await.expect("verdict");
                let last = store.events_since(Cursor::START, 0).await.expect("events").last().expect("an event").seq;
                let (sent, lines) = relay_until(&store, recording_send(&sent), &sent, last).await;
                (asked.summary.id, sent, lines)
            })
            .await;

        // Assert
        let to_agent = |text: &str| {
            (
                "ldthmrgp".to_owned(),
                format!(
                    "{text}\n\nAnswer with `egregore board reply {thread} <text>`. New to the board? Run `egregore board --help`."
                ),
            )
        };
        assert_eq!(
            sent,
            [
                to_agent(&format!("operator replied on thread {thread}:\n\nYes, bump it")),
                to_agent(&format!("operator answered thread {thread} with approve.\n\nGo ahead")),
            ]
        );
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines.iter().all(|line| line.starts_with("Told agent ldthmrgp")), "{lines:?}");
    }

    #[tokio::test]
    async fn a_mention_in_a_post_or_reply_wakes_the_agents_it_names_and_the_author_hears_once() {
        // Setup
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let sent: Sent = Arc::default();
        let mut aeon = live_agent("aeon");
        aeon.labels = BTreeMap::from([(AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned())]);
        let terminals = vec![live_agent("ldthmrgp"), live_agent("qrstvwxz"), aeon];
        let local = LocalSet::new();

        // Execute
        let sent = local
            .run_until(async {
                post(&store, "xarillian", "@qrstvwxz, is CI green?").await;
                let asked = post(&store, "ldthmrgp", "Bump ureq?").await;
                reply(&store, &asked, "xarillian", "@aeon and @qrstvwxz, take a look").await;
                let last = reply(&store, &asked, "qrstvwxz", "@ldthmrgp done, and @nobody").await;
                relay_with(&store, terminals, recording_send(&sent), &sent, last).await.0
            })
            .await;

        // Assert
        // Each agent hears its own wake-ups in order; agents no longer wait on each other.
        let heard_by = |agent: &str| -> Vec<bool> {
            sent.iter()
                .filter(|(terminal, _)| terminal == agent)
                .map(|(_, text)| text.contains("mentioned you"))
                .collect()
        };
        assert_eq!(
            (heard_by("qrstvwxz"), heard_by("aeon"), heard_by("ldthmrgp")),
            (vec![true, true], vec![true], vec![false, false])
        );
        let first = sent.iter().find(|(terminal, _)| terminal == "qrstvwxz").map(|(_, text)| text.as_str());
        assert!(first.is_some_and(|text| text.starts_with("xarillian posted thread")), "{first:?}");
    }

    #[tokio::test]
    async fn a_held_terminal_does_not_hold_up_another_agents_wake_up() {
        // Setup
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let sent: Sent = Arc::default();
        let record = recording_send(&sent);
        // Stand in for Herdr holding a send while someone has a draft in ldthmrgp's pane.
        let send: SendHook = Arc::new(move |terminal, text| {
            if terminal == "ldthmrgp" {
                std::thread::sleep(Duration::from_millis(500));
            }
            record(terminal, text)
        });
        let local = LocalSet::new();

        // Execute
        let sent = local
            .run_until(async {
                let asked = post(&store, "ldthmrgp", "Bump ureq?").await;
                let last = reply(&store, &asked, "xarillian", "@qrstvwxz, take a look").await;
                relay_with(&store, vec![live_agent("ldthmrgp"), live_agent("qrstvwxz")], send, &sent, last).await.0
            })
            .await;

        // Assert
        let order: Vec<&str> = sent.iter().map(|(terminal, _)| terminal.as_str()).collect();
        assert_eq!(order, ["qrstvwxz", "ldthmrgp"]);
    }

    #[tokio::test]
    async fn a_terminal_list_that_fails_is_logged() {
        // Setup
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let sent: Sent = Arc::default();
        let log = Arc::new(RecordingLog::default());
        let shared_log: Arc<dyn DaemonLog + Send + Sync> = Arc::<RecordingLog>::clone(&log);
        let failing: TerminalLister = Arc::new(|| Err(Error::Config("hc is gone".to_owned())));
        let local = LocalSet::new();

        // Execute
        local
            .run_until(async {
                let asked = post(&store, "ldthmrgp", "Bump ureq?").await;
                let last = reply(&store, &asked, "operator", "Yes").await;
                let relay = BoardRelay::new(store.clone(), failing, recording_send(&sent), shared_log);
                let (stop, stopped) = oneshot::channel();
                let task = tokio::task::spawn_local(relay.run(stopped));
                for _ in 0..200 {
                    if store.subscription_checkpoint(CONSUMER.to_owned()).await.expect("checkpoint")
                        == Cursor::after(last)
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                stop.send(()).expect("relay still running");
                task.await.expect("relay task");
            })
            .await;

        // Assert
        let lines = log.lines.lock().expect("log lock").clone();
        assert!(sent.lock().expect("sent lock").is_empty());
        assert!(lines.iter().any(|line| line.contains("hc is gone")), "{lines:?}");
    }

    #[tokio::test]
    async fn a_gone_terminal_is_logged_and_the_relay_moves_on() {
        // Setup
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let sent: Sent = Arc::default();
        let gone: SendHook = Arc::new(|agent, _text| Err(Error::TerminalGone(agent.to_owned())));
        let local = LocalSet::new();

        // Execute
        let (_, lines) = local
            .run_until(async {
                let asked = post(&store, "ldthmrgp", "Bump ureq?").await;
                let last = reply(&store, &asked, "operator", "Yes").await;
                relay_until(&store, gone, &sent, last).await
            })
            .await;

        // Assert
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("Could not tell agent ldthmrgp about a reply from operator"), "{}", lines[0]);
    }
}
