//! Local git CLI and project rule-command adapters implementing [`GitInspector`] and [`RuleRunner`].

use std::fs::{self, File};
use std::io::Write as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use egregore_config::config::ForgeKind;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::git::{ChangeDiff, ORIGIN_HEAD};
use egregore_contracts::git::{CommitMessage, GitInspector, RuleRunner};
use egregore_contracts::git::{HoldReason, parse_rule_command_output};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group};

use crate::logged_command::exit_by;

/// Executes `git` commands against a local checkout.
#[derive(Debug, Clone, Default)]
pub struct LocalGit {
    forge: ForgeKind,
    credential_helper: Option<String>,
}

impl LocalGit {
    /// Constructs a local git inspector configured for `forge` PR/MR ref layouts.
    #[must_use]
    pub const fn for_forge(forge: ForgeKind) -> Self {
        Self { forge, credential_helper: None }
    }

    /// Overrides the git `credential.helper` value used when fetching GitHub pull request refs.
    #[must_use]
    pub fn with_credential_helper(mut self, helper: impl Into<String>) -> Self {
        self.credential_helper = Some(helper.into());
        self
    }

    /// Fetches `refspecs` from `origin` without storing credentials.
    fn fetch(&self, repo_path: &Path, refspecs: &[&str]) -> Result<()> {
        let helper = self.credential_helper.as_deref().unwrap_or("!gh auth git-credential");
        let helper = format!("credential.helper={helper}");
        let credentials: &[&str] = match self.forge {
            ForgeKind::GitHub => &["-c", "credential.helper=", "-c", &helper],
            ForgeKind::GitLab | ForgeKind::Forgejo => &[],
        };
        let fetch = ["fetch", "--quiet", "--no-tags", "origin"];
        run_git(repo_path, &[credentials, &fetch, refspecs].concat()).map(drop)
    }
}

impl GitInspector for LocalGit {
    fn check_out_tip(&self, clone: &Path, repo_path: &Path, branch: &str, tip: &str) -> Result<()> {
        if !clone.join(".git").exists() {
            fs::create_dir_all(clone)?;
            run_git(clone, &["init", "--quiet", "--template="])?;
        }
        let git_dir = clone.join(".git");
        remove_stale_locks(&git_dir)?;
        remove_stale_ref_locks(&git_dir.join("refs"))?;
        run_git(clone, &["config", "core.hooksPath", "/dev/null"])?;
        run_git(clone, &["config", "remote.origin.url", &origin_url(repo_path)?])?;
        copy_transport_settings(repo_path, clone)?;
        self.fetch(clone, &[&format!("+refs/heads/{branch}:refs/remotes/origin/{branch}")])?;
        if !run_git(clone, &["branch", "--remotes", "--contains", tip])?.contains(&format!("origin/{branch}")) {
            return Err(Error::Git(format!("`{branch}` on origin does not hold {tip}")));
        }
        run_git(clone, &["checkout", "--quiet", "--force", "--detach", tip])?;
        run_git(clone, &["clean", "--quiet", "-ffd"]).map(drop)
    }

    fn fetch_pr_refs(&self, repo_path: &Path, base_ref: &str, pr_number: u64) -> Result<()> {
        let base_refspec = format!("+refs/heads/{base_ref}:refs/triage/base");
        let head_refspec = match self.forge {
            ForgeKind::GitHub | ForgeKind::Forgejo => format!("+refs/pull/{pr_number}/head:refs/triage/head"),
            ForgeKind::GitLab => format!("+refs/merge-requests/{pr_number}/head:refs/triage/head"),
        };
        self.fetch(repo_path, &[&base_refspec, &head_refspec])
    }

    fn merge_base(&self, repo_path: &Path, base_sha: &str, head_sha: &str) -> Result<String> {
        Ok(run_git(repo_path, &["merge-base", base_sha, head_sha])?.trim().to_owned())
    }

    fn changed_paths(&self, repo_path: &Path, base: &str, head: &str) -> Result<Vec<PathBuf>> {
        let output = run_git(repo_path, &["diff", "-z", "--name-status", "--find-renames", base, head])?;
        let mut fields = output.split('\0').filter(|f| !f.is_empty());
        let mut paths = Vec::new();

        while let Some(status) = fields.next() {
            match status.chars().next() {
                Some('R' | 'C') => {
                    if let Some(src) = fields.next() {
                        paths.push(PathBuf::from(src));
                    }
                    if let Some(dst) = fields.next() {
                        paths.push(PathBuf::from(dst));
                    }
                }
                Some(_) => {
                    if let Some(name) = fields.next() {
                        paths.push(PathBuf::from(name));
                    }
                }
                None => {}
            }
        }

        paths.sort();
        paths.dedup();
        Ok(paths)
    }

    fn commit_messages(&self, repo_path: &Path, base: &str, head: &str) -> Result<Vec<CommitMessage>> {
        let range = format!("{base}..{head}");
        let log = run_git(repo_path, &[&["log"], COMMIT_LOG_FORMAT.as_slice(), &[&range]].concat())?;
        Ok(parse_commit_log(&log))
    }

    fn diff(&self, repo_path: &Path, base: &str, head: &str) -> Result<ChangeDiff> {
        split_generated(repo_path, base, &[base, head])
    }

    fn working_tree_diff(&self, repo_path: &Path, base: &str) -> Result<ChangeDiff> {
        split_generated(repo_path, base, &[base])
    }

    fn snapshot_working_tree(&self, repo_path: &Path) -> Result<String> {
        // Name the snapshot's author, since a CI checkout may have no git identity and the commit is never shared.
        let identity = ["-c", "user.name=egregore", "-c", "user.email=egregore@localhost"];
        let snapshot = run_git(repo_path, &[identity.as_slice(), &["stash", "create"]].concat())?;
        match snapshot.trim() {
            "" => Ok(run_git(repo_path, &["rev-parse", "HEAD"])?.trim().to_owned()),
            sha => Ok(sha.to_owned()),
        }
    }
}

/// Names the settings by which a checkout reaches its remote.
const TRANSPORT_SETTINGS: &str = r"^(credential|http)\.|^core\.(sshcommand|askpass)$|^ssh\.variant$";

/// Gives `clone` the transport settings of the checkout at `repo_path`, and drops those the checkout no longer has. They
/// go in an included file of their own, so the clone takes no other setting, such as a hook.
fn copy_transport_settings(repo_path: &Path, clone: &Path) -> Result<()> {
    let query = ["config", "--local", "--includes", "--null", "--get-regexp", TRANSPORT_SETTINGS];
    let found = git_output(repo_path, &query)?;
    // Git exits with 1 when no setting matches.
    if !found.status.success() && found.status.code() != Some(1) {
        return Err(Error::Git(format!("read transport settings: {}", String::from_utf8_lossy(&found.stderr).trim())));
    }
    let copied = clone.join(".git/transport");
    fs::write(&copied, "")?;
    let copied = copied.to_string_lossy();
    for setting in String::from_utf8_lossy(&found.stdout).split_terminator('\0') {
        // Git prints a setting without a value, which means true, as the key alone.
        let (key, value) = setting.split_once('\n').unwrap_or((setting, "true"));
        run_git(clone, &["config", "--file", &copied, "--add", key, value])?;
    }
    run_git(clone, &["config", "include.path", "transport"]).map(drop)
}

/// Removes the locks directly in `dir` that a git process killed in a private clone leaves behind, since no other
/// process uses the clone.
fn remove_stale_locks(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "lock") {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

/// Removes stale locks as [`remove_stale_locks`] does, from `refs` and every folder in it. Git forbids a ref whose name
/// ends in `.lock`, so no ref is lost.
fn remove_stale_ref_locks(refs: &Path) -> Result<()> {
    remove_stale_locks(refs)?;
    for entry in fs::read_dir(refs)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_stale_ref_locks(&entry.path())?;
        }
    }
    Ok(())
}

/// `git log` arguments printing each commit as abbreviated SHA, newline, and body, NUL-separated.
pub(crate) const COMMIT_LOG_FORMAT: [&str; 2] = ["-z", "--format=%h%n%B"];

/// Parses `git log` output formatted with [`COMMIT_LOG_FORMAT`].
pub(crate) fn parse_commit_log(log: &str) -> Vec<CommitMessage> {
    log.split('\0')
        .filter_map(|entry| entry.split_once('\n'))
        .map(|(sha, message)| CommitMessage { sha: sha.to_owned(), message: message.to_owned() })
        .collect()
}

/// Pathspecs matching every file `.gitattributes` marks generated, set bare or to `true` as GitLab and GitHub's
/// Linguist read the attributes.
const GENERATED: [&str; 4] = [
    ":(top,attr:gitlab-generated)",
    ":(top,attr:gitlab-generated=true)",
    ":(top,attr:linguist-generated)",
    ":(top,attr:linguist-generated=true)",
];

/// Pathspecs matching every file [`GENERATED`] does not.
const AUTHORED: [&str; 5] = [
    ":(top)",
    ":(top,exclude,attr:gitlab-generated)",
    ":(top,exclude,attr:gitlab-generated=true)",
    ":(top,exclude,attr:linguist-generated)",
    ":(top,exclude,attr:linguist-generated=true)",
];

fn split_generated(repo_path: &Path, attr_source: &str, revisions: &[&str]) -> Result<ChangeDiff> {
    let attr_source = format!("--attr-source={attr_source}");
    // Git's index preload threads crash when a pathspec reads attributes from a commit.
    let diff = ["-c", "core.preloadIndex=false", attr_source.as_str(), "diff"];
    let authored = run_git(repo_path, &[diff.as_slice(), revisions, &["--"], &AUTHORED].concat())?;
    let names =
        run_git(repo_path, &[diff.as_slice(), &["-z", "--name-only"], revisions, &["--"], &GENERATED].concat())?;
    let generated = names.split('\0').filter(|name| !name.is_empty()).map(PathBuf::from).collect();
    Ok(ChangeDiff { authored, generated })
}

/// Returns the program that `cmd` names and the command that judges the change from `base` to `head`, or `None` when
/// the project has no rule command.
fn rule_command<'a>(repo_path: &Path, cmd: &'a [String], base: &str, head: &str) -> Option<(&'a str, Command)> {
    let (program, args) = cmd.split_first()?;
    let mut command = Command::new(program);
    command.args(args).arg(base).arg(head).current_dir(repo_path);
    Some((program, command))
}

fn not_executed(program: &str, err: &std::io::Error) -> Error {
    Error::RuleCommand(format!("failed to execute `{program}`: {err}"))
}

/// Executes project-defined deterministic review rule commands.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalRuleRunner;

impl RuleRunner for LocalRuleRunner {
    fn run_review_rules(&self, repo_path: &Path, cmd: &[String], base: &str, head: &str) -> Result<Vec<HoldReason>> {
        let Some((program, mut command)) = rule_command(repo_path, cmd, base, head) else {
            return Ok(Vec::new());
        };
        let output = command.output().map_err(|err| not_executed(program, &err))?;
        rule_holds(program, output.status, &output.stdout, &output.stderr)
    }
}

/// Executes project-defined review rule commands as [`LocalRuleRunner`] does, stopping one, with every process it
/// started, that runs past `time_limit`.
#[derive(Debug, Clone)]
pub struct TimedRuleRunner {
    pub time_limit: Duration,
    /// Folder the command's output is written to while it runs. A pipe would stay open as long as any process that the
    /// command left behind.
    pub output_dir: PathBuf,
}

const RULE_POLL: Duration = Duration::from_millis(50);

impl RuleRunner for TimedRuleRunner {
    fn run_review_rules(&self, repo_path: &Path, cmd: &[String], base: &str, head: &str) -> Result<Vec<HoldReason>> {
        let Some((program, mut command)) = rule_command(repo_path, cmd, base, head) else {
            return Ok(Vec::new());
        };
        fs::create_dir_all(&self.output_dir)?;
        let [stdout, stderr] = ["stdout", "stderr"].map(|stream| self.output_dir.join(format!("rules-{stream}.log")));
        let mut child = command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(File::create(&stdout)?)
            .stderr(File::create(&stderr)?)
            .spawn()
            .map_err(|err| not_executed(program, &err))?;
        let exit = exit_by(&mut child, Instant::now() + self.time_limit, RULE_POLL);
        let stopped = stop_group(&child);
        let status = child.wait()?;
        stopped?;
        if exit?.is_none() {
            let limit = self.time_limit.as_secs();
            return Err(Error::RuleCommand(format!("`{program}` did not finish in {limit} seconds and was stopped")));
        }
        rule_holds(program, status, &fs::read(&stdout)?, &fs::read(&stderr)?)
    }
}

/// Kills every process left in the group that `leader` started, which is none when the command cleaned up after itself.
fn stop_group(leader: &Child) -> Result<()> {
    let id = i32::try_from(leader.id()).map_err(|err| Error::RuleCommand(format!("process id: {err}")))?;
    let Some(group) = Pid::from_raw(id) else {
        return Ok(());
    };
    match kill_process_group(group, Signal::KILL) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(err) => Err(Error::RuleCommand(format!("cannot stop process group {id}: {err}"))),
    }
}

/// Reads the holds a review rule command printed, or why it failed.
fn rule_holds(program: &str, status: ExitStatus, stdout: &[u8], stderr: &[u8]) -> Result<Vec<HoldReason>> {
    if !status.success() {
        let stderr = String::from_utf8_lossy(stderr);
        return Err(Error::RuleCommand(format!("`{program}` exited with {status}: {}", stderr.trim())));
    }
    parse_rule_command_output(&String::from_utf8_lossy(stdout))
}

/// Returns the top-level directory of the git checkout that contains `path`.
///
/// # Errors
///
/// Returns [`Error::Git`] if `path` is not inside a git checkout.
pub fn checkout_root(path: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(run_git(path, &["rev-parse", "--show-toplevel"])?.trim()))
}

/// Returns the top-level directory of the main checkout of the repository that contains `path`. A worktree resolves
/// to the main checkout it was added from.
///
/// # Errors
///
/// Returns [`Error::Git`] if `path` is not inside a git checkout.
pub fn main_checkout_root(path: &Path) -> Result<PathBuf> {
    let common = common_dir(path)?;
    common
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| Error::Git(format!("unexpected git-common-dir: {}", common.display())))
}

/// Returns the name of the branch checked out at `repo_path`, or `HEAD` when it is detached.
///
/// # Errors
///
/// Returns [`Error::Git`] if `path` is not inside a git checkout.
pub fn current_branch(repo_path: &Path) -> Result<String> {
    Ok(run_git(repo_path, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim().to_owned())
}

/// Returns the URL of the `origin` remote of the checkout at `repo_path`.
///
/// # Errors
///
/// Returns [`Error::Git`] if the checkout has no `origin` remote.
pub fn origin_url(repo_path: &Path) -> Result<String> {
    Ok(run_git(repo_path, &["remote", "get-url", "origin"])?.trim().to_owned())
}

/// Records `branch` as the default branch of `origin` in the checkout at `repo_path`, as `git clone` does.
///
/// # Errors
///
/// Returns [`Error::Git`] if git refuses the name.
pub fn record_default_branch(repo_path: &Path, branch: &str) -> Result<()> {
    run_git(repo_path, &["symbolic-ref", ORIGIN_HEAD, &format!("refs/remotes/origin/{branch}")]).map(drop)
}

/// Returns the commit `rev` names in the checkout at `repo_path`.
///
/// # Errors
///
/// Returns [`Error::Git`] if `rev` names no commit there.
pub fn commit_of(repo_path: &Path, rev: &str) -> Result<String> {
    Ok(run_git(repo_path, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")])?.trim().to_owned())
}

/// Returns the git directory that every worktree of the repository containing `path` shares.
pub(crate) fn common_dir(path: &Path) -> Result<PathBuf> {
    let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    // A hook or an alias that git runs inherits the location of its own repository, which git would answer with instead.
    let output = Command::new("git")
        .args(args)
        .current_dir(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .map_err(|err| Error::Git(format!("failed to run git: {err}")))?;
    if !output.status.success() {
        return Err(git_failure(&args, &output));
    }
    Ok(PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
}

pub(crate) fn run_git(repo_path: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&run_git_bytes(repo_path, args)?).into_owned())
}

/// Runs git as [`run_git`] does, returning its output byte for byte.
pub(crate) fn run_git_bytes(repo_path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = git_output(repo_path, args)?;
    if !output.status.success() {
        return Err(git_failure(args, &output));
    }
    Ok(output.stdout)
}

/// Runs git and returns how it exited, for a caller that reads meaning into a failure.
pub(crate) fn git_output(repo_path: &Path, args: &[&str]) -> Result<Output> {
    Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .output()
        .map_err(|err| Error::Git(format!("failed to run git: {err}")))
}

/// Runs git with `input` on its standard input.
pub(crate) fn run_git_with_input(repo_path: &Path, args: &[&str], input: &[u8]) -> Result<String> {
    let failed = |err| Error::Git(format!("failed to run git: {err}"));
    let mut child = Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    // Dropping the pipe after the write is what tells git the input has ended.
    child.stdin.take().map_or(Ok(()), |mut stdin| stdin.write_all(input)).map_err(failed)?;
    let output = child.wait_with_output().map_err(failed)?;
    if !output.status.success() {
        return Err(git_failure(args, &output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn git_failure(args: &[&str], output: &Output) -> Error {
    let stderr = String::from_utf8_lossy(&output.stderr);
    Error::Git(format!("git {} failed: {}", args.join(" "), stderr.trim()))
}
