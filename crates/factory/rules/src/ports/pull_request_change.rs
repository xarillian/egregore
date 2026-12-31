//! What the operator does to held pull requests, and the port that stores it.

use std::collections::{BTreeMap, BTreeSet};

pub use egregore_contracts::pull_request_control::{PullRequestAction, PullRequestChangeState};

use crate::error::Result;

use super::{IssueId, RepoId, UndoTime};

/// The version of a pull request that the operator acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownPullRequest {
    pub repo: RepoId,
    pub number: u64,
    /// The head that the window showed. A change of it affects no other head.
    pub head_sha: String,
    pub issue: Option<IssueId>,
}

/// The last change of a held pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestChange {
    /// Never used twice, so the ID of an earlier change undoes nothing.
    pub id: u64,
    pub pull_request: ShownPullRequest,
    pub action: PullRequestAction,
    /// When the change can no longer be undone (milliseconds since the Unix epoch).
    pub undo_until_ms: u64,
    pub undo_ms: u64,
    /// When the daemon applied it (Unix epoch seconds), or `None` while it has not.
    pub applied_at: Option<u64>,
    pub state: PullRequestChangeState,
}

impl PullRequestChange {
    /// Returns whether a world read at `read_at` (Unix epoch seconds) does not show yet what the change did, or will do
    /// once its undo time ends.
    #[must_use]
    pub fn is_newer_than(&self, read_at: u64) -> bool {
        match self.state {
            PullRequestChangeState::Waiting | PullRequestChangeState::Applying => true,
            PullRequestChangeState::Applied => self.applied_at.is_some_and(|applied_at| applied_at >= read_at),
            PullRequestChangeState::NotApplied { .. } => false,
        }
    }

    /// Returns whether the operator sent `head_sha` back, and can no longer undo it.
    #[must_use]
    pub fn sent_back(&self, head_sha: &str) -> bool {
        self.applied_to(head_sha) == Some(PullRequestAction::SendBack)
    }

    /// Returns whether the forge has the operator's approval of `head_sha`.
    #[must_use]
    pub fn approved(&self, head_sha: &str) -> bool {
        self.applied_to(head_sha) == Some(PullRequestAction::Approve)
    }

    fn applied_to(&self, head_sha: &str) -> Option<PullRequestAction> {
        let is_applied = self.state == PullRequestChangeState::Applied && self.pull_request.head_sha == head_sha;
        is_applied.then_some(self.action)
    }
}

/// The last change of each pull request that the operator changed, by its number.
pub type PullRequestChanges = BTreeMap<(RepoId, u64), PullRequestChange>;

/// Returns the change of the pull request `number` of `repo` that a world read at `read_at` (Unix epoch seconds) does not
/// show yet.
#[must_use]
pub fn newer_change<'a>(
    changes: &'a PullRequestChanges,
    repo: &RepoId,
    number: u64,
    read_at: u64,
) -> Option<&'a PullRequestChange> {
    changes.get(&(repo.clone(), number)).filter(|change| change.is_newer_than(read_at))
}

/// Persistence port for the operator's changes of held pull requests. Each write is one transaction.
pub trait PullRequestChangeStore {
    /// Returns the last change of each pull request.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure or a stored row that does not parse.
    fn pull_request_changes(&self) -> Result<PullRequestChanges>;

    /// Records `action` on `shown` as waiting, in place of the pull request's earlier change, which is never applied.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Validation`] while the daemon applies the earlier change, or
    /// [`crate::error::Error::Database`] on storage failure.
    fn change_pull_request(
        &self,
        shown: &ShownPullRequest,
        action: PullRequestAction,
        undo: UndoTime,
    ) -> Result<PullRequestChange>;

    /// Forgets the change `id`, which waits or was not applied.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::too_late_to_undo`] when the change was replaced or taken up, or
    /// [`crate::error::Error::Database`] on storage failure.
    fn undo_pull_request_change(&self, id: u64) -> Result<()>;

    /// Marks the waiting change `id` as [`PullRequestChangeState::Applying`] and returns it, or `None` when it was undone,
    /// replaced, or taken up before.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn take_up_pull_request_change(&self, id: u64) -> Result<Option<PullRequestChange>>;

    /// Marks the change `id`, which the daemon took up, as applied at `now` (Unix epoch seconds). An approval also ends
    /// the operator's own hold of the issue.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn conclude_pull_request_change(&self, id: u64, now: u64) -> Result<()>;

    /// Marks the change `id`, which the daemon took up, as not applied because of `reason`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn refuse_pull_request_change(&self, id: u64, reason: &str) -> Result<()>;

    /// Makes the change `id`, which the daemon did not apply, wait for a new undo time, and returns it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Validation`] when no such change exists, or [`crate::error::Error::Database`] on
    /// storage failure.
    fn send_pull_request_change_again(&self, id: u64, undo: UndoTime) -> Result<PullRequestChange>;

    /// Marks each change that waits or that the daemon took up as not applied because of `reason`, for what an earlier
    /// daemon left behind.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn refuse_unfinished_pull_request_changes(&self, reason: &str) -> Result<()>;

    /// Forgets the changes of the pull requests of `repo` that are not in `open`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn drop_changes_of_closed_pull_requests(&self, repo: &RepoId, open: &BTreeSet<u64>) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_newer_than_a_world_until_one_that_was_read_after_it_applied() {
        // Setup
        let change = |state, applied_at| PullRequestChange {
            id: 1,
            pull_request: ShownPullRequest {
                repo: RepoId::parse("acme/app").expect("repo"),
                number: 7,
                head_sha: "sha-7".to_owned(),
                issue: None,
            },
            action: PullRequestAction::Approve,
            undo_until_ms: 0,
            undo_ms: 0,
            applied_at,
            state,
        };
        let changes = [
            change(PullRequestChangeState::Waiting, None),
            change(PullRequestChangeState::Applying, None),
            change(PullRequestChangeState::Applied, Some(100)),
            change(PullRequestChangeState::NotApplied { reason: "HTTP 422".to_owned() }, None),
        ];

        // Execute
        let newer = changes.map(|change| [99, 100, 101].map(|read_at| change.is_newer_than(read_at)));

        // Assert
        assert_eq!(newer, [[true; 3], [true; 3], [true, true, false], [false; 3]]);
    }
}
