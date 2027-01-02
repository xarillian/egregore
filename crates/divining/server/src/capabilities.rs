//! Attenuated Cap'n Proto capability implementations for the `divining` subsystem.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use capnp::capability::Rc;
use egregore_contracts::common_capnp::thread_id;
use egregore_contracts::divining_capnp as dc;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::factory_capnp::{issue_desk, snag_desk, transcript_desk, usage_desk, worktree_desk};
use egregore_contracts::ids::{BoardId, Cursor, MessageId, ThreadId};
use egregore_contracts::operator_name;
use egregore_contracts::wire::work::work_reaction_from_wire;
use egregore_contracts::wire::{
    list_len, read_cursor, read_seq, read_texts, read_thread_id, text_str, write_list, write_seq,
};
use egregore_contracts::xdg::BOARD_SOCKET_ENV;
use egregore_divining_domain::wire::{
    from_capnp_reaction_kind, from_capnp_role, from_capnp_verdict_kind, read_board_scope, read_new_engagement,
    read_new_spec, read_new_thread_request, write_board, write_detail, write_event, write_held_answer, write_message,
    write_question, write_spec, write_summary, write_verdict,
};
use egregore_divining_domain::{
    AttachmentId, AttachmentPayload, AttachmentVerdict, AuthorRole, HeldAction, NewQuestion, NewReply, NewThread,
    NewVerdict, ReactionTarget, SpecRecord, ThreadDetail, ThreadEvent, ThreadFilter, ThreadSummary,
};
use egregore_divining_rank::RankedThread;
use egregore_divining_rank::wire::write_ranked;
use egregore_ipc::rpc::{UdsServerHandle, spawn_uds_server};
use egregore_ipc::uds::PrivateUnixListener;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use crate::held::HeldAnswers;
use crate::worker::StoreHandle;

/// Controls whether a `BoardPoster` capability may submit verdicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerdictPermission {
    Allowed,
    Denied,
}

/// Controls whether a `BoardPoster` capability may save specs straight to the board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpecPermission {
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

/// Builds an unrestricted `DiviningService` client backed by `handle`, which holds in `held` what the operator can undo.
#[must_use]
pub fn service_client(handle: StoreHandle, held: HeldAnswers) -> dc::divining_service::Client {
    capnp_rpc::new_client(DiviningServiceServer { handle, held })
}

/// Builds an attenuated `BoardPoster` capability pinned to optional `agent_id` and `board_scope`.
#[must_use]
pub fn board_poster_client(
    handle: StoreHandle,
    pinned_agent_id: Option<String>,
    board_scope: Option<BoardId>,
    verdicts: VerdictPermission,
) -> dc::board_poster::Client {
    capnp_rpc::new_client(BoardPosterServer {
        handle,
        pinned_agent_id,
        pinned_role: None,
        board_scope,
        verdicts,
        specs: SpecPermission::Allowed,
    })
}

/// Builds the `BoardPoster` behind an agent's socket: every post and reply carries `identity`'s name and role. A
/// servitor's can neither submit verdicts nor save specs.
fn identity_poster_client(handle: StoreHandle, identity: &BoardIdentity) -> dc::board_poster::Client {
    capnp_rpc::new_client(BoardPosterServer {
        handle,
        pinned_agent_id: Some(identity.name.clone()),
        pinned_role: Some(identity.role),
        board_scope: None,
        verdicts: identity.verdicts,
        specs: identity.specs,
    })
}

/// Builds a `BoardReader` capability backed by `handle`.
#[must_use]
pub fn board_reader_client(handle: StoreHandle) -> dc::board_reader::Client {
    capnp_rpc::new_client(BoardReaderServer { handle, only_from: None })
}

/// Builds an attenuated `ThreadSubscription` capability restricted to `scope`.
#[must_use]
pub fn thread_subscription_client(handle: StoreHandle, scope: ThreadScope) -> dc::thread_subscription::Client {
    capnp_rpc::new_client(ThreadSubscriptionServer { handle, scope })
}

/// Builds a `FeedViewer` capability backed by `handle` and `held`.
#[must_use]
pub fn feed_viewer_client(handle: StoreHandle, held: HeldAnswers) -> dc::feed_viewer::Client {
    capnp_rpc::new_client(FeedViewerServer { handle, held })
}

/// Binds an owner-only Unix domain socket at `socket_path` serving `DiviningService`.
///
/// # Errors
///
/// Returns [`Error::Config`] or [`Error::Io`] if binding the private listener fails.
pub fn spawn_divining_uds_server(
    socket_path: &Path,
    handle: StoreHandle,
    held: HeldAnswers,
) -> Result<UdsServerHandle> {
    let listener = PrivateUnixListener::bind(socket_path)?;
    Ok(spawn_uds_server(listener, move || service_client(handle.clone(), held.clone()).client))
}

/// Binds an owner-only Unix domain socket at `socket_path` serving the `DiviningService` that `identity` may use, with
/// `desks`. Every capability it does not hold is refused.
///
/// # Errors
///
/// Returns [`Error::Config`] or [`Error::Io`] if binding the private listener fails.
pub fn spawn_agent_uds_server(
    socket_path: &Path,
    handle: StoreHandle,
    identity: BoardIdentity,
    desks: AgentDesks,
) -> Result<UdsServerHandle> {
    let listener = PrivateUnixListener::bind(socket_path)?;
    Ok(spawn_uds_server(listener, move || {
        let service: dc::divining_service::Client = capnp_rpc::new_client(AgentServiceServer {
            handle: handle.clone(),
            identity: identity.clone(),
            desks: desks.clone(),
        });
        service.client
    }))
}

/// The desks that an agent socket grants beside the board. The socket refuses a missing one.
#[derive(Clone, Default)]
pub struct AgentDesks {
    /// Runs the issue commands of a servitor.
    pub issue: Option<issue_desk::Client>,
    /// Takes the limits that the agent's harness shows.
    pub usage: Option<usage_desk::Client>,
    /// Makes the worktrees of an archon.
    pub worktree: Option<worktree_desk::Client>,
    /// Records and files the snags of the agent.
    pub snag: Option<snag_desk::Client>,
    /// Takes the sessions that the agent runs.
    pub transcript: Option<transcript_desk::Client>,
}

impl fmt::Debug for AgentDesks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentDesks")
            .field("issue", &self.issue.is_some())
            .field("usage", &self.usage.is_some())
            .field("worktree", &self.worktree.is_some())
            .field("snag", &self.snag.is_some())
            .field("transcript", &self.transcript.is_some())
            .finish()
    }
}

/// Who an agent socket speaks for: every post and reply through it carries this name and role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardIdentity {
    name: String,
    role: AuthorRole,
    verdicts: VerdictPermission,
    specs: SpecPermission,
}

impl BoardIdentity {
    /// Returns the name that the agent posts under.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns whether the daemon launched the agent for one piece of work.
    #[must_use]
    pub fn is_servitor(&self) -> bool {
        self.role == AuthorRole::Servitor
    }

    /// Returns a servitor's identity, which can ask for approvals, question the aeon, and see only what it started. Its
    /// spec goes through `IssueDesk`, which checks the issue it was launched for.
    #[must_use]
    pub const fn servitor(name: String) -> Self {
        Self { name, role: AuthorRole::Servitor, verdicts: VerdictPermission::Denied, specs: SpecPermission::Denied }
    }

    /// Returns the aeon's identity, which can post anything, answer questions, and record verdicts the operator gives it
    /// in chat.
    #[must_use]
    pub const fn aeon(name: String) -> Self {
        Self { name, role: AuthorRole::Aeon, verdicts: VerdictPermission::Allowed, specs: SpecPermission::Allowed }
    }

    /// Returns an archon's (long-lived persistent agent's) identity, which posts directly to the board as
    /// `AuthorRole::Archon` with explicit verdict permission.
    #[must_use]
    pub const fn archon(name: String, verdicts: VerdictPermission) -> Self {
        Self { name, role: AuthorRole::Archon, verdicts, specs: SpecPermission::Denied }
    }

    /// Returns the author whose threads and questions are the only ones this agent may read, or `None` for all.
    fn only_from(&self) -> Option<String> {
        (self.role == AuthorRole::Servitor).then(|| self.name.clone())
    }

    /// Returns whether this identity may answer servitors' questions on `QuestionDesk`.
    const fn can_answer_questions(&self) -> bool {
        matches!(self.role, AuthorRole::Aeon)
    }

    /// Returns whether this identity may read servitors' questions on `QuestionDesk`.
    const fn can_read_questions(&self) -> bool {
        matches!(self.role, AuthorRole::Aeon | AuthorRole::Servitor)
    }
}

/// The `DiviningService` behind an agent's own socket. It acts only as its identity, and a servitor reads only what it
/// started. It grants none of the operator's capabilities, so an agent cannot record engagement.
struct AgentServiceServer {
    handle: StoreHandle,
    identity: BoardIdentity,
    desks: AgentDesks,
}

impl AgentServiceServer {
    fn refuse(capability: &str) -> capnp::Error {
        capnp::Error::failed(format!("this agent socket does not grant {capability}"))
    }
}

impl dc::divining_service::Server for AgentServiceServer {
    async fn board_reader(
        self: Rc<Self>,
        _params: dc::divining_service::BoardReaderParams,
        mut results: dc::divining_service::BoardReaderResults,
    ) -> capnp::Result<()> {
        let reader = BoardReaderServer { handle: self.handle.clone(), only_from: self.identity.only_from() };
        results.get().set_reader(capnp_rpc::new_client(reader));
        Ok(())
    }

    async fn question_desk(
        self: Rc<Self>,
        _params: dc::divining_service::QuestionDeskParams,
        mut results: dc::divining_service::QuestionDeskResults,
    ) -> capnp::Result<()> {
        let desk = QuestionDeskServer { handle: self.handle.clone(), identity: Some(self.identity.clone()) };
        results.get().set_desk(capnp_rpc::new_client(desk));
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
        if self.identity.only_from().is_some() {
            return Err(Self::refuse("ThreadSubscription"));
        }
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

    async fn issue_desk(
        self: Rc<Self>,
        _params: dc::divining_service::IssueDeskParams,
        mut results: dc::divining_service::IssueDeskResults,
    ) -> capnp::Result<()> {
        let desk = self.desks.issue.clone().ok_or_else(|| {
            capnp::Error::failed(format!(
                "only a servitor's socket grants IssueDesk, for the issue the servitor was launched for. Outside the \
                 sandbox, run the command without the socket: `env -u {BOARD_SOCKET_ENV} egregore ...`"
            ))
        })?;
        results.get().set_desk(desk);
        Ok(())
    }

    async fn usage_desk(
        self: Rc<Self>,
        _params: dc::divining_service::UsageDeskParams,
        mut results: dc::divining_service::UsageDeskResults,
    ) -> capnp::Result<()> {
        results.get().set_desk(self.desks.usage.clone().ok_or_else(|| Self::refuse("UsageDesk"))?);
        Ok(())
    }

    async fn worktree_desk(
        self: Rc<Self>,
        _params: dc::divining_service::WorktreeDeskParams,
        mut results: dc::divining_service::WorktreeDeskResults,
    ) -> capnp::Result<()> {
        let desk = self.desks.worktree.clone().ok_or_else(|| {
            capnp::Error::failed("only an archon with an [archons.<name>] table can use WorktreeDesk".to_owned())
        })?;
        results.get().set_desk(desk);
        Ok(())
    }

    async fn snag_desk(
        self: Rc<Self>,
        _params: dc::divining_service::SnagDeskParams,
        mut results: dc::divining_service::SnagDeskResults,
    ) -> capnp::Result<()> {
        results.get().set_desk(self.desks.snag.clone().ok_or_else(|| Self::refuse("SnagDesk"))?);
        Ok(())
    }

    async fn transcript_desk(
        self: Rc<Self>,
        _params: dc::divining_service::TranscriptDeskParams,
        mut results: dc::divining_service::TranscriptDeskResults,
    ) -> capnp::Result<()> {
        results.get().set_desk(self.desks.transcript.clone().ok_or_else(|| Self::refuse("TranscriptDesk"))?);
        Ok(())
    }
}

struct DiviningServiceServer {
    handle: StoreHandle,
    held: HeldAnswers,
}

impl dc::divining_service::Server for DiviningServiceServer {
    async fn question_desk(
        self: Rc<Self>,
        _params: dc::divining_service::QuestionDeskParams,
        mut results: dc::divining_service::QuestionDeskResults,
    ) -> capnp::Result<()> {
        let desk = QuestionDeskServer { handle: self.handle.clone(), identity: None };
        results.get().set_desk(capnp_rpc::new_client(desk));
        Ok(())
    }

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
        let agent_raw = text_str(p.get_agent_id()?)?;
        let board_scope = read_board_scope(p.get_board_scope()?)?;
        let verdicts = if p.get_allow_verdicts() { VerdictPermission::Allowed } else { VerdictPermission::Denied };
        let (pinned_agent_id, pinned_role) = if agent_raw.trim().is_empty() {
            // Pin direct `divining.sock` operator writes on the server side so callers cannot forge provenance.
            (Some(operator_name()), Some(AuthorRole::Operator))
        } else {
            (Some(agent_raw.trim().to_owned()), None)
        };
        results.get().set_poster(capnp_rpc::new_client(BoardPosterServer {
            handle: self.handle.clone(),
            pinned_agent_id,
            pinned_role,
            board_scope,
            verdicts,
            specs: SpecPermission::Allowed,
        }));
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
                set.insert(ThreadId::parse(text_str(item?)?)?);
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
        results.get().set_viewer(feed_viewer_client(self.handle.clone(), self.held.clone()));
        Ok(())
    }
}

struct BoardPosterServer {
    handle: StoreHandle,
    pinned_agent_id: Option<String>,
    pinned_role: Option<AuthorRole>,
    board_scope: Option<BoardId>,
    verdicts: VerdictPermission,
    specs: SpecPermission,
}

impl BoardPosterServer {
    /// Checks that a servitor posts nothing but requests to change files.
    fn check_post(&self, request: &NewThread) -> Result<()> {
        let approvals_only = !request.attachments.is_empty()
            && request.attachments.iter().all(|att| matches!(att.payload, AttachmentPayload::FileRequest { .. }));
        if self.pinned_role == Some(AuthorRole::Servitor) && !approvals_only {
            return Err(Error::Validation(
                "a servitor cannot post on the board. Ask for a file change with `egregore divine approval`, or put a \
                 question to the aeon with `egregore divine ask`"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// Checks that a servitor replies only on a thread it started.
    async fn check_reply(&self, thread_id: &ThreadId) -> Result<()> {
        if self.pinned_role != Some(AuthorRole::Servitor) {
            return Ok(());
        }
        let author = self.handle.get_thread_summary(thread_id.clone()).await?.map(|thread| thread.author_id);
        if author == self.pinned_agent_id {
            return Ok(());
        }
        Err(Error::Validation(format!("a servitor replies only on threads it started, and `{thread_id}` is not one")))
    }

    /// Checks that `thread_id` belongs to `self.board_scope` when this poster is scoped to one board.
    async fn check_board_scope(&self, thread_id: &ThreadId, action: &str) -> Result<()> {
        let Some(expected_board) = &self.board_scope else {
            return Ok(());
        };
        let actual = self.handle.thread_board_id(thread_id.clone()).await?;
        if actual.as_ref() != Some(expected_board) {
            return Err(Error::Validation(format!(
                "poster capability scoped to board `{expected_board}`, cannot {action}"
            )));
        }
        Ok(())
    }
}

impl dc::board_poster::Server for BoardPosterServer {
    async fn post_thread(
        self: Rc<Self>,
        params: dc::board_poster::PostThreadParams,
        mut results: dc::board_poster::PostThreadResults,
    ) -> capnp::Result<()> {
        let mut req = read_new_thread_request(params.get()?.get_request()?)?;
        if let Some(expected_board) = &self.board_scope
            && &req.board_id != expected_board
        {
            return Err(capnp::Error::from(Error::Validation(format!(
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
        self.check_post(&req)?;
        let detail = self.handle.post_thread(req).await?;
        write_detail(results.get().init_thread(), &detail);
        Ok(())
    }

    async fn reply(
        self: Rc<Self>,
        params: dc::board_poster::ReplyParams,
        mut results: dc::board_poster::ReplyResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let thread_id = read_thread_id(p.get_thread_id()?)?;
        self.check_board_scope(&thread_id, &format!("reply on thread `{thread_id}`")).await?;
        self.check_reply(&thread_id).await?;
        let parent_raw = text_str(p.get_parent_message_id()?)?;
        let author_raw = text_str(p.get_author_id()?)?;
        let author_id = self.pinned_agent_id.clone().unwrap_or_else(|| author_raw.to_owned());
        let (msg, _seq) = self
            .handle
            .add_reply(NewReply {
                id: None,
                thread_id,
                parent_message_id: (!parent_raw.is_empty()).then(|| MessageId::parse(parent_raw)).transpose()?,
                author_id,
                author_role: self.pinned_role.unwrap_or(from_capnp_role(p.get_author_role()?)),
                body: text_str(p.get_body()?)?.to_owned(),
                created_at: p.get_created_at(),
            })
            .await?;
        write_message(results.get().init_message(), &msg);
        Ok(())
    }

    async fn set_tags(
        self: Rc<Self>,
        params: dc::board_poster::SetTagsParams,
        mut results: dc::board_poster::SetTagsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let thread_id = read_thread_id(p.get_thread_id()?)?;
        self.check_board_scope(&thread_id, &format!("retag thread `{thread_id}`")).await?;
        let actor_raw = text_str(p.get_actor_id()?)?;
        let actor_id = self.pinned_agent_id.clone().unwrap_or_else(|| actor_raw.to_owned());
        let tags = read_texts(p.get_tags()?)?;
        let summary = self.handle.set_tags(thread_id, actor_id, tags).await?;
        write_summary(results.get().init_thread(), &summary);
        Ok(())
    }

    async fn submit_verdict(
        self: Rc<Self>,
        params: dc::board_poster::SubmitVerdictParams,
        mut results: dc::board_poster::SubmitVerdictResults,
    ) -> capnp::Result<()> {
        if self.verdicts == VerdictPermission::Denied {
            return Err(capnp::Error::from(Error::Validation(
                "this BoardPoster capability is not permitted to submit verdicts".to_owned(),
            )));
        }
        let p = params.get()?;
        let attachment_id = AttachmentId::parse(text_str(p.get_attachment_id()?)?)?;
        if self.board_scope.is_some() {
            let tid = self.handle.attachment_thread_id(attachment_id.clone()).await?.ok_or_else(|| {
                capnp::Error::from(Error::Validation(format!("attachment `{attachment_id}` was not found")))
            })?;
            self.check_board_scope(&tid, &format!("resolve `{attachment_id}`")).await?;
        }
        let choice_raw = text_str(p.get_choice()?)?;
        let actor_raw = text_str(p.get_actor_id()?)?;
        let resolved = self
            .handle
            .submit_verdict(NewVerdict {
                attachment_id,
                actor_id: self.pinned_agent_id.clone().unwrap_or_else(|| actor_raw.to_owned()),
                actor_role: self.pinned_role.unwrap_or(from_capnp_role(p.get_actor_role()?)),
                verdict: from_capnp_verdict_kind(p.get_verdict()?),
                choice: (!choice_raw.is_empty()).then(|| choice_raw.to_owned()),
                note: text_str(p.get_note()?)?.to_owned(),
                message_id: None,
                resolved_at: p.get_resolved_at(),
            })
            .await?;
        write_verdict(results.get().init_resolved(), &resolved);
        Ok(())
    }

    async fn save_spec(
        self: Rc<Self>,
        params: dc::board_poster::SaveSpecParams,
        mut results: dc::board_poster::SaveSpecResults,
    ) -> capnp::Result<()> {
        if self.specs == SpecPermission::Denied {
            return Err(capnp::Error::from(Error::Validation(
                "this BoardPoster capability is not permitted to save specs; use `egregore spec submit`".to_owned(),
            )));
        }
        let mut req = read_new_spec(params.get()?.get_request()?)?;
        if let Some(agent_id) = &self.pinned_agent_id {
            req.author_id.clone_from(agent_id);
        }
        let saved = self.handle.save_spec(req).await?;
        write_spec(results.get().init_spec(), &saved);
        Ok(())
    }
}

/// Takes servitors' questions and the aeon's answers.
struct QuestionDeskServer {
    handle: StoreHandle,
    /// The agent whose socket this is, or `None` on the operator's.
    identity: Option<BoardIdentity>,
}

impl dc::question_desk::Server for QuestionDeskServer {
    async fn ask(
        self: Rc<Self>,
        params: dc::question_desk::AskParams,
        mut results: dc::question_desk::AskResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let Some(agent) = self.identity.as_ref().and_then(BoardIdentity::only_from) else {
            return Err(capnp::Error::from(Error::Validation(
                "only a servitor asks the aeon. Put a decision before the operator with `egregore divine post`"
                    .to_owned(),
            )));
        };
        let asked = NewQuestion {
            at: p.get_at(),
            agent,
            repo: text_str(p.get_repo()?)?.to_owned(),
            issue: text_str(p.get_issue()?)?.to_owned(),
            question: text_str(p.get_question()?)?.to_owned(),
            why: text_str(p.get_why()?)?.to_owned(),
        };
        write_question(results.get().init_question(), &self.handle.ask(asked).await?);
        Ok(())
    }

    async fn answer(
        self: Rc<Self>,
        params: dc::question_desk::AnswerParams,
        mut results: dc::question_desk::AnswerResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let by = match &self.identity {
            Some(identity) if !identity.can_answer_questions() => {
                let message = if identity.only_from().is_some() {
                    "the aeon answers questions. To add to one of yours, ask again with `egregore divine ask`"
                } else {
                    "only the aeon or the operator may answer servitor questions"
                };
                return Err(capnp::Error::from(Error::Validation(message.to_owned())));
            }
            Some(identity) => identity.name.clone(),
            None => operator_name(),
        };
        let (id, text) = (text_str(p.get_id()?)?.to_owned(), text_str(p.get_text()?)?.to_owned());
        let answered = self.handle.answer_question(id, by, text, p.get_at()).await?;
        write_question(results.get().init_question(), &answered);
        Ok(())
    }

    async fn list(
        self: Rc<Self>,
        _params: dc::question_desk::ListParams,
        mut results: dc::question_desk::ListResults,
    ) -> capnp::Result<()> {
        if let Some(identity) = &self.identity
            && !identity.can_read_questions()
        {
            return Err(capnp::Error::from(Error::Validation(
                "only the aeon, the operator, or the asking servitor may list servitor questions".to_owned(),
            )));
        }
        let mut questions = self.handle.questions().await?;
        if let Some(agent) = self.identity.as_ref().and_then(BoardIdentity::only_from) {
            questions.retain(|question| question.agent == agent);
        }
        write_list(results.get().init_questions(list_len(questions.len())), &questions, write_question);
        Ok(())
    }
}

struct BoardReaderServer {
    handle: StoreHandle,
    /// The author whose threads and specs are the only ones this reader shows, or `None` for the whole board.
    only_from: Option<String>,
}

impl BoardReaderServer {
    fn shows(&self, thread: &ThreadSummary) -> bool {
        self.only_from.as_ref().is_none_or(|author| *author == thread.author_id)
    }

    fn shows_spec(&self, spec: &SpecRecord) -> bool {
        self.only_from.as_ref().is_none_or(|author| *author == spec.author_id)
    }
}

impl dc::board_reader::Server for BoardReaderServer {
    async fn ranked_feed(
        self: Rc<Self>,
        params: dc::board_reader::RankedFeedParams,
        mut results: dc::board_reader::RankedFeedResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let filter = if p.get_include_resolved() { ThreadFilter::All } else { ThreadFilter::OpenOnly };
        let mut ranked = ranked_feed(&self.handle, p.get_board_id()?, filter, p.get_now_epoch_secs()).await?;
        ranked.retain(|thread| self.shows(&thread.summary));
        write_list(results.get().init_threads(list_len(ranked.len())), &ranked, write_ranked);
        Ok(())
    }

    async fn list_boards(
        self: Rc<Self>,
        _params: dc::board_reader::ListBoardsParams,
        mut results: dc::board_reader::ListBoardsResults,
    ) -> capnp::Result<()> {
        let boards = self.handle.list_boards().await?;
        write_list(results.get().init_boards(list_len(boards.len())), &boards, write_board);
        Ok(())
    }

    async fn list_threads(
        self: Rc<Self>,
        params: dc::board_reader::ListThreadsParams,
        mut results: dc::board_reader::ListThreadsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let board_id = read_board_scope(p.get_board_id()?)?;
        let filter = if p.get_include_resolved() { ThreadFilter::All } else { ThreadFilter::OpenOnly };
        let mut threads = self.handle.list_threads(board_id, filter).await?;
        threads.retain(|thread| self.shows(thread));
        write_list(results.get().init_threads(list_len(threads.len())), &threads, write_summary);
        Ok(())
    }

    async fn get_thread(
        self: Rc<Self>,
        params: dc::board_reader::GetThreadParams,
        mut results: dc::board_reader::GetThreadResults,
    ) -> capnp::Result<()> {
        let detail = find_thread(&self.handle, params.get()?.get_thread_id()?).await?;
        if !self.shows(&detail.summary) {
            let id = &detail.summary.id;
            return Err(capnp::Error::from(Error::Validation(format!(
                "a servitor cannot read `{id}`, which it did not start"
            ))));
        }
        write_detail(results.get().init_thread(), &detail);
        Ok(())
    }

    async fn search_threads(
        self: Rc<Self>,
        params: dc::board_reader::SearchThreadsParams,
        mut results: dc::board_reader::SearchThreadsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let query = text_str(p.get_query()?)?.to_owned();
        // Filter before the limit, or other agents' threads could fill it.
        let limit = if self.only_from.is_some() { 0 } else { p.get_limit() };
        let mut threads = self.handle.search_threads(query, limit).await?;
        threads.retain(|thread| self.shows(thread));
        if p.get_limit() > 0 {
            threads.truncate(usize::try_from(p.get_limit()).unwrap_or(usize::MAX));
        }
        write_list(results.get().init_threads(list_len(threads.len())), &threads, write_summary);
        Ok(())
    }

    async fn get_spec(
        self: Rc<Self>,
        params: dc::board_reader::GetSpecParams,
        mut results: dc::board_reader::GetSpecResults,
    ) -> capnp::Result<()> {
        let spec_id = text_str(params.get()?.get_spec_id()?)?.to_owned();
        let spec = self.handle.get_spec(spec_id).await?.filter(|spec| self.shows_spec(spec));
        let mut res = results.get();
        res.set_found(spec.is_some());
        if let Some(spec) = &spec {
            write_spec(res.init_spec(), spec);
        }
        Ok(())
    }

    async fn latest_spec(
        self: Rc<Self>,
        params: dc::board_reader::LatestSpecParams,
        mut results: dc::board_reader::LatestSpecResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let repo = text_str(p.get_repo()?)?.to_owned();
        let issue = text_str(p.get_issue()?)?.to_owned();
        let episode = p.get_has_episode().then_some(p.get_episode());
        let spec = self.handle.latest_spec(repo, issue, episode).await?.filter(|spec| self.shows_spec(spec));
        let mut res = results.get();
        res.set_found(spec.is_some());
        if let Some(spec) = &spec {
            write_spec(res.init_spec(), spec);
        }
        Ok(())
    }
}

/// Sends one subscriber the events its scope permits, each once and in order.
struct EventFeed {
    scope: ThreadScope,
    sink: dc::thread_event_sink::Client,
    last_seq: u64,
}

impl EventFeed {
    async fn send(&mut self, events: Vec<ThreadEvent>) -> capnp::Result<()> {
        for event in events {
            if event.seq.value() <= self.last_seq || !self.scope.permits(&event.thread_id) {
                continue;
            }
            let mut req = self.sink.on_event_request();
            write_event(req.get().init_event(), &event);
            req.send().promise.await?;
            self.last_seq = event.seq.value();
        }
        Ok(())
    }

    /// Sends live events until the subscriber or the store goes away. Events that arrived faster than the subscriber
    /// took them are read back from the store.
    async fn follow(mut self, handle: StoreHandle, mut live: broadcast::Receiver<ThreadEvent>) {
        loop {
            let events = match live.recv().await {
                Ok(event) => vec![event],
                Err(RecvError::Lagged(_)) => match handle.events_since(Cursor::new(self.last_seq), 0).await {
                    Ok(missed) => missed,
                    Err(_) => return,
                },
                Err(RecvError::Closed) => return,
            };
            if self.send(events).await.is_err() {
                return;
            }
        }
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
        let events: Vec<ThreadEvent> = self
            .handle
            .events_since(cursor, p.get_limit())
            .await?
            .into_iter()
            .filter(|ev| self.scope.permits(&ev.thread_id))
            .collect();
        write_list(results.get().init_events(list_len(events.len())), &events, write_event);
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
        let live_rx = self.handle.subscribe_events();
        let replayed = self.handle.events_since(cursor, 0).await?;
        let mut feed = EventFeed { scope: self.scope.clone(), sink, last_seq: cursor.after_seq() };
        feed.send(replayed).await?;

        drop(tokio::task::spawn_local(feed.follow(self.handle.clone(), live_rx)));
        Ok(())
    }

    async fn unresolved_verdicts_since(
        self: Rc<Self>,
        params: dc::thread_subscription::UnresolvedVerdictsSinceParams,
        mut results: dc::thread_subscription::UnresolvedVerdictsSinceResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let cursor = read_cursor(p.get_cursor()?);
        let verdicts: Vec<AttachmentVerdict> = self
            .handle
            .verdicts_since(cursor, p.get_limit())
            .await?
            .into_iter()
            .filter_map(|(thread_id, verdict)| self.scope.permits(&thread_id).then_some(verdict))
            .collect();
        write_list(results.get().init_verdicts(list_len(verdicts.len())), &verdicts, write_verdict);
        Ok(())
    }

    async fn ack_verdicts(
        self: Rc<Self>,
        params: dc::thread_subscription::AckVerdictsParams,
        _results: dc::thread_subscription::AckVerdictsResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let consumer = text_str(p.get_consumer()?)?.to_owned();
        let seq = read_seq(p.get_seq()?);
        self.handle.ack_verdicts(consumer, seq, 0).await?;
        Ok(())
    }
}

struct FeedViewerServer {
    handle: StoreHandle,
    held: HeldAnswers,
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
        write_list(results.get().init_threads(list_len(ranked.len())), &ranked, write_ranked);
        Ok(())
    }

    async fn get_thread(
        self: Rc<Self>,
        params: dc::feed_viewer::GetThreadParams,
        mut results: dc::feed_viewer::GetThreadResults,
    ) -> capnp::Result<()> {
        let detail = find_thread(&self.handle, params.get()?.get_thread_id()?).await?;
        write_detail(results.get().init_thread(), &detail);
        Ok(())
    }

    async fn reply(
        self: Rc<Self>,
        params: dc::feed_viewer::ReplyParams,
        mut results: dc::feed_viewer::ReplyResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let thread_id = read_thread_id(p.get_thread_id()?)?;
        let parent_raw = text_str(p.get_parent_message_id()?)?;
        let (msg, _seq) = self
            .handle
            .add_reply(NewReply {
                id: None,
                thread_id,
                parent_message_id: (!parent_raw.is_empty()).then(|| MessageId::parse(parent_raw)).transpose()?,
                author_id: operator_name(),
                author_role: AuthorRole::Operator,
                body: text_str(p.get_body()?)?.to_owned(),
                created_at: p.get_created_at(),
            })
            .await?;
        write_message(results.get().init_message(), &msg);
        Ok(())
    }

    async fn submit_verdict(
        self: Rc<Self>,
        params: dc::feed_viewer::SubmitVerdictParams,
        mut results: dc::feed_viewer::SubmitVerdictResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let choice_raw = text_str(p.get_choice()?)?;
        let resolved = self
            .handle
            .submit_verdict(NewVerdict {
                attachment_id: AttachmentId::parse(text_str(p.get_attachment_id()?)?)?,
                actor_id: operator_name(),
                actor_role: AuthorRole::Operator,
                verdict: from_capnp_verdict_kind(p.get_verdict()?),
                choice: (!choice_raw.is_empty()).then(|| choice_raw.to_owned()),
                note: text_str(p.get_note()?)?.to_owned(),
                message_id: None,
                resolved_at: p.get_resolved_at(),
            })
            .await?;
        write_verdict(results.get().init_resolved(), &resolved);
        Ok(())
    }

    async fn set_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::SetReactionParams,
        _results: dc::feed_viewer::SetReactionResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let tid_raw = text_str(p.get_thread_id()?)?;
        let mid_raw = text_str(p.get_message_id()?)?;
        let target = match (!tid_raw.is_empty(), !mid_raw.is_empty()) {
            (true, false) => ReactionTarget::Thread(ThreadId::parse(tid_raw)?),
            (false, true) => ReactionTarget::Message(MessageId::parse(mid_raw)?),
            _ => {
                return Err(capnp::Error::from(Error::Validation(
                    "reaction must target exactly one of threadId or messageId".to_owned(),
                )));
            }
        };
        self.handle
            .add_reaction(
                target,
                text_str(p.get_actor_id()?)?.to_owned(),
                from_capnp_reaction_kind(p.get_kind()?),
                p.get_created_at(),
            )
            .await?;
        Ok(())
    }

    async fn remove_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::RemoveReactionParams,
        _results: dc::feed_viewer::RemoveReactionResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let thread_id = read_thread_id(p.get_thread_id()?)?;
        self.handle.remove_reaction(thread_id, from_capnp_reaction_kind(p.get_kind()?)).await?;
        Ok(())
    }

    async fn react_to_work(
        self: Rc<Self>,
        params: dc::feed_viewer::ReactToWorkParams,
        mut results: dc::feed_viewer::ReactToWorkResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let (work, revision) = (text_str(p.get_work()?)?.to_owned(), text_str(p.get_revision()?)?.to_owned());
        let id = self.held.react_to_work(work, revision, work_reaction_from_wire(p.get_kind()?)).await?;
        results.get().set_id(id);
        Ok(())
    }

    async fn undo_work_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::UndoWorkReactionParams,
        _results: dc::feed_viewer::UndoWorkReactionResults,
    ) -> capnp::Result<()> {
        self.handle.undo_work_reaction(params.get()?.get_id()).await?;
        Ok(())
    }

    async fn remove_work_reaction(
        self: Rc<Self>,
        params: dc::feed_viewer::RemoveWorkReactionParams,
        _results: dc::feed_viewer::RemoveWorkReactionResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let work = text_str(p.get_work()?)?.to_owned();
        self.handle.remove_work_reaction(work, work_reaction_from_wire(p.get_kind()?)).await?;
        Ok(())
    }

    async fn remove_reminder(
        self: Rc<Self>,
        params: dc::feed_viewer::RemoveReminderParams,
        _results: dc::feed_viewer::RemoveReminderResults,
    ) -> capnp::Result<()> {
        self.handle.remove_reminder(read_thread_id(params.get()?.get_thread_id()?)?).await?;
        Ok(())
    }

    async fn record_engagement(
        self: Rc<Self>,
        params: dc::feed_viewer::RecordEngagementParams,
        mut results: dc::feed_viewer::RecordEngagementResults,
    ) -> capnp::Result<()> {
        let events = params.get()?.get_events()?.iter().map(read_new_engagement).collect::<Result<_>>()?;
        let last_seq = self.handle.record_engagement(events).await?;
        write_seq(results.get().init_last_seq(), last_seq);
        Ok(())
    }

    async fn get_spec(
        self: Rc<Self>,
        params: dc::feed_viewer::GetSpecParams,
        mut results: dc::feed_viewer::GetSpecResults,
    ) -> capnp::Result<()> {
        let spec_id = text_str(params.get()?.get_spec_id()?)?.to_owned();
        let spec = self.handle.get_spec(spec_id).await?;
        let mut res = results.get();
        res.set_found(spec.is_some());
        if let Some(spec) = &spec {
            write_spec(res.init_spec(), spec);
        }
        Ok(())
    }

    async fn revise_spec(
        self: Rc<Self>,
        params: dc::feed_viewer::ReviseSpecParams,
        mut results: dc::feed_viewer::ReviseSpecResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let attachment_id = AttachmentId::parse(text_str(p.get_attachment_id()?)?)?;
        let body = text_str(p.get_body()?)?.to_owned();
        let note = text_str(p.get_note()?)?.to_owned();
        let (spec, resolved) = self
            .handle
            .revise_spec(attachment_id, operator_name(), AuthorRole::Operator, body, note, p.get_resolved_at())
            .await?;
        let mut res = results.get();
        write_spec(res.reborrow().init_spec(), &spec);
        write_verdict(res.init_resolved(), &resolved);
        Ok(())
    }

    async fn hold(
        self: Rc<Self>,
        params: dc::feed_viewer::HoldParams,
        mut results: dc::feed_viewer::HoldResults,
    ) -> capnp::Result<()> {
        let action = HeldAction::from_json(text_str(params.get()?.get_action_json()?)?)?;
        results.get().set_id(self.held.hold(action).await?);
        Ok(())
    }

    async fn undo(
        self: Rc<Self>,
        params: dc::feed_viewer::UndoParams,
        _results: dc::feed_viewer::UndoResults,
    ) -> capnp::Result<()> {
        self.held.undo(params.get()?.get_id()).await?;
        Ok(())
    }

    async fn send_again(
        self: Rc<Self>,
        params: dc::feed_viewer::SendAgainParams,
        _results: dc::feed_viewer::SendAgainResults,
    ) -> capnp::Result<()> {
        self.held.send_again(params.get()?.get_id()).await?;
        Ok(())
    }

    async fn waiting_answers(
        self: Rc<Self>,
        _params: dc::feed_viewer::WaitingAnswersParams,
        mut results: dc::feed_viewer::WaitingAnswersResults,
    ) -> capnp::Result<()> {
        let held = self.held.list().await?;
        let mut list = results.get().init_answers(list_len(held.len()));
        for (index, answer) in (0..).zip(&held) {
            write_held_answer(list.reborrow().get(index), answer)?;
        }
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
    let board_id = read_board_scope(board_raw)?;
    Ok(handle.ranked_feed(board_id, filter, now_epoch_secs).await?)
}

/// Returns the thread `raw` names, for `FeedViewer` and `BoardReader` alike, or fails when there is none.
async fn find_thread(handle: &StoreHandle, raw: thread_id::Reader<'_>) -> capnp::Result<ThreadDetail> {
    let tid = read_thread_id(raw)?;
    handle
        .get_thread(tid.clone())
        .await?
        .ok_or_else(|| capnp::Error::from(Error::Validation(format!("thread `{tid}` was not found"))))
}
