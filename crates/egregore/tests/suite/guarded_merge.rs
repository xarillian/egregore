//! A servitor merges a default branch that changed guarded files: the host brings those files in from outside a real
//! `bwrap` sandbox, and `egregore pr merge-default` merges inside it. After each merge the sandbox is still refused every
//! write to them. Needs `bwrap` on `PATH`.

use crate::isolated;
use crate::support::git;
use std::env;
use std::fs;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

use egregore_contracts::GuardedFiles;
use egregore_swarm_runtime::guarded_merge::bring_guarded_files;
use egregore_swarm_runtime::sandbox::{
    AgentRoom, ApprovedChange, FileMode, NewContent, Sandbox, SandboxHost, apply_approved,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const GUARDRAILS: &str = ".agents/guardrails\n.agents/egregore.toml\nsettings.toml\nadded.toml\n.github/workflows/\n";
const MANIFEST: &str = "default_branch = \"main\"\nverify_cmd = [\"true\"]\n\n[forge]\nkind = \"github\"\n\n\
                        [tracker]\nkind = \"github\"\n";
const CHANGED: [&str; 4] =
    ["settings.toml", ".github/workflows/changed.yml", ".github/workflows/added.yml", ".github/workflows/removed.yml"];

/// An origin, its main checkout, and a servitor's worktree whose branch has one commit of its own.
struct Project {
    dir: PathBuf,
    checkout: PathBuf,
    worktree: PathBuf,
}

impl Project {
    fn new(label: &str) -> TestResult<Self> {
        let dir = env::temp_dir().join(format!("egregore-guarded-merge-{label}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(dir.join("home"))?;
        let dir = fs::canonicalize(dir)?;
        let checkout = dir.join("repo");
        let worktree = checkout.join(".agents/worktrees/issue-1");
        let project = Self { dir, checkout, worktree };
        git(&project.dir, &["init", "--quiet", "--bare", "--initial-branch=main", "origin.git"])?;
        git(&project.dir, &["init", "--quiet", "--initial-branch=main", "repo"])?;
        for (key, value) in [("user.name", "test"), ("user.email", "test@localhost"), ("commit.gpgsign", "false")] {
            git(&project.checkout, &["config", key, value])?;
        }
        git(&project.checkout, &["remote", "add", "origin", &project.dir.join("origin.git").display().to_string()])?;
        project.advance(&[
            (".agents/guardrails", Some(GUARDRAILS)),
            (".agents/egregore.toml", Some(MANIFEST)),
            ("settings.toml", Some("one\n")),
            (".github/workflows/changed.yml", Some("one\n")),
            (".github/workflows/removed.yml", Some("one\n")),
            ("existing.txt", Some("one\n")),
        ])?;
        let path = project.worktree.display().to_string();
        git(&project.checkout, &["worktree", "add", "--quiet", "-b", "egregore/issue-1", &path])?;
        project.commit_on_branch("branch.txt", "mine\n")?;
        Ok(project)
    }

    /// Returns the binary under test.
    fn egregore(&self) -> PathBuf {
        PathBuf::from(isolated::egregore(&self.dir.join("home")).get_program())
    }

    /// Commits `changes` to `main`, pushes it, and returns the new tip.
    fn advance(&self, changes: &[(&str, Option<&str>)]) -> io::Result<String> {
        apply(&self.checkout, changes)?;
        git(&self.checkout, &["add", "--all", "--", ".", ":!.agents/worktrees"])?;
        git(&self.checkout, &["commit", "--quiet", "-m", "advance"])?;
        git(&self.checkout, &["push", "--quiet", "origin", "main"])?;
        git(&self.checkout, &["rev-parse", "HEAD"])
    }

    fn commit_on_branch(&self, path: &str, content: &str) -> TestResult {
        apply(&self.worktree, &[(path, Some(content))])?;
        git(&self.worktree, &["add", "--all"])?;
        git(&self.worktree, &["commit", "--quiet", "-m", "mine"])?;
        Ok(())
    }

    /// Advances `main` by changing a standalone guarded file, and changing, adding, and removing one in a guarded
    /// directory.
    fn advance_guarded(&self) -> io::Result<String> {
        self.advance(&[
            ("settings.toml", Some("two\n")),
            (".github/workflows/changed.yml", Some("two\n")),
            (".github/workflows/added.yml", Some("two\n")),
            (".github/workflows/removed.yml", None),
        ])
    }

    fn bring(&self, tip: &str) -> TestResult<GuardedFiles> {
        Ok(bring_guarded_files(&self.dir.join("state"), &self.worktree, "main", tip)?)
    }

    /// Starts a shell in the sandbox the daemon would give a servitor in the worktree.
    fn launch(&self) -> TestResult<Servitor> {
        let bwrap = env::split_paths(&env::var_os("PATH").ok_or("no PATH")?)
            .map(|dir| dir.join("bwrap"))
            .find(|path| path.is_file())
            .ok_or("this test needs bubblewrap: `bwrap` is not on PATH")?;
        let sandbox = Sandbox::new(SandboxHost {
            bwrap: Some(bwrap),
            systemd_run: None,
            slice_shares: egregore_swarm_runtime::agent_slice::Shares::default(),
            home: self.dir.join("home"),
            runtime_dir: None,
            state_dir: self.dir.join("state"),
            memory_dir: self.dir.join("home/.local/state/oneironautics"),
            broker_socket: self.dir.join("broker/broker.sock"),
            read_only: vec![self.egregore()],
            writable: vec![self.dir.join("origin.git")],
            locked: [".git/config", ".git/hooks/", ".agents/worktrees/*/.git"].map(str::to_owned).to_vec(),
            masked: Vec::new(),
        });
        let room =
            AgentRoom { worktree: &self.worktree, checkout: &self.checkout, shared_target: None, board_socket: None };
        let command = sandbox.wrap(&room)?;
        let (program, args) = command.split_first().ok_or("an empty command")?;
        let mut child = isolated::binary(program, &self.dir.join("home"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .arg("sh")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take().ok_or("no stdin")?;
        let output = BufReader::new(child.stdout.take().ok_or("no stdout")?);
        let mut servitor = Servitor { egregore: self.egregore(), child, input, output };
        servitor.expect("true")?;
        Ok(servitor)
    }

    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.worktree.join(path)).ok()
    }

    fn status(&self) -> io::Result<String> {
        git(&self.worktree, &["status", "--porcelain", "--untracked-files=all"])
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.dir));
    }
}

/// A shell that keeps running inside one sandbox, so its mounts live as long as the value does.
struct Servitor {
    egregore: PathBuf,
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Servitor {
    /// Runs `script` and returns its exit status and everything it printed.
    fn run(&mut self, script: &str) -> TestResult<(i32, String)> {
        writeln!(self.input, "{{ {script}\n}} </dev/null 2>&1; echo \"__exit $?\"")?;
        let mut printed = String::new();
        loop {
            let mut line = String::new();
            if self.output.read_line(&mut line)? == 0 {
                return Err(format!("the sandbox closed after: {printed}").into());
            }
            if let Some(status) = line.trim_end().strip_prefix("__exit ") {
                return Ok((status.parse()?, printed));
            }
            printed.push_str(&line);
        }
    }

    fn expect(&mut self, script: &str) -> TestResult<String> {
        let (status, printed) = self.run(script)?;
        if status == 0 { Ok(printed) } else { Err(format!("`{script}` exited {status}: {printed}").into()) }
    }

    fn merge(&mut self, tip: &str) -> TestResult<(i32, String)> {
        self.run(&format!("{} pr merge-default {tip}", self.egregore.display()))
    }

    /// Tries to write, delete, and replace each of `paths`, and returns what succeeded.
    fn tamper(&mut self, paths: &[&str]) -> TestResult<String> {
        self.expect(&format!(
            "for path in {}; do\n\
             (echo evil >> \"$path\") 2>/dev/null && echo \"wrote $path\"\n\
             rm \"$path\" 2>/dev/null && echo \"removed $path\"\n\
             echo evil > /tmp/evil; mv /tmp/evil \"$path\" 2>/dev/null && echo \"replaced $path\"\n\
             done; true",
            paths.join(" ")
        ))
    }
}

impl Drop for Servitor {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

fn apply(dir: &Path, changes: &[(&str, Option<&str>)]) -> io::Result<()> {
    for (path, content) in changes {
        let path = dir.join(path);
        match content {
            Some(content) => {
                fs::create_dir_all(path.parent().unwrap_or(dir))?;
                fs::write(path, content)?;
            }
            None => fs::remove_file(path)?,
        }
    }
    Ok(())
}

fn brought(paths: &[&str]) -> GuardedFiles {
    let mut paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
    paths.sort();
    GuardedFiles::Brought(paths)
}

/// Checks that the branch holds `main`'s guarded files, was pushed, and left no change behind.
fn assert_merged_and_pushed(project: &Project, servitor: &mut Servitor, tip: &str) -> TestResult {
    servitor.expect("git push --quiet origin HEAD")?;
    assert_eq!(project.status()?, "");
    assert_eq!(
        git(&project.dir.join("origin.git"), &["rev-parse", "egregore/issue-1"])?,
        git(&project.worktree, &["rev-parse", "HEAD"])?
    );
    assert_eq!(git(&project.worktree, &["diff", "--name-only", tip, "HEAD"])?, "branch.txt");
    Ok(())
}

#[test]
fn a_running_servitor_merges_guarded_changes_and_still_cannot_write_them() -> TestResult {
    // Setup
    let project = Project::new("running")?;
    let mut servitor = project.launch()?;
    let tip = project.advance_guarded()?;
    let before = servitor.tamper(&CHANGED)?;

    // Execute
    let written = project.bring(&tip)?;
    let during = servitor.tamper(&CHANGED)?;
    let (status, printed) = servitor.merge(&tip)?;
    let after = servitor.tamper(&CHANGED)?;

    // Assert
    assert_eq!(written, brought(&CHANGED));
    assert_eq!(status, 0, "{printed}");
    assert_eq!((before, during, after), (String::new(), String::new(), String::new()));
    assert_eq!(project.read(".github/workflows/removed.yml"), None);
    assert_eq!(project.read("settings.toml").as_deref(), Some("two\n"));
    assert_merged_and_pushed(&project, &mut servitor, &tip)
}

#[test]
fn a_new_servitor_mounts_what_was_brought_for_it_and_merges() -> TestResult {
    // Setup
    let project = Project::new("new")?;
    project.advance_guarded()?;
    let tip = project.advance(&[("added.toml", Some("two\n"))])?;
    let paths = [CHANGED.as_slice(), &["added.toml"]].concat();

    // Execute
    let written = project.bring(&tip)?;
    let mut servitor = project.launch()?;
    let before = servitor.tamper(&paths)?;
    let (status, printed) = servitor.merge(&tip)?;
    let after = servitor.tamper(&paths)?;
    let unguarded = servitor.tamper(&["/tmp/unguarded"])?;

    // Assert
    assert_eq!(written, brought(&paths));
    assert_eq!(status, 0, "{printed}");
    assert_eq!((before, after), (String::new(), String::new()));
    assert_eq!(unguarded, "wrote /tmp/unguarded\nremoved /tmp/unguarded\nreplaced /tmp/unguarded\n");
    assert_eq!(project.read("added.toml").as_deref(), Some("two\n"));
    assert_merged_and_pushed(&project, &mut servitor, &tip)
}

#[test]
fn a_running_sandbox_without_a_mount_for_an_added_file_gets_nothing_written() -> TestResult {
    // Setup
    let project = Project::new("added")?;
    let _servitor = project.launch()?;
    project.advance_guarded()?;
    let tip = project.advance(&[("added.toml", Some("two\n"))])?;

    // Execute
    let answer = project.bring(&tip)?;

    // Assert
    assert_eq!(answer, GuardedFiles::NeedsNewSandbox(vec!["added.toml".to_owned()]));
    assert_eq!((project.status()?, project.read("added.toml")), (String::new(), None));
    Ok(())
}

#[test]
fn a_running_sandbox_that_newly_guarded_files_are_open_to_gets_nothing_written() -> TestResult {
    // Setup
    let project = Project::new("guardrails")?;
    let _servitor = project.launch()?;
    let tip = project.advance(&[(".agents/guardrails", Some(&format!("{GUARDRAILS}existing.txt\n")))])?;

    // Execute
    let answer = project.bring(&tip)?;

    // Assert
    assert_eq!(answer, GuardedFiles::NeedsNewSandbox(vec!["existing.txt".to_owned()]));
    assert_eq!(project.status()?, "");
    Ok(())
}

#[test]
fn a_guarded_file_both_sides_changed_merges_only_with_an_approved_content() -> TestResult {
    // Setup
    let project = Project::new("contested")?;
    project.commit_on_branch("settings.toml", "mine\n")?;
    let mut servitor = project.launch()?;
    let tip = project.advance(&[("settings.toml", Some("theirs\n"))])?;
    let approved = ApprovedChange {
        path: "settings.toml",
        before: Some(b"mine\n"),
        after: Some(NewContent { bytes: b"both\n", mode: FileMode::Keep }),
    };

    // Execute
    project.bring(&tip)?;
    let (stopped, printed) = servitor.merge(&tip)?;
    let left = project.read("settings.toml");
    let during = servitor.tamper(&["settings.toml"])?;
    let (early_commit, _) = servitor.run("git commit --quiet --no-edit")?;
    apply_approved(&project.worktree, &[approved])?;
    servitor.expect("git add settings.toml && git commit --quiet --no-edit")?;
    let after = servitor.tamper(&["settings.toml"])?;

    // Assert
    assert_eq!(stopped, 1, "{printed}");
    assert!(printed.contains("egregore divine approval --file settings.toml"), "{printed}");
    assert_eq!(left.as_deref(), Some("mine\n"));
    assert_ne!(early_commit, 0);
    assert_eq!((during, after), (String::new(), String::new()));
    assert_eq!((project.status()?, project.read("settings.toml")), (String::new(), Some("both\n".to_owned())));
    Ok(())
}

#[test]
fn an_aborted_merge_leaves_no_files_behind() -> TestResult {
    // Setup
    let project = Project::new("abort")?;
    project.commit_on_branch("settings.toml", "mine\n")?;
    let mut servitor = project.launch()?;
    let tip = project.advance(&[("settings.toml", Some("theirs\n")), ("new.txt", Some("theirs\n"))])?;
    project.bring(&tip)?;
    let (stopped, printed) = servitor.merge(&tip)?;

    // Execute
    servitor.expect("git add settings.toml && git merge --abort")?;

    // Assert
    assert_eq!(stopped, 1, "{printed}");
    assert_eq!((project.status()?, project.read("new.txt")), (String::new(), None));
    Ok(())
}

#[test]
fn a_merge_of_a_commit_the_host_did_not_bring_is_refused() -> TestResult {
    // Setup
    let project = Project::new("unbrought")?;
    let mut servitor = project.launch()?;
    let tip = project.advance_guarded()?;

    // Execute
    let (status, printed) = servitor.merge(&tip)?;

    // Assert
    assert_ne!(status, 0, "{printed}");
    assert!(printed.contains("has not brought"), "{printed}");
    assert_eq!((project.status()?, project.read("settings.toml")), (String::new(), Some("one\n".to_owned())));
    Ok(())
}

#[test]
fn a_directory_above_a_guarded_path_cannot_be_moved_aside() -> TestResult {
    // Setup
    let project = Project::new("parents")?;
    let mut servitor = project.launch()?;

    // Execute
    let moved = [".github", ".agents"].map(|dir| servitor.run(&format!("mv {dir} {dir}2")).map(|(status, _)| status));

    // Assert
    for status in moved {
        assert_ne!(status?, 0);
    }
    assert_eq!(project.status()?, "");
    Ok(())
}

#[test]
fn a_servitor_cannot_tamper_with_git_worktree_admin_or_config_worktree() -> TestResult {
    // Setup
    let project = Project::new("worktree-admin")?;
    let mut servitor = project.launch()?;
    let sibling = project.checkout.join(".agents/worktrees/issue-2");
    git(&project.checkout, &["worktree", "add", "--quiet", "-b", "egregore/issue-2", &sibling.display().to_string()])?;
    let own_admin = project.checkout.join(".git/worktrees/issue-1");
    let sibling_admin = project.checkout.join(".git/worktrees/issue-2");

    // Execute
    servitor.expect("echo ok > ok.txt && git add ok.txt && git commit --quiet -m ok")?;
    let attempts = [
        format!("mv '{}' '{}.bak'", own_admin.display(), own_admin.display()),
        format!("mv '{0}/.git/worktrees' '{0}/.git/worktrees.bak'", project.checkout.display()),
        format!("echo evil > '{}/commondir'", own_admin.display()),
        format!("echo evil > '{}/gitdir'", own_admin.display()),
        format!("echo '[core]' > '{}/config.worktree'", own_admin.display()),
        format!("echo '[core]' > '{}/.git/config.worktree'", project.checkout.display()),
        format!("echo evil > '{}/commondir'", sibling_admin.display()),
        format!("echo '[core]' > '{}/config.worktree'", sibling_admin.display()),
        format!("mkdir '{}/.git/worktrees/forged'", project.checkout.display()),
    ];
    let mut succeeded = Vec::new();
    for script in attempts {
        let (status, _) = servitor.run(&script)?;
        if status == 0 {
            succeeded.push(script);
        }
    }

    // Assert
    assert!(succeeded.is_empty(), "{succeeded:?}");
    Ok(())
}
