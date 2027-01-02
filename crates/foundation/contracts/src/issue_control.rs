//! What the operator does to a single issue through `IssueControl` on `factory.sock`, shared by the daemon, the client,
//! and the window. Every time is in milliseconds since the Unix epoch.

use serde::{Deserialize, Serialize};

/// Whether a start waits for issue triage to pass the issue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueTriageGate {
    #[default]
    Respected,
    Skipped,
}

/// Whether a launch waits for a free slot of its harness, its role, and its project.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotGate {
    #[default]
    Respected,
    Skipped,
}

/// The kind of an action on an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IssueActionKind {
    Start,
    Pause,
    Resume,
    Hold,
    Release,
    AddToQueue,
    RemoveFromQueue,
    /// Takes back a removal, so the filter decides again.
    BringBack,
}

impl IssueActionKind {
    pub const ALL: [Self; 8] = [
        Self::Start,
        Self::Pause,
        Self::Resume,
        Self::Hold,
        Self::Release,
        Self::AddToQueue,
        Self::RemoveFromQueue,
        Self::BringBack,
    ];

    /// Returns whether the action applies only once it can no longer be undone.
    #[must_use]
    pub const fn waits(self) -> bool {
        matches!(self, Self::Start | Self::Resume)
    }
}

/// Where a change stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueChangeState {
    /// Applies when its undo time ends.
    Waiting,
    Applied,
    /// The daemon stopped before the undo time ended.
    NotApplied,
}

/// A change of one issue that the operator can undo, or that the daemon did not apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentIssueChange {
    pub id: u64,
    /// What `WorkViewer.item` takes.
    pub work: String,
    /// The project's `owner/repo`.
    pub project: String,
    /// The issue as its tracker writes it, such as `#12` or `OPS-7`.
    pub issue: String,
    pub action: IssueActionKind,
    pub undo_until_ms: u64,
    /// How long the change could be undone when it was made.
    pub undo_ms: u64,
    pub state: IssueChangeState,
}

/// An open issue that the queue does not list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueOutsideQueue {
    /// What `IssueControl` and `WorkViewer.item` take.
    pub id: String,
    /// The project's `owner/repo`.
    pub project: String,
    pub issue: String,
    pub title: String,
    /// Whether the operator removed it from the queue.
    pub is_removed: bool,
}
