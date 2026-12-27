//! Local git CLI and project rule-command adapters implementing [`GitInspector`] and [`RuleRunner`].

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use egregore_config::config::ForgeKind;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::git::ChangeDiff;
use egregore_contracts::git::{CommitMessage, GitInspector, RuleRunner};
use egregore_contracts::git::{HoldReason, parse_rule_command_output};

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
}

impl GitInspector for LocalGit {
    fn fetch_pr_refs(&self, repo_path: &Path, base_ref: &str, pr_number: u64) -> Result<()> {
        let base_refspec = format!("+refs/heads/{base_ref}:refs/triage/base");
        let head_refspec = match self.forge {
            ForgeKind::GitHub | ForgeKind::Forgejo => format!("+refs/pull/{pr_number}/head:refs/triage/head"),
            ForgeKind::GitLab => format!("+refs/merge-requests/{pr_number}/head:refs/triage/head"),
        };
        let helper_arg =
            format!("credential.helper={}", self.credential_helper.as_deref().unwrap_or("!gh auth git-credential"));
        let args: Vec<&str> = match self.forge {
            ForgeKind::GitHub => vec![
                "-c",
                "credential.helper=",
                "-c",
                &helper_arg,
                "fetch",
                "--quiet",
                "--no-tags",
                "origin",
                &base_refspec,
                &head_refspec,
            ],
            ForgeKind::GitLab | ForgeKind::Forgejo => {
                vec!["fetch", "--quiet", "--no-tags", "origin", &base_refspec, &head_refspec]
            }
        };
        run_git(repo_path, &args).map(drop)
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

/// Executes project-defined deterministic review rule commands.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalRuleRunner;

impl RuleRunner for LocalRuleRunner {
    fn run_review_rules(&self, repo_path: &Path, cmd: &[String], base: &str, head: &str) -> Result<Vec<HoldReason>> {
        let Some((program, args)) = cmd.split_first() else {
            return Ok(Vec::new());
        };
        let output = Command::new(program)
            .args(args)
            .arg(base)
            .arg(head)
            .current_dir(repo_path)
            .output()
            .map_err(|err| Error::RuleCommand(format!("failed to execute `{program}`: {err}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::RuleCommand(format!("`{program}` exited with {}: {}", output.status, stderr.trim())));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_rule_command_output(&stdout)
    }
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
    Ok(PathBuf::from(run_git(path, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?.trim()))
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
