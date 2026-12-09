//! Local git CLI and project rule-command adapters implementing [`GitInspector`] and [`RuleRunner`].

use std::path::{Path, PathBuf};
use std::process::Command;

use egregore_domain::config::ForgeKind;
use egregore_domain::diff::ChangeDiff;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{CommitMessage, GitInspector, RuleRunner};
use egregore_domain::triage::review_rules::{HoldReason, parse_rule_command_output};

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

/// Formats a git `credential.helper` command value invoking `egregore_bin token --git-credential`.
#[must_use]
pub fn egregore_credential_helper(egregore_bin: &Path, config_path: Option<&Path>) -> String {
    let bin = shell_quote(&egregore_bin.display().to_string());
    match config_path {
        Some(cfg) => format!("!{bin} token --config {} --git-credential", shell_quote(&cfg.display().to_string())),
        None => format!("!{bin} token --git-credential"),
    }
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

impl GitInspector for LocalGit {
    fn fetch_pr_refs(&self, repo_path: &Path, base_ref: &str, pr_number: u64) -> Result<()> {
        let base_refspec = format!("+refs/heads/{base_ref}:refs/triage/base");
        let head_refspec = match self.forge {
            ForgeKind::GitHub => format!("+refs/pull/{pr_number}/head:refs/triage/head"),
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
            ForgeKind::GitLab => vec!["fetch", "--quiet", "--no-tags", "origin", &base_refspec, &head_refspec],
        };
        let _stdout = run_git(repo_path, &args)?;
        Ok(())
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
    let diff = [attr_source.as_str(), "diff"];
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
    let common = PathBuf::from(run_git(path, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?.trim());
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
