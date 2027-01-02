//! Port to the mailbox that wakes an archon for work on its pull requests.

use std::collections::BTreeSet;

use crate::error::Result;

use super::{Letter, RepoId};

/// Work on an archon's pull request, bound for its mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestMail {
    /// The name of the archon, as in `[archons.<name>]`.
    pub archon: String,
    pub repo: RepoId,
    pub pr_number: u64,
    /// Tells one event from another. The mailbox takes each key once per archon.
    pub event: String,
    pub title: String,
    pub body: String,
}

/// Whether an archon's terminal may be closed now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchonActivity {
    /// The archon runs no turn, and its terminal, if one is open, holds no draft of the operator.
    Resting,
    /// The archon is in a turn, or the operator types in its terminal.
    Occupied,
}

/// The mailboxes of this machine's archons, and the terminals that they run in.
pub trait ArchonMailbox {
    /// Queues `mail`, which wakes the archon once its settle time has passed. Mail with a known event changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn queue(&self, mail: &PullRequestMail, now_epoch_secs: u64) -> Result<()>;

    /// Queues `letter` for `archon`, which wakes it as [`Self::queue`] does. An archon that already got the reply, because
    /// it started the thread or the reply names it, does not get it again.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn queue_letter(&self, archon: &str, letter: &Letter, now_epoch_secs: u64) -> Result<()>;

    /// Returns the pull requests with mail that an archon has not finished, by repository and number.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn mailed_pull_requests(&self) -> Result<BTreeSet<(RepoId, u64)>>;

    /// Returns whether `archon` is in a turn, or the operator types in its terminal.
    ///
    /// # Errors
    ///
    /// Returns an error when the archon's state cannot be read.
    fn activity(&self, archon: &str) -> Result<ArchonActivity>;

    /// Closes the terminal of `archon` unless it is occupied, so that its next turn starts in a new sandbox. Returns
    /// [`ArchonActivity::Occupied`] when it left the terminal open.
    ///
    /// # Errors
    ///
    /// Returns an error when the archon's state cannot be read, or its terminal does not close.
    fn close_terminal(&self, archon: &str) -> Result<ArchonActivity>;
}
