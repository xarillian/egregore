//! Repository/project scope resolution for `oneironautics`.

use std::path::{Path, PathBuf};
use std::process::Command;

use egregore_contracts::ids::ISSUE_SLUG_PREFIX;

/// Returns the issue, such as `#632`, of a directory in an `issue-<number>` worktree, at any depth below it.
#[must_use]
pub fn issue_of_worktree(cwd: &Path) -> Option<String> {
    let names: Vec<&str> = cwd.iter().filter_map(|name| name.to_str()).collect();
    names.windows(2).find_map(|pair| {
        let [parent, worktree] = pair else {
            return None;
        };
        let number = worktree.strip_prefix(ISSUE_SLUG_PREFIX).filter(|_| *parent == "worktrees")?;
        let digits = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
        digits.then(|| format!("#{number}"))
    })
}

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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use proptest::prelude::*;

    use super::issue_of_worktree;

    proptest! {
        #[test]
        fn every_directory_of_an_issue_worktree_belongs_to_that_issue_and_no_other_worktree_does(
            number in "[0-9]{1,6}",
            below in prop::collection::vec("[a-z]{1,8}", 0..4),
            other in "(issue-|issue-[a-z]{1,4}|[0-9]{1,4}-[a-z]{1,8}|chr-[0-9]{1,4}|slop-audit)",
        ) {
            // Setup
            let within = |name: &str| {
                let mut cwd = PathBuf::from("/home/me/repo/.agents/worktrees");
                cwd.push(name);
                cwd.extend(&below);
                cwd
            };

            // Execute
            let issue = issue_of_worktree(&within(&format!("issue-{number}")));
            let unnamed = issue_of_worktree(&within(&other));

            // Assert
            prop_assert_eq!(issue, Some(format!("#{number}")));
            prop_assert_eq!(unnamed, None);
        }
    }
}
