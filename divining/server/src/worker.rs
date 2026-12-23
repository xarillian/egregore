//! Dedicated worker thread isolating blocking `rusqlite` work off the Cap'n Proto `LocalSet`.

use std::sync::Arc;
use std::thread;

use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::{BoardId, Cursor, Seq, ThreadId};
use egregore_divining_domain::{
    AttachmentId, AttachmentVerdict, AuthorRole, Board, EngagementEvent, Message, NewEngagementEvent, NewQuestion,
    NewReply, NewSpec, NewThread, NewVerdict, ProposalDecision, Question, RankWeights, ReactionKind, ReactionTarget,
    SpecRecord, ThreadDetail, ThreadEvent, ThreadEventBody, ThreadFilter, ThreadSummary, WeightProposal,
};
use egregore_divining_rank::{RankedThread, rank};
use egregore_divining_store::DiviningStore;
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
            drop(events.send(ThreadEvent {
                seq,
                thread_id: msg.thread_id.clone(),
                created_at: msg.created_at,
                body: ThreadEventBody::ReplyPosted(msg.clone()),
            }));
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

    /// Deletes high-frequency attention rows older than `older_than_epoch_secs` that every consumer has read, and
    /// returns how many it deleted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn prune_high_frequency_attention(&self, older_than_epoch_secs: u64) -> Result<usize> {
        self.run(move |store| store.prune_high_frequency_attention(older_than_epoch_secs)).await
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
        self.run(move |store| store.add_reaction(&target, &actor_id, kind, created_at).map(drop)).await
    }

    /// Appends engagement events and returns the latest sequence number.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn record_engagement(&self, events: Vec<NewEngagementEvent>) -> Result<Seq> {
        self.run(move |store| store.record_engagement(&events)).await
    }

    /// Reads engagement events after `cursor`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn read_attention_since(&self, cursor: Cursor, limit: u32) -> Result<Vec<EngagementEvent>> {
        self.run(move |store| store.read_attention_since(cursor, limit)).await
    }

    /// Acknowledges attention log consumption up to `seq` for `consumer`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn ack_attention(&self, consumer: String, seq: Seq, updated_at: u64) -> Result<()> {
        self.run(move |store| store.ack_attention_checkpoint(&consumer, seq, updated_at)).await
    }

    /// Returns the currently active rank weights.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn active_weights(&self) -> Result<RankWeights> {
        self.run(|store| store.active_weights().map(|active| active.weights)).await
    }

    /// Submits a pending rank weight proposal without mutating active weights.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid weights or SQLite failure.
    pub async fn propose_weights(
        &self,
        proposer_id: String,
        weights: RankWeights,
        rationale: String,
        based_on_seq: Seq,
        created_at: u64,
    ) -> Result<WeightProposal> {
        self.run(move |store| store.propose_weights(&proposer_id, &weights, &rationale, based_on_seq, created_at)).await
    }

    /// Lists all weight proposals.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn list_proposals(&self) -> Result<Vec<WeightProposal>> {
        self.run(DiviningStore::list_weight_proposals).await
    }

    /// Resolves a pending weight proposal.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid state or SQLite failure.
    pub async fn resolve_proposal(
        &self,
        proposal_id: String,
        decision: ProposalDecision,
        resolved_at: u64,
    ) -> Result<WeightProposal> {
        self.run(move |store| store.resolve_weight_proposal(&proposal_id, decision, resolved_at)).await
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
    let snapshots = store.load_rank_snapshots(board_id, filter, recent_since)?;
    let signals = store.attention_signals()?;
    let active = store.active_weights()?;
    let reads = store.operator_reads()?;
    let mut ranked = rank(&snapshots, &signals, &active.weights, now_epoch_secs);
    for thread in &mut ranked {
        thread.read_at = reads.get(&thread.summary.id).copied();
    }
    Ok(ranked)
}
