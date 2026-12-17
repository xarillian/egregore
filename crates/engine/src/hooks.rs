//! Execution engine for `egregore hook` across Claude Code, Antigravity, and Pi.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use egregore_domain::config::ProjectConfig;
use egregore_domain::error::{Error, Result};
use egregore_domain::guardrails::{covers, listed_patterns};
use egregore_domain::hooks::{HookVerdict, validate_commit_message, validate_pr_body};

use crate::lint::{LintDeps, advise_on_lints};

const OUTPUT_EDGE_CHARS: usize = 2000;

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
/// from. Only the body can refuse, and the lints come back as an advisory notice.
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
    let config = ProjectConfig::load_or_default(repo_path)?;
    let body_verdict = validate_pr_body(body, head_ref, &config.tracker);
    if body_verdict != HookVerdict::Allow {
        return Ok(body_verdict);
    }
    let base = format!("origin/{}", base_branch.unwrap_or(&config.default_branch));
    Ok(advise_on_lints(lints, &config, repo_path, &base))
}

/// Runs the repository's `verify_cmd` when the worktree changed since the last passing check.
///
/// # Errors
///
/// Returns [`Error::Config`], [`Error::Git`], or [`Error::Io`] if verification setup fails.
pub fn run_stop(repo_path: &Path) -> Result<HookVerdict> {
    let config_path = repo_path.join(".agents").join("egregore.toml");
    if !config_path.is_file() {
        return Ok(HookVerdict::Allow);
    }
    let config = ProjectConfig::load_from_repo(repo_path)?;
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
        let shown = head_and_tail_chars(trimmed, OUTPUT_EDGE_CHARS);
        return Ok(HookVerdict::Refuse(format!(
            "Checks failed in {}. Fix the failures below before finishing:\n\n{shown}",
            repo_path.display()
        )));
    }

    fs::write(state_record, current_state)?;
    Ok(HookVerdict::Allow)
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

/// Returns `text` unchanged when it holds at most `2 * edge_chars` chars. Otherwise returns the first and last
/// `edge_chars` chars with one marker line between them that gives the number of chars left out. Counts are in Unicode
/// scalar values, so no cut splits a character.
fn head_and_tail_chars(text: &str, edge_chars: usize) -> String {
    let count = text.chars().count();
    let kept = edge_chars.saturating_mul(2);
    if count <= kept {
        return text.to_owned();
    }
    let omitted = count - kept;
    let head: String = text.chars().take(edge_chars).collect();
    let tail: String = text.chars().skip(count - edge_chars).collect();
    format!("{head}\n[... {omitted} characters omitted ...]\n{tail}")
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

#[cfg(test)]
mod tests {
    use super::{OUTPUT_EDGE_CHARS, head_and_tail_chars};

    fn lines(text: &str) -> Vec<&str> {
        text.split('\n').collect()
    }

    #[test]
    fn keeps_output_that_fits_the_limit() {
        // Setup
        let at_limit = "abcdef";
        let short = "ab";

        // Execute
        let at_limit_shown = head_and_tail_chars(at_limit, 3);
        let short_shown = head_and_tail_chars(short, 3);

        // Assert
        assert_eq!(at_limit_shown, at_limit);
        assert_eq!(short_shown, short);
    }

    #[test]
    fn keeps_head_and_tail_of_long_output() {
        // Setup
        let head = "a".repeat(OUTPUT_EDGE_CHARS);
        let tail = "z".repeat(OUTPUT_EDGE_CHARS);
        let text = format!("{head}{}{tail}", "m".repeat(500));

        // Execute
        let shown = head_and_tail_chars(&text, OUTPUT_EDGE_CHARS);

        // Assert
        assert_eq!(lines(&shown), vec![head.as_str(), "[... 500 characters omitted ...]", tail.as_str()]);
    }

    #[test]
    fn reports_one_omitted_character() {
        // Setup
        let text = "abcXdef";

        // Execute
        let shown = head_and_tail_chars(text, 3);

        // Assert
        assert_eq!(shown, "abc\n[... 1 characters omitted ...]\ndef");
    }

    #[test]
    fn cuts_multibyte_output_at_char_boundaries() {
        // Setup
        let text = "ab\u{e9}\u{65e5}\u{1f600}\u{65e5}\u{1f600}xy";

        // Execute
        let shown = head_and_tail_chars(text, 3);

        // Assert
        assert_eq!(shown, "ab\u{e9}\n[... 3 characters omitted ...]\n\u{1f600}xy");
    }
}
