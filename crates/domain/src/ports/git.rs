//! Git repository inspection and deterministic review-rule runner ports.

use std::path::{Path, PathBuf};

use crate::diff::ChangeDiff;
use crate::error::Result;
use crate::triage::review_rules::HoldReason;

/// A commit's abbreviated SHA and full message, as review triage reads them from a change's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMessage {
    pub sha: String,
    pub message: String,
}

/// Local git repository inspection port used by review triage and lints.
pub trait GitInspector {
    /// Fetches `base_ref` and `refs/pull/<pr_number>/head` from `origin` without storing credentials.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if `git fetch` fails.
    fn fetch_pr_refs(&self, repo_path: &Path, base_ref: &str, pr_number: u64) -> Result<()>;

    /// Computes `git merge-base <base_sha> <head_sha>`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if `git merge-base` fails.
    fn merge_base(&self, repo_path: &Path, base_sha: &str, head_sha: &str) -> Result<String>;

    /// Lists files touched between `base` and `head` (including rename sources).
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if `git diff` fails.
    fn changed_paths(&self, repo_path: &Path, base: &str, head: &str) -> Result<Vec<PathBuf>>;

    /// Lists the commits reachable from `head` but not from `base`, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if `git log` fails.
    fn commit_messages(&self, repo_path: &Path, base: &str, head: &str) -> Result<Vec<CommitMessage>>;

    /// Computes the diff between `base` and `head`, setting aside the files `.gitattributes` at `base` marks generated,
    /// so a change cannot mark its own files generated.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if `git diff` fails.
    fn diff(&self, repo_path: &Path, base: &str, head: &str) -> Result<ChangeDiff>;

    /// Computes the diff from `base` to the working tree's tracked files, staged or not, setting aside the files
    /// `.gitattributes` at `base` marks generated.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if `git diff` fails.
    fn working_tree_diff(&self, repo_path: &Path, base: &str) -> Result<ChangeDiff>;

    /// Returns a commit holding the working tree's tracked files, staged or not, without moving any ref, or `HEAD` itself
    /// when nothing differs from it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if git cannot record the snapshot.
    fn snapshot_working_tree(&self, repo_path: &Path) -> Result<String>;
}

/// Project-specific deterministic rule runner port.
pub trait RuleRunner {
    /// Executes `cmd` with `base` and `head` arguments in `repo_path` and parses JSON hold lines.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::RuleCommand`] if execution fails or stdout is invalid JSON lines.
    fn run_review_rules(&self, repo_path: &Path, cmd: &[String], base: &str, head: &str) -> Result<Vec<HoldReason>>;
}
