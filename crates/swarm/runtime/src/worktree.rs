//! Git worktree lifecycle adapter implementing [`WorktreeManager`].

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::fingerprint::Fingerprint;
use egregore_contracts::git::CommitMessage;
use egregore_contracts::ids::ISSUE_BRANCH_PREFIX;
use egregore_contracts::{Checkout, GuardedFiles, WorktreeManager};

use crate::git::{COMMIT_LOG_FORMAT, common_dir, main_checkout_root, parse_commit_log, run_git};
use crate::logged_command::{Exit, run_logged};
use crate::{guarded_merge, review_copy, xdg_path};

const FINGERPRINT_FILE: &str = "egregore-fingerprint";

/// Marks, in its git directory, a worktree on a local branch that a person made and that outlives the worktree.
const KEEP_BRANCH_FILE: &str = "egregore-keep-branch";

/// How long a worktree's teardown may run before it is stopped, so a hung command cannot stall the daemon's pass.
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(300);

/// How often a running teardown is checked for its exit.
const TEARDOWN_POLL: Duration = Duration::from_millis(200);

/// Manages isolated git worktrees under `.agents/worktrees/` of the main checkout.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalWorktreeManager;

impl WorktreeManager for LocalWorktreeManager {
    fn list_managed(&self, repo_path: &Path) -> Result<Vec<Checkout>> {
        let worktree_root = worktrees_dir(&main_checkout_root(repo_path)?);
        let checkouts = self.list_checkouts(repo_path)?;
        Ok(checkouts.into_iter().filter(|c| c.path.starts_with(&worktree_root)).collect())
    }

    fn list_checkouts(&self, repo_path: &Path) -> Result<Vec<Checkout>> {
        let output = run_git(repo_path, &["worktree", "list", "--porcelain"])?;
        let mut checkouts = parse_worktree_list(&output);
        // Git keeps listing a worktree after its directory is deleted, and nothing can be read from it.
        checkouts.retain(|checkout| checkout.path.is_dir());
        for checkout in &mut checkouts {
            // An unreadable fingerprint lists as none; the launch reads it again and fails loudly there.
            checkout.fingerprint = self.read_fingerprint(&checkout.path).ok().flatten();
        }
        Ok(checkouts)
    }

    fn open_or_reuse(&self, repo_path: &Path, default_branch: &str, slug: &str, branch: &str) -> Result<PathBuf> {
        let root = main_checkout_root(repo_path)?;
        let worktree = worktrees_dir(&root).join(slug);
        if worktree.is_dir() {
            return Ok(worktree);
        }

        forget_deleted(&root, &worktree, branch)?;
        let _fetch = run_git(&root, &["fetch", "--quiet", "origin", default_branch])?;
        let wt_str = worktree.to_string_lossy().into_owned();
        if has_local_branch(&root, branch)? {
            let _out = run_git(&root, &["worktree", "add", "--quiet", &wt_str, branch])?;
        } else {
            let start_point = format!("origin/{default_branch}");
            let _out = run_git(&root, &["worktree", "add", "--quiet", "-b", branch, &wt_str, &start_point])?;
        }

        Ok(worktree)
    }

    fn open_for_pull_request(&self, repo_path: &Path, slug: &str, head_ref: &str) -> Result<PathBuf> {
        let root = main_checkout_root(repo_path)?;
        let worktree = worktrees_dir(&root).join(slug);
        if worktree.is_dir() {
            let on = run_git(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"])?;
            return if on.trim() == head_ref {
                Ok(worktree)
            } else {
                Err(Error::Git(format!("{} is on `{}`, not on `{head_ref}`", worktree.display(), on.trim())))
            };
        }

        forget_deleted(&root, &worktree, head_ref)?;
        let remote_ref = format!("origin/{head_ref}");
        let refspec = format!("+refs/heads/{head_ref}:refs/remotes/{remote_ref}");
        let _fetch = run_git(&root, &["fetch", "--quiet", "origin", &refspec])?;
        let wt_str = worktree.to_string_lossy().into_owned();
        if !has_local_branch(&root, head_ref)? {
            let _out =
                run_git(&root, &["worktree", "add", "--quiet", "--track", "-b", head_ref, &wt_str, &remote_ref])?;
            return Ok(worktree);
        }

        let _out = run_git(&root, &["worktree", "add", "--quiet", &wt_str, head_ref])?;
        // Never reset a diverged branch: it may hold commits nobody pushed.
        if let Err(refusal) = fast_forward(&worktree, head_ref, &remote_ref) {
            let removal = match run_git(&root, &["worktree", "remove", "--force", &wt_str]) {
                Ok(_) => String::new(),
                Err(removal) => format!("; removing {wt_str} also failed: {removal}"),
            };
            return Err(Error::Git(format!("{refusal}{removal}")));
        }
        let _upstream = run_git(&worktree, &["branch", "--quiet", "--set-upstream-to", &remote_ref])?;
        if !head_ref.starts_with(ISSUE_BRANCH_PREFIX) {
            write_in_git_dir(&worktree, KEEP_BRANCH_FILE, "")?;
        }
        Ok(worktree)
    }

    fn write_fingerprint(&self, worktree: &Path, fingerprint: &Fingerprint) -> Result<()> {
        write_in_git_dir(worktree, FINGERPRINT_FILE, &format!("{fingerprint}\n"))
    }

    fn read_fingerprint(&self, worktree: &Path) -> Result<Option<Fingerprint>> {
        let Some(path) = git_dir(worktree)?.map(|dir| dir.join(FINGERPRINT_FILE)) else {
            return Ok(None);
        };
        match fs::read_to_string(&path) {
            Ok(text) => Ok(Fingerprint::parse(text.trim())),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(Error::Git(format!("failed to read {}: {err}", path.display()))),
        }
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

    fn tear_down(&self, worktree: &Path, command: &[String]) -> Result<()> {
        let log = teardown_log(worktree)?;
        let deadline = Instant::now() + TEARDOWN_TIMEOUT;
        match run_logged(command, Some(worktree), &log, deadline, TEARDOWN_POLL)? {
            Exit::Success => Ok(()),
            Exit::Failed(reason) => Err(Error::RuleCommand(format!("teardown {reason}"))),
        }
    }

    fn remove_worktree(&self, repo_path: &Path, worktree: &Path, branch: &str) -> Result<()> {
        let root = main_checkout_root(repo_path)?;
        let wt_str = worktree.to_string_lossy().into_owned();
        let keeps_branch = git_dir(worktree)?.is_some_and(|dir| dir.join(KEEP_BRANCH_FILE).exists());
        let _rm = run_git(&root, &["worktree", "remove", &wt_str])?;
        if !keeps_branch {
            let _branch = run_git(&root, &["branch", "--quiet", "-D", branch])?;
        }
        Ok(())
    }

    fn shared_target_dir(&self, repo_path: &Path) -> Result<PathBuf> {
        let shared = main_checkout_root(repo_path)?.join(".agents").join("target");
        fs::create_dir_all(&shared)?;
        Ok(shared)
    }

    fn bring_guarded_files(&self, worktree: &Path, default_branch: &str, tip: &str) -> Result<GuardedFiles> {
        let state_dir = xdg_path("XDG_STATE_HOME", &[".local", "state"], "", "the default branch's commit")?;
        guarded_merge::bring_guarded_files(&state_dir, worktree, default_branch, tip)
    }

    fn copy_commit(&self, repo_path: &Path, commit: &str, default_branch: &str, copy: &Path) -> Result<String> {
        review_copy::make(repo_path, commit, copy)?;
        let base = run_git(repo_path, &["merge-base", &format!("origin/{default_branch}"), commit])?;
        Ok(base.trim().to_owned())
    }

    fn review_copies_dir(&self) -> Result<PathBuf> {
        crate::review_copies_dir()
    }

    fn remove_copy(&self, copy: &Path) -> Result<()> {
        review_copy::remove(copy)
    }
}

impl LocalWorktreeManager {
    /// Makes a worktree at `worktree`, outside the managed directory, on the new branch `branch` from
    /// `origin/<default_branch>`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] when git does not accept `branch` as a name, when it exists here or on `origin`, or
    /// when `worktree` exists, and [`Error::Git`] when git fails. A failure leaves neither the worktree nor the branch.
    pub fn open_on_new_branch(
        &self,
        repo_path: &Path,
        default_branch: &str,
        worktree: &Path,
        branch: &str,
    ) -> Result<()> {
        let root = main_checkout_root(repo_path)?;
        if run_git(&root, &["check-ref-format", &format!("refs/heads/{branch}")]).is_err() || branch.starts_with('-') {
            return Err(Error::Validation(format!("git does not accept `{branch}` as a branch name")));
        }
        let pushed = run_git(&root, &["ls-remote", "--heads", "origin", &format!("refs/heads/{branch}")])?;
        if has_local_branch(&root, branch)? || !pushed.trim().is_empty() {
            return Err(Error::Validation(format!("the branch `{branch}` already exists. Name a new one")));
        }
        if worktree.exists() {
            return Err(Error::Validation(format!("{} already exists. Name another branch", worktree.display())));
        }
        let _fetch = run_git(&root, &["fetch", "--quiet", "origin", default_branch])?;
        let start_point = format!("origin/{default_branch}");
        // Track nothing, so that a bare `git push` never targets the default branch.
        let path = worktree.to_string_lossy();
        let added = run_git(&root, &["worktree", "add", "--quiet", "--no-track", "-b", branch, &path, &start_point]);
        added.map(drop).map_err(|err| match remove_partial(&root, worktree, branch) {
            Ok(()) => err,
            Err(left) => Error::Git(format!("{err}; removing {path} also failed: {left}")),
        })
    }
}

/// Removes what a failed `git worktree add` left at `worktree` and on `branch`, which it created. Git makes the branch
/// before the files, and keeps both when a `post-checkout` hook fails.
fn remove_partial(root: &Path, worktree: &Path, branch: &str) -> Result<()> {
    if worktree.exists() {
        let _out = run_git(root, &["worktree", "remove", "--force", &worktree.to_string_lossy()])?;
    }
    if has_local_branch(root, branch)? {
        let _out = run_git(root, &["branch", "--quiet", "-D", branch])?;
    }
    Ok(())
}

/// Drops git's records of deleted managed worktrees at `worktree` or on `branch`, since `git worktree add` refuses a
/// recorded path and a branch that another record holds. A worktree elsewhere may only be on an unmounted disk, so its
/// record stays.
fn forget_deleted(root: &Path, worktree: &Path, branch: &str) -> Result<()> {
    let recorded = parse_worktree_list(&run_git(root, &["worktree", "list", "--porcelain"])?);
    let managed = worktrees_dir(root);
    let blocking = |checkout: &&Checkout| {
        checkout.path == worktree || (checkout.branch == branch && checkout.path.starts_with(&managed))
    };
    for deleted in recorded.iter().filter(blocking).filter(|checkout| !checkout.path.is_dir()) {
        let _out = run_git(root, &["worktree", "remove", &deleted.path.to_string_lossy()])?;
    }
    Ok(())
}

/// Brings `branch`, checked out in `worktree`, to the pull request's pushed head `remote_ref`.
///
/// # Errors
///
/// Returns [`Error::Git`] when the branch holds commits that `remote_ref` does not.
fn fast_forward(worktree: &Path, branch: &str, remote_ref: &str) -> Result<()> {
    if let Err(err) = run_git(worktree, &["merge", "--ff-only", "--quiet", remote_ref]) {
        return Err(Error::Git(format!(
            "local branch `{branch}` has diverged from the pull request's head `{remote_ref}`: {err}"
        )));
    }
    // A fast-forward also succeeds on a branch that is ahead, and leaves it there.
    if LocalWorktreeManager.has_commits_beyond(worktree, remote_ref)? {
        return Err(Error::Git(format!(
            "local branch `{branch}` has unpushed commits beyond the pull request's head `{remote_ref}`"
        )));
    }
    Ok(())
}

/// Returns where the teardown of `worktree` writes its output: a file in the repository's shared git directory, which
/// outlives the worktree and is never committed.
fn teardown_log(worktree: &Path) -> Result<PathBuf> {
    let name = worktree.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    Ok(common_dir(worktree)?.join(format!("egregore-teardown-{name}.log")))
}

/// Returns the directory that holds the managed worktrees of the repository containing `repo_path`.
///
/// # Errors
///
/// Returns [`Error::Git`] if `repo_path` is not inside a git checkout.
pub fn managed_worktrees_dir(repo_path: &Path) -> Result<PathBuf> {
    Ok(worktrees_dir(&main_checkout_root(repo_path)?))
}

/// Returns the directory holding the managed worktrees of the main checkout at `root`.
fn worktrees_dir(root: &Path) -> PathBuf {
    root.join(".agents").join("worktrees")
}

/// Writes `content` to the file `name` in the git directory of `worktree`, which is never committed.
fn write_in_git_dir(worktree: &Path, name: &str, content: &str) -> Result<()> {
    let git_dir =
        git_dir(worktree)?.ok_or_else(|| Error::Git(format!("{} is not a git checkout", worktree.display())))?;
    let path = git_dir.join(name);
    fs::write(&path, content).map_err(|err| Error::Git(format!("failed to write {}: {err}", path.display())))
}

/// Returns the git directory of `worktree`. A linked worktree's `.git` is a file naming that directory, possibly
/// relative to the worktree. The main checkout's is the directory. Returns `None` when `worktree` has no `.git`, as a
/// worktree git still lists after its directory was deleted.
fn git_dir(worktree: &Path) -> Result<Option<PathBuf>> {
    let dot_git = worktree.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let pointer = match fs::read_to_string(&dot_git) {
            Ok(pointer) => pointer,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(Error::Git(format!("failed to read {}: {err}", dot_git.display()))),
        };
        let target = pointer
            .lines()
            .find_map(|line| line.strip_prefix("gitdir:"))
            .ok_or_else(|| Error::Git(format!("{} names no git directory", dot_git.display())))?;
        worktree.join(target.trim())
    };
    Ok(Some(git_dir))
}

fn has_local_branch(root: &Path, branch: &str) -> Result<bool> {
    let status = Command::new("git")
        .args(["show-ref", "--quiet", "--verify", &format!("refs/heads/{branch}")])
        .current_dir(root)
        .status()
        .map_err(|err| Error::Git(format!("failed checking branch ref `{branch}`: {err}")))?;
    Ok(status.success())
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
            checkouts.push(Checkout { path, branch, head, fingerprint: None });
        } else if line.is_empty() {
            current_path = None;
            current_head = None;
        }
    }
    checkouts
}

#[cfg(test)]
mod tests;
