//! What the operator does to a held pull request through `PullRequestControl` on `factory.sock`, shared by the daemon,
//! the client, and the window. Every time is in milliseconds since the Unix epoch.

use serde::{Deserialize, Serialize};

/// An action on a pull request that is held for the operator. Each applies only once it can no longer be undone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestAction {
    /// Posts an approving review on the forge in the name of the operator.
    Approve,
    /// Hands the pull request back to its agent.
    SendBack,
}

impl PullRequestAction {
    pub const ALL: [Self; 2] = [Self::Approve, Self::SendBack];
}

/// Where a change of a pull request stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestChangeState {
    /// Applies when its undo time ends. Nothing is on the forge.
    Waiting,
    /// The undo time ended, and the daemon posts the review.
    Applying,
    Applied,
    /// Nothing was approved or sent back.
    NotApplied {
        reason: String,
    },
}

/// A change of a held pull request that the operator can undo, that the daemon applies now, or that it did not apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentPullRequestChange {
    pub id: u64,
    /// The ID of the `WorkForOperator` that the action was taken on.
    pub work: String,
    /// The project's `owner/repo`.
    pub project: String,
    /// The pull request as its forge writes it, such as `#12`.
    pub pull_request: String,
    /// The issue of the pull request as its tracker writes it, such as `#12` or `OPS-7`.
    pub issue: Option<String>,
    pub action: PullRequestAction,
    pub undo_until_ms: u64,
    /// How long the change could be undone when it was made.
    pub undo_ms: u64,
    pub state: PullRequestChangeState,
}
