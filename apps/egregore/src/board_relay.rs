//! Wakes an agent when someone answers a board thread it started. `swarm` subscribes to `divining` for replies
//! and verdicts and delivers each one to the asking terminal with `hc send`, so `divining` never touches Herdr. An
//! agent's own socket grants no `BoardReader`, so the message carries the whole reply or verdict.

use std::collections::BTreeMap;
use std::sync::Arc;

use egregore_divining_domain::{AttachmentVerdict, Message, ThreadEvent, ThreadEventBody, ThreadSummary, mentions};
use egregore_divining_server::{
    StoreHandle, ThreadScope, rpc_ack_events, rpc_subscribe_since, thread_subscription_client,
};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_swarm_server::{SendHook, TerminalLister};
use tokio::sync::{mpsc, oneshot};

use crate::agent_sockets::live_agents;

/// The `subscription_checkpoints` consumer whose watermark records the last thread event handled.
const CONSUMER: &str = "swarm";

/// Delivers board replies and verdicts to the agents waiting on them.
pub(crate) struct BoardRelay {
    store: StoreHandle,
    list_terminals: TerminalLister,
    send: SendHook,
    log: Arc<dyn DaemonLog + Send + Sync>,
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

/// Why an agent hears about an event.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reason {
    OwnThread,
    Mentioned,
}

/// What an event says, and who said it.
enum Said<'a> {
    Thread(&'a ThreadSummary),
    Reply(&'a Message),
    Verdict(&'a AttachmentVerdict),
}

impl BoardRelay {
    pub(crate) fn new(
        store: StoreHandle,
        list_terminals: TerminalLister,
        send: SendHook,
        log: Arc<dyn DaemonLog + Send + Sync>,
    ) -> Self {
        Self { store, list_terminals, send, log }
    }

    /// Relays events from the last checkpoint on, then live ones, until `stop` fires.
    pub(crate) async fn run(self, stop: oneshot::Receiver<()>) {
        if let Err(err) = self.relay(stop).await {
            self.report("relay board replies to agents", &err);
        }
    }

    async fn relay(&self, mut stop: oneshot::Receiver<()>) -> Result<()> {
        let subscription = thread_subscription_client(self.store.clone(), ThreadScope::All);
        let cursor = self.store.subscription_checkpoint(CONSUMER.to_owned()).await?;
        let (events, mut received) = mpsc::unbounded_channel();
        rpc_subscribe_since(&subscription, cursor, events).await?;
        loop {
            tokio::select! {
                _ = &mut stop => return Ok(()),
                event = received.recv() => {
                    let Some(event) = event else { return Ok(()) };
                    self.deliver(&event).await;
                    rpc_ack_events(&subscription, CONSUMER, event.seq).await?;
                }
            }
        }
    }

    /// Sends `event` to every agent it concerns and logs each outcome. A failed send is logged, not retried, so a gone
    /// terminal does not stall every later event.
    async fn deliver(&self, event: &ThreadEvent) {
        match self.wake_ups(event).await {
            Ok(wake_ups) => {
                for wake_up in wake_ups {
                    self.send(&event.thread_id.to_string(), wake_up).await;
                }
            }
            Err(err) => self.report("read a board event for agents", &err),
        }
    }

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

    /// Returns a message for each live agent `event` concerns: the agent that started the thread and every agent the
    /// event mentions as `@name`, except the one who wrote it.
    async fn wake_ups(&self, event: &ThreadEvent) -> Result<Vec<WakeUp>> {
        let Some(thread) = self.store.get_thread_summary(event.thread_id.clone()).await? else {
            return Ok(Vec::new());
        };
        let said = Said::of(&event.body);
        let mut concerned = mentions(&said.words());
        concerned.insert(thread.author_id.clone());
        concerned.remove(said.actor());
        if concerned.is_empty() {
            return Ok(Vec::new());
        }
        let live = self.live_agents().await?;
        Ok(concerned
            .into_iter()
            .filter_map(|agent| {
                let terminal = live.get(&agent)?.clone();
                let reason = if agent == thread.author_id { Reason::OwnThread } else { Reason::Mentioned };
                Some(WakeUp { about: said.about(), text: said.text(&thread, reason), agent, terminal })
            })
            .collect())
    }

    async fn live_agents(&self) -> Result<BTreeMap<String, String>> {
        let list = Arc::clone(&self.list_terminals);
        let terminals =
            tokio::task::spawn_blocking(move || list()).await.map_err(|err| Error::Config(err.to_string()))??;
        Ok(live_agents(&terminals))
    }

    fn report(&self, call: &str, error: &Error) {
        // A log that cannot record has nowhere left to report to.
        drop(self.log.record(&DaemonEvent::CallFailed { repo: None, call, error }));
    }
}

impl<'a> Said<'a> {
    const fn of(body: &'a ThreadEventBody) -> Self {
        match body {
            ThreadEventBody::ThreadPosted(thread) => Self::Thread(thread),
            ThreadEventBody::ReplyPosted(reply) => Self::Reply(reply),
            ThreadEventBody::AttachmentResolved(verdict) => Self::Verdict(verdict),
        }
    }

    fn actor(&self) -> &str {
        match self {
            Self::Thread(thread) => &thread.author_id,
            Self::Reply(reply) => &reply.author_id,
            Self::Verdict(verdict) => &verdict.actor_id,
        }
    }

    fn words(&self) -> String {
        match self {
            Self::Thread(thread) => format!("{}\n{}", thread.title, thread.body),
            Self::Reply(reply) => reply.body.clone(),
            Self::Verdict(verdict) => verdict.note.clone(),
        }
    }

    fn about(&self) -> String {
        match self {
            Self::Thread(thread) => format!("a new thread from {}", thread.author_id),
            Self::Reply(reply) => format!("a reply from {}", reply.author_id),
            Self::Verdict(verdict) => format!("a {} verdict from {}", verdict.verdict.as_str(), verdict.actor_id),
        }
    }

    fn text(&self, thread: &ThreadSummary, reason: Reason) -> String {
        let place = match reason {
            Reason::OwnThread => format!("your board thread {} \"{}\"", thread.id, thread.title),
            Reason::Mentioned => format!("board thread {} \"{}\"", thread.id, thread.title),
        };
        let mentioned = if reason == Reason::Mentioned { " and mentioned you" } else { "" };
        match self {
            Self::Thread(thread) => format!("{} posted {place}{mentioned}:\n\n{}", thread.author_id, thread.body),
            Self::Reply(reply) => format!("{} replied on {place}{mentioned}:\n\n{}", reply.author_id, reply.body),
            Self::Verdict(verdict) => {
                let choice =
                    verdict.choice.as_ref().map_or_else(String::new, |choice| format!(", choosing \"{choice}\""));
                let note = if verdict.note.is_empty() { String::new() } else { format!("\n\n{}", verdict.note) };
                format!(
                    "{} answered {place} with {}{choice}{mentioned}.{note}",
                    verdict.actor_id,
                    verdict.verdict.as_str()
                )
            }
        }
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
    use egregore_swarm_server::SendHook;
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
                        files: vec![RequestedFile { path: "Cargo.toml".to_owned(), reason: "bump".to_owned() }],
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
        let to_agent = |text: &str| ("ldthmrgp".to_owned(), text.to_owned());
        assert_eq!(
            sent,
            [
                to_agent(&format!("operator replied on your board thread {thread} \"Bump ureq?\":\n\nYes, bump it")),
                to_agent(&format!(
                    "operator answered your board thread {thread} \"Bump ureq?\" with approve.\n\nGo ahead"
                )),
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
        let heard: Vec<(&str, bool)> =
            sent.iter().map(|(terminal, text)| (terminal.as_str(), text.contains("mentioned you"))).collect();
        assert_eq!(
            heard,
            [("qrstvwxz", true), ("aeon", true), ("ldthmrgp", false), ("qrstvwxz", true), ("ldthmrgp", false)]
        );
        assert!(sent[0].1.starts_with("xarillian posted board thread"), "{}", sent[0].1);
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
