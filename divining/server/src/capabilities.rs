//! Attenuated Cap'n Proto capability implementations for the `divining` pillar.

use std::collections::BTreeSet;
use std::path::Path;

use capnp::capability::Rc;
use egregore_contracts::divining_capnp as dc;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::{BoardId, Cursor, MessageId, ThreadId};
use egregore_contracts::wire::{read_cursor, read_seq, read_thread_id, write_seq};
use egregore_divining_domain::{
    AttachmentId, AuthorRole, NewReply, NewVerdict, ProposalDecision, ReactionTarget, ThreadEvent, ThreadFilter,
};
use egregore_divining_rank::RankedThread;
use egregore_ipc::rpc::{UdsServerHandle, spawn_uds_server};
use egregore_ipc::uds::PrivateUnixListener;

use crate::wire::{
    capnp_err, from_capnp_reaction_kind, from_capnp_role, from_capnp_verdict_kind, read_new_engagement, read_new_spec,
    read_new_thread_request, read_tags, read_weights, text_str, write_board, write_detail, write_engagement,
    write_event, write_message, write_proposal, write_ranked, write_spec, write_summary, write_verdict, write_weights,
};
use crate::worker::StoreHandle;

/// Controls whether a `BoardPoster` capability may submit verdicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerdictPermission {
    Allowed,
    Denied,
}

/// Scope restricting a `BoardPoster` or `ThreadSubscription` capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadScope {
    All,
    Threads(BTreeSet<ThreadId>),
}

impl ThreadScope {
    /// Checks whether the scope covers `thread_id`.
    fn permits(&self, thread_id: &ThreadId) -> bool {
        match self {
            Self::All => true,
            Self::Threads(allowed) => allowed.contains(thread_id),
        }
    }
}

/// Builds an unrestricted `DiviningService` client backed by `handle`.
#[must_use]
pub fn service_client(handle: StoreHandle) -> dc::divining_service::Client {
    capnp_rpc::new_client(DiviningServiceServer { handle })
}

/// Builds an attenuated `BoardPoster` capability pinned to optional `agent_id` and `board_scope`.
#[must_use]
pub fn board_poster_client(
    handle: StoreHandle,
    pinned_agent_id: Option<String>,
    board_scope: Option<BoardId>,
    verdicts: VerdictPermission,
) -> dc::board_poster::Client {
    capnp_rpc::new_client(BoardPosterServer { handle, pinned_agent_id, pinned_role: None, board_scope, verdicts })
}

/// Builds the `BoardPoster` a servitor holds: every post, reply, and spec carries `agent_id` as a servitor, and it
/// cannot submit verdicts.
fn identity_poster_client(handle: StoreHandle, identity: &BoardIdentity) -> dc::board_poster::Client {
    capnp_rpc::new_client(BoardPosterServer {
        handle,
        pinned_agent_id: Some(identity.name.clone()),
        pinned_role: Some(identity.role),
        board_scope: None,
        verdicts: identity.verdicts,
    })
}

/// Builds a `BoardReader` capability backed by `handle`.
#[must_use]
pub fn board_reader_client(handle: StoreHandle) -> dc::board_reader::Client {
    capnp_rpc::new_client(BoardReaderServer { handle })
}

/// Builds an attenuated `ThreadSubscription` capability restricted to `scope`.
#[must_use]
pub fn thread_subscription_client(handle: StoreHandle, scope: ThreadScope) -> dc::thread_subscription::Client {
    capnp_rpc::new_client(ThreadSubscriptionServer { handle, scope })
}

/// Builds a `FeedViewer` capability backed by `handle`.
#[must_use]
pub fn feed_viewer_client(handle: StoreHandle) -> dc::feed_viewer::Client {
    capnp_rpc::new_client(FeedViewerServer { handle })
}

/// Builds a read-only `AttentionLogReader` capability backed by `handle`.
#[must_use]
pub fn attention_log_reader_client(handle: StoreHandle) -> dc::attention_log_reader::Client {
    capnp_rpc::new_client(AttentionLogReaderServer { handle })
}

/// Builds a `RankWeightProposer` capability (pending proposals only, never mutating active weights).
#[must_use]
pub fn rank_weight_proposer_client(handle: StoreHandle) -> dc::rank_weight_proposer::Client {
    capnp_rpc::new_client(RankWeightProposerServer { handle })
}

/// Binds an owner-only Unix domain socket at `socket_path` serving `DiviningService`.
///
/// # Errors
///
/// Returns [`Error::Config`] or [`Error::Io`] if binding the private listener fails.
pub fn spawn_divining_uds_server(socket_path: &Path, handle: StoreHandle) -> Result<UdsServerHandle> {
    let listener = PrivateUnixListener::bind(socket_path)?;
    Ok(spawn_uds_server(listener, move |_peer| service_client(handle.clone()).client))
}

/// Binds an owner-only Unix domain socket at `socket_path` serving the `DiviningService` one agent may use: a
/// `BoardPoster` pinned to `agent_id` and a `ThreadSubscription` on the threads it started. Every other capability
/// is refused.
///
/// # Errors
///
/// Returns [`Error::Config`] or [`Error::Io`] if binding the private listener fails.
pub fn spawn_agent_uds_server(
    socket_path: &Path,
    handle: StoreHandle,
    identity: BoardIdentity,
) -> Result<UdsServerHandle> {
    let listener = PrivateUnixListener::bind(socket_path)?;
    Ok(spawn_uds_server(listener, move |_peer| {
        let service: dc::divining_service::Client =
            capnp_rpc::new_client(AgentServiceServer { handle: handle.clone(), identity: identity.clone() });
        service.client
    }))
}

/// Who an agent socket speaks for: every post and reply through it carries this name and role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardIdentity {
    name: String,
    role: AuthorRole,
    verdicts: VerdictPermission,
}

impl BoardIdentity {
    /// Returns a servitor's identity, which can post and reply but not resolve attachments.
    #[must_use]
    pub const fn servitor(name: String) -> Self {
        Self { name, role: AuthorRole::Servitor, verdicts: VerdictPermission::Denied }
    }

    /// Returns the aeon's identity, which can also record verdicts the operator gives it in chat.
    #[must_use]
    pub const fn aeon(name: String) -> Self {
        Self { name, role: AuthorRole::Aeon, verdicts: VerdictPermission::Allowed }
    }
}

/// The `DiviningService` behind an agent's own socket. It reads the whole board and posts only as its identity. It
/// grants none of the operator's capabilities, so an agent cannot record engagement, read attention, or propose weights.
struct AgentServiceServer {
    handle: StoreHandle,
    identity: BoardIdentity,
}

impl AgentServiceServer {
    fn refuse(capability: &str) -> capnp::Error {
        capnp::Error::failed(format!(
            "an agent socket grants BoardReader, BoardPoster, and ThreadSubscription, not {capability}"
        ))
    }
}

impl dc::divining_service::Server for AgentServiceServer {
    async fn board_reader(
        self: Rc<Self>,
        _params: dc::divining_service::BoardReaderParams,
        mut results: dc::divining_service::BoardReaderResults,
    ) -> capnp::Result<()> {
        results.get().set_reader(board_reader_client(self.handle.clone()));
        Ok(())
    }

    async fn board_poster(
        self: Rc<Self>,
        _params: dc::divining_service::BoardPosterParams,
        mut results: dc::divining_service::BoardPosterResults,
    ) -> capnp::Result<()> {
        results.get().set_poster(identity_poster_client(self.handle.clone(), &self.identity));
        Ok(())
    }

    async fn thread_subscription(
        self: Rc<Self>,
        _params: dc::divining_service::ThreadSubscriptionParams,
        mut results: dc::divining_service::ThreadSubscriptionResults,
    ) -> capnp::Result<()> {
        results.get().set_subscription(thread_subscription_client(self.handle.clone(), ThreadScope::All));
        Ok(())
    }

    async fn feed_viewer(
        self: Rc<Self>,
        _params: dc::divining_service::FeedViewerParams,
        _results: dc::divining_service::FeedViewerResults,
    ) -> capnp::Result<()> {
        Err(Self::refuse("FeedViewer"))
    }

    async fn attention_log_reader(
        self: Rc<Self>,
        _params: dc::divining_service::AttentionLogReaderParams,
        _results: dc::divining_service::AttentionLogReaderResults,
    ) -> capnp::Result<()> {
        Err(Self::refuse("AttentionLogReader"))
    }

    async fn rank_weight_proposer(
        self: Rc<Self>,
        _params: dc::divining_service::RankWeightProposerParams,
        _results: dc::divining_service::RankWeightProposerResults,
    ) -> capnp::Result<()> {
        Err(Self::refuse("RankWeightProposer"))
    }
}

struct DiviningServiceServer {
    handle: StoreHandle,
}

impl dc::divining_service::Server for DiviningServiceServer {
    async fn board_reader(
        self: Rc<Self>,
        _params: dc::divining_service::BoardReaderParams,
        mut results: dc::divining_service::BoardReaderResults,
    ) -> capnp::Result<()> {
        results.get().set_reader(board_reader_client(self.handle.clone()));
        Ok(())
    }

    async fn board_poster(
        self: Rc<Self>,
        params: dc::divining_service::BoardPosterParams,
        mut results: dc::divining_service::BoardPosterResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let agent_raw = text_str(p.get_agent_id()?).map_err(|e| capnp_err(&e))?;
        let board_raw = text_str(p.get_board_scope()?).map_err(|e| capnp_err(&e))?;
        let pinned_agent = (!agent_raw.trim().is_empty()).then(|| agent_raw.trim().to_owned());
        let board_scope =
            (!board_raw.trim().is_empty()).then(|| BoardId::parse(board_raw)).transpose().map_err(|e| capnp_err(&e))?;
        let verdicts = if p.get_allow_verdicts() { VerdictPermission::Allowed } else { VerdictPermission::Denied };
        results.get().set_poster(board_poster_client(self.handle.clone(), pinned_agent, board_scope, verdicts));
        Ok(())
    }

    async fn thread_subscription(
        self: Rc<Self>,
        params: dc::divining_service::ThreadSubscriptionParams,
        mut results: dc::divining_service::ThreadSubscriptionResults,
    ) -> capnp::Result<()> {
        let allowed = params.get()?.get_allowed_threads()?;
        let scope = if allowed.is_empty() {
            ThreadScope::All
        } else {
            let mut set = BTreeSet::new();
            for item in allowed {
                set.insert(ThreadId::parse(text_str(item?).map_err(|e| capnp_err(&e))?).map_err(|e| capnp_err(&e))?);
            }
            ThreadScope::Threads(set)
        };
        results.get().set_subscription(thread_subscription_client(self.handle.clone(), scope));
        Ok(())
    }

    async fn feed_viewer(
        self: Rc<Self>,
        _params: dc::divining_service::FeedViewerParams,
        mut results: dc::divining_service::FeedViewerResults,
    ) -> capnp::Result<()> {
        results.get().set_viewer(feed_viewer_client(self.handle.clone()));
        Ok(())
    }

    async fn attention_log_reader(
        self: Rc<Self>,
        _params: dc::divining_service::AttentionLogReaderParams,
        mut results: dc::divining_service::AttentionLogReaderResults,
    ) -> capnp::Result<()> {
        results.get().set_reader(attention_log_reader_client(self.handle.clone()));
        Ok(())
    }

    async fn rank_weight_proposer(
        self: Rc<Self>,
        _params: dc::divining_service::RankWeightProposerParams,
        mut results: dc::divining_service::RankWeightProposerResults,
    ) -> capnp::Result<()> {
        results.get().set_proposer(rank_weight_proposer_client(self.handle.clone()));
        Ok(())
    }
}

struct BoardPosterServer {
    handle: StoreHandle,
    pinned_agent_id: Option<String>,
    pinned_role: Option<AuthorRole>,
    board_scope: Option<BoardId>,
    verdicts: VerdictPermission,
}

impl dc::board_poster::Server for BoardPosterServer {
    async fn post_thread(
        self: Rc<Self>,
        params: dc::board_poster::PostThreadParams,
        mut results: dc::board_poster::PostThreadResults,
    ) -> capnp::Result<()> {
        let mut req = read_new_thread_request(params.get()?.get_request()?).map_err(|e| capnp_err(&e))?;
        if let Some(expected_board) = &self.board_scope
            && &req.board_id != expected_board
        {
            return Err(capnp_err(&Error::Validation(format!(
                "poster capability scoped to board `{expected_board}`, cannot post to `{}`",
                req.board_id
            ))));
        }
        if let Some(agent_id) = &self.pinned_agent_id {
            req.author_id.clone_from(agent_id);
        }
        if let Some(role) = self.pinned_role {
            req.author_role = role;
        }
        let detail = self.handle.post_thread(req).await.map_err(|e| capnp_err(&e))?;
        write_detail(results.get().init_thread(), &detail);
        Ok(())
    }

    async fn reply(
        self: Rc<Self>,
        params: dc::board_poster::ReplyParams,
        mut results: dc::board_poster::ReplyResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let thread_id = read_thread_id(p.get_thread_id()?).map_err(|e| capnp_err(&e))?;
        if let Some(expected_board) = &self.board_scope {
            let actual = self.handle.thread_board_id(thread_id.clone()).await.map_err(|e| capnp_err(&e))?;
            if actual.as_ref() != Some(expected_board) {
                return Err(capnp_err(&Error::Validation(format!(
                    "poster capability scoped to board `{expected_board}`, cannot reply on thread `{thread_id}`"
                ))));
            }
        }
        let parent_raw = text_str(p.get_parent_message_id()?).map_err(|e| capnp_err(&e))?;
        let author_raw = text_str(p.get_author_id()?).map_err(|e| capnp_err(&e))?;
        let author_id = self.pinned_agent_id.clone().unwrap_or_else(|| author_raw.to_owned());
        let (msg, _seq) = self
            .handle
            .add_reply(NewReply {
                id: None,
                thread_id,
                parent_message_id: (!parent_raw.is_empty())
                    .then(|| MessageId::parse(parent_raw))
                    .transpose()
                    .map_err(|e| capnp_err(&e))?,
                author_id,
                author_role: self.pinned_role.unwrap_or(from_capnp_role(p.get_author_role()?)),
                body: text_str(p.get_body()?).map_err(|e| capnp_err(&e))?.to_owned(),
                created_at: p.get_created_at(),
            })
            .await
            .map_err(|e| capnp_err(&e))?;
        write_message(results.get().init_message(), &msg);
        Ok(())
    }

    async fn set_tags(
        self: Rc<Self>,
        params: dc::board_poster::SetTagsParams,
        mut results: dc::board_poster::SetTagsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let thread_id = read_thread_id(p.get_thread_id()?).map_err(|e| capnp_err(&e))?;
        let actor_raw = text_str(p.get_actor_id()?).map_err(|e| capnp_err(&e))?;
        let actor_id = self.pinned_agent_id.clone().unwrap_or_else(|| actor_raw.to_owned());
        let tags = read_tags(p.get_tags()?).map_err(|e| capnp_err(&e))?;
        let summary = self.handle.set_tags(thread_id, actor_id, tags).await.map_err(|e| capnp_err(&e))?;
        write_summary(results.get().init_thread(), &summary);
        Ok(())
    }

    async fn submit_verdict(
        self: Rc<Self>,
        params: dc::board_poster::SubmitVerdictParams,
        mut results: dc::board_poster::SubmitVerdictResults,
    ) -> capnp::Result<()> {
        if self.verdicts == VerdictPermission::Denied {
            return Err(capnp_err(&Error::Validation(
                "this BoardPoster capability is not permitted to submit verdicts".to_owned(),
            )));
        }
        let p = params.get()?;
        let attachment_id = AttachmentId::parse(text_str(p.get_attachment_id()?).map_err(|e| capnp_err(&e))?)
            .map_err(|e| capnp_err(&e))?;
        if let Some(expected_board) = &self.board_scope {
            let tid =
                self.handle.attachment_thread_id(attachment_id.clone()).await.map_err(|e| capnp_err(&e))?.ok_or_else(
                    || capnp_err(&Error::Validation(format!("attachment `{attachment_id}` was not found"))),
                )?;
            let actual = self.handle.thread_board_id(tid).await.map_err(|e| capnp_err(&e))?;
            if actual.as_ref() != Some(expected_board) {
                return Err(capnp_err(&Error::Validation(format!(
                    "poster capability scoped to board `{expected_board}`, cannot resolve `{attachment_id}`"
                ))));
            }
        }
        let choice_raw = text_str(p.get_choice()?).map_err(|e| capnp_err(&e))?;
        let actor_raw = text_str(p.get_actor_id()?).map_err(|e| capnp_err(&e))?;
        let resolved = self
            .handle
            .submit_verdict(NewVerdict {
                attachment_id,
                actor_id: self.pinned_agent_id.clone().unwrap_or_else(|| actor_raw.to_owned()),
                actor_role: self.pinned_role.unwrap_or(from_capnp_role(p.get_actor_role()?)),
                verdict: from_capnp_verdict_kind(p.get_verdict()?),
                choice: (!choice_raw.is_empty()).then(|| choice_raw.to_owned()),
                note: text_str(p.get_note()?).map_err(|e| capnp_err(&e))?.to_owned(),
                message_id: None,
                resolved_at: p.get_resolved_at(),
            })
            .await
            .map_err(|e| capnp_err(&e))?;
        write_verdict(results.get().init_resolved(), &resolved);
        Ok(())
    }

    async fn save_spec(
        self: Rc<Self>,
        params: dc::board_poster::SaveSpecParams,
        mut results: dc::board_poster::SaveSpecResults,
    ) -> capnp::Result<()> {
        let mut req = read_new_spec(params.get()?.get_request()?).map_err(|e| capnp_err(&e))?;
        if let Some(agent_id) = &self.pinned_agent_id {
            req.author_id.clone_from(agent_id);
        }
        let saved = self.handle.save_spec(req).await.map_err(|e| capnp_err(&e))?;
        write_spec(results.get().init_spec(), &saved);
        Ok(())
    }
}

struct BoardReaderServer {
    handle: StoreHandle,
}

impl dc::board_reader::Server for BoardReaderServer {
    async fn ranked_feed(
        self: Rc<Self>,
        params: dc::board_reader::RankedFeedParams,
        mut results: dc::board_reader::RankedFeedResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let filter = if p.get_include_resolved() { ThreadFilter::All } else { ThreadFilter::OpenOnly };
        let ranked = ranked_feed(&self.handle, p.get_board_id()?, filter, p.get_now_epoch_secs()).await?;
        write_ranked_list(results.get().init_threads(list_len(&ranked)), &ranked);
        Ok(())
    }

    async fn list_boards(
        self: Rc<Self>,
        _params: dc::board_reader::ListBoardsParams,
        mut results: dc::board_reader::ListBoardsResults,
    ) -> capnp::Result<()> {
        let boards = self.handle.list_boards().await.map_err(|e| capnp_err(&e))?;
        let len = u32::try_from(boards.len()).unwrap_or(u32::MAX);
        let mut out = results.get().init_boards(len);
        for (idx, board) in boards.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_board(out.reborrow().get(i), board);
            }
        }
        Ok(())
    }

    async fn list_threads(
        self: Rc<Self>,
        params: dc::board_reader::ListThreadsParams,
        mut results: dc::board_reader::ListThreadsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let board_raw = text_str(p.get_board_id()?).map_err(|e| capnp_err(&e))?;
        let board_id =
            (!board_raw.trim().is_empty()).then(|| BoardId::parse(board_raw)).transpose().map_err(|e| capnp_err(&e))?;
        let filter = if p.get_include_resolved() { ThreadFilter::All } else { ThreadFilter::OpenOnly };
        let threads = self.handle.list_threads(board_id, filter).await.map_err(|e| capnp_err(&e))?;
        let len = u32::try_from(threads.len()).unwrap_or(u32::MAX);
        let mut out = results.get().init_threads(len);
        for (idx, summary) in threads.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_summary(out.reborrow().get(i), summary);
            }
        }
        Ok(())
    }

    async fn get_thread(
        self: Rc<Self>,
        params: dc::board_reader::GetThreadParams,
        mut results: dc::board_reader::GetThreadResults,
    ) -> capnp::Result<()> {
        let tid = read_thread_id(params.get()?.get_thread_id()?).map_err(|e| capnp_err(&e))?;
        let detail = self
            .handle
            .get_thread(tid.clone())
            .await
            .map_err(|e| capnp_err(&e))?
            .ok_or_else(|| capnp_err(&Error::Validation(format!("thread `{tid}` was not found"))))?;
        write_detail(results.get().init_thread(), &detail);
        Ok(())
    }

    async fn search_threads(
        self: Rc<Self>,
        params: dc::board_reader::SearchThreadsParams,
        mut results: dc::board_reader::SearchThreadsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let query = text_str(p.get_query()?).map_err(|e| capnp_err(&e))?.to_owned();
        let threads = self.handle.search_threads(query, p.get_limit()).await.map_err(|e| capnp_err(&e))?;
        let len = u32::try_from(threads.len()).unwrap_or(u32::MAX);
        let mut out = results.get().init_threads(len);
        for (idx, summary) in threads.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_summary(out.reborrow().get(i), summary);
            }
        }
        Ok(())
    }

    async fn get_spec(
        self: Rc<Self>,
        params: dc::board_reader::GetSpecParams,
        mut results: dc::board_reader::GetSpecResults,
    ) -> capnp::Result<()> {
        let spec_id = text_str(params.get()?.get_spec_id()?).map_err(|e| capnp_err(&e))?.to_owned();
        match self.handle.get_spec(spec_id).await.map_err(|e| capnp_err(&e))? {
            Some(spec) => {
                let mut res = results.get();
                res.set_found(true);
                write_spec(res.init_spec(), &spec);
            }
            None => results.get().set_found(false),
        }
        Ok(())
    }

    async fn latest_spec(
        self: Rc<Self>,
        params: dc::board_reader::LatestSpecParams,
        mut results: dc::board_reader::LatestSpecResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let repo = text_str(p.get_repo()?).map_err(|e| capnp_err(&e))?.to_owned();
        let issue = text_str(p.get_issue()?).map_err(|e| capnp_err(&e))?.to_owned();
        let episode = p.get_has_episode().then_some(p.get_episode());
        match self.handle.latest_spec(repo, issue, episode).await.map_err(|e| capnp_err(&e))? {
            Some(spec) => {
                let mut res = results.get();
                res.set_found(true);
                write_spec(res.init_spec(), &spec);
            }
            None => results.get().set_found(false),
        }
        Ok(())
    }
}

struct ThreadSubscriptionServer {
    handle: StoreHandle,
    scope: ThreadScope,
}

impl dc::thread_subscription::Server for ThreadSubscriptionServer {
    async fn events_since(
        self: Rc<Self>,
        params: dc::thread_subscription::EventsSinceParams,
        mut results: dc::thread_subscription::EventsSinceResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let cursor = read_cursor(p.get_cursor()?);
        let mut events: Vec<ThreadEvent> = Vec::new();
        for ev in self.handle.events_since(cursor, p.get_limit()).await.map_err(|e| capnp_err(&e))? {
            if self.scope.permits(&ev.thread_id) {
                events.push(ev);
            }
        }
        let len = u32::try_from(events.len()).unwrap_or(u32::MAX);
        let mut out = results.get().init_events(len);
        for (idx, ev) in events.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_event(out.reborrow().get(i), ev);
            }
        }
        Ok(())
    }

    async fn subscribe_since(
        self: Rc<Self>,
        params: dc::thread_subscription::SubscribeSinceParams,
        _results: dc::thread_subscription::SubscribeSinceResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let cursor = read_cursor(p.get_cursor()?);
        let sink = p.get_sink()?;

        // Subscribe before replaying so events committed during replay are not missed.
        let mut live_rx = self.handle.subscribe_events();
        let replayed = self.handle.events_since(cursor, 0).await.map_err(|e| capnp_err(&e))?;
        let mut last_seq = cursor.after_seq();
        for ev in replayed {
            if !self.scope.permits(&ev.thread_id) {
                continue;
            }
            let mut req = sink.on_event_request();
            write_event(req.get().init_event(), &ev);
            req.send().promise.await?;
            last_seq = last_seq.max(ev.seq.value());
        }

        let scope = self.scope.clone();
        drop(tokio::task::spawn_local(async move {
            while let Ok(ev) = live_rx.recv().await {
                if ev.seq.value() <= last_seq || !scope.permits(&ev.thread_id) {
                    continue;
                }
                let mut req = sink.on_event_request();
                write_event(req.get().init_event(), &ev);
                if req.send().promise.await.is_err() {
                    break;
                }
                last_seq = ev.seq.value();
            }
        }));
        Ok(())
    }

    async fn unresolved_verdicts_since(
        self: Rc<Self>,
        params: dc::thread_subscription::UnresolvedVerdictsSinceParams,
        mut results: dc::thread_subscription::UnresolvedVerdictsSinceResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let cursor = read_cursor(p.get_cursor()?);
        let all = self.handle.verdicts_since(cursor, p.get_limit()).await.map_err(|e| capnp_err(&e))?;
        let mut filtered = Vec::new();
        for v in all {
            if let Some(tid) =
                self.handle.attachment_thread_id(v.attachment_id.clone()).await.map_err(|e| capnp_err(&e))?
                && self.scope.permits(&tid)
            {
                filtered.push(v);
            }
        }
        let len = u32::try_from(filtered.len()).unwrap_or(u32::MAX);
        let mut out = results.get().init_verdicts(len);
        for (idx, v) in filtered.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_verdict(out.reborrow().get(i), v);
            }
        }
        Ok(())
    }

    async fn ack_verdicts(
        self: Rc<Self>,
        params: dc::thread_subscription::AckVerdictsParams,
        _results: dc::thread_subscription::AckVerdictsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let consumer = text_str(p.get_consumer()?).map_err(|e| capnp_err(&e))?.to_owned();
        let seq = read_seq(p.get_seq()?);
        self.handle.ack_verdicts(consumer, seq, 0).await.map_err(|e| capnp_err(&e))?;
        Ok(())
    }
}

struct FeedViewerServer {
    handle: StoreHandle,
}

impl dc::feed_viewer::Server for FeedViewerServer {
    async fn ranked_feed(
        self: Rc<Self>,
        params: dc::feed_viewer::RankedFeedParams,
        mut results: dc::feed_viewer::RankedFeedResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let filter = if p.get_include_resolved() { ThreadFilter::All } else { ThreadFilter::OpenOnly };
        let ranked = ranked_feed(&self.handle, p.get_board_id()?, filter, p.get_now_epoch_secs()).await?;
        write_ranked_list(results.get().init_threads(list_len(&ranked)), &ranked);
        Ok(())
    }

    async fn get_thread(
        self: Rc<Self>,
        params: dc::feed_viewer::GetThreadParams,
        mut results: dc::feed_viewer::GetThreadResults,
    ) -> capnp::Result<()> {
        let tid = read_thread_id(params.get()?.get_thread_id()?).map_err(|e| capnp_err(&e))?;
        let detail = self
            .handle
            .get_thread(tid.clone())
            .await
            .map_err(|e| capnp_err(&e))?
            .ok_or_else(|| capnp_err(&Error::Validation(format!("thread `{tid}` was not found"))))?;
        write_detail(results.get().init_thread(), &detail);
        Ok(())
    }

    async fn reply(
        self: Rc<Self>,
        params: dc::feed_viewer::ReplyParams,
        mut results: dc::feed_viewer::ReplyResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let thread_id = read_thread_id(p.get_thread_id()?).map_err(|e| capnp_err(&e))?;
        let parent_raw = text_str(p.get_parent_message_id()?).map_err(|e| capnp_err(&e))?;
        let (msg, _seq) = self
            .handle
            .add_reply(NewReply {
                id: None,
                thread_id,
                parent_message_id: (!parent_raw.is_empty())
                    .then(|| MessageId::parse(parent_raw))
                    .transpose()
                    .map_err(|e| capnp_err(&e))?,
                author_id: text_str(p.get_author_id()?).map_err(|e| capnp_err(&e))?.to_owned(),
                author_role: from_capnp_role(p.get_author_role()?),
                body: text_str(p.get_body()?).map_err(|e| capnp_err(&e))?.to_owned(),
                created_at: p.get_created_at(),
            })
            .await
            .map_err(|e| capnp_err(&e))?;
        write_message(results.get().init_message(), &msg);
        Ok(())
    }

    async fn submit_verdict(
        self: Rc<Self>,
        params: dc::feed_viewer::SubmitVerdictParams,
        mut results: dc::feed_viewer::SubmitVerdictResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let choice_raw = text_str(p.get_choice()?).map_err(|e| capnp_err(&e))?;
        let resolved = self
            .handle
            .submit_verdict(NewVerdict {
                attachment_id: AttachmentId::parse(text_str(p.get_attachment_id()?).map_err(|e| capnp_err(&e))?)
                    .map_err(|e| capnp_err(&e))?,
                actor_id: text_str(p.get_actor_id()?).map_err(|e| capnp_err(&e))?.to_owned(),
                actor_role: from_capnp_role(p.get_actor_role()?),
                verdict: from_capnp_verdict_kind(p.get_verdict()?),
                choice: (!choice_raw.is_empty()).then(|| choice_raw.to_owned()),
                note: text_str(p.get_note()?).map_err(|e| capnp_err(&e))?.to_owned(),
                message_id: None,
                resolved_at: p.get_resolved_at(),
            })
            .await
            .map_err(|e| capnp_err(&e))?;
        write_verdict(results.get().init_resolved(), &resolved);
        Ok(())
    }

    async fn set_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::SetReactionParams,
        _results: dc::feed_viewer::SetReactionResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let tid_raw = text_str(p.get_thread_id()?).map_err(|e| capnp_err(&e))?;
        let mid_raw = text_str(p.get_message_id()?).map_err(|e| capnp_err(&e))?;
        let target = match (!tid_raw.is_empty(), !mid_raw.is_empty()) {
            (true, false) => ReactionTarget::Thread(ThreadId::parse(tid_raw).map_err(|e| capnp_err(&e))?),
            (false, true) => ReactionTarget::Message(MessageId::parse(mid_raw).map_err(|e| capnp_err(&e))?),
            _ => {
                return Err(capnp_err(&Error::Validation(
                    "reaction must target exactly one of threadId or messageId".to_owned(),
                )));
            }
        };
        self.handle
            .add_reaction(
                target,
                text_str(p.get_actor_id()?).map_err(|e| capnp_err(&e))?.to_owned(),
                from_capnp_reaction_kind(p.get_kind()?),
                p.get_created_at(),
            )
            .await
            .map_err(|e| capnp_err(&e))?;
        Ok(())
    }

    async fn record_engagement(
        self: Rc<Self>,
        params: dc::feed_viewer::RecordEngagementParams,
        mut results: dc::feed_viewer::RecordEngagementResults,
    ) -> capnp::Result<()> {
        let mut events = Vec::new();
        for ev in params.get()?.get_events()? {
            events.push(read_new_engagement(ev).map_err(|e| capnp_err(&e))?);
        }
        let last_seq = self.handle.record_engagement(events).await.map_err(|e| capnp_err(&e))?;
        write_seq(results.get().init_last_seq(), last_seq);
        Ok(())
    }

    async fn list_proposals(
        self: Rc<Self>,
        _params: dc::feed_viewer::ListProposalsParams,
        mut results: dc::feed_viewer::ListProposalsResults,
    ) -> capnp::Result<()> {
        let proposals = self.handle.list_proposals().await.map_err(|e| capnp_err(&e))?;
        let len = u32::try_from(proposals.len()).unwrap_or(u32::MAX);
        let mut out = results.get().init_proposals(len);
        for (idx, p) in proposals.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_proposal(out.reborrow().get(i), p);
            }
        }
        Ok(())
    }

    async fn resolve_proposal(
        self: Rc<Self>,
        params: dc::feed_viewer::ResolveProposalParams,
        mut results: dc::feed_viewer::ResolveProposalResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let decision = if p.get_approve() { ProposalDecision::Approve } else { ProposalDecision::Reject };
        let resolved = self
            .handle
            .resolve_proposal(
                text_str(p.get_proposal_id()?).map_err(|e| capnp_err(&e))?.to_owned(),
                decision,
                p.get_resolved_at(),
            )
            .await
            .map_err(|e| capnp_err(&e))?;
        write_proposal(results.get().init_proposal(), &resolved);
        Ok(())
    }

    async fn get_spec(
        self: Rc<Self>,
        params: dc::feed_viewer::GetSpecParams,
        mut results: dc::feed_viewer::GetSpecResults,
    ) -> capnp::Result<()> {
        let spec_id = text_str(params.get()?.get_spec_id()?).map_err(|e| capnp_err(&e))?.to_owned();
        match self.handle.get_spec(spec_id).await.map_err(|e| capnp_err(&e))? {
            Some(spec) => {
                let mut res = results.get();
                res.set_found(true);
                write_spec(res.init_spec(), &spec);
            }
            None => results.get().set_found(false),
        }
        Ok(())
    }

    async fn revise_spec(
        self: Rc<Self>,
        params: dc::feed_viewer::ReviseSpecParams,
        mut results: dc::feed_viewer::ReviseSpecResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let attachment_id = AttachmentId::parse(text_str(p.get_attachment_id()?).map_err(|e| capnp_err(&e))?)
            .map_err(|e| capnp_err(&e))?;
        let actor_id = text_str(p.get_actor_id()?).map_err(|e| capnp_err(&e))?.to_owned();
        let actor_role = from_capnp_role(p.get_actor_role()?);
        let body = text_str(p.get_body()?).map_err(|e| capnp_err(&e))?.to_owned();
        let note = text_str(p.get_note()?).map_err(|e| capnp_err(&e))?.to_owned();
        let (spec, resolved) = self
            .handle
            .revise_spec(attachment_id, actor_id, actor_role, body, note, p.get_resolved_at())
            .await
            .map_err(|e| capnp_err(&e))?;
        let mut res = results.get();
        write_spec(res.reborrow().init_spec(), &spec);
        write_verdict(res.init_resolved(), &resolved);
        Ok(())
    }
}

struct AttentionLogReaderServer {
    handle: StoreHandle,
}

impl dc::attention_log_reader::Server for AttentionLogReaderServer {
    async fn read_since(
        self: Rc<Self>,
        params: dc::attention_log_reader::ReadSinceParams,
        mut results: dc::attention_log_reader::ReadSinceResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let cursor: Cursor = read_cursor(p.get_cursor()?);
        let events = self.handle.read_attention_since(cursor, p.get_limit()).await.map_err(|e| capnp_err(&e))?;
        let len = u32::try_from(events.len()).unwrap_or(u32::MAX);
        let mut out = results.get().init_events(len);
        for (idx, ev) in events.iter().enumerate() {
            if let Ok(i) = u32::try_from(idx) {
                write_engagement(out.reborrow().get(i), ev);
            }
        }
        Ok(())
    }

    async fn ack_checkpoint(
        self: Rc<Self>,
        params: dc::attention_log_reader::AckCheckpointParams,
        _results: dc::attention_log_reader::AckCheckpointResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let consumer = text_str(p.get_consumer()?).map_err(|e| capnp_err(&e))?.to_owned();
        let seq = read_seq(p.get_seq()?);
        self.handle.ack_attention(consumer, seq, 0).await.map_err(|e| capnp_err(&e))?;
        Ok(())
    }

    async fn get_thread_metadata(
        self: Rc<Self>,
        params: dc::attention_log_reader::GetThreadMetadataParams,
        mut results: dc::attention_log_reader::GetThreadMetadataResults,
    ) -> capnp::Result<()> {
        let tid = read_thread_id(params.get()?.get_thread_id()?).map_err(|e| capnp_err(&e))?;
        let summary = self
            .handle
            .get_thread_summary(tid.clone())
            .await
            .map_err(|e| capnp_err(&e))?
            .ok_or_else(|| capnp_err(&Error::Validation(format!("thread `{tid}` was not found"))))?;
        write_summary(results.get().init_summary(), &summary);
        Ok(())
    }
}

struct RankWeightProposerServer {
    handle: StoreHandle,
}

impl dc::rank_weight_proposer::Server for RankWeightProposerServer {
    async fn active_weights(
        self: Rc<Self>,
        _params: dc::rank_weight_proposer::ActiveWeightsParams,
        mut results: dc::rank_weight_proposer::ActiveWeightsResults,
    ) -> capnp::Result<()> {
        let weights = self.handle.active_weights().await.map_err(|e| capnp_err(&e))?;
        write_weights(results.get().init_weights(), &weights);
        Ok(())
    }

    async fn propose_weights(
        self: Rc<Self>,
        params: dc::rank_weight_proposer::ProposeWeightsParams,
        mut results: dc::rank_weight_proposer::ProposeWeightsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let proposal = self
            .handle
            .propose_weights(
                text_str(p.get_proposer_id()?).map_err(|e| capnp_err(&e))?.to_owned(),
                read_weights(p.get_weights()?),
                text_str(p.get_rationale()?).map_err(|e| capnp_err(&e))?.to_owned(),
                read_seq(p.get_based_on_seq()?),
                p.get_created_at(),
            )
            .await
            .map_err(|e| capnp_err(&e))?;
        write_proposal(results.get().init_proposal(), &proposal);
        Ok(())
    }
}

/// Ranks the threads of `board_raw` (every board when blank) for `FeedViewer` and `BoardReader` alike.
async fn ranked_feed(
    handle: &StoreHandle,
    board_raw: capnp::text::Reader<'_>,
    filter: ThreadFilter,
    now_epoch_secs: u64,
) -> capnp::Result<Vec<RankedThread>> {
    let board_raw = text_str(board_raw).map_err(|e| capnp_err(&e))?;
    let board_id =
        (!board_raw.trim().is_empty()).then(|| BoardId::parse(board_raw)).transpose().map_err(|e| capnp_err(&e))?;
    handle.ranked_feed(board_id, filter, now_epoch_secs).await.map_err(|e| capnp_err(&e))
}

fn write_ranked_list(mut out: capnp::struct_list::Builder<'_, dc::ranked_thread::Owned>, ranked: &[RankedThread]) {
    for (idx, item) in ranked.iter().enumerate() {
        if let Ok(i) = u32::try_from(idx) {
            write_ranked(out.reborrow().get(i), item);
        }
    }
}

fn list_len<T>(items: &[T]) -> u32 {
    u32::try_from(items.len()).unwrap_or(u32::MAX)
}
