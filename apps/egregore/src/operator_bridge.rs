//! Carries board threads to the operator outside the interface. A thread that waits on the operator, and any post,
//! reply, or verdict on the operator's threads or naming `@<operator>`, goes out as a Discord direct message and a
//! Herdr focus on the aeon terminal. The operator's Discord replies come back as replies or verdicts.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use egregore_contracts::ids::{Cursor, Seq, ThreadId};
use egregore_contracts::operator_name;
use egregore_divining_bridge::{
    DiscordBridge, HerdrBridge, HerdrFocusAction, ParsedBridgeReply, TrackedLink, match_inbound_message,
    parse_reply_for_attachment,
};
use egregore_divining_domain::{
    AuthorRole, ExternalLink, NewReply, NewVerdict, ThreadEvent, ThreadFilter, ThreadSummary,
};
use egregore_divining_server::StoreHandle;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::notify::{HerdrNotifyAction, NotifyConfig};
use tokio::sync::oneshot;

use crate::board_events::{Said, concerned, reason};
use crate::interface::FaceLog;
use crate::wiring::now_epoch_secs;

/// How often the bridge announces new threads and reads Discord replies.
const BRIDGE_EVERY: Duration = Duration::from_secs(60);
/// The `external_links` and `bridge_cursors` key of Discord direct messages.
const DISCORD: &str = "discord";
/// The `bridge_cursors` key holding the creation time the last announcement reached.
const ANNOUNCED: (&str, &str) = ("operator", "announced");
/// The `bridge_cursors` key holding the seq of the last thread event the operator was told about.
const HEARD: (&str, &str) = ("operator", "heard");

/// The channels that reach the operator, as `[notify]` configures them.
pub(crate) struct OperatorBridge {
    discord: Option<DiscordBridge>,
    herdr: Option<HerdrBridge>,
}

impl OperatorBridge {
    /// Builds the channels `notify` turns on. Discord also needs `bot_token`, the `DISCORD_BOT_TOKEN` secret.
    pub(crate) fn from_config(notify: Option<&NotifyConfig>, bot_token: Option<String>) -> Self {
        let discord = notify
            .and_then(|notify| notify.discord.as_ref())
            .zip(bot_token)
            .map(|(discord, token)| DiscordBridge::new(token, discord.user_id.clone()));
        let herdr = notify.and_then(|notify| notify.herdr.as_ref()).map(|herdr| {
            HerdrBridge::new(match herdr.action {
                HerdrNotifyAction::Focus => HerdrFocusAction::Focus,
                HerdrNotifyAction::Peek => HerdrFocusAction::Peek,
            })
        });
        Self { discord, herdr }
    }

    const fn is_off(&self) -> bool {
        self.discord.is_none() && self.herdr.is_none()
    }

    /// Announces new threads that wait on the operator and events that concern them, then reads the operator's
    /// Discord replies.
    async fn pass(&self, store: &StoreHandle, now: u64, report: &dyn Fn(&'static str, &Error)) {
        if let Err(err) = self.announce_new_threads(store, now).await {
            report("announce new board threads", &err);
        }
        if let Err(err) = self.tell_of_events(store).await {
            report("tell the operator about board events", &err);
        }
        if let Some(discord) = &self.discord {
            read_discord_replies(store, discord, now, report).await;
        }
    }

    /// Announces each open thread with an unanswered attachment created since the last announcement. The first pass
    /// only records the time, so a board migrated from decisions does not flood the operator.
    async fn announce_new_threads(&self, store: &StoreHandle, now: u64) -> Result<()> {
        let (bridge, channel) = ANNOUNCED;
        let Some(since) = store.bridge_cursor(bridge.to_owned(), channel.to_owned()).await? else {
            return store.set_bridge_cursor(bridge.to_owned(), channel.to_owned(), now.to_string()).await;
        };
        let since = since.parse::<u64>().map_err(|err| Error::Validation(format!("announce cursor {since}: {err}")))?;
        let waiting = waiting_since(store.list_threads(None, ThreadFilter::OpenOnly).await?, since);
        if let Some(discord) = &self.discord {
            send_to_discord(store, discord, &waiting).await?;
        }
        if let Some(herdr) = &self.herdr
            && !waiting.is_empty()
        {
            herdr.notify_operator()?;
        }
        store.set_bridge_cursor(bridge.to_owned(), channel.to_owned(), now.to_string()).await
    }

    /// Tells the operator about each thread event since the last pass that concerns them. The first pass only records
    /// where the log ends, so the operator hears nothing from before the bridge started.
    async fn tell_of_events(&self, store: &StoreHandle) -> Result<()> {
        let (bridge, channel) = HEARD;
        let heard = store.bridge_cursor(bridge.to_owned(), channel.to_owned()).await?;
        let heard = heard
            .map(|seq| seq.parse::<u64>().map_err(|err| Error::Validation(format!("heard cursor {seq}: {err}"))))
            .transpose()?;
        let events = store.events_since(heard.map_or(Cursor::START, |seq| Cursor::after(Seq::new(seq))), 0).await?;
        if heard.is_some() {
            self.tell(store, &operator_news(store, &events).await?).await?;
        }
        let last = events.last().map_or(heard.unwrap_or(0), |event| event.seq.value());
        store.set_bridge_cursor(bridge.to_owned(), channel.to_owned(), last.to_string()).await
    }

    async fn tell(&self, store: &StoreHandle, news: &[(ThreadId, String)]) -> Result<()> {
        if let Some(discord) = &self.discord {
            for (thread_id, text) in news {
                let receipt =
                    discord.notify_text(&format!("{text}\n\nReply to this message to answer on the board."))?;
                store
                    .record_external_link(ExternalLink {
                        thread_id: thread_id.clone(),
                        message_id: None,
                        bridge: DISCORD.to_owned(),
                        external_channel_id: receipt.external_channel_id,
                        external_message_id: receipt.external_message_id,
                    })
                    .await?;
            }
        }
        if let Some(herdr) = &self.herdr
            && !news.is_empty()
        {
            herdr.notify_operator()?;
        }
        Ok(())
    }
}

/// Returns a message for each event in `events` that concerns the operator. A new thread that waits on the operator
/// is left out, because `announce_new_threads` already sends it whole.
async fn operator_news(store: &StoreHandle, events: &[ThreadEvent]) -> Result<Vec<(ThreadId, String)>> {
    let operator = operator_name();
    let mut news = Vec::new();
    for event in events {
        let Some(thread) = store.get_thread_summary(event.thread_id.clone()).await? else {
            continue;
        };
        let said = Said::of(&event.body);
        let announced = matches!(said, Said::Thread(_)) && thread.unresolved_attachments > 0;
        if !announced && concerned(&said, &thread).contains(&operator) {
            news.push((thread.id.clone(), said.text(&thread, reason(&operator, &thread))));
        }
    }
    Ok(news)
}

/// Returns the threads with an unanswered attachment created at or after `since`. The bound is inclusive because a
/// thread can land in the same second as the previous pass, after it listed the board.
fn waiting_since(threads: Vec<ThreadSummary>, since: u64) -> Vec<ThreadSummary> {
    threads.into_iter().filter(|thread| thread.unresolved_attachments > 0 && thread.created_at >= since).collect()
}

/// Sends each thread Discord has not seen yet, and links the message so the operator's reply routes back to it.
async fn send_to_discord(store: &StoreHandle, discord: &DiscordBridge, threads: &[ThreadSummary]) -> Result<()> {
    let sent: BTreeSet<ThreadId> =
        store.list_external_links(DISCORD.to_owned()).await?.into_iter().map(|link| link.thread_id).collect();
    for thread in threads.iter().filter(|thread| !sent.contains(&thread.id)) {
        let Some(detail) = store.get_thread(thread.id.clone()).await? else {
            continue;
        };
        let receipt = discord.notify_thread(&detail.summary, &detail.attachments)?;
        store
            .record_external_link(ExternalLink {
                thread_id: thread.id.clone(),
                message_id: None,
                bridge: DISCORD.to_owned(),
                external_channel_id: receipt.external_channel_id,
                external_message_id: receipt.external_message_id,
            })
            .await?;
    }
    Ok(())
}

/// Reads new messages in every Discord channel a thread went out on.
async fn read_discord_replies(
    store: &StoreHandle,
    discord: &DiscordBridge,
    now: u64,
    report: &dyn Fn(&'static str, &Error),
) {
    let links = match store.list_external_links(DISCORD.to_owned()).await {
        Ok(links) => links,
        Err(err) => return report("list Discord links", &err),
    };
    for (channel, tracked) in links_by_channel(links) {
        if let Err(err) = read_channel(store, discord, &channel, &tracked, now, report).await {
            report("read Discord replies", &err);
        }
    }
}

fn links_by_channel(links: Vec<ExternalLink>) -> BTreeMap<String, Vec<TrackedLink>> {
    let mut by_channel: BTreeMap<String, Vec<TrackedLink>> = BTreeMap::new();
    for link in links {
        by_channel
            .entry(link.external_channel_id)
            .or_default()
            .push(TrackedLink { thread_id: link.thread_id, external_message_id: link.external_message_id });
    }
    by_channel
}

/// Records the operator's replies in `channel` after its cursor. A reply that fails to land is reported and
/// skipped, so one bad message cannot hold the channel back.
async fn read_channel(
    store: &StoreHandle,
    discord: &DiscordBridge,
    channel: &str,
    tracked: &[TrackedLink],
    now: u64,
    report: &dyn Fn(&'static str, &Error),
) -> Result<()> {
    let cursor = store.bridge_cursor(DISCORD.to_owned(), channel.to_owned()).await?;
    let messages = discord.read_replies(channel, cursor.as_deref())?;
    let Some(latest) = messages.last().map(|msg| msg.message_id.clone()) else {
        return Ok(());
    };
    for msg in messages {
        if msg.author_id != discord.expected_author_id() || msg.content.trim().is_empty() {
            continue;
        }
        if let Some((thread_id, text)) =
            match_inbound_message(msg.reply_to_message_id.as_deref(), &msg.content, tracked)
            && let Err(err) = record_reply(store, thread_id, text, now).await
        {
            report("record a Discord reply", &err);
        }
    }
    store.set_bridge_cursor(DISCORD.to_owned(), channel.to_owned(), latest).await
}

/// Records `text` as the verdict on the thread's first unanswered attachment when it reads as one, and as a reply
/// otherwise.
async fn record_reply(store: &StoreHandle, thread_id: ThreadId, text: String, now: u64) -> Result<()> {
    let Some(detail) = store.get_thread(thread_id.clone()).await? else {
        return Ok(());
    };
    let pending = detail.attachments.iter().find(|attachment| attachment.verdict.is_none());
    let parsed = match pending.map(|attachment| (attachment, attachment.decode_payload())) {
        Some((attachment, Ok(payload))) => Some((attachment.id.clone(), parse_reply_for_attachment(&payload, &text))),
        _ => None,
    };
    match parsed {
        Some((attachment_id, ParsedBridgeReply::Verdict { verdict, choice, note })) => store
            .submit_verdict(NewVerdict {
                attachment_id,
                actor_id: operator_name(),
                actor_role: AuthorRole::Operator,
                verdict,
                choice,
                note,
                message_id: None,
                resolved_at: now,
            })
            .await
            .map(drop),
        Some((_, ParsedBridgeReply::Reply { body })) => add_reply(store, thread_id, body, now).await,
        None => add_reply(store, thread_id, text, now).await,
    }
}

async fn add_reply(store: &StoreHandle, thread_id: ThreadId, body: String, now: u64) -> Result<()> {
    let reply = NewReply {
        id: None,
        thread_id,
        parent_message_id: None,
        author_id: operator_name(),
        author_role: AuthorRole::Operator,
        body,
        created_at: now,
    };
    store.add_reply(reply).await.map(drop)
}

/// The bridge's own thread. Discord's HTTP calls and `hc` block, so they stay off the RPC `LocalSet`.
pub(crate) struct BridgeThread {
    stop: Option<oneshot::Sender<()>>,
    join: Option<thread::JoinHandle<()>>,
}

impl BridgeThread {
    /// Starts the bridge, or returns `None` when `[notify]` turns no channel on.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if the thread cannot start.
    pub(crate) fn start(bridge: OperatorBridge, store: StoreHandle, log: Arc<FaceLog>) -> Result<Option<Self>> {
        if bridge.is_off() {
            return Ok(None);
        }
        let (stop, mut stopped) = oneshot::channel::<()>();
        let join = thread::Builder::new()
            .name("operator-bridge".to_owned())
            .spawn(move || {
                let report = |call: &'static str, error: &Error| {
                    // A log that cannot record has nowhere left to report to.
                    drop(log.record(&DaemonEvent::CallFailed { repo: None, call, error }));
                };
                let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(runtime) => runtime,
                    Err(err) => return report("start the operator bridge", &Error::Io(err)),
                };
                runtime.block_on(async {
                    let mut tick = tokio::time::interval(BRIDGE_EVERY);
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    loop {
                        tokio::select! {
                            _ = &mut stopped => break,
                            _ = tick.tick() => bridge.pass(&store, now_epoch_secs(), &report).await,
                        }
                    }
                });
            })
            .map_err(|err| Error::Config(format!("failed to spawn the operator bridge thread: {err}")))?;
        Ok(Some(Self { stop: Some(stop), join: Some(join) }))
    }
}

impl Drop for BridgeThread {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take()
            && stop.send(()).is_err()
        {
            // The thread stopped on its own.
        }
        if let Some(join) = self.join.take() {
            drop(join.join());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use egregore_contracts::ids::{BoardId, Cursor, ThreadId};
    use egregore_divining_bridge::{HerdrBridge, HerdrFocusAction};
    use egregore_divining_domain::{
        AttachmentPayload, AuthorRole, NewAttachment, NewReply, NewThread, RequestedFile, ThreadStatus, ThreadSummary,
        Urgency, VerdictKind,
    };
    use egregore_divining_server::StoreHandle;
    use egregore_divining_store::DiviningStore;
    use egregore_factory_rules::error::Error;
    use egregore_test_support::write_executable;

    use egregore_contracts::operator_name;

    use super::{OperatorBridge, operator_news, record_reply, waiting_since};

    fn thread(id: &str, created_at: u64, unresolved_attachments: u32) -> ThreadSummary {
        ThreadSummary {
            id: ThreadId::parse(id).expect("thread id"),
            board_id: BoardId::parse("general").expect("board id"),
            author_id: "421-ldthmrgp".to_owned(),
            author_role: AuthorRole::Servitor,
            title: id.to_owned(),
            body: String::new(),
            status: ThreadStatus::Open,
            urgency: Urgency::Normal,
            parent_ref: None,
            created_at,
            updated_at: created_at,
            last_activity_at: created_at,
            reply_count: 0,
            unresolved_attachments,
        }
    }

    fn file_request(created_at: u64) -> NewThread {
        NewThread {
            id: None,
            board_id: BoardId::parse("general").expect("board id"),
            author_id: "421-ldthmrgp".to_owned(),
            author_role: AuthorRole::Servitor,
            title: "Edit the lockfile".to_owned(),
            body: String::new(),
            urgency: Urgency::Normal,
            parent_ref: Some("acme/app#421".to_owned()),
            attachments: vec![NewAttachment {
                id: None,
                payload: AttachmentPayload::FileRequest {
                    files: vec![RequestedFile { path: "Cargo.lock".to_owned(), reason: "bump ureq".to_owned() }],
                },
            }],
            created_at,
        }
    }

    fn scratch_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-bridge-{label}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// Builds a Herdr channel whose `herdr-app` appends each call to the returned log.
    fn recording_herdr(dir: &std::path::Path) -> (OperatorBridge, PathBuf) {
        let hc = dir.join("hc");
        let app = dir.join("herdr-app");
        let calls = dir.join("calls.log");
        write_executable(&hc, "#!/bin/sh\necho '{\"address\":\"t9\"}'\n").expect("fake hc");
        write_executable(&app, &format!("#!/bin/sh\necho \"$@\" >> {}\n", calls.display())).expect("fake herdr-app");
        let herdr = HerdrBridge::with_bins(
            HerdrFocusAction::Focus,
            hc.display().to_string(),
            app.display().to_string(),
            "aeon",
        );
        (OperatorBridge { discord: None, herdr: Some(herdr) }, calls)
    }

    fn no_failures(call: &'static str, error: &Error) {
        panic!("{call} failed: {error}");
    }

    #[test]
    fn only_new_threads_that_wait_on_the_operator_are_announced() {
        // Setup
        let board = vec![
            thread("thr_old", 99, 1),
            thread("thr_same_second", 100, 1),
            thread("thr_new", 101, 1),
            thread("thr_chatter", 101, 0),
        ];

        // Execute
        let waiting = waiting_since(board, 100);

        // Assert
        let ids: Vec<&str> = waiting.iter().map(|thread| thread.id.as_str()).collect();
        assert_eq!(ids, ["thr_same_second", "thr_new"]);
    }

    #[tokio::test]
    async fn an_operator_reply_that_reads_as_a_verdict_answers_the_request() {
        // Setup
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let posted = store.post_thread(file_request(100)).await.expect("post");

        // Execute
        record_reply(&store, posted.summary.id.clone(), "approve go ahead".to_owned(), 200).await.expect("record");

        // Assert
        let detail = store.get_thread(posted.summary.id).await.expect("get").expect("thread");
        let verdict = detail.attachments[0].verdict.as_ref().expect("verdict");
        assert_eq!(
            (verdict.verdict, verdict.actor_id.clone(), verdict.note.as_str()),
            (VerdictKind::Approve, operator_name(), "go ahead")
        );
        assert!(detail.messages.is_empty(), "{:?}", detail.messages);
    }

    #[tokio::test]
    async fn an_operator_reply_that_is_not_a_verdict_lands_as_a_reply() {
        // Setup
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let posted = store.post_thread(file_request(100)).await.expect("post");

        // Execute
        record_reply(&store, posted.summary.id.clone(), "why the lockfile?".to_owned(), 200).await.expect("record");

        // Assert
        let detail = store.get_thread(posted.summary.id).await.expect("get").expect("thread");
        assert!(detail.attachments[0].verdict.is_none());
        let replies: Vec<(String, &str)> =
            detail.messages.iter().map(|msg| (msg.author_id.clone(), msg.body.as_str())).collect();
        assert_eq!(replies, [(operator_name(), "why the lockfile?")]);
    }

    #[tokio::test]
    async fn the_operator_hears_of_replies_on_their_threads_and_of_mentions_but_not_of_the_rest() {
        // Setup
        let dir = scratch_dir("operator-news");
        let (bridge, calls) = recording_herdr(&dir);
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let mut asked = file_request(50);
        asked.author_id = operator_name();
        asked.author_role = AuthorRole::Operator;
        asked.attachments.clear();
        let mine = store.post_thread(asked).await.expect("operator thread");
        let theirs = store.post_thread(file_request(60)).await.expect("agent thread");
        let reply = |thread: &ThreadSummary, body: String| NewReply {
            id: None,
            thread_id: thread.id.clone(),
            parent_message_id: None,
            author_id: "ldthmrgp".to_owned(),
            author_role: AuthorRole::Servitor,
            body,
            created_at: 70,
        };

        // Execute
        bridge.pass(&store, 100, &no_failures).await;
        store.add_reply(reply(&mine.summary, "Done".to_owned())).await.expect("reply on the operator's thread");
        bridge.pass(&store, 160, &no_failures).await;
        let after_own_thread = fs::read_to_string(&calls).expect("calls after the reply");
        store.add_reply(reply(&theirs.summary, "Talking to myself".to_owned())).await.expect("quiet reply");
        bridge.pass(&store, 220, &no_failures).await;
        let after_quiet_reply = fs::read_to_string(&calls).expect("calls after the quiet reply");
        let named = format!("@{} which crate?", operator_name());
        store.add_reply(reply(&theirs.summary, named)).await.expect("mention");
        let events = store.events_since(Cursor::START, 0).await.expect("events");
        let news = operator_news(&store, &events).await.expect("news");
        bridge.pass(&store, 280, &no_failures).await;

        // Assert
        assert_eq!(after_own_thread, "do agent.focus --terminal t9\n");
        assert_eq!(after_quiet_reply, after_own_thread, "a reply that names no one stays quiet");
        assert_eq!(fs::read_to_string(&calls).expect("calls").lines().count(), 2);
        let texts: Vec<&str> = news.iter().map(|(_, text)| text.as_str()).collect();
        assert!(texts[0].starts_with("ldthmrgp replied on your board thread"), "{texts:?}");
        assert!(texts[1].contains("and mentioned you"), "{texts:?}");
        assert_eq!(texts.len(), 2, "{texts:?}");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn the_first_pass_marks_the_time_and_a_later_request_focuses_the_aeon() {
        // Setup
        let dir = scratch_dir("announce");
        let (bridge, calls) = recording_herdr(&dir);
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        store.post_thread(file_request(50)).await.expect("post before the bridge started");

        // Execute
        bridge.pass(&store, 100, &no_failures).await;
        let focused_on_first_pass = calls.exists();
        store.post_thread(file_request(120)).await.expect("post after");
        bridge.pass(&store, 160, &no_failures).await;
        bridge.pass(&store, 220, &no_failures).await;

        // Assert
        assert!(!focused_on_first_pass);
        assert_eq!(fs::read_to_string(&calls).expect("calls"), "do agent.focus --terminal t9\n");
        drop(fs::remove_dir_all(&dir));
    }
}
