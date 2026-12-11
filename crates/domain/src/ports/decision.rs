//! Agent-to-maintainer decision records and external notification payloads.

use serde::{Deserialize, Serialize};

use crate::config::ForgeKind;

use super::{IssueId, RepoId};

/// Notification sent to the maintainer when a new decision is recorded via `egregore ask`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionNotification {
    pub decision_id: u64,
    pub repo: RepoId,
    pub issue: IssueId,
    pub question: String,
    pub why: String,
    pub options: Vec<String>,
    pub recommendation: String,
    pub context: String,
    pub files: Vec<RequestedFile>,
}

/// External channel/message identifiers returned by a [`super::Notifier`], if any.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotificationReceipt {
    pub external_channel_id: Option<String>,
    pub external_message_id: Option<String>,
}

/// Persisted mapping between a decision ID and the external notification message sent for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionNotificationRecord {
    pub decision_id: u64,
    pub channel: String,
    pub external_channel_id: String,
    pub external_message_id: String,
}

/// Reply read back from an external notification channel during read-only polling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundDecisionMessage {
    pub message_id: String,
    pub channel_id: String,
    pub author_id: String,
    pub content: String,
    pub reply_to_message_id: Option<String>,
}

/// Whether a decision answer reached the asking agent's terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryStatus {
    Delivered,
    Undelivered,
}

impl DeliveryStatus {
    /// Returns the canonical lowercase delivery status string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Undelivered => "undelivered",
        }
    }

    /// Parses a stored delivery status string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "delivered" => Some(Self::Delivered),
            "undelivered" => Some(Self::Undelivered),
            _ => None,
        }
    }
}

/// Filter selecting which recorded decisions to list from the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionFilter {
    PendingOnly,
    All,
}

/// Maintainer's answer to a recorded agent decision and whether it reached the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionAnswer {
    pub text: String,
    pub answered_at_epoch_secs: u64,
    pub delivery: DeliveryStatus,
}

/// File an agent asks the maintainer's approval to change, with the agent's reason for that file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedFile {
    pub path: String,
    pub reason: String,
}

/// Web links to a decision's repository and issue, and the issue's title, worked out when the decision is asked so
/// a card names the issue without asking the tracker again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecisionLinks {
    /// Forge hosting the repository, which decides the form of a pull or merge request link.
    pub forge: Option<ForgeKind>,
    pub repo_web_url: Option<String>,
    pub issue_url: Option<String>,
    pub issue_title: Option<String>,
}

/// Input recorded when an agent asks the maintainer for a decision, or for approval to change files, through
/// `egregore ask`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDecision {
    pub repo: RepoId,
    pub issue: IssueId,
    pub terminal: String,
    pub question: String,
    /// What forced the question now. Empty for approval requests and decisions recorded in conversation.
    pub why: String,
    pub options: Vec<String>,
    pub recommendation: String,
    pub context: String,
    /// Files an approval request names. Empty for a decision.
    pub files: Vec<RequestedFile>,
    pub links: DecisionLinks,
    pub asked_at_epoch_secs: u64,
}

/// Stored agent decision row from the SQLite ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionRecord {
    pub id: u64,
    pub repo: RepoId,
    pub issue: IssueId,
    pub terminal: String,
    pub question: String,
    pub why: String,
    pub options: Vec<String>,
    pub recommendation: String,
    pub context: String,
    pub files: Vec<RequestedFile>,
    pub links: DecisionLinks,
    pub asked_at_epoch_secs: u64,
    pub answer: Option<DecisionAnswer>,
}

impl DecisionRecord {
    /// Returns whether this decision still waits for an answer.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        self.answer.is_none()
    }

    /// Returns whether this record asks for approval to change files rather than for a decision.
    #[must_use]
    pub const fn is_approval(&self) -> bool {
        !self.files.is_empty()
    }
}
