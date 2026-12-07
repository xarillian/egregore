//! Execution engine for `egregore hook` across Claude Code, Antigravity, and Pi.

use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use egregore_domain::config::ProjectConfig;
use egregore_domain::error::{Error, Result};
use egregore_domain::guardrails::{covers, listed_patterns};
use egregore_domain::hooks::{HookVerdict, validate_commit_message, validate_pr_body};
use egregore_domain::labels::EgregoreLabel;
use egregore_domain::ports::{CodeForge, IssueTracker, PullRequestBranchState};
use egregore_domain::triage::review_rules::extract_issue_id;

use crate::lint::{LintDeps, advise_on_lints};

const MAX_OUTPUT_CHARS: usize = 4000;

/// Configures `core.hooksPath` to `.githooks` when `.githooks/` exists in `repo_path`.
///
/// # Errors
///
/// Returns [`Error::Git`] if `git config` fails.
pub fn run_start(repo_path: &Path) -> Result<HookVerdict> {
    if repo_path.join(".githooks").is_dir() {
        run_git(repo_path, &["config", "core.hooksPath", ".githooks"], None)?;
    }
    Ok(HookVerdict::Allow)
}

/// Checks `.agents/guardrails` and optional `guard_cmd` before permitting a file edit.
///
/// # Errors
///
/// Returns [`Error::Io`] or [`Error::RuleCommand`] if guardrail reading or `guard_cmd` fails.
pub fn run_guard(repo_path: &Path, target_path: &Path) -> Result<HookVerdict> {
    let resolved_root = fs::canonicalize(repo_path).unwrap_or_else(|_| repo_path.to_path_buf());
    let resolved_target = resolve_target_path(&resolved_root, target_path);

    let Ok(relative) = resolved_target.strip_prefix(&resolved_root) else {
        return Ok(HookVerdict::Allow);
    };

    let guardrails_file = resolved_root.join(".agents").join("guardrails");
    if guardrails_file.is_file() {
        let raw = fs::read_to_string(&guardrails_file)?;
        for pattern in listed_patterns(&raw) {
            if covers(pattern, relative) && !maintainer_allows_guardrail_edit(relative) {
                return Ok(HookVerdict::Refuse(format!(
                    "Refused: {} is a guardrail file. Changes to guardrail files need the maintainer.",
                    relative.display()
                )));
            }
        }
    }

    let config_path = resolved_root.join(".agents").join("egregore.toml");
    if config_path.is_file() {
        let config = ProjectConfig::load_from_repo(&resolved_root)?;
        if let Some(cmd) = &config.guard_cmd
            && let Some((program, args)) = cmd.split_first()
        {
            let output = Command::new(program)
                .args(args)
                .arg(relative)
                .current_dir(&resolved_root)
                .output()
                .map_err(|err| Error::RuleCommand(format!("failed to execute `{program}`: {err}")))?;
            if !output.status.success() {
                let msg =
                    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
                return Ok(HookVerdict::Refuse(msg.trim().to_owned()));
            }
        }
    }

    Ok(HookVerdict::Allow)
}

/// Validates a commit message against Conventional Commits rules.
#[must_use]
pub fn run_commit_msg(message: &str) -> HookVerdict {
    validate_commit_message(message)
}

/// Validates a pull request body against `pr-authoring` and mechanical `humanize` rules, then runs the lints against
/// `origin/<base_branch>` (the manifest's `default_branch` when `None`), the base a pull request's review triage diffs
/// from. Only the body can refuse; the lints come back as an advisory notice.
///
/// # Errors
///
/// Returns [`Error::Config`] if `.agents/egregore.toml` exists and cannot be parsed.
pub fn run_preflight(
    repo_path: &Path,
    body: &str,
    head_ref: &str,
    base_branch: Option<&str>,
    lints: &LintDeps<'_>,
) -> Result<HookVerdict> {
    let config_path = repo_path.join(".agents").join("egregore.toml");
    let config =
        if config_path.is_file() { ProjectConfig::load_from_repo(repo_path)? } else { ProjectConfig::parse("")? };
    let body_verdict = validate_pr_body(body, head_ref, &config.tracker);
    if body_verdict != HookVerdict::Allow {
        return Ok(body_verdict);
    }
    let base = format!("origin/{}", base_branch.unwrap_or(&config.default_branch));
    Ok(advise_on_lints(lints, &config, repo_path, &base))
}

/// The forge and tracker the `stop` hook asks whether a run left its report where the maintainer looks.
pub struct Outbox {
    pub forge: Box<dyn CodeForge>,
    pub tracker: Box<dyn IssueTracker>,
}

impl fmt::Debug for Outbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Outbox").field("repo", self.forge.repo_id()).finish_non_exhaustive()
    }
}

/// Runs the repository's `verify_cmd` when the worktree changed since the last passing check, then checks the run's
/// outbox: a branch that names an issue and has commits beyond the default branch needs an open or merged pull request,
/// or an `egregore:awaiting-decision` label on the issue. `connect` reaches the forge and tracker only for such a
/// branch.
///
/// # Errors
///
/// Returns [`Error::Config`], [`Error::Git`], or [`Error::Io`] if verification setup fails, and the forge or tracker
/// error when `connect` or either lookup fails.
pub fn run_stop(repo_path: &Path, connect: &dyn Fn(&ProjectConfig) -> Result<Outbox>) -> Result<HookVerdict> {
    let config_path = repo_path.join(".agents").join("egregore.toml");
    if !config_path.is_file() {
        return Ok(HookVerdict::Allow);
    }
    let config = ProjectConfig::load_from_repo(repo_path)?;
    let verified = verify_worktree(repo_path, &config)?;
    if verified != HookVerdict::Allow {
        return Ok(verified);
    }
    check_outbox(repo_path, &config, connect)
}

fn verify_worktree(repo_path: &Path, config: &ProjectConfig) -> Result<HookVerdict> {
    let Some((program, args)) = config.verify_cmd.split_first() else {
        return Ok(HookVerdict::Allow);
    };

    if !worktree_changed_against_default(repo_path, &config.default_branch) {
        return Ok(HookVerdict::Allow);
    }

    let git_dir = PathBuf::from(run_git(repo_path, &["rev-parse", "--absolute-git-dir"], None)?.trim());
    let state_record = git_dir.join("egregore-hooks-passed-state");
    let current_state = worktree_tree_hash(repo_path, &git_dir)?;
    if state_record.is_file() && fs::read_to_string(&state_record).is_ok_and(|prev| prev.trim() == current_state) {
        return Ok(HookVerdict::Allow);
    }

    let output = Command::new(program)
        .args(args)
        .current_dir(repo_path)
        .output()
        .map_err(|err| Error::RuleCommand(format!("failed to execute `{program}`: {err}")))?;

    if !output.status.success() {
        let combined =
            format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        let trimmed = combined.trim();
        let tail = tail_chars(trimmed, MAX_OUTPUT_CHARS);
        return Ok(HookVerdict::Refuse(format!(
            "Checks failed in {}. Fix the failures below before finishing:\n\n{tail}",
            repo_path.display()
        )));
    }

    fs::write(state_record, current_state)?;
    Ok(HookVerdict::Allow)
}

/// Refuses to end a run whose commits for an issue reached neither a pull request nor the maintainer's inbox, since
/// its report would then live only in the agent's terminal.
fn check_outbox(
    repo_path: &Path,
    config: &ProjectConfig,
    connect: &dyn Fn(&ProjectConfig) -> Result<Outbox>,
) -> Result<HookVerdict> {
    let branch = run_git(repo_path, &["rev-parse", "--abbrev-ref", "HEAD"], None)?.trim().to_owned();
    let Some(issue) = extract_issue_id("", &branch, &config.tracker) else {
        return Ok(HookVerdict::Allow);
    };
    let base = format!("origin/{}", config.default_branch);
    if !has_commits_beyond(repo_path, &base)? {
        return Ok(HookVerdict::Allow);
    }

    let outbox = connect(config)?;
    if matches!(
        outbox.forge.pr_state_for_branch(&branch)?,
        PullRequestBranchState::Open | PullRequestBranchState::Merged
    ) {
        return Ok(HookVerdict::Allow);
    }
    let awaiting = EgregoreLabel::AwaitingDecision.name();
    if outbox.tracker.get_issue(&issue)?.labels.iter().any(|label| label == awaiting) {
        return Ok(HookVerdict::Allow);
    }
    Ok(HookVerdict::Refuse(format!(
        "Branch `{branch}` has commits beyond `{base}`, but it has no open pull request and {issue} has no \
         `{awaiting}` label. Open the pull request, or post the decision you need as one comment on {issue} with the \
         options and your recommendation, then add the `{awaiting}` label to {issue}."
    )))
}

fn has_commits_beyond(repo_path: &Path, base: &str) -> Result<bool> {
    let range = format!("{base}..HEAD");
    Ok(run_git(repo_path, &["rev-list", "--count", &range], None)?.trim() != "0")
}

fn maintainer_allows_guardrail_edit(relative_path: &Path) -> bool {
    for var in ["EGREGORE_ALLOW_GUARDRAIL_EDITS", "CHORUS_ALLOW_GUARDRAIL_EDITS"] {
        if let Ok(allowed) = env::var(var) {
            if allowed == "1" {
                return true;
            }
            if allowed.split(':').filter(|pattern| !pattern.is_empty()).any(|pattern| covers(pattern, relative_path)) {
                return true;
            }
        }
    }
    false
}

fn resolve_target_path(repo_root: &Path, target: &Path) -> PathBuf {
    let joined = if target.is_absolute() { target.to_path_buf() } else { repo_root.join(target) };
    if let Ok(canonical) = fs::canonicalize(&joined) {
        return canonical;
    }
    if let (Some(parent), Some(name)) = (joined.parent(), joined.file_name())
        && let Ok(canonical_parent) = fs::canonicalize(parent)
    {
        return canonical_parent.join(name);
    }
    joined
}

fn worktree_changed_against_default(repo_path: &Path, default_branch: &str) -> bool {
    let Ok(status) = run_git(repo_path, &["status", "--porcelain"], None) else {
        return true;
    };
    if !status.trim().is_empty() {
        return true;
    }
    let range = format!("origin/{default_branch}...HEAD");
    Command::new("git")
        .args(["diff", "--quiet", &range])
        .current_dir(repo_path)
        .status()
        .map_or(true, |st| !st.success())
}

static NEXT_INDEX_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn worktree_tree_hash(repo_path: &Path, git_dir: &Path) -> Result<String> {
    let real_index = git_dir.join("index");
    let scratch_dir = env::temp_dir().join(format!(
        "egregore-index-{}-{}-{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()),
        std::process::id(),
        NEXT_INDEX_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir_all(&scratch_dir)?;
    let scratch_index = scratch_dir.join("index");
    if real_index.is_file() {
        fs::copy(&real_index, &scratch_index)?;
    }

    let add_res = run_git(repo_path, &["add", "--all"], Some(&scratch_index));
    let write_res = add_res.and_then(|_| run_git(repo_path, &["write-tree"], Some(&scratch_index)));
    let _cleanup = fs::remove_dir_all(&scratch_dir);
    Ok(write_res?.trim().to_owned())
}

fn tail_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let tail: String = text.chars().skip(count - max_chars).collect();
    format!("...\n{tail}")
}

fn run_git(repo_path: &Path, args: &[&str], index_file: Option<&Path>) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(repo_path);
    if let Some(index) = index_file {
        cmd.env("GIT_INDEX_FILE", index);
    }
    let output = cmd.output().map_err(|err| Error::Git(format!("failed to run git: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Git(format!("git {} failed: {}", args.join(" "), stderr.trim())));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
