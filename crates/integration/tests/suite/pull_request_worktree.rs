//! A worktree opened for an existing pull request starts at the head its author pushed, and the fingerprint egregore
//! writes into a worktree's git directory reads back.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::support::TempRepo;
use crate::support::TestResult;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::WorktreeManager;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

/// A main checkout whose `origin` holds branch `feature/x` one commit past `main`.
struct Pushed {
    _origin: TempRepo,
    repo: TempRepo,
    head: String,
}

impl Pushed {
    fn new(prefix: &str) -> TestResult<Self> {
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let repo = TempRepo::new(prefix)?;
        repo.write("README.md", "base\n")?;
        repo.init_git_with_base("main")?;
        repo.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        repo.git(&["push", "--quiet", "-u", "origin", "main"])?;
        let head = commit_on(&repo, "feature/x", "feature.txt", "pushed\n")?;
        repo.git(&["push", "--quiet", "origin", "feature/x"])?;
        repo.git(&["checkout", "--quiet", "main"])?;
        Ok(Self { _origin: origin, repo, head })
    }

    fn open(&self) -> egregore_factory_rules::error::Result<PathBuf> {
        LocalWorktreeManager.open_for_pull_request(&self.repo.path, "pr-7", "feature/x")
    }
}

fn commit_on(repo: &TempRepo, branch: &str, file: &str, content: &str) -> TestResult<String> {
    repo.git(&["checkout", "--quiet", "-B", branch])?;
    repo.write(file, content)?;
    repo.git(&["add", file])?;
    repo.git(&["commit", "--quiet", "-m", file])?;
    Ok(repo.git(&["rev-parse", "HEAD"])?)
}

fn git_in(dir: &Path, args: &[&str]) -> TestResult<String> {
    let out = Command::new("git").args(args).current_dir(dir).output()?;
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

#[test]
fn a_pull_request_branch_only_on_origin_opens_at_its_pushed_head_and_tracks_it() -> TestResult {
    let pushed = Pushed::new("prwt-remote-only")?;
    pushed.repo.git(&["branch", "--quiet", "-D", "feature/x"])?;

    let opened = pushed.open()?;

    assert_eq!(git_in(&opened, &["rev-parse", "HEAD"])?, pushed.head);
    assert_eq!(git_in(&opened, &["rev-parse", "--abbrev-ref", "@{upstream}"])?, "origin/feature/x");
    Ok(())
}

#[test]
fn a_stale_local_branch_fast_forwards_to_the_pushed_head() -> TestResult {
    let pushed = Pushed::new("prwt-stale")?;
    pushed.repo.git(&["branch", "--quiet", "-f", "feature/x", "main"])?;

    let opened = pushed.open()?;

    assert_eq!(git_in(&opened, &["rev-parse", "HEAD"])?, pushed.head);
    Ok(())
}

#[test]
fn a_local_branch_that_diverged_from_the_pull_request_is_refused_and_leaves_no_worktree() -> TestResult {
    let pushed = Pushed::new("prwt-diverged")?;
    pushed.repo.git(&["branch", "--quiet", "-f", "feature/x", "main"])?;
    let unpushed = commit_on(&pushed.repo, "feature/x", "local.txt", "never pushed\n")?;
    pushed.repo.git(&["checkout", "--quiet", "main"])?;

    let refused = pushed.open().expect_err("a diverged branch is refused");

    assert!(refused.to_string().contains("has diverged"), "{refused}");
    assert!(!pushed.repo.path.join(".agents/worktrees/pr-7").exists());
    assert_eq!(pushed.repo.git(&["rev-parse", "feature/x"])?, unpushed, "the unpushed commit stays");
    Ok(())
}

#[test]
fn an_existing_pull_request_worktree_is_reused_untouched() -> TestResult {
    let pushed = Pushed::new("prwt-reuse")?;
    let first = pushed.open()?;
    std::fs::write(first.join("work.txt"), "in progress\n")?;

    let second = pushed.open()?;

    assert_eq!(second, first);
    assert_eq!(std::fs::read_to_string(second.join("work.txt"))?, "in progress\n");
    Ok(())
}

#[test]
fn a_fingerprint_written_into_a_worktree_reads_back_and_stays_out_of_its_files() -> TestResult {
    let pushed = Pushed::new("prwt-fingerprint")?;
    let opened = pushed.open()?;
    let fingerprint = Fingerprint::parse("fxbg-3f9a2c").ok_or("fingerprint")?;
    assert_eq!(LocalWorktreeManager.read_fingerprint(&opened)?, None);

    LocalWorktreeManager.write_fingerprint(&opened, &fingerprint)?;

    assert_eq!(LocalWorktreeManager.read_fingerprint(&opened)?, Some(fingerprint));
    assert_eq!(git_in(&opened, &["status", "--porcelain"])?, "", "the fingerprint lives in the git directory");
    assert_eq!(LocalWorktreeManager.read_fingerprint(&pushed.repo.path)?, None, "the main checkout carries none");
    Ok(())
}

#[test]
fn a_worktree_whose_directory_was_deleted_is_not_listed_and_opens_again() -> TestResult {
    // Setup
    let pushed = Pushed::new("prwt-deleted")?;
    let issue = || LocalWorktreeManager.open_or_reuse(&pushed.repo.path, "main", "issue-9", "egregore/issue-9");
    let deleted = [pushed.open()?, issue()?];
    for worktree in &deleted {
        std::fs::remove_dir_all(worktree)?;
    }

    // Execute
    let listed = LocalWorktreeManager.list_managed(&pushed.repo.path)?;
    let reopened = [pushed.open()?, issue()?];

    // Assert
    assert_eq!(listed, []);
    assert_eq!(reopened, deleted);
    assert_eq!(git_in(&reopened[0], &["rev-parse", "HEAD"])?, pushed.head);
    assert_eq!(LocalWorktreeManager.list_managed(&pushed.repo.path)?.len(), 2);
    Ok(())
}

#[test]
fn a_local_branch_ahead_of_the_pushed_head_is_refused_and_keeps_its_commit() -> TestResult {
    // Setup
    let pushed = Pushed::new("prwt-ahead")?;
    pushed.repo.git(&["checkout", "--quiet", "feature/x"])?;
    let unpushed = commit_on(&pushed.repo, "feature/x", "local.txt", "never pushed\n")?;
    pushed.repo.git(&["checkout", "--quiet", "main"])?;

    // Execute
    let refused = pushed.open().expect_err("a branch with unpushed commits is refused");

    // Assert
    assert!(refused.to_string().contains("has unpushed commits"), "{refused}");
    assert!(!pushed.repo.path.join(".agents/worktrees/pr-7").exists());
    assert_eq!(pushed.repo.git(&["rev-parse", "feature/x"])?, unpushed);
    Ok(())
}

#[test]
fn a_branch_opens_for_its_pull_request_after_the_directory_of_its_issue_worktree_was_deleted() -> TestResult {
    // Setup
    let pushed = Pushed::new("prwt-issue-deleted")?;
    let issue = pushed.repo.path.join(".agents/worktrees/issue-7");
    pushed.repo.git(&["worktree", "add", "--quiet", &issue.display().to_string(), "feature/x"])?;
    std::fs::remove_dir_all(&issue)?;

    // Execute
    let opened = pushed.open()?;

    // Assert
    assert_eq!(git_in(&opened, &["rev-parse", "HEAD"])?, pushed.head);
    Ok(())
}
