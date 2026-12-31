//! What a reviewer can reach and write from its sandbox, in a real `bwrap`.

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Output;

use egregore_contracts::WorktreeManager as _;
use egregore_swarm_runtime::sandbox::{ReviewerRoom, Sandbox, SandboxHost};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use egregore_test_support::git::TempRepo;

use crate::isolated;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const BRANCH: &str = "egregore/issue-7";

/// A project with an `origin` and the worktree of an implementing agent, and the copy of its commit that a reviewer reads.
struct Review {
    dir: TempRepo,
    worktree: PathBuf,
    copy: PathBuf,
    commit: String,
}

impl Review {
    fn new(prefix: &str) -> TestResult<Self> {
        let dir = TempRepo::new(prefix)?;
        let (origin, app) = (dir.path.join("origin.git"), dir.path.join("app"));
        let worktree = app.join(".agents/worktrees/issue-7");
        for made in [&origin, &app, &dir.path.join("home")] {
            fs::create_dir_all(made)?;
        }
        git(&origin, &["init", "--bare", "--quiet", "--initial-branch=main"])?;
        git(&app, &["init", "--quiet", "--initial-branch=main"])?;
        git(&app, &["remote", "add", "origin", &origin.display().to_string()])?;
        fs::write(app.join("lib.rs"), "one\n")?;
        git(&app, &["add", "lib.rs"])?;
        git(&app, &["commit", "--quiet", "-m", "feat: begin"])?;
        git(&app, &["push", "--quiet", "origin", "main"])?;
        git(&app, &["worktree", "add", "--quiet", "-b", BRANCH, &worktree.display().to_string()])?;
        fs::write(worktree.join("lib.rs"), "two\n")?;
        git(&worktree, &["commit", "--quiet", "--all", "-m", "feat: change it"])?;
        let commit = git(&worktree, &["rev-parse", "HEAD"])?;
        let copy = dir.path.join("state/reviews/app-7-1");
        LocalWorktreeManager.copy_commit(&app, &commit, "main", &copy)?;
        Ok(Self { dir, worktree, copy, commit })
    }

    /// Runs `script` in the room of the reviewer.
    fn run(&self, script: &str) -> TestResult<Output> {
        let home = self.dir.path.join("home");
        let sandbox = Sandbox::new(SandboxHost {
            bwrap: Some(on_path("bwrap").ok_or("this test needs bubblewrap: `bwrap` is not on PATH")?),
            systemd_run: None,
            slice_shares: egregore_swarm_runtime::agent_slice::Shares::default(),
            runtime_dir: None,
            state_dir: self.dir.path.join("state"),
            memory_dir: home.join(".local/state/oneironautics"),
            broker_socket: self.dir.path.join("broker/broker.sock"),
            read_only: Vec::new(),
            writable: Vec::new(),
            locked: Vec::new(),
            masked: Vec::new(),
            home: home.clone(),
        });
        let command = sandbox.wrap_reviewer(&ReviewerRoom { copy: &self.copy, board_socket: None })?;
        let (program, args) = command.split_first().ok_or("an empty command")?;
        let mut run = isolated::binary(program, &home);
        run.args(args).args(["sh", "-c", script]);
        for (key, value) in IDENTITY {
            run.env(key, value);
        }
        Ok(run.output()?)
    }

    /// Returns the content of the worktree, and every ref of the project and of `origin`.
    fn state(&self) -> TestResult<[String; 4]> {
        let origin = self.dir.path.join("origin.git");
        let refs = ["for-each-ref"];
        Ok([
            fs::read_to_string(self.worktree.join("lib.rs"))?,
            git(&self.worktree, &["status", "--porcelain"])?,
            git(&self.worktree, &refs)?,
            git(&origin, &refs)?,
        ])
    }
}

const IDENTITY: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "agent"),
    ("GIT_AUTHOR_EMAIL", "agent@example.com"),
    ("GIT_COMMITTER_NAME", "agent"),
    ("GIT_COMMITTER_EMAIL", "agent@example.com"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

fn git(dir: &std::path::Path, args: &[&str]) -> io::Result<String> {
    let output = std::process::Command::new("git").args(args).current_dir(dir).envs(IDENTITY).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!("git {args:?}: {}", String::from_utf8_lossy(&output.stderr))));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn on_path(program: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?).map(|dir| dir.join(program)).find(|path| path.is_file())
}

/// Returns a script that prints the name of each of `attempts` whose command succeeds.
fn succeeding(attempts: &[(&str, String)]) -> String {
    let lines: Vec<String> =
        attempts.iter().map(|(name, command)| format!("( {command} ) >/dev/null 2>&1 && echo {name}")).collect();
    format!("{}\ntrue", lines.join("\n"))
}

#[test]
fn a_reviewer_reads_the_commit_and_its_history_without_the_projects_checkout() -> TestResult {
    // Setup
    let review = Review::new("reviewer-reads")?;

    // Execute
    let output = review.run("cat lib.rs && git log --format=%s && git rev-parse HEAD && git remote get-url origin")?;

    // Assert
    let origin = review.dir.path.join("origin.git");
    let expected = format!("two\nfeat: change it\nfeat: begin\n{}\n{}\n", review.commit, origin.display());
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected, "{}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

#[test]
fn a_reviewer_can_change_no_file_of_the_worktree_and_push_no_commit() -> TestResult {
    // Setup
    let review = Review::new("reviewer-writes")?;
    let before = review.state()?;
    let push = format!("git push --quiet origin {}:refs/heads/pushed", review.commit);
    let attempts = [
        ("read", "cat lib.rs".to_owned()),
        ("write-copy", "echo three > lib.rs".to_owned()),
        ("write-git-config", "git config user.name reviewer".to_owned()),
        ("write-worktree", format!("echo three > '{}'", review.worktree.join("lib.rs").display())),
        ("commit", "git commit --allow-empty -m change".to_owned()),
        ("push", push.clone()),
        ("write-root", "touch /left".to_owned()),
    ];

    // Execute
    let output = review.run(&succeeding(&attempts))?;
    let after = review.state()?;
    let pushed_outside = std::process::Command::new("sh").args(["-c", &push]).current_dir(&review.copy).status()?;

    // Assert
    assert_eq!(String::from_utf8_lossy(&output.stdout), "read\n", "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(after, before);
    assert!(pushed_outside.success(), "the same push works outside the room");
    assert_ne!(review.state()?, before);
    Ok(())
}

#[test]
fn a_file_over_the_limit_does_not_fit_in_the_tmp_of_a_reviewer() -> TestResult {
    // Setup
    let review = Review::new("reviewer-tmp")?;
    let fill = |path: &str, mebibytes: u32| {
        format!("head -c {mebibytes}M /dev/zero > {path}/build && rm {path}/build || {{ rm -f {path}/build; false; }}")
    };
    let attempts = [
        ("small-tmp", fill("/tmp", 8)),
        ("large-tmp", fill("/tmp", 300)),
        ("large-home", fill("\"$HOME\"", 300)),
        ("large-shm", fill("/dev/shm", 300)),
        ("dev", fill("/dev", 1)),
    ];

    // Execute
    let output = review.run(&succeeding(&attempts))?;

    // Assert
    assert_eq!(String::from_utf8_lossy(&output.stdout), "small-tmp\n", "{}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}
