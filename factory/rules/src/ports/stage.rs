//! Stage store for a tracker whose forge cannot hold an issue's stage.

use std::collections::BTreeMap;

use crate::config::TrackerKind;
use crate::error::Result;

use super::{IssueId, RepoId, Stage};

/// Persistence of the issue stages a tracker cannot hold itself, such as Forgejo's.
///
/// The daemon and `egregore` commands are the only writers. A tracker adapter wrapped in a stage store reads and writes
/// these stages in place of labels or a status.
pub trait StageStore: Send + Sync {
    /// Returns every stage recorded for `repo`'s issues, read as `tracker`'s identifiers.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage or parse failure.
    fn stages(&self, repo: &RepoId, tracker: TrackerKind) -> Result<BTreeMap<IssueId, Stage>>;

    /// Records `stage` for `issue` in `repo`, replacing any recorded stage.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn set_stage(&self, repo: &RepoId, issue: &IssueId, stage: Stage) -> Result<()>;

    /// Forgets the stage recorded for `issue` in `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn clear_stage(&self, repo: &RepoId, issue: &IssueId) -> Result<()>;
}
