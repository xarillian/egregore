//! The change a working tree makes since its merge base with a base ref, uncommitted edits included.

use std::path::Path;

use egregore_factory_rules::diff::ChangeDiff;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::GitInspector;

/// Diff from the merge base of a base ref and `HEAD` to the working tree's tracked files, generated files set aside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkingChange {
    pub(crate) merge_base: String,
    pub(crate) diff: ChangeDiff,
}

/// Reads the change the working tree at `repo_path` makes against `base`.
pub(crate) fn working_change(git: &dyn GitInspector, repo_path: &Path, base: &str) -> Result<WorkingChange> {
    let merge_base = git.merge_base(repo_path, base, "HEAD")?;
    let diff = git.working_tree_diff(repo_path, &merge_base)?;
    Ok(WorkingChange { merge_base, diff })
}
