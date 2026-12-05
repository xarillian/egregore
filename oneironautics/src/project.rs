//! Repository/project scope resolution for `oneironautics`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Resolves the canonical project directory for `cwd` so worktrees share their parent repo's memory.
///
/// Submodules keep their git dir under `.git/modules/...`, so their own checkout root is used instead.
#[must_use]
pub fn project_of(cwd: &Path) -> PathBuf {
    let output = Command::new("git")
        .args(["-C"])
        .arg(cwd)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir", "--show-toplevel"])
        .output();

    let Ok(out) = output else {
        return cwd.to_path_buf();
    };
    if !out.status.success() {
        return cwd.to_path_buf();
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.trim().lines();
    let Some(git_dir_raw) = lines.next() else {
        return cwd.to_path_buf();
    };
    let Some(checkout_raw) = lines.next() else {
        return cwd.to_path_buf();
    };

    let git_dir = Path::new(git_dir_raw);
    if git_dir.file_name().is_some_and(|name| name == ".git")
        && let Some(parent) = git_dir.parent()
    {
        return parent.to_path_buf();
    }
    PathBuf::from(checkout_raw)
}
