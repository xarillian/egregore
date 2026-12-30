//! Dedicated worker thread isolating blocking `rusqlite` work off the Cap'n Proto `LocalSet`.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use egregore_contracts::SpecReview;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::{BoardId, Cursor, Seq, ThreadId};
use egregore_contracts::time::now_ms;
use egregore_divining_domain::{
    ActiveRankWeights, AttachmentId, AttachmentVerdict, AuthorRole, Board, HeldAction, HeldAnswer, Message,
    NewEngagementEvent, NewQuestion, NewReply, NewSpec, NewThread, NewVerdict, Question, ReactionKind, ReactionTarget,
    SpecRecord, ThreadDetail, ThreadEvent, ThreadEventBody, ThreadFilter, ThreadSummary, WorkReaction,
    WorkReactionKind,
};
use egregore_divining_rank::{RankedThread, rank};
use egregore_divining_store::{Application, BoardWrite, DiviningStore, GivenAnswer, SpecVerdictGiven, UndoPeriod};
use tokio::sync::{Notify, broadcast, mpsc, oneshot};

const WORKER_QUEUE_CAPACITY: usize = 64;
const EVENT_BROADCAST_CAPACITY: usize = 128;
const RECENT_VELOCITY_WINDOW_SECS: u64 = 3600;

/// Work the store thread runs against the `DiviningStore` it owns.
type StoreJob = Box<dyn FnOnce(&DiviningStore) + Send>;

/// Cloneable handle dispatching storage requests to the dedicated `DiviningStore` thread.
#[derive(Debug, Clone)]
pub struct StoreHandle {
    tx: mpsc::Sender<StoreJob>,
    events_tx: broadcast::Sender<ThreadEvent>,
    /// Told of every change that may need to reach an agent.
    news: Arc<Notify>,
}

impl StoreHandle {
    /// Spawns a dedicated OS thread owning `store` and returns a cloneable async handle.
    #[must_use]
    pub fn spawn(store: DiviningStore) -> Self {
        let (tx, mut rx) = mpsc::channel::<StoreJob>(WORKER_QUEUE_CAPACITY);
        let (events_tx, _initial_rx) = broadcast::channel(EVENT_BROADCAST_CAPACITY);
        drop(thread::Builder::new().name("divining-store".to_owned()).spawn(move || {
            while let Some(job) = rx.blocking_recv() {
                job(&store);
            }
        }));
        Self { tx, events_tx, news: Arc::default() }
    }

    /// Waits for a question, an answer, a post, a reply, or a verdict made since the last call returned. Several made
    /// meanwhile count as one. It serves a single waiter.
    pub async fn news(&self) {
        self.news.notified().await;
    }

    /// Records a servitor's question.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn ask(&self, asked: NewQuestion) -> Result<Question> {
        let question = self.run(move |store| store.ask(&asked)).await?;
        self.news.notify_one();
        Ok(question)
    }

    /// Answers question `id` as `by`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the answer is empty or the question is missing or answered, or
    /// [`Error::Database`] on SQLite failure.
    pub async fn answer_question(&self, id: String, by: String, text: String, at: u64) -> Result<Question> {
        let question = self.run(move |store| store.answer_question(&id, &by, &text, at)).await?;
        self.news.notify_one();
        Ok(question)
    }

    /// Lists every question, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn questions(&self) -> Result<Vec<Question>> {
        self.run(DiviningStore::questions).await
    }

    /// Returns the questions asked about `issue` of `repo`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn questions_about(&self, repo: String, issue: String) -> Result<Vec<Question>> {
        self.run(move |store| store.questions_about(&repo, &issue)).await
    }

    /// Returns every spec revision that has a verdict.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn spec_verdicts(&self) -> Result<Vec<SpecVerdictGiven>> {
        self.run(DiviningStore::spec_verdicts).await
    }

    /// Returns every verdict on an attachment, and every answer to a question that no thread put before the operator.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn given_answers(&self) -> Result<Vec<GivenAnswer>> {
        self.run(DiviningStore::given_answers).await
    }

    /// Subscribes to live [`ThreadEvent`] notifications before replaying missed rows.
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<ThreadEvent> {
        self.events_tx.subscribe()
    }

    /// Runs `job` on the store thread and returns what it returns.
    async fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&DiviningStore) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let job: StoreJob = Box::new(move |store| drop(reply_tx.send(job(store))));
        self.tx.send(job).await.map_err(|err| Error::Ipc(format!("divining store worker stopped: {err}")))?;
        reply_rx.await.map_err(|err| Error::Ipc(format!("divining store worker dropped reply: {err}")))?
    }

    /// Lists all boards.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn list_boards(&self) -> Result<Vec<Board>> {
        self.run(DiviningStore::list_boards).await
    }

    /// Lists thread summaries matching `board_id` and `filter`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn list_threads(&self, board_id: Option<BoardId>, filter: ThreadFilter) -> Result<Vec<ThreadSummary>> {
        self.run(move |store| store.list_threads(board_id.as_ref(), filter)).await
    }

    /// Fetches a full thread detail.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn get_thread(&self, thread_id: ThreadId) -> Result<Option<ThreadDetail>> {
        self.run(move |store| store.get_thread(&thread_id)).await
    }

    /// Fetches thread summary metadata.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn get_thread_summary(&self, thread_id: ThreadId) -> Result<Option<ThreadSummary>> {
        self.run(move |store| store.get_thread_summary(&thread_id)).await
    }

    /// Returns the board ID owning `thread_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn thread_board_id(&self, thread_id: ThreadId) -> Result<Option<BoardId>> {
        self.run(move |store| store.thread_board_id(&thread_id)).await
    }

    /// Returns the thread ID owning `attachment_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn attachment_thread_id(&self, attachment_id: AttachmentId) -> Result<Option<ThreadId>> {
        self.run(move |store| store.attachment_thread_id(&attachment_id)).await
    }

    /// Searches threads matching all whitespace-separated terms in `query`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn search_threads(&self, query: String, limit: u32) -> Result<Vec<ThreadSummary>> {
        self.run(move |store| store.search_threads(&query, limit)).await
    }

    /// Replaces the author's tags on `thread_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `actor_id` did not start the thread or a tag is invalid, and [`Error::Database`]
    /// on SQLite failure.
    pub async fn set_tags(&self, thread_id: ThreadId, actor_id: String, tags: Vec<String>) -> Result<ThreadSummary> {
        self.run(move |store| store.set_tags(&thread_id, &actor_id, &tags)).await
    }

    /// Creates a new thread and returns its full detail.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn post_thread(&self, request: NewThread) -> Result<ThreadDetail> {
        let events = self.events_tx.clone();
        self.run(move |store| {
            let (thread, seq) = store.post_thread_sequenced(&request)?;
            drop(events.send(ThreadEvent {
                seq,
                thread_id: thread.summary.id.clone(),
                created_at: thread.summary.created_at,
                body: ThreadEventBody::ThreadPosted(thread.summary.clone()),
            }));
            Ok(thread)
        })
        .await
        .inspect(|_| self.news.notify_one())
    }

    /// Appends a reply and broadcasts a `ReplyPosted` event.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn add_reply(&self, request: NewReply) -> Result<(Message, Seq)> {
        let events = self.events_tx.clone();
        self.run(move |store| {
            let (msg, seq) = store.add_reply(&request)?;
            publish_reply(&events, &msg, seq);
            Ok((msg, seq))
        })
        .await
        .inspect(|_| self.news.notify_one())
    }

    /// Records a verdict and broadcasts an `AttachmentResolved` event.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn submit_verdict(&self, request: NewVerdict) -> Result<AttachmentVerdict> {
        let events = self.events_tx.clone();
        self.run(move |store| {
            let verdict = store.submit_verdict(&request)?;
            publish_verdict(store, &events, &verdict);
            Ok(verdict)
        })
        .await
        .inspect(|_| self.news.notify_one())
    }

    /// Replays thread events after `cursor`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn events_since(&self, cursor: Cursor, limit: u32) -> Result<Vec<ThreadEvent>> {
        self.run(move |store| store.events_since(cursor, limit)).await
    }

    /// Lists verdicts with `seq > cursor`, each with the thread its attachment belongs to.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn verdicts_since(&self, cursor: Cursor, limit: u32) -> Result<Vec<(ThreadId, AttachmentVerdict)>> {
        self.run(move |store| store.verdicts_since(cursor, limit)).await
    }

    /// Acknowledges verdict consumption up to `seq` for `consumer`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn ack_verdicts(&self, consumer: String, seq: Seq, updated_at: u64) -> Result<()> {
        self.run(move |store| store.ack_subscription(&consumer, seq, updated_at)).await
    }

    /// Returns the last verdict cursor `consumer` acknowledged, or the start when it never acknowledged one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn subscription_checkpoint(&self, consumer: String) -> Result<Cursor> {
        self.run(move |store| store.subscription_checkpoint(&consumer)).await
    }

    /// Returns the polling cursor `bridge` stored for `channel`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn bridge_cursor(&self, bridge: String, channel: String) -> Result<Option<String>> {
        self.run(move |store| store.bridge_cursor(&bridge, &channel)).await
    }

    /// Stores the polling cursor `bridge` has read up to in `channel`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn set_bridge_cursor(&self, bridge: String, channel: String, cursor: String) -> Result<()> {
        self.run(move |store| store.set_bridge_cursor(&bridge, &channel, &cursor)).await
    }

    /// Deletes high-frequency attention rows that are past their retention, and returns how many it deleted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn prune_high_frequency_attention(&self, now_epoch_secs: u64) -> Result<usize> {
        self.run(move |store| store.prune_high_frequency_attention(now_epoch_secs)).await
    }

    /// Returns the ranked feed for `board_id` and `filter`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn ranked_feed(
        &self,
        board_id: Option<BoardId>,
        filter: ThreadFilter,
        now_epoch_secs: u64,
    ) -> Result<Vec<RankedThread>> {
        self.run(move |store| compute_ranked_feed(store, board_id.as_ref(), filter, now_epoch_secs)).await
    }

    /// Records a reaction on a thread or message.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn add_reaction(
        &self,
        target: ReactionTarget,
        actor_id: String,
        kind: ReactionKind,
        created_at: u64,
    ) -> Result<()> {
        self.run(move |store| store.add_reaction(&target, &actor_id, kind, created_at)).await
    }

    /// Takes every `kind` reaction off `thread_id`. See [`DiviningStore::remove_reaction`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn remove_reaction(&self, thread_id: ThreadId, kind: ReactionKind) -> Result<()> {
        self.run(move |store| store.remove_reaction(&thread_id, kind)).await
    }

    /// Records a reaction to `work` at `revision`, which can be undone for `undo_time`, and returns its id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn react_to_work(
        &self,
        work: String,
        revision: String,
        kind: WorkReactionKind,
        undo_time: Duration,
    ) -> Result<u64> {
        self.run(move |store| store.react_to_work(&work, &revision, kind, undo_period(undo_time))).await
    }

    /// Takes the reaction `id` to work back. See [`DiviningStore::undo_work_reaction`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] once its undo time has ended, or [`Error::Database`] on SQLite failure.
    pub async fn undo_work_reaction(&self, id: u64) -> Result<()> {
        self.run(move |store| store.undo_work_reaction(id, now_ms())).await
    }

    /// Takes every `kind` reaction off `work`. See [`DiviningStore::remove_work_reaction`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn remove_work_reaction(&self, work: String, kind: WorkReactionKind) -> Result<()> {
        self.run(move |store| store.remove_work_reaction(&work, kind)).await
    }

    /// Lists every reaction to work, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn work_reactions(&self) -> Result<Vec<WorkReaction>> {
        self.run(DiviningStore::work_reactions).await
    }

    /// Ends the reminder on `thread_id`. See [`DiviningStore::remove_reminder`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn remove_reminder(&self, thread_id: ThreadId) -> Result<()> {
        self.run(move |store| store.remove_reminder(&thread_id)).await
    }

    /// Appends engagement events and returns the latest sequence number.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn record_engagement(&self, events: Vec<NewEngagementEvent>) -> Result<Seq> {
        self.run(move |store| store.record_engagement(&events)).await
    }

    /// Runs a learning pass if one is due, and returns the weights it made active.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn learn_from_attention(&self, now_epoch_secs: u64) -> Result<Option<ActiveRankWeights>> {
        self.run(move |store| store.learn_from_attention(now_epoch_secs)).await
    }

    /// Saves a new factory issue spec revision.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn save_spec(&self, request: NewSpec) -> Result<SpecRecord> {
        self.run(move |store| store.save_spec(&request)).await
    }

    /// Fetches a spec revision by its `spec_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn get_spec(&self, spec_id: String) -> Result<Option<SpecRecord>> {
        self.run(move |store| store.get_spec(&spec_id)).await
    }

    /// Fetches the latest spec revision for `(repo, issue)` and optional `episode`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn latest_spec(&self, repo: String, issue: String, episode: Option<u64>) -> Result<Option<SpecRecord>> {
        self.run(move |store| store.latest_spec(&repo, &issue, episode)).await
    }

    /// Returns where the review of spec revision `id` stands. See [`DiviningStore::spec_review`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if there is no such spec, or [`Error::Database`] on SQLite failure.
    pub async fn spec_review(&self, id: String) -> Result<SpecReview> {
        self.run(move |store| store.spec_review(&id)).await
    }

    /// Holds `action` for `undo_time` and returns its id. See [`DiviningStore::hold`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn hold(&self, action: HeldAction, undo_time: Duration) -> Result<u64> {
        self.run(move |store| store.hold(&action, undo_period(undo_time))).await
    }

    /// Writes the waiting answer `id` to the board, and broadcasts what it wrote.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn apply_held(&self, id: u64, now_ms: u64) -> Result<Application> {
        let events = self.events_tx.clone();
        self.run(move |store| {
            let application = store.apply_held(id, now_ms)?;
            match &application {
                Application::Written(BoardWrite::Reply(message, seq)) => publish_reply(&events, message, *seq),
                Application::Written(BoardWrite::Verdict(verdict)) => publish_verdict(store, &events, verdict),
                Application::Written(BoardWrite::Reaction(_) | BoardWrite::Reminder)
                | Application::Refused { .. }
                | Application::Gone => {}
            }
            Ok(application)
        })
        .await
        .inspect(|application| {
            if matches!(application, Application::Written(_)) {
                self.news.notify_one();
            }
        })
    }

    /// Forgets the held action `id`. See [`DiviningStore::undo_held`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn undo_held(&self, id: u64) -> Result<()> {
        self.run(move |store| store.undo_held(id)).await
    }

    /// Holds the answer `id`, which was not applied, for `undo_time`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn send_again(&self, id: u64, undo_time: Duration) -> Result<()> {
        self.run(move |store| store.send_again(id, undo_period(undo_time))).await
    }

    /// Lists every held action, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn held_answers(&self) -> Result<Vec<HeldAnswer>> {
        self.run(DiviningStore::held_answers).await
    }

    /// Lists the ids of the waiting answers, in the order their undo times end.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn waiting_ids(&self) -> Result<Vec<u64>> {
        self.run(DiviningStore::waiting_ids).await
    }

    /// Marks every waiting answer as not applied for `reason`, and returns them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn mark_not_applied(&self, reason: String) -> Result<Vec<HeldAnswer>> {
        self.run(move |store| store.mark_not_applied(&reason)).await
    }

    /// Saves a revised spec and records a `revise` verdict on the referencing `spec_draft` attachment.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn revise_spec(
        &self,
        attachment_id: AttachmentId,
        actor_id: String,
        actor_role: AuthorRole,
        body: String,
        note: String,
        resolved_at: u64,
    ) -> Result<(SpecRecord, AttachmentVerdict)> {
        let events = self.events_tx.clone();
        self.run(move |store| {
            let (spec, verdict) =
                store.revise_spec_attachment(&attachment_id, &actor_id, actor_role, &body, &note, resolved_at)?;
            publish_verdict(store, &events, &verdict);
            Ok((spec, verdict))
        })
        .await
        .inspect(|_| self.news.notify_one())
    }
}

/// Returns an undo time of `length` that starts now.
fn undo_period(length: Duration) -> UndoPeriod {
    UndoPeriod { now_ms: now_ms(), undo_ms: u64::try_from(length.as_millis()).unwrap_or(u64::MAX) }
}

/// Announces `message` to live subscribers.
fn publish_reply(events: &broadcast::Sender<ThreadEvent>, message: &Message, seq: Seq) {
    drop(events.send(ThreadEvent {
        seq,
        thread_id: message.thread_id.clone(),
        created_at: message.created_at,
        body: ThreadEventBody::ReplyPosted(message.clone()),
    }));
}

/// Announces `verdict` to live subscribers. A verdict whose attachment has gone missing goes unannounced.
fn publish_verdict(store: &DiviningStore, events: &broadcast::Sender<ThreadEvent>, verdict: &AttachmentVerdict) {
    if let Ok(Some(thread_id)) = store.attachment_thread_id(&verdict.attachment_id) {
        drop(events.send(ThreadEvent {
            seq: verdict.seq,
            thread_id,
            created_at: verdict.resolved_at,
            body: ThreadEventBody::AttachmentResolved(verdict.clone()),
        }));
    }
}

/// Ranks the threads of `board_id` (every board when `None`) that `filter` admits, as of `now_epoch_secs`, and marks
/// when the operator last read each one.
///
/// # Errors
///
/// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
pub fn compute_ranked_feed(
    store: &DiviningStore,
    board_id: Option<&BoardId>,
    filter: ThreadFilter,
    now_epoch_secs: u64,
) -> Result<Vec<RankedThread>> {
    let recent_since = now_epoch_secs.saturating_sub(RECENT_VELOCITY_WINDOW_SECS);
    let snapshots = store.load_rank_snapshots(board_id, filter, recent_since, now_epoch_secs)?;
    let signals = store.attention_signals()?;
    let active = store.active_weights()?;
    let reads = store.operator_reads()?;
    let mut ranked = rank(&snapshots, &signals, &active.weights, now_epoch_secs);
    for thread in &mut ranked {
        thread.read_at = reads.get(&thread.summary.id).copied();
    }
    Ok(ranked)
}
