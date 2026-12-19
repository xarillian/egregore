//! Wakes an agent when someone answers a board thread it started. `swarm` subscribes to `divining` for replies
//! and verdicts and delivers each one to the asking terminal with `hc send`, so `divining` never touches Herdr. An
//! agent's own socket grants no `BoardReader`, so the message carries the whole reply or verdict.

use std::collections::BTreeMap;
use std::sync::Arc;

use egregore_contracts::AEON_TERMINAL_NAME;
use egregore_divining_domain::{AttachmentKind, ThreadEvent, ThreadEventBody, VerdictKind};
use egregore_divining_server::{
    StoreHandle, ThreadScope, rpc_ack_events, rpc_subscribe_since, thread_subscription_client,
};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_swarm_server::{RestartHook, SendHook, TerminalLister};
use tokio::sync::{mpsc, oneshot};

use crate::agent_sockets::live_agents;
use crate::board_events::{Said, concerned, reason};

/// The `subscription_checkpoints` consumer whose watermark records the last thread event handled.
const CONSUMER: &str = "swarm";

/// Delivers board replies and verdicts to the agents waiting on them.
pub(crate) struct BoardRelay {
    store: StoreHandle,
    list_terminals: TerminalLister,
    send: SendHook,
    restart: Option<RestartHook>,
    log: Arc<dyn DaemonLog + Send + Sync>,
}

/// How a message reaches its agent.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    /// Typed into the agent's running session.
    Message,
    /// Opens a restarted session, whose new sandbox makes the files the operator just approved writable.
    Restart,
}

/// What a restarted agent reads first, after the verdict.
const RESTARTED: &str = "Your session restarted with the approved files writable.";
/// What an agent reads when the daemon approved its files but could not restart it.
const NOT_RESTARTED: &str = "The daemon could not restart your session, so the approved files stay read-only for now.";

/// One message bound for an agent's terminal.
struct WakeUp {
    /// The agent's board name.
    agent: String,
    /// The terminal `hc send` addresses.
    terminal: String,
    about: String,
    text: String,
    delivery: Delivery,
}

impl BoardRelay {
    pub(crate) fn new(
        store: StoreHandle,
        list_terminals: TerminalLister,
        send: SendHook,
        log: Arc<dyn DaemonLog + Send + Sync>,
    ) -> Self {
        Self { store, list_terminals, send, restart: None, log }
    }

    /// Restarts an agent through `restart` when the operator approves files it asked for.
    pub(crate) fn with_restart(mut self, restart: RestartHook) -> Self {
        self.restart = Some(restart);
        self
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
                    self.wake(&event.thread_id.to_string(), wake_up).await;
                }
            }
            Err(err) => self.report("read a board event for agents", &err),
        }
    }

    /// Restarts the agent when `wake_up` asks for it and the relay can, and otherwise types the message into its session.
    async fn wake(&self, thread: &str, mut wake_up: WakeUp) {
        if let (Delivery::Restart, Some(restart)) = (wake_up.delivery, &self.restart) {
            let text = format!("{}\n\n{RESTARTED}", wake_up.text);
            match blocking(Arc::clone(restart), wake_up.agent.clone(), text).await {
                Ok(()) => {
                    let about = format!("{}, restarting it with the approved files writable", wake_up.about);
                    let event = DaemonEvent::BoardEventRelayed { agent: &wake_up.agent, thread, about: &about };
                    // A log that cannot record has nowhere left to report to.
                    drop(self.log.record(&event));
                    return;
                }
                Err(err) => {
                    self.report("restart an agent with the files the operator approved", &err);
                    wake_up.text = format!("{}\n\n{NOT_RESTARTED}", wake_up.text);
                }
            }
        }
        self.send(thread, wake_up).await;
    }

    async fn send(&self, thread: &str, wake_up: WakeUp) {
        let sent = blocking(Arc::clone(&self.send), wake_up.terminal, wake_up.text).await;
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
        let concerned = concerned(&said, &thread);
        if concerned.is_empty() {
            return Ok(Vec::new());
        }
        let live = self.live_agents().await?;
        let to_author = self.author_delivery(event).await?;
        Ok(concerned
            .into_iter()
            .filter_map(|agent| {
                let terminal = live.get(&agent)?.clone();
                let text = said.text(&thread, reason(&agent, &thread));
                let restarts = agent == thread.author_id && agent != AEON_TERMINAL_NAME;
                let delivery = if restarts { to_author } else { Delivery::Message };
                Some(WakeUp { about: said.about(), text, agent, terminal, delivery })
            })
            .collect())
    }

    /// Returns how the thread's author hears of `event`: by restarting, when it approves a `file_request`, since only a
    /// new sandbox can make the files writable.
    async fn author_delivery(&self, event: &ThreadEvent) -> Result<Delivery> {
        let ThreadEventBody::AttachmentResolved(verdict) = &event.body else {
            return Ok(Delivery::Message);
        };
        if verdict.verdict != VerdictKind::Approve || self.restart.is_none() {
            return Ok(Delivery::Message);
        }
        let thread = self.store.get_thread(event.thread_id.clone()).await?;
        let approves_files = thread.is_some_and(|thread| {
            thread.attachments.iter().any(|attachment| {
                attachment.id == verdict.attachment_id && attachment.kind == AttachmentKind::FileRequest
            })
        });
        Ok(if approves_files { Delivery::Restart } else { Delivery::Message })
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

/// Calls `hook` with `agent` and `text` on the blocking pool, since it runs `hc`.
async fn blocking(hook: SendHook, agent: String, text: String) -> Result<()> {
    tokio::task::spawn_blocking(move || hook(&agent, &text))
        .await
        .unwrap_or_else(|err| Err(Error::Config(err.to_string())))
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
    use egregore_swarm_server::{RestartHook, SendHook};
    use tokio::sync::oneshot;
    use tokio::task::LocalSet;

    use super::{BoardRelay, CONSUMER, NOT_RESTARTED, RESTARTED};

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
        relay_with(store, vec![live_agent("ldthmrgp")], (send, None), sent, last).await
    }

    /// Runs a relay as `relay_until` does, with `terminals` live, sending and restarting through `hooks`.
    async fn relay_with(
        store: &StoreHandle,
        terminals: Vec<TerminalInfo>,
        (send, restart): (SendHook, Option<RestartHook>),
        sent: &Sent,
        last: Seq,
    ) -> (Vec<(String, String)>, Vec<String>) {
        let log = Arc::new(RecordingLog::default());
        let shared_log: Arc<dyn DaemonLog + Send + Sync> = Arc::<RecordingLog>::clone(&log);
        let relay = BoardRelay::new(store.clone(), Arc::new(move || Ok(terminals.clone())), send, shared_log);
        let relay = match restart {
            Some(restart) => relay.with_restart(restart),
            None => relay,
        };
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
                relay_with(&store, terminals, (recording_send(&sent), None), &sent, last).await.0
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

    /// Posts a file request from `ldthmrgp`, answers it, approves it, and relays everything with `restart`.
    async fn approve_files(store: &StoreHandle, restart: RestartHook, sent: &Sent) -> Vec<String> {
        let asked = post(store, "ldthmrgp", "May I bump Cargo.toml?").await;
        reply(store, &asked, "xarillian", "Looking").await;
        let approval = NewVerdict {
            attachment_id: asked.attachments[0].id.clone(),
            actor_id: "xarillian".to_owned(),
            actor_role: AuthorRole::Operator,
            verdict: VerdictKind::Approve,
            choice: None,
            note: "Go ahead".to_owned(),
            message_id: None,
            resolved_at: 300,
        };
        store.submit_verdict(approval).await.expect("verdict");
        let last = store.events_since(Cursor::START, 0).await.expect("events").last().expect("an event").seq;
        let terminals = vec![live_agent("ldthmrgp")];
        relay_with(store, terminals, (recording_send(sent), Some(restart)), sent, last).await.1
    }

    #[tokio::test]
    async fn approving_a_file_request_restarts_its_author_with_the_files_writable() {
        // Setup
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let (sent, restarted): (Sent, Sent) = (Arc::default(), Arc::default());
        let restart = recording_send(&restarted);
        let local = LocalSet::new();

        // Execute
        local.run_until(approve_files(&store, restart, &sent)).await;

        // Assert
        let sent = sent.lock().expect("sent lock").clone();
        let restarted = restarted.lock().expect("restarted lock").clone();
        assert_eq!(sent.len(), 1, "only the reply is typed into the session: {sent:?}");
        assert_eq!(restarted.len(), 1, "{restarted:?}");
        assert_eq!(restarted[0].0, "ldthmrgp");
        assert!(restarted[0].1.contains("with approve.\n\nGo ahead"), "{}", restarted[0].1);
        assert!(restarted[0].1.ends_with(RESTARTED), "{}", restarted[0].1);
    }

    #[tokio::test]
    async fn an_agent_the_daemon_cannot_restart_hears_that_its_files_stay_read_only() {
        // Setup
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let sent: Sent = Arc::default();
        let unknown: RestartHook = Arc::new(|agent, _text| Err(Error::Config(format!("{agent} was not launched"))));
        let local = LocalSet::new();

        // Execute
        let lines = local.run_until(approve_files(&store, unknown, &sent)).await;

        // Assert
        let sent = sent.lock().expect("sent lock").clone();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[1].1.ends_with(NOT_RESTARTED), "{}", sent[1].1);
        assert!(lines.iter().any(|line| line.contains("ldthmrgp was not launched")), "{lines:?}");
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
