//! `egregore issue resolve`: an implementing agent closes an issue the default branch already solves.

use std::fmt;

use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{IssueId, IssueTracker, LedgerStore, RepoId, Resolution};

use crate::claim::current_episode;

/// Ports a resolution writes through.
pub struct ResolveDesk<'a> {
    pub tracker: &'a dyn IssueTracker,
    pub ledger: &'a dyn LedgerStore,
    pub log: &'a dyn DaemonLog,
}

impl fmt::Debug for ResolveDesk<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolveDesk").finish_non_exhaustive()
    }
}

impl ResolveDesk<'_> {
    /// Posts `comment` on the issue, labels it `duplicate`, and closes it, then records the resolution
    /// against the issue's current claim episode and `branch`, the worktree branch the agent ran on. Returns the
    /// episode.
    ///
    /// The worktree cleanup reads the episode to tell this resolution apart from a later claim of the reopened issue.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] for an empty comment or an issue the daemon never claimed, and any tracker,
    /// ledger, or log failure.
    pub fn resolve(&self, repo: &RepoId, issue: &IssueId, branch: &str, comment: &str) -> Result<u64> {
        if comment.trim().is_empty() {
            return Err(Error::Validation("the comment is empty".to_owned()));
        }
        let episode = current_episode(self.ledger, repo, issue)?;
        self.tracker.close_as_solved(issue, comment)?;
        let resolution = Resolution { repo: repo.clone(), issue: issue.clone(), episode, branch: branch.to_owned() };
        self.ledger.record_resolution(&resolution)?;
        self.log.record(&DaemonEvent::IssueResolved { repo, issue_id: issue, episode })?;
        Ok(episode)
    }
}
