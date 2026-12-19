//! Dedicated worker thread isolating blocking `rusqlite` work off the Cap'n Proto `LocalSet`.

use std::collections::BTreeMap;
use std::thread;

use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::{BoardId, Cursor, Seq, ThreadId};
use egregore_divining_domain::{
    AttachmentId, AttachmentVerdict, AuthorRole, Board, EngagementEvent, ExternalLink, Message, NewEngagementEvent,
    NewReply, NewSpec, NewThread, NewVerdict, ProposalDecision, RankWeights, ReactionKind, ReactionTarget, SpecRecord,
    ThreadDetail, ThreadEvent, ThreadEventBody, ThreadFilter, ThreadSummary, WeightProposal,
};
use egregore_divining_rank::{AttentionSignals, RankedThread, rank};
use egregore_divining_store::DiviningStore;
use tokio::sync::{broadcast, mpsc, oneshot};

const WORKER_QUEUE_CAPACITY: usize = 64;
const EVENT_BROADCAST_CAPACITY: usize = 128;
const RECENT_VELOCITY_WINDOW_SECS: u64 = 3600;

/// Cloneable handle dispatching storage requests to the dedicated `DiviningStore` thread.
#[derive(Debug, Clone)]
pub struct StoreHandle {
    tx: mpsc::Sender<StoreCommand>,
    events_tx: broadcast::Sender<ThreadEvent>,
}

enum StoreCommand {
    ListBoards(oneshot::Sender<Result<Vec<Board>>>),
    ListThreads {
        board_id: Option<BoardId>,
        filter: ThreadFilter,
        reply: oneshot::Sender<Result<Vec<ThreadSummary>>>,
    },
    GetThread {
        thread_id: ThreadId,
        reply: oneshot::Sender<Result<Option<ThreadDetail>>>,
    },
    GetThreadSummary {
        thread_id: ThreadId,
        reply: oneshot::Sender<Result<Option<ThreadSummary>>>,
    },
    SetTags {
        thread_id: ThreadId,
        actor_id: String,
        tags: Vec<String>,
        reply: oneshot::Sender<Result<ThreadSummary>>,
    },
    ThreadBoardId {
        thread_id: ThreadId,
        reply: oneshot::Sender<Result<Option<BoardId>>>,
    },
    AttachmentThreadId {
        attachment_id: AttachmentId,
        reply: oneshot::Sender<Result<Option<ThreadId>>>,
    },
    SearchThreads {
        query: String,
        limit: u32,
        reply: oneshot::Sender<Result<Vec<ThreadSummary>>>,
    },
    PostThread {
        request: NewThread,
        reply: oneshot::Sender<Result<ThreadDetail>>,
    },
    AddReply {
        request: NewReply,
        reply: oneshot::Sender<Result<(Message, Seq)>>,
    },
    SubmitVerdict {
        request: NewVerdict,
        reply: oneshot::Sender<Result<AttachmentVerdict>>,
    },
    EventsSince {
        cursor: Cursor,
        limit: u32,
        reply: oneshot::Sender<Result<Vec<ThreadEvent>>>,
    },
    VerdictsSince {
        cursor: Cursor,
        limit: u32,
        reply: oneshot::Sender<Result<Vec<AttachmentVerdict>>>,
    },
    AckVerdicts {
        consumer: String,
        seq: Seq,
        updated_at: u64,
        reply: oneshot::Sender<Result<()>>,
    },
    SubscriptionCheckpoint {
        consumer: String,
        reply: oneshot::Sender<Result<Cursor>>,
    },
    ListExternalLinks {
        bridge: String,
        reply: oneshot::Sender<Result<Vec<ExternalLink>>>,
    },
    RecordExternalLink {
        link: ExternalLink,
        reply: oneshot::Sender<Result<()>>,
    },
    BridgeCursor {
        bridge: String,
        channel: String,
        reply: oneshot::Sender<Result<Option<String>>>,
    },
    SetBridgeCursor {
        bridge: String,
        channel: String,
        cursor: String,
        reply: oneshot::Sender<Result<()>>,
    },
    PruneAttention {
        older_than_epoch_secs: u64,
        reply: oneshot::Sender<Result<usize>>,
    },
    RankedFeed {
        board_id: Option<BoardId>,
        filter: ThreadFilter,
        now_epoch_secs: u64,
        reply: oneshot::Sender<Result<Vec<RankedThread>>>,
    },
    AddReaction {
        target: ReactionTarget,
        actor_id: String,
        kind: ReactionKind,
        created_at: u64,
        reply: oneshot::Sender<Result<()>>,
    },
    RecordEngagement {
        events: Vec<NewEngagementEvent>,
        reply: oneshot::Sender<Result<Seq>>,
    },
    ReadAttentionSince {
        cursor: Cursor,
        limit: u32,
        reply: oneshot::Sender<Result<Vec<EngagementEvent>>>,
    },
    AckAttention {
        consumer: String,
        seq: Seq,
        updated_at: u64,
        reply: oneshot::Sender<Result<()>>,
    },
    ActiveWeights(oneshot::Sender<Result<RankWeights>>),
    ProposeWeights {
        proposer_id: String,
        weights: RankWeights,
        rationale: String,
        based_on_seq: Seq,
        created_at: u64,
        reply: oneshot::Sender<Result<WeightProposal>>,
    },
    ListProposals(oneshot::Sender<Result<Vec<WeightProposal>>>),
    ResolveProposal {
        proposal_id: String,
        decision: ProposalDecision,
        resolved_at: u64,
        reply: oneshot::Sender<Result<WeightProposal>>,
    },
    SaveSpec {
        request: NewSpec,
        reply: oneshot::Sender<Result<SpecRecord>>,
    },
    GetSpec {
        spec_id: String,
        reply: oneshot::Sender<Result<Option<SpecRecord>>>,
    },
    LatestSpec {
        repo: String,
        issue: String,
        episode: Option<u64>,
        reply: oneshot::Sender<Result<Option<SpecRecord>>>,
    },
    ReviseSpec {
        attachment_id: AttachmentId,
        actor_id: String,
        actor_role: AuthorRole,
        body: String,
        note: String,
        resolved_at: u64,
        reply: oneshot::Sender<Result<(SpecRecord, AttachmentVerdict)>>,
    },
}

impl StoreHandle {
    /// Spawns a dedicated OS thread owning `store` and returns a cloneable async handle.
    #[must_use]
    pub fn spawn(store: DiviningStore) -> Self {
        let (tx, mut rx) = mpsc::channel::<StoreCommand>(WORKER_QUEUE_CAPACITY);
        let (events_tx, _initial_rx) = broadcast::channel(EVENT_BROADCAST_CAPACITY);
        let events_sender = events_tx.clone();
        drop(thread::Builder::new().name("divining-store".to_owned()).spawn(move || {
            while let Some(cmd) = rx.blocking_recv() {
                dispatch_command(&store, &events_sender, cmd);
            }
        }));
        Self { tx, events_tx }
    }

    /// Subscribes to live [`ThreadEvent`] notifications before replaying missed rows.
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<ThreadEvent> {
        self.events_tx.subscribe()
    }

    async fn call<T>(&self, build: impl FnOnce(oneshot::Sender<Result<T>>) -> StoreCommand) -> Result<T> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(build(reply_tx))
            .await
            .map_err(|err| Error::Ipc(format!("divining store worker stopped: {err}")))?;
        reply_rx.await.map_err(|err| Error::Ipc(format!("divining store worker dropped reply: {err}")))?
    }

    /// Lists all boards.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn list_boards(&self) -> Result<Vec<Board>> {
        self.call(StoreCommand::ListBoards).await
    }

    /// Lists thread summaries matching `board_id` and `filter`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn list_threads(&self, board_id: Option<BoardId>, filter: ThreadFilter) -> Result<Vec<ThreadSummary>> {
        self.call(|reply| StoreCommand::ListThreads { board_id, filter, reply }).await
    }

    /// Fetches a full thread detail.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn get_thread(&self, thread_id: ThreadId) -> Result<Option<ThreadDetail>> {
        self.call(|reply| StoreCommand::GetThread { thread_id, reply }).await
    }

    /// Fetches thread summary metadata.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn get_thread_summary(&self, thread_id: ThreadId) -> Result<Option<ThreadSummary>> {
        self.call(|reply| StoreCommand::GetThreadSummary { thread_id, reply }).await
    }

    /// Returns the board ID owning `thread_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn thread_board_id(&self, thread_id: ThreadId) -> Result<Option<BoardId>> {
        self.call(|reply| StoreCommand::ThreadBoardId { thread_id, reply }).await
    }

    /// Returns the thread ID owning `attachment_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn attachment_thread_id(&self, attachment_id: AttachmentId) -> Result<Option<ThreadId>> {
        self.call(|reply| StoreCommand::AttachmentThreadId { attachment_id, reply }).await
    }

    /// Searches threads matching all whitespace-separated terms in `query`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the worker stops or [`Error::Database`] on SQLite failure.
    pub async fn search_threads(&self, query: String, limit: u32) -> Result<Vec<ThreadSummary>> {
        self.call(|reply| StoreCommand::SearchThreads { query, limit, reply }).await
    }

    /// Replaces the author's tags on `thread_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `actor_id` did not start the thread or a tag is invalid, and [`Error::Database`]
    /// on SQLite failure.
    pub async fn set_tags(&self, thread_id: ThreadId, actor_id: String, tags: Vec<String>) -> Result<ThreadSummary> {
        self.call(|reply| StoreCommand::SetTags { thread_id, actor_id, tags, reply }).await
    }

    /// Creates a new thread and returns its full detail.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn post_thread(&self, request: NewThread) -> Result<ThreadDetail> {
        self.call(|reply| StoreCommand::PostThread { request, reply }).await
    }

    /// Appends a reply and broadcasts a `ReplyPosted` event.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn add_reply(&self, request: NewReply) -> Result<(Message, Seq)> {
        self.call(|reply| StoreCommand::AddReply { request, reply }).await
    }

    /// Records a verdict and broadcasts an `AttachmentResolved` event.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn submit_verdict(&self, request: NewVerdict) -> Result<AttachmentVerdict> {
        self.call(|reply| StoreCommand::SubmitVerdict { request, reply }).await
    }

    /// Replays thread events after `cursor`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn events_since(&self, cursor: Cursor, limit: u32) -> Result<Vec<ThreadEvent>> {
        self.call(|reply| StoreCommand::EventsSince { cursor, limit, reply }).await
    }

    /// Lists verdicts with `seq > cursor`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn verdicts_since(&self, cursor: Cursor, limit: u32) -> Result<Vec<AttachmentVerdict>> {
        self.call(|reply| StoreCommand::VerdictsSince { cursor, limit, reply }).await
    }

    /// Acknowledges verdict consumption up to `seq` for `consumer`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn ack_verdicts(&self, consumer: String, seq: Seq, updated_at: u64) -> Result<()> {
        self.call(|reply| StoreCommand::AckVerdicts { consumer, seq, updated_at, reply }).await
    }

    /// Returns the last verdict cursor `consumer` acknowledged, or the start when it never acknowledged one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn subscription_checkpoint(&self, consumer: String) -> Result<Cursor> {
        self.call(|reply| StoreCommand::SubscriptionCheckpoint { consumer, reply }).await
    }

    /// Lists the external messages `bridge` has linked to threads.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn list_external_links(&self, bridge: String) -> Result<Vec<ExternalLink>> {
        self.call(|reply| StoreCommand::ListExternalLinks { bridge, reply }).await
    }

    /// Links a thread to the external message a bridge sent for it, so replies to that message route back.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn record_external_link(&self, link: ExternalLink) -> Result<()> {
        self.call(|reply| StoreCommand::RecordExternalLink { link, reply }).await
    }

    /// Returns the polling cursor `bridge` stored for `channel`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn bridge_cursor(&self, bridge: String, channel: String) -> Result<Option<String>> {
        self.call(|reply| StoreCommand::BridgeCursor { bridge, channel, reply }).await
    }

    /// Stores the polling cursor `bridge` has read up to in `channel`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn set_bridge_cursor(&self, bridge: String, channel: String, cursor: String) -> Result<()> {
        self.call(|reply| StoreCommand::SetBridgeCursor { bridge, channel, cursor, reply }).await
    }

    /// Deletes high-frequency attention rows older than `older_than_epoch_secs` that every consumer has read, and
    /// returns how many it deleted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn prune_high_frequency_attention(&self, older_than_epoch_secs: u64) -> Result<usize> {
        self.call(|reply| StoreCommand::PruneAttention { older_than_epoch_secs, reply }).await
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
        self.call(|reply| StoreCommand::RankedFeed { board_id, filter, now_epoch_secs, reply }).await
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
        self.call(|reply| StoreCommand::AddReaction { target, actor_id, kind, created_at, reply }).await
    }

    /// Appends engagement events and returns the latest sequence number.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn record_engagement(&self, events: Vec<NewEngagementEvent>) -> Result<Seq> {
        self.call(|reply| StoreCommand::RecordEngagement { events, reply }).await
    }

    /// Reads engagement events after `cursor`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn read_attention_since(&self, cursor: Cursor, limit: u32) -> Result<Vec<EngagementEvent>> {
        self.call(|reply| StoreCommand::ReadAttentionSince { cursor, limit, reply }).await
    }

    /// Acknowledges attention log consumption up to `seq` for `consumer`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn ack_attention(&self, consumer: String, seq: Seq, updated_at: u64) -> Result<()> {
        self.call(|reply| StoreCommand::AckAttention { consumer, seq, updated_at, reply }).await
    }

    /// Returns the currently active rank weights.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn active_weights(&self) -> Result<RankWeights> {
        self.call(StoreCommand::ActiveWeights).await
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
        self.call(|reply| StoreCommand::ProposeWeights {
            proposer_id,
            weights,
            rationale,
            based_on_seq,
            created_at,
            reply,
        })
        .await
    }

    /// Lists all weight proposals.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn list_proposals(&self) -> Result<Vec<WeightProposal>> {
        self.call(StoreCommand::ListProposals).await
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
        self.call(|reply| StoreCommand::ResolveProposal { proposal_id, decision, resolved_at, reply }).await
    }

    /// Saves a new factory issue spec revision.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] or [`Error::Database`] on invalid input or SQLite failure.
    pub async fn save_spec(&self, request: NewSpec) -> Result<SpecRecord> {
        self.call(|reply| StoreCommand::SaveSpec { request, reply }).await
    }

    /// Fetches a spec revision by its `spec_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn get_spec(&self, spec_id: String) -> Result<Option<SpecRecord>> {
        self.call(|reply| StoreCommand::GetSpec { spec_id, reply }).await
    }

    /// Fetches the latest spec revision for `(repo, issue)` and optional `episode`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub async fn latest_spec(&self, repo: String, issue: String, episode: Option<u64>) -> Result<Option<SpecRecord>> {
        self.call(|reply| StoreCommand::LatestSpec { repo, issue, episode, reply }).await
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
        self.call(|reply| StoreCommand::ReviseSpec {
            attachment_id,
            actor_id,
            actor_role,
            body,
            note,
            resolved_at,
            reply,
        })
        .await
    }
}

fn dispatch_command(store: &DiviningStore, events_tx: &broadcast::Sender<ThreadEvent>, cmd: StoreCommand) {
    match cmd {
        StoreCommand::ListBoards(reply) => drop(reply.send(store.list_boards())),
        StoreCommand::ListThreads { board_id, filter, reply } => {
            drop(reply.send(store.list_threads(board_id.as_ref(), filter)));
        }
        StoreCommand::GetThread { thread_id, reply } => drop(reply.send(store.get_thread(&thread_id))),
        StoreCommand::GetThreadSummary { thread_id, reply } => drop(reply.send(store.get_thread_summary(&thread_id))),
        StoreCommand::SetTags { thread_id, actor_id, tags, reply } => {
            drop(reply.send(store.set_tags(&thread_id, &actor_id, &tags)));
        }
        StoreCommand::ThreadBoardId { thread_id, reply } => drop(reply.send(store.thread_board_id(&thread_id))),
        StoreCommand::AttachmentThreadId { attachment_id, reply } => {
            drop(reply.send(store.attachment_thread_id(&attachment_id)));
        }
        StoreCommand::SearchThreads { query, limit, reply } => drop(reply.send(store.search_threads(&query, limit))),
        StoreCommand::PostThread { request, reply } => {
            let result = store.post_thread_sequenced(&request);
            if let Ok((ref thread, seq)) = result {
                drop(events_tx.send(ThreadEvent {
                    seq,
                    thread_id: thread.summary.id.clone(),
                    created_at: thread.summary.created_at,
                    body: ThreadEventBody::ThreadPosted(thread.summary.clone()),
                }));
            }
            drop(reply.send(result.map(|(thread, _seq)| thread)));
        }
        StoreCommand::AddReply { request, reply } => {
            let result = store.add_reply(&request);
            if let Ok((ref msg, seq)) = result {
                drop(events_tx.send(ThreadEvent {
                    seq,
                    thread_id: msg.thread_id.clone(),
                    created_at: msg.created_at,
                    body: ThreadEventBody::ReplyPosted(msg.clone()),
                }));
            }
            drop(reply.send(result));
        }
        StoreCommand::SubmitVerdict { request, reply } => {
            let result = store.submit_verdict(&request);
            if let Ok(ref verdict) = result
                && let Ok(Some(thread_id)) = store.attachment_thread_id(&verdict.attachment_id)
            {
                drop(events_tx.send(ThreadEvent {
                    seq: verdict.seq,
                    thread_id,
                    created_at: verdict.resolved_at,
                    body: ThreadEventBody::AttachmentResolved(verdict.clone()),
                }));
            }
            drop(reply.send(result));
        }
        StoreCommand::EventsSince { cursor, limit, reply } => drop(reply.send(store.events_since(cursor, limit))),
        StoreCommand::VerdictsSince { cursor, limit, reply } => drop(reply.send(store.verdicts_since(cursor, limit))),
        StoreCommand::AckVerdicts { consumer, seq, updated_at, reply } => {
            drop(reply.send(store.ack_subscription(&consumer, seq, updated_at)));
        }
        StoreCommand::SubscriptionCheckpoint { consumer, reply } => {
            drop(reply.send(store.subscription_checkpoint(&consumer)));
        }
        StoreCommand::ListExternalLinks { bridge, reply } => drop(reply.send(store.list_external_links(&bridge))),
        StoreCommand::RecordExternalLink { link, reply } => drop(reply.send(store.record_external_link(&link))),
        StoreCommand::BridgeCursor { bridge, channel, reply } => {
            drop(reply.send(store.bridge_cursor(&bridge, &channel)));
        }
        StoreCommand::SetBridgeCursor { bridge, channel, cursor, reply } => {
            drop(reply.send(store.set_bridge_cursor(&bridge, &channel, &cursor)));
        }
        StoreCommand::PruneAttention { older_than_epoch_secs, reply } => {
            drop(reply.send(store.prune_high_frequency_attention(older_than_epoch_secs)));
        }
        StoreCommand::RankedFeed { board_id, filter, now_epoch_secs, reply } => {
            let outcome = compute_ranked_feed(store, board_id.as_ref(), filter, now_epoch_secs);
            drop(reply.send(outcome));
        }
        StoreCommand::AddReaction { target, actor_id, kind, created_at, reply } => {
            drop(reply.send(store.add_reaction(&target, &actor_id, kind, created_at).map(drop)));
        }
        StoreCommand::RecordEngagement { events, reply } => drop(reply.send(store.record_engagement(&events))),
        StoreCommand::ReadAttentionSince { cursor, limit, reply } => {
            drop(reply.send(store.read_attention_since(cursor, limit)));
        }
        StoreCommand::AckAttention { consumer, seq, updated_at, reply } => {
            drop(reply.send(store.ack_attention_checkpoint(&consumer, seq, updated_at)));
        }
        StoreCommand::ActiveWeights(reply) => drop(reply.send(store.active_weights().map(|a| a.weights))),
        StoreCommand::ProposeWeights { proposer_id, weights, rationale, based_on_seq, created_at, reply } => {
            drop(reply.send(store.propose_weights(&proposer_id, &weights, &rationale, based_on_seq, created_at)));
        }
        StoreCommand::ListProposals(reply) => drop(reply.send(store.list_weight_proposals())),
        StoreCommand::ResolveProposal { proposal_id, decision, resolved_at, reply } => {
            drop(reply.send(store.resolve_weight_proposal(&proposal_id, decision, resolved_at)));
        }
        StoreCommand::SaveSpec { request, reply } => drop(reply.send(store.save_spec(&request))),
        StoreCommand::GetSpec { spec_id, reply } => drop(reply.send(store.get_spec(&spec_id))),
        StoreCommand::LatestSpec { repo, issue, episode, reply } => {
            drop(reply.send(store.latest_spec(&repo, &issue, episode)));
        }
        StoreCommand::ReviseSpec { attachment_id, actor_id, actor_role, body, note, resolved_at, reply } => {
            let result = store.revise_spec_attachment(&attachment_id, &actor_id, actor_role, &body, &note, resolved_at);
            if let Ok((_, ref verdict)) = result
                && let Ok(Some(thread_id)) = store.attachment_thread_id(&verdict.attachment_id)
            {
                drop(events_tx.send(ThreadEvent {
                    seq: verdict.seq,
                    thread_id,
                    created_at: verdict.resolved_at,
                    body: ThreadEventBody::AttachmentResolved(verdict.clone()),
                }));
            }
            drop(reply.send(result));
        }
    }
}

fn compute_ranked_feed(
    store: &DiviningStore,
    board_id: Option<&BoardId>,
    filter: ThreadFilter,
    now_epoch_secs: u64,
) -> Result<Vec<RankedThread>> {
    let recent_since = now_epoch_secs.saturating_sub(RECENT_VELOCITY_WINDOW_SECS);
    let snapshots = store.load_rank_snapshots(board_id, filter, recent_since)?;
    let events = store.read_attention_since(Cursor::START, 0)?;
    let authors: BTreeMap<ThreadId, String> =
        snapshots.iter().map(|s| (s.summary.id.clone(), s.summary.author_id.clone())).collect();
    let signals = AttentionSignals::from_events(&events, &authors);
    let active = store.active_weights()?;
    let reads = store.operator_reads()?;
    let mut ranked = rank(&snapshots, &signals, &active.weights, now_epoch_secs);
    for thread in &mut ranked {
        thread.read_at = reads.get(&thread.summary.id).copied();
    }
    Ok(ranked)
}
