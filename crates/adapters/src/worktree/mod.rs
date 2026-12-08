//! Git worktree lifecycle adapter implementing [`WorktreeManager`].

use std::path::{Path, PathBuf};
use std::process::Command;

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{Checkout, CommitMessage, WorktreeManager};

use crate::git::{COMMIT_LOG_FORMAT, parse_commit_log};

/// Manages isolated git worktrees under `<common_root>/.agents/worktrees/`.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalWorktreeManager;

impl LocalWorktreeManager {
    fn common_root(repo_path: &Path) -> Result<PathBuf> {
        let common = run_git(repo_path, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let common_path = PathBuf::from(common.trim());
        common_path
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| Error::Git(format!("unexpected git-common-dir: {}", common_path.display())))
    }
}

impl WorktreeManager for LocalWorktreeManager {
    fn list_managed(&self, repo_path: &Path) -> Result<Vec<Checkout>> {
        let worktree_root = Self::common_root(repo_path)?.join(".agents").join("worktrees");
        let checkouts = self.list_checkouts(repo_path)?;
        Ok(checkouts.into_iter().filter(|c| c.path.starts_with(&worktree_root)).collect())
    }

    fn list_checkouts(&self, repo_path: &Path) -> Result<Vec<Checkout>> {
        let output = run_git(repo_path, &["worktree", "list", "--porcelain"])?;
        Ok(parse_worktree_list(&output))
    }

    fn open_or_reuse(&self, repo_path: &Path, default_branch: &str, slug: &str, branch: &str) -> Result<PathBuf> {
        let root = Self::common_root(repo_path)?;
        let worktree = root.join(".agents").join("worktrees").join(slug);
        if worktree.is_dir() {
            return Ok(worktree);
        }

        let _fetch = run_git(&root, &["fetch", "--quiet", "origin", default_branch])?;
        let ref_check = Command::new("git")
            .args(["show-ref", "--quiet", "--verify", &format!("refs/heads/{branch}")])
            .current_dir(&root)
            .status()
            .map_err(|err| Error::Git(format!("failed checking branch ref `{branch}`: {err}")))?;

        let wt_str = worktree.to_string_lossy().into_owned();
        if ref_check.success() {
            let _out = run_git(&root, &["worktree", "add", "--quiet", &wt_str, branch])?;
        } else {
            let start_point = format!("origin/{default_branch}");
            let _out = run_git(&root, &["worktree", "add", "--quiet", "-b", branch, &wt_str, &start_point])?;
        }

        Ok(worktree)
    }

    fn is_dirty(&self, worktree: &Path) -> Result<bool> {
        let status = run_git(worktree, &["status", "--porcelain"])?;
        Ok(!status.trim().is_empty())
    }

    fn unpushed_commits(&self, worktree: &Path) -> Result<Vec<CommitMessage>> {
        let log =
            run_git(worktree, &[&["log"], COMMIT_LOG_FORMAT.as_slice(), &["HEAD", "--not", "--remotes"]].concat())?;
        Ok(parse_commit_log(&log))
    }

    fn has_commits_beyond(&self, worktree: &Path, base: &str) -> Result<bool> {
        let count = run_git(worktree, &["rev-list", "--count", &format!("{base}..HEAD")])?;
        let count: u64 =
            count.trim().parse().map_err(|err| Error::Git(format!("git rev-list --count printed `{count}`: {err}")))?;
        Ok(count > 0)
    }

    fn remove_worktree(&self, repo_path: &Path, worktree: &Path, branch: &str) -> Result<()> {
        let root = Self::common_root(repo_path)?;
        let wt_str = worktree.to_string_lossy().into_owned();
        let _rm = run_git(&root, &["worktree", "remove", &wt_str])?;
        let _branch = run_git(&root, &["branch", "--quiet", "-D", branch])?;
        Ok(())
    }

    fn shared_target_dir(&self, repo_path: &Path) -> PathBuf {
        Self::common_root(repo_path).unwrap_or_else(|_| repo_path.to_path_buf()).join(".agents").join("target")
    }
}

/// Reads `git worktree list --porcelain`, skipping bare and detached entries since they have no branch.
fn parse_worktree_list(porcelain: &str) -> Vec<Checkout> {
    let mut checkouts = Vec::new();
    let mut current_path: Option<PathBuf> = None;
    let mut current_head: Option<String> = None;
    for line in porcelain.lines() {
        if let Some(path_str) = line.strip_prefix("worktree ") {
            current_path = Some(PathBuf::from(path_str));
            current_head = None;
        } else if let Some(head_sha) = line.strip_prefix("HEAD ") {
            current_head = Some(head_sha.trim().to_owned());
        } else if let Some(branch_ref) = line.strip_prefix("branch ")
            && let Some(path) = current_path.take()
        {
            let branch = branch_ref.strip_prefix("refs/heads/").unwrap_or(branch_ref).to_owned();
            let head = current_head.take().unwrap_or_default();
            checkouts.push(Checkout { path, branch, head });
        } else if line.is_empty() {
            current_path = None;
            current_head = None;
        }
    }
    checkouts
}

fn run_git(repo_path: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .output()
        .map_err(|err| Error::Git(format!("failed to run git: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Git(format!("git {} failed: {}", args.join(" "), stderr.trim())));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egregore_domain::ports::Checkout;

    use super::parse_worktree_list;

    #[test]
    fn worktree_list_keeps_every_branch_checkout_and_skips_detached_and_bare_ones() {
        let porcelain = "worktree /repo\nHEAD aaa\nbranch refs/heads/main\n\n\
                         worktree /repo/.agents/worktrees/issue-7\nHEAD bbb\nbranch refs/heads/egregore/issue-7\n\n\
                         worktree /scratch/bisect\nHEAD ccc\ndetached\n\n\
                         worktree /mirror.git\nbare\n\n\
                         worktree /side\nHEAD ddd\nbranch refs/heads/fix/red-ci\n";

        let checkouts = parse_worktree_list(porcelain);

        let expected = [
            ("/repo", "main", "aaa"),
            ("/repo/.agents/worktrees/issue-7", "egregore/issue-7", "bbb"),
            ("/side", "fix/red-ci", "ddd"),
        ]
        .map(|(path, branch, head)| Checkout {
            path: PathBuf::from(path),
            branch: branch.to_owned(),
            head: head.to_owned(),
        });
        assert_eq!(checkouts, expected);
    }
}
