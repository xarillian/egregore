//! Core board, thread, message, and mutation request types for `divining`.

use std::fmt::Display;

use egregore_contracts::operator_name;
use serde::{Deserialize, Serialize};

use crate::attachment::{AttachmentKind, AttachmentPayload, VerdictKind};
use crate::ids::{AttachmentId, BoardId, MessageId, ThreadId};
use crate::persisted::persisted_enum;

persisted_enum! {
    /// Role of the actor posting a thread, reply, or verdict.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum AuthorRole: "author role" {
        Servitor = "servitor",
        Aeon = "aeon",
        Archon = "archon",
        Operator = "operator",
        Swarm = "swarm",
        Factory = "factory",
        Bridge = "bridge",
        System = "system",
    }
}

persisted_enum! {
    /// Lifecycle state of a thread.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ThreadStatus: "thread status" {
        Open = "open",
        Resolved = "resolved",
        Archived = "archived",
    }
}

persisted_enum! {
    /// Explicit urgency marker on a thread.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Urgency: "urgency" {
        #[default]
        Normal = "normal",
        Blocking = "blocking",
        Urgent = "urgent",
    }
}

/// Selects whether queries return only open threads or all threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadFilter {
    OpenOnly,
    All,
}

/// A board grouping related threads (for example, one per project or a cross-project channel).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    pub id: String,
    pub slug: String,
    pub project_scope: String,
    pub description: String,
    pub created_at: u64,
}

persisted_enum! {
    /// What a [`ParentRef`] names.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ParentKind: "parent kind" {
        Issue = "issue",
        PullRequest = "pull_request",
    }
}

/// What a thread is about, such as the issue `acme/app#12`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentRef {
    /// The text of the reference, such as `acme/app#12`, `acme/appOPS-7`, or the question `q-3`.
    pub name: String,
    /// `None` for a thread from before references had a kind, and for a reference whose author gave none.
    pub kind: Option<ParentKind>,
}

impl ParentRef {
    /// Returns the reference to an issue, whose key is as its tracker writes it, such as `#12` or `OPS-7`.
    #[must_use]
    pub fn issue(repo: impl Display, issue: impl Display) -> Self {
        Self { name: format!("{repo}{issue}"), kind: Some(ParentKind::Issue) }
    }

    #[must_use]
    pub fn pull_request(repo: impl Display, number: u64) -> Self {
        Self { name: format!("{repo}#{number}"), kind: Some(ParentKind::PullRequest) }
    }

    #[must_use]
    pub const fn of_unknown_kind(name: String) -> Self {
        Self { name, kind: None }
    }

    /// Returns the name that the kind persists as, or `None` when the kind is unknown.
    #[must_use]
    pub fn kind_name(&self) -> Option<&'static str> {
        self.kind.map(ParentKind::as_str)
    }
}

/// Thread metadata with aggregate counts for feed and list views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSummary {
    pub id: ThreadId,
    pub board_id: BoardId,
    pub author_id: String,
    pub author_role: AuthorRole,
    pub title: String,
    pub body: String,
    pub status: ThreadStatus,
    pub urgency: Urgency,
    pub parent_ref: Option<ParentRef>,
    pub created_at: u64,
    pub updated_at: u64,
    pub last_activity_at: u64,
    pub reply_count: u32,
    pub unresolved_attachments: u32,
    /// Every tag on the thread, the author's and the board's, in order.
    pub tags: Vec<String>,
}

/// A nested comment belonging to a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub id: MessageId,
    pub thread_id: ThreadId,
    pub parent_message_id: Option<MessageId>,
    pub author_id: String,
    pub author_role: AuthorRole,
    pub body: String,
    pub created_at: u64,
}

/// Full thread view containing summary metadata, nested messages, and attachments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadDetail {
    pub summary: ThreadSummary,
    pub messages: Vec<Message>,
    pub attachments: Vec<crate::attachment::Attachment>,
}

/// Structured attachment to insert alongside a new thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAttachment {
    pub id: Option<AttachmentId>,
    pub payload: AttachmentPayload,
}

impl NewAttachment {
    /// Returns the kind tag matching `self.payload`.
    #[must_use]
    pub const fn kind(&self) -> AttachmentKind {
        self.payload.kind()
    }
}

/// Input to create a new thread on a board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewThread {
    pub id: Option<ThreadId>,
    pub board_id: BoardId,
    pub author_id: String,
    pub author_role: AuthorRole,
    pub title: String,
    pub body: String,
    pub urgency: Urgency,
    pub parent_ref: Option<ParentRef>,
    pub attachments: Vec<NewAttachment>,
    /// The tags the author gives the thread.
    pub tags: Vec<String>,
    pub created_at: u64,
}

/// Input to append a nested reply to a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReply {
    pub id: Option<MessageId>,
    pub thread_id: ThreadId,
    pub parent_message_id: Option<MessageId>,
    pub author_id: String,
    pub author_role: AuthorRole,
    pub body: String,
    pub created_at: u64,
}

impl NewReply {
    /// Returns the operator's top-level reply to `thread_id`.
    #[must_use]
    pub fn by_operator(thread_id: ThreadId, body: String, created_at: u64) -> Self {
        Self {
            id: None,
            thread_id,
            parent_message_id: None,
            author_id: operator_name(),
            author_role: AuthorRole::Operator,
            body,
            created_at,
        }
    }
}

/// Input to record a typed verdict against an attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewVerdict {
    pub attachment_id: AttachmentId,
    pub actor_id: String,
    pub actor_role: AuthorRole,
    pub verdict: VerdictKind,
    pub choice: Option<String>,
    pub note: String,
    pub message_id: Option<MessageId>,
    pub resolved_at: u64,
}

impl NewVerdict {
    /// Returns the operator's `verdict` on `attachment_id`, with no choice and no note.
    #[must_use]
    pub fn by_operator(attachment_id: AttachmentId, verdict: VerdictKind, resolved_at: u64) -> Self {
        Self {
            attachment_id,
            actor_id: operator_name(),
            actor_role: AuthorRole::Operator,
            verdict,
            choice: None,
            note: String::new(),
            message_id: None,
            resolved_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AuthorRole, ThreadStatus, Urgency};

    #[test]
    fn model_enums_round_trip_and_reject_unknown_values() {
        // Setup
        let roles = [
            AuthorRole::Servitor,
            AuthorRole::Aeon,
            AuthorRole::Archon,
            AuthorRole::Operator,
            AuthorRole::Swarm,
            AuthorRole::Factory,
            AuthorRole::Bridge,
            AuthorRole::System,
        ];
        let statuses = [ThreadStatus::Open, ThreadStatus::Resolved, ThreadStatus::Archived];
        let urgencies = [Urgency::Normal, Urgency::Blocking, Urgency::Urgent];

        // Execute / Assert
        for role in roles {
            assert_eq!(AuthorRole::parse(role.as_str()).expect("role"), role);
        }
        for status in statuses {
            assert_eq!(ThreadStatus::parse(status.as_str()).expect("status"), status);
        }
        for urgency in urgencies {
            assert_eq!(Urgency::parse(urgency.as_str()).expect("urgency"), urgency);
        }
        assert!(AuthorRole::parse("unknown").is_err());
        assert!(ThreadStatus::parse("pending").is_err());
        assert!(Urgency::parse("critical").is_err());
    }
}
