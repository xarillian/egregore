//! Core board, thread, message, and mutation request types for `divining`.

use egregore_contracts::error::{Error, Result};
use serde::{Deserialize, Serialize};

use crate::attachment::{AttachmentKind, AttachmentPayload, AttachmentVerdict, VerdictKind};
use crate::ids::{AttachmentId, BoardId, MessageId, ThreadId};

/// Role of the actor posting a thread, reply, or verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorRole {
    Servitor,
    Aeon,
    Operator,
    Swarm,
    Factory,
    Bridge,
    System,
}

impl AuthorRole {
    /// Returns the persisted lowercase name for this role.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Servitor => "servitor",
            Self::Aeon => "aeon",
            Self::Operator => "operator",
            Self::Swarm => "swarm",
            Self::Factory => "factory",
            Self::Bridge => "bridge",
            Self::System => "system",
        }
    }

    /// Parses a persisted role name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not match a known role.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "servitor" => Ok(Self::Servitor),
            "aeon" => Ok(Self::Aeon),
            "operator" => Ok(Self::Operator),
            "swarm" => Ok(Self::Swarm),
            "factory" => Ok(Self::Factory),
            "bridge" => Ok(Self::Bridge),
            "system" => Ok(Self::System),
            other => Err(Error::Validation(format!("unknown author role `{other}`"))),
        }
    }
}

/// Lifecycle state of a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Open,
    Resolved,
    Archived,
}

impl ThreadStatus {
    /// Returns the persisted lowercase name for this status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
            Self::Archived => "archived",
        }
    }

    /// Parses a persisted thread status.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not match a known status.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "open" => Ok(Self::Open),
            "resolved" => Ok(Self::Resolved),
            "archived" => Ok(Self::Archived),
            other => Err(Error::Validation(format!("unknown thread status `{other}`"))),
        }
    }
}

/// Explicit urgency marker on a thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Urgency {
    #[default]
    Normal,
    Blocking,
    Urgent,
}

impl Urgency {
    /// Returns the persisted lowercase name for this urgency level.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Blocking => "blocking",
            Self::Urgent => "urgent",
        }
    }

    /// Parses a persisted urgency level.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not match a known urgency.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "normal" => Ok(Self::Normal),
            "blocking" => Ok(Self::Blocking),
            "urgent" => Ok(Self::Urgent),
            other => Err(Error::Validation(format!("unknown urgency `{other}`"))),
        }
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

/// Core thread record without nested messages or attachments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    pub id: ThreadId,
    pub board_id: BoardId,
    pub author_id: String,
    pub author_role: AuthorRole,
    pub title: String,
    pub body: String,
    pub status: ThreadStatus,
    pub urgency: Urgency,
    pub parent_ref: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    pub last_activity_at: u64,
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
    pub parent_ref: Option<String>,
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
    pub parent_ref: Option<String>,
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

impl ThreadDetail {
    /// Returns the first unresolved attachment, if any.
    #[must_use]
    pub fn first_unresolved_attachment(&self) -> Option<&crate::attachment::Attachment> {
        self.attachments.iter().find(|att| att.verdict.is_none())
    }

    /// Returns the verdict recorded on `attachment_id`, if present.
    #[must_use]
    pub fn verdict_for(&self, attachment_id: &AttachmentId) -> Option<&AttachmentVerdict> {
        self.attachments.iter().find(|att| &att.id == attachment_id).and_then(|att| att.verdict.as_ref())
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
