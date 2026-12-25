//! Guardrail pattern matching and filesystem-backed `start`, `guard`, and `stop` hook execution.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use egregore_contracts::HookVerdict;
use egregore_contracts::error::{Error, Result};

pub use egregore_contracts::guardrails::{covered_paths, covers, listed_patterns, validate_requested_file};

const OUTPUT_EDGE_CHARS: usize = 2000;

/// Configures `core.hooksPath` to `.githooks` when `.githooks/` exists in `repo_path`.
///
/// # Errors
///
/// Returns [`Error::Git`] if `git config` fails.
pub fn run_start(repo_path: &Path) -> Result<HookVerdict> {
    let configured =
        || run_git(repo_path, &["config", "core.hooksPath"], None).is_ok_and(|path| path.trim() == ".githooks");
    // A sandboxed agent sees `.git/config` read-only, so write only when the setting is missing.
    if repo_path.join(".githooks").is_dir() && !configured() {
        run_git(repo_path, &["config", "core.hooksPath", ".githooks"], None)?;
    }
    Ok(HookVerdict::Allow)
}

/// Checks `.agents/guardrails` and optional `guard_cmd` before permitting a file edit.
///
/// # Errors
///
/// Returns [`Error::Io`] or [`Error::RuleCommand`] if guardrail reading or `guard_cmd` fails.
pub fn run_guard(repo_path: &Path, target_path: &Path, guard_cmd: Option<&[String]>) -> Result<HookVerdict> {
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
                let path = relative.display();
                return Ok(HookVerdict::Refuse(format!(
                    "Refused: {path} is a guardrail file. Write the whole new file outside the worktree and ask the \
                     operator with `egregore divine approval --file {path} <new file> <reason>`."
                )));
            }
        }
    }

    if let Some(cmd) = guard_cmd
        && let Some((program, args)) = cmd.split_first()
        && let Some(failure) =
            rule_command_failure(Command::new(program).args(args).arg(relative), program, &resolved_root)?
    {
        return Ok(HookVerdict::Refuse(failure));
    }

    Ok(HookVerdict::Allow)
}

/// The content of a worktree, and the file in its git directory that records the last content to pass `verify_cmd`.
#[derive(Debug)]
pub struct WorktreeContent {
    tree_hash: String,
    passed_record: PathBuf,
}

impl WorktreeContent {
    /// Hashes the tracked and untracked files in `repo_path`, leaving out ignored ones.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] or [`Error::Io`] if git cannot hash the worktree.
    pub fn read(repo_path: &Path) -> Result<Self> {
        let git_dir = PathBuf::from(run_git(repo_path, &["rev-parse", "--absolute-git-dir"], None)?.trim());
        Ok(Self {
            tree_hash: worktree_tree_hash(repo_path, &git_dir)?,
            passed_record: git_dir.join("egregore-hooks-passed-state"),
        })
    }

    fn passed_already(&self) -> bool {
        fs::read_to_string(&self.passed_record).is_ok_and(|passed| passed.trim() == self.tree_hash)
    }

    /// Records that this content passed `verify_cmd`, so [`run_stop`] skips the command until the worktree changes.
    /// Read the content before running the command, so that an edit made during the run is checked again.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the record cannot be written.
    pub fn record_pass(&self) -> Result<()> {
        Ok(fs::write(&self.passed_record, &self.tree_hash)?)
    }
}

/// Runs `verify_cmd` when the worktree changed against `origin/<default_branch>` since the last passing check.
///
/// # Errors
///
/// Returns [`Error::Git`] or [`Error::Io`] if verification setup fails.
pub fn run_stop(repo_path: &Path, verify_cmd: &[String], default_branch: &str) -> Result<HookVerdict> {
    let Some((program, args)) = verify_cmd.split_first() else {
        return Ok(HookVerdict::Allow);
    };

    if !worktree_changed_against_default(repo_path, default_branch) {
        return Ok(HookVerdict::Allow);
    }

    let content = WorktreeContent::read(repo_path)?;
    if content.passed_already() {
        return Ok(HookVerdict::Allow);
    }

    if let Some(failure) = rule_command_failure(Command::new(program).args(args), program, repo_path)? {
        let shown = head_and_tail_chars(&failure, OUTPUT_EDGE_CHARS);
        return Ok(HookVerdict::Refuse(format!(
            "Checks failed in {}. Fix the failures below before finishing:\n\n{shown}",
            repo_path.display()
        )));
    }

    content.record_pass()?;
    Ok(HookVerdict::Allow)
}

/// Runs `command` in `dir` and returns its trimmed stdout and stderr when it fails, or `None` when it succeeds.
fn rule_command_failure(command: &mut Command, program: &str, dir: &Path) -> Result<Option<String>> {
    let output = command
        .current_dir(dir)
        .output()
        .map_err(|err| Error::RuleCommand(format!("failed to execute `{program}`: {err}")))?;
    if output.status.success() {
        return Ok(None);
    }
    let combined = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    Ok(Some(combined.trim().to_owned()))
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
    run_git(repo_path, &["diff", "--quiet", &range], None).is_err()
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
    use std::fs;
    use std::process::Command;

    use egregore_contracts::HookVerdict;

    use super::{OUTPUT_EDGE_CHARS, WorktreeContent, head_and_tail_chars, run_stop};

    fn lines(text: &str) -> Vec<&str> {
        text.split('\n').collect()
    }

    #[test]
    fn stop_skips_a_failing_command_only_while_the_worktree_holds_the_content_recorded_as_passed() {
        // Setup
        let repo = std::env::temp_dir().join(format!("egregore-recorded-pass-{}", std::process::id()));
        fs::create_dir_all(&repo).expect("directory");
        let init = Command::new("git").args(["init", "--quiet"]).current_dir(&repo).status().expect("git runs");
        assert!(init.success());
        fs::write(repo.join("work.txt"), "first").expect("work");
        let stop = || run_stop(&repo, &["false".to_owned()], "main").expect("stop runs");

        // Execute
        let before_the_record = stop();
        WorktreeContent::read(&repo).and_then(|content| content.record_pass()).expect("record");
        let recorded = stop();
        fs::write(repo.join("work.txt"), "second").expect("edit");
        let after_an_edit = stop();
        fs::remove_dir_all(&repo).expect("cleanup");

        // Assert
        assert!(matches!(before_the_record, HookVerdict::Refuse(_)), "{before_the_record:?}");
        assert_eq!(recorded, HookVerdict::Allow);
        assert!(matches!(after_an_edit, HookVerdict::Refuse(_)), "{after_an_edit:?}");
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
