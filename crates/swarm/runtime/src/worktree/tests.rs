use std::path::PathBuf;

use egregore_contracts::error::{Error, Result};
use egregore_contracts::fingerprint::Fingerprint;
use egregore_contracts::{Checkout, WorktreeManager};
use egregore_test_support::git::{TempRepo, git_in};

use super::{LocalWorktreeManager, parse_worktree_list};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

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

    fn open(&self) -> Result<PathBuf> {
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

#[test]
fn removing_the_worktree_of_a_pull_request_keeps_a_local_branch_a_person_made_and_deletes_any_other() -> TestResult {
    // Setup
    let by_hand = Pushed::new("prwt-keep")?;
    let remote_only = Pushed::new("prwt-drop")?;
    remote_only.repo.git(&["branch", "--quiet", "-D", "feature/x"])?;

    // Execute
    for pushed in [&by_hand, &remote_only] {
        LocalWorktreeManager.remove_worktree(&pushed.repo.path, &pushed.open()?, "feature/x")?;
    }

    // Assert
    let branches = |pushed: &Pushed| git_in(&pushed.repo.path, &["branch", "--list", "feature/x"]);
    assert_eq!((branches(&by_hand)?.as_str(), branches(&remote_only)?.as_str()), ("feature/x", ""));
    Ok(())
}

#[test]
fn a_pull_request_worktree_that_left_its_branch_is_refused() -> TestResult {
    // Setup
    let pushed = Pushed::new("prwt-detached")?;
    git_in(&pushed.open()?, &["checkout", "--quiet", "--detach"])?;

    // Execute
    let refusal = pushed.open();

    // Assert
    let message = refusal.expect_err("refused").to_string();
    assert!(message.contains("is on `HEAD`, not on `feature/x`"), "{message}");
    Ok(())
}

#[test]
fn a_missing_worktree_outside_the_managed_directory_keeps_its_record_and_its_branch() -> TestResult {
    // Setup
    let pushed = Pushed::new("prwt-unmounted")?;
    let disk = TempRepo::new("prwt-disk")?;
    let (elsewhere, unmounted) = (disk.path.join("mounted"), disk.path.join("unmounted"));
    pushed.repo.git(&["worktree", "add", "--quiet", &elsewhere.display().to_string(), "feature/x"])?;
    std::fs::rename(&elsewhere, &unmounted)?;

    // Execute
    let opened = pushed.open();

    // Assert
    assert!(opened.is_err(), "{opened:?}");
    std::fs::rename(&unmounted, &elsewhere)?;
    assert_eq!(git_in(&elsewhere, &["rev-parse", "HEAD"])?, pushed.head);
    Ok(())
}

#[test]
fn a_new_branch_takes_only_a_name_git_accepts_and_that_neither_the_checkout_nor_origin_has() -> TestResult {
    // Setup
    let pushed = Pushed::new("prwt-names")?;
    pushed.repo.git(&["branch", "--quiet", "local-only", "main"])?;
    pushed.repo.git(&["branch", "--quiet", "-D", "feature/x"])?;
    let folder = TempRepo::new("prwt-names-folder")?;
    let refused = [
        ("two..dots", "does not accept"),
        ("-dash", "does not accept"),
        ("local-only", "already exists"),
        ("feature/x", "already exists"),
    ];
    for (branch, reason) in refused {
        // Execute
        let worktree = folder.path.join("fix");
        let opened = LocalWorktreeManager.open_on_new_branch(&pushed.repo.path, "main", &worktree, branch);

        // Assert
        let error = opened.expect_err(branch);
        assert!(matches!(error, Error::Validation(_)), "{error:?}");
        assert!(error.to_string().contains(reason), "{error}");
        assert!(!worktree.exists(), "{branch}");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_new_branch_whose_checkout_hook_fails_leaves_neither_a_worktree_nor_a_branch() -> TestResult {
    // Setup
    let pushed = Pushed::new("prwt-hook")?;
    let folder = TempRepo::new("prwt-folder")?;
    let hook = pushed.repo.path.join(".git/hooks/post-checkout");
    pushed.repo.write(".git/hooks/post-checkout", "#!/bin/sh\nexit 1\n")?;
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    let worktree = folder.path.join("fix");
    let open = || LocalWorktreeManager.open_on_new_branch(&pushed.repo.path, "main", &worktree, "fix");

    // Execute
    let failed = open();
    let left = (worktree.exists(), pushed.repo.git(&["branch", "--list", "fix"])?);
    std::fs::remove_file(&hook)?;
    let again = open();

    // Assert
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(left, (false, String::new()));
    assert!(again.is_ok(), "{again:?}");
    Ok(())
}

#[test]
fn worktree_list_keeps_every_branch_checkout_and_skips_detached_and_bare_ones() {
    // Setup
    let porcelain = "worktree /repo\nHEAD aaa\nbranch refs/heads/main\n\n\
                     worktree /repo/.agents/worktrees/issue-7\nHEAD bbb\nbranch refs/heads/egregore/issue-7\n\n\
                     worktree /scratch/bisect\nHEAD ccc\ndetached\n\n\
                     worktree /mirror.git\nbare\n\n\
                     worktree /side\nHEAD ddd\nbranch refs/heads/fix/red-ci\n";

    // Execute
    let checkouts = parse_worktree_list(porcelain);

    // Assert
    let expected = [
        ("/repo", "main", "aaa"),
        ("/repo/.agents/worktrees/issue-7", "egregore/issue-7", "bbb"),
        ("/side", "fix/red-ci", "ddd"),
    ]
    .map(|(path, branch, head)| Checkout {
        path: PathBuf::from(path),
        branch: branch.to_owned(),
        head: head.to_owned(),
        fingerprint: None,
    });
    assert_eq!(checkouts, expected);
}

#[test]
fn every_worktree_gets_the_same_shared_target_directory_created_in_the_main_checkout() -> TestResult {
    // Setup
    let pushed = Pushed::new("shared-target")?;
    let worktree = pushed.open()?;

    // Execute
    let from_worktree = LocalWorktreeManager.shared_target_dir(&worktree)?;
    let from_checkout = LocalWorktreeManager.shared_target_dir(&pushed.repo.path)?;

    // Assert
    assert_eq!(from_worktree, from_checkout);
    assert_eq!(from_checkout, pushed.repo.path.join(".agents/target"));
    assert!(from_checkout.is_dir());
    Ok(())
}
