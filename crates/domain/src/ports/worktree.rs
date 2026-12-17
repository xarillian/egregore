//! Git worktree lifecycle manager port.

use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::fingerprint::Fingerprint;

use super::CommitMessage;

/// Git checkout of a branch: the main checkout or a linked worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub path: PathBuf,
    pub branch: String,
    pub head: String,
    /// The fingerprint the daemon wrote into the checkout's git directory, `None` for a checkout it did not make.
    pub fingerprint: Option<Fingerprint>,
}

/// Alias kept for mirror and reconciler call sites that refer to a branch checkout as a managed worktree.
pub type ManagedWorktree = Checkout;

/// Git worktree lifecycle manager port.
pub trait WorktreeManager: Sync {
    /// Lists worktrees currently checked out under `<repo_path>/.agents/worktrees/`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] on git worktree inspection failure.
    fn list_managed(&self, repo_path: &Path) -> Result<Vec<Checkout>>;

    /// Lists every checkout of `repo_path` that has a branch, the main checkout included.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] on git worktree inspection failure.
    fn list_checkouts(&self, repo_path: &Path) -> Result<Vec<Checkout>>;

    /// Opens or reuses a worktree at `<repo_path>/.agents/worktrees/<slug>` off `origin/<default_branch>`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if git worktree creation fails.
    fn open_or_reuse(&self, repo_path: &Path, default_branch: &str, slug: &str, branch: &str) -> Result<PathBuf>;

    /// Opens or reuses a worktree at `<repo_path>/.agents/worktrees/<slug>` holding the head of `origin/<head_ref>`, the
    /// head branch of an existing pull request.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if the fetch or worktree creation fails, or if a local `head_ref` has diverged from the
    /// pull request's head.
    fn open_for_pull_request(&self, repo_path: &Path, slug: &str, head_ref: &str) -> Result<PathBuf>;

    /// Writes `fingerprint` into the git directory of `worktree`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if the git directory cannot be found or written.
    fn write_fingerprint(&self, worktree: &Path, fingerprint: &Fingerprint) -> Result<()>;

    /// Reads the fingerprint in the git directory of `worktree`, `None` when there is none or it does not parse.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if the git directory cannot be found or the file cannot be read.
    fn read_fingerprint(&self, worktree: &Path) -> Result<Option<Fingerprint>>;

    /// Returns whether `worktree` has uncommitted modifications.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if git status fails.
    fn is_dirty(&self, worktree: &Path) -> Result<bool>;

    /// Lists commits checked out in `worktree` that no remote-tracking branch holds, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if `git log` fails.
    fn unpushed_commits(&self, worktree: &Path) -> Result<Vec<CommitMessage>>;

    /// Returns whether `worktree`'s `HEAD` has commits that `base` does not, pushed or not.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if `git rev-list` fails.
    fn has_commits_beyond(&self, worktree: &Path, base: &str) -> Result<bool>;

    /// Runs the project's teardown `command` in `worktree`, stopping it if it runs too long.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::RuleCommand`] when the command cannot start, fails, or runs too long, with the
    /// end of its output.
    fn tear_down(&self, worktree: &Path, command: &[String]) -> Result<()>;

    /// Removes `worktree` and deletes its local `branch`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if removal fails.
    fn remove_worktree(&self, repo_path: &Path, worktree: &Path, branch: &str) -> Result<()>;

    /// Returns the shared Cargo target directory path for `repo_path`.
    fn shared_target_dir(&self, repo_path: &Path) -> PathBuf;
}
