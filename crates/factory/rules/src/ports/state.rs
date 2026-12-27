//! Factory state the daemon observes and the changes to it, which the daemon log prints and the aeon queries.

use crate::error::Result;

use super::{AgentStage, RepoId};

/// One committed change to the factory's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub id: u64,
    /// When the daemon saw or made the change (Unix epoch seconds).
    pub at: u64,
    pub entry: ChangeEntry,
}

/// What changed, from which value to which, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEntry {
    /// `None` for the daemon itself.
    pub repo: Option<RepoId>,
    /// The agent (`#42/ldthmrgp`), pull request (`PR 51`), or work the change is about.
    pub subject: String,
    pub field: String,
    pub old: Option<String>,
    pub new: Option<String>,
    pub reason: Option<String>,
}

/// An agent terminal as one pass saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentObservation {
    pub repo: RepoId,
    pub work: RunWork,
    pub stage: AgentStage,
    /// The agent's sigil, or its terminal address when it has none.
    pub agent: String,
    pub terminal: String,
    pub harness: String,
    /// `None`, like the effort and branch, for an agent the daemon did not launch.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub worktree: String,
    pub branch: Option<String>,
    pub state: String,
    pub status_message: Option<String>,
}

/// The issue or pull request an agent works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunWork {
    /// An issue in its display form, such as `#42` or `OPS-7`.
    Issue(String),
    PullRequest(u64),
}

/// An open pull request as one pass saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestObservation {
    pub number: u64,
    pub issue: Option<u64>,
    pub head_sha: String,
    pub ci: String,
    /// The failed workflow and its run's URL.
    pub ci_run: Option<String>,
    pub review: Option<String>,
}

/// A pull request that closed since the last pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClosedObservation {
    pub number: u64,
    pub ending: PullRequestEnding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestEnding {
    Merged,
    Closed,
}

/// Work that cannot start or go on yet, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitObservation {
    pub work: String,
    pub reason: String,
}

/// A pull request the ledger holds as open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedPullRequest {
    pub number: u64,
    /// Epoch seconds at which its record last changed, when it was still open.
    pub recorded_at: u64,
}

/// Stores the factory's state. Each method compares what the daemon saw with the stored rows, writes the difference
/// and its changes in one transaction, and returns the changes it committed.
pub trait StateStore {
    /// Records the live agents. A terminal with no open run gets one, and an open run whose terminal is missing ends.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn observe_agents(&self, agents: &[AgentObservation], at: u64) -> Result<Vec<Change>>;

    /// Records the run of an agent the daemon launched.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn record_run_start(&self, agent: &AgentObservation, at: u64) -> Result<Change>;

    /// Ends the open run in `terminal` with `outcome`, returning `None` when it has no open run.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn end_run(&self, terminal: &str, outcome: &str, at: u64) -> Result<Option<Change>>;

    /// Records the open and newly closed pull requests of `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn observe_pull_requests(
        &self,
        repo: &RepoId,
        open: &[PullRequestObservation],
        closed: &[ClosedObservation],
        at: u64,
    ) -> Result<Vec<Change>>;

    /// Lists the pull requests of `repo` recorded as open, which includes any that ended while no daemon ran.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn recorded_open_pull_requests(&self, repo: &RepoId) -> Result<Vec<RecordedPullRequest>>;

    /// Replaces what waits in `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn observe_waits(&self, repo: &RepoId, waits: &[WaitObservation], at: u64) -> Result<Vec<Change>>;

    /// Lists what waited in `repo` when the daemon last looked.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn waits(&self, repo: &RepoId) -> Result<Vec<WaitObservation>>;

    /// Records that `call` failed with `error`. Only a new fault or a new error is a change.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn record_fault(&self, repo: Option<&RepoId>, call: &str, error: &str, at: u64) -> Result<Option<Change>>;

    /// Clears every open fault last seen before `since`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn clear_faults(&self, since: u64, at: u64) -> Result<Vec<Change>>;

    /// Returns the name of the agent whose last run was in `terminal`, such as `#42/ldthmrgp`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn agent_in(&self, terminal: &str) -> Result<Option<String>>;

    /// Records a change the daemon made that no other table holds.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_change(&self, entry: &ChangeEntry, at: u64) -> Result<Change>;

    /// Returns the changes after `id`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn changes_after(&self, id: u64) -> Result<Vec<Change>>;
}
