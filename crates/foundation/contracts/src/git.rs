//! Git inspection, unified diff, and deterministic rule-runner contracts shared across `crates/swarm/runtime` and
//! `factory`.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::guardrails::covers;

/// Maximum generated files [`ChangeDiff::for_model`] names before counting the rest.
const NAMED_GENERATED_FILES: usize = 20;

/// A change's unified diff without its generated files, and the generated files it also touches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeDiff {
    /// Unified diff of every changed file not marked generated.
    pub authored: String,
    /// Changed files marked generated, in the order git lists them.
    pub generated: Vec<PathBuf>,
}

impl ChangeDiff {
    /// Counts the lines the authored diff adds or removes, excluding generated files.
    #[must_use]
    pub fn changed_lines(&self) -> usize {
        changed_lines(&self.authored)
    }

    /// Counts the authored lines in all, and again leaving out files `exclude` covers.
    ///
    /// A file whose path cannot be read counts as code, so a misread errs toward holding the change.
    #[must_use]
    pub fn size(&self, exclude: &[String]) -> ChangeSize {
        let excluded = |path: &str| exclude.iter().any(|pattern| covers(pattern, Path::new(path)));
        file_sections(&self.authored).fold(ChangeSize { code: 0, all: 0 }, |size, section| {
            let lines = changed_lines(section);
            let code = if section_path(section).is_some_and(excluded) { 0 } else { lines };
            ChangeSize { code: size.code + code, all: size.all + lines }
        })
    }

    /// Names how many generated files the change touches, such as `3 generated files`, or `None` when it touches none.
    #[must_use]
    pub fn generated_files(&self) -> Option<String> {
        match self.generated.len() {
            0 => None,
            1 => Some("1 generated file".to_owned()),
            n => Some(format!("{n} generated files")),
        }
    }

    /// Renders the authored diff followed by a note naming any generated files left out.
    #[must_use]
    pub fn for_model(&self) -> String {
        if self.generated.is_empty() {
            return self.authored.clone();
        }
        let named = self.generated.iter().take(NAMED_GENERATED_FILES).map(|path| format!("# {}\n", path.display()));
        let unnamed = self.generated.len().saturating_sub(NAMED_GENERATED_FILES);
        let rest = (unnamed > 0).then(|| format!("# and {unnamed} more\n"));
        let header = "# Generated files left out of this diff, as .gitattributes marks them:\n".to_owned();
        [self.authored.clone(), header].into_iter().chain(named).chain(rest).collect()
    }
}

/// Lines a change adds or removes, counted outside the files its size leaves out and in all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeSize {
    pub code: usize,
    pub all: usize,
}

/// Splits a unified diff into one section per file.
fn file_sections(diff: &str) -> impl Iterator<Item = &str> {
    diff.split("\ndiff --git ")
}

/// Reads a file section's path from its `+++ b/` header, or its `--- a/` header when the change deletes the file.
fn section_path(section: &str) -> Option<&str> {
    let header = section.lines().take_while(|line| !line.starts_with("@@"));
    let (mut old, mut new) = (None, None);
    for line in header {
        if let Some(path) = line.strip_prefix("--- ") {
            old = Some(path);
        } else if let Some(path) = line.strip_prefix("+++ ") {
            new = Some(path);
        }
    }
    let path = match new? {
        "/dev/null" => old?.strip_prefix("a/"),
        path => path.strip_prefix("b/"),
    }?;
    // Git ends a path that holds a space with a tab.
    Some(path.strip_suffix('\t').unwrap_or(path))
}

/// Counts the lines a unified diff adds or removes, as a forge counts a pull request's additions and deletions.
#[must_use]
pub fn changed_lines(diff: &str) -> usize {
    let mut in_hunk = false;
    let mut count = 0;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        } else if line.starts_with("@@") {
            in_hunk = true;
        } else if in_hunk && (line.starts_with('+') || line.starts_with('-')) {
            count += 1;
        }
    }
    count
}

/// Deterministic reason a pull request is held for maintainer review.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HoldReason {
    pub reason: String,
    #[serde(default)]
    pub findings: Vec<String>,
}

/// Parses JSON-lines output emitted by a project's `review_rules_cmd`.
///
/// # Errors
///
/// Returns [`Error::RuleCommand`] if any non-empty stdout line is not a valid `HoldReason` JSON object.
pub fn parse_rule_command_output(stdout: &str) -> Result<Vec<HoldReason>> {
    let mut reasons = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let reason: HoldReason = serde_json::from_str(trimmed)
            .map_err(|err| Error::RuleCommand(format!("invalid JSON line `{trimmed}`: {err}")))?;
        reasons.push(reason);
    }
    Ok(reasons)
}

/// A commit's abbreviated SHA and full message, as review triage reads them from a change's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMessage {
    pub sha: String,
    pub message: String,
}

/// Local git repository inspection port used by review triage and lints.
pub trait GitInspector {
    /// Fetches `base_ref` and `refs/pull/<pr_number>/head` from `origin` without storing credentials.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git fetch` fails.
    fn fetch_pr_refs(&self, repo_path: &Path, base_ref: &str, pr_number: u64) -> Result<()>;

    /// Computes `git merge-base <base_sha> <head_sha>`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git merge-base` fails.
    fn merge_base(&self, repo_path: &Path, base_sha: &str, head_sha: &str) -> Result<String>;

    /// Lists files touched between `base` and `head` (including rename sources).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git diff` fails.
    fn changed_paths(&self, repo_path: &Path, base: &str, head: &str) -> Result<Vec<PathBuf>>;

    /// Lists the commits reachable from `head` but not from `base`, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git log` fails.
    fn commit_messages(&self, repo_path: &Path, base: &str, head: &str) -> Result<Vec<CommitMessage>>;

    /// Computes the diff between `base` and `head`, setting aside the files `.gitattributes` at `base` marks generated.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git diff` fails.
    fn diff(&self, repo_path: &Path, base: &str, head: &str) -> Result<ChangeDiff>;

    /// Computes the diff from `base` to the working tree's tracked files, staged or not, setting aside the files
    /// `.gitattributes` at `base` marks generated.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git diff` fails.
    fn working_tree_diff(&self, repo_path: &Path, base: &str) -> Result<ChangeDiff>;

    /// Returns a commit holding the working tree's tracked files, staged or not, without moving any ref, or `HEAD` itself
    /// when nothing differs from it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if git cannot record the snapshot.
    fn snapshot_working_tree(&self, repo_path: &Path) -> Result<String>;
}

/// Project-specific deterministic rule runner port.
pub trait RuleRunner {
    /// Executes `cmd` with `base` and `head` arguments in `repo_path` and parses JSON hold lines.
    ///
    /// # Errors
    ///
    /// Returns [`Error::RuleCommand`] if execution fails or stdout is invalid JSON lines.
    fn run_review_rules(&self, repo_path: &Path, cmd: &[String], base: &str, head: &str) -> Result<Vec<HoldReason>>;
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::{ChangeDiff, ChangeSize, changed_lines};

    /// A hunk line: a context, added, or removed line whose text may itself start with `-` or `+`.
    fn hunk_line() -> impl Strategy<Value = (char, String)> {
        (prop_oneof![Just(' '), Just('+'), Just('-')], "[a-z +-]{0,12}")
    }

    /// One file's section of a unified diff as git writes it, with the number of lines it adds or removes.
    fn file_section(name: &'static str) -> impl Strategy<Value = (String, usize)> {
        (name, prop::collection::vec(hunk_line(), 0..10)).prop_map(|(name, lines)| {
            let changed = lines.iter().filter(|(marker, _)| *marker != ' ').count();
            let hunk: String = lines.iter().map(|(marker, text)| format!("{marker}{text}\n")).collect();
            let end = if name.contains(' ') { "\t" } else { "" };
            let section =
                format!("diff --git a/{name} b/{name}\n--- a/{name}{end}\n+++ b/{name}{end}\n@@ -1,1 +1,1 @@\n{hunk}");
            (section, changed)
        })
    }

    /// A diff of files whose paths match `name`, with the number of lines it adds or removes.
    fn diff(name: &'static str) -> impl Strategy<Value = (String, usize)> {
        prop::collection::vec(file_section(name), 0..5).prop_map(|sections| {
            let total = sections.iter().map(|(_, changed)| changed).sum();
            (sections.into_iter().map(|(section, _)| section).collect(), total)
        })
    }

    proptest! {
        #[test]
        fn every_added_or_removed_hunk_line_counts_once((text, expected) in diff("[a-z]{1,8}")) {
            // Execute
            let counted = changed_lines(&text);

            // Assert
            prop_assert_eq!(counted, expected);
        }

        #[test]
        fn a_size_leaves_out_exactly_the_lines_of_excluded_files(
            (kept, kept_lines) in diff("src/[a-z]{1,8}"),
            (excluded, excluded_lines) in diff("docs/[a-z]{1,8}( [a-z]{1,8})?[.]md"),
        ) {
            // Setup
            let change = ChangeDiff { authored: format!("{kept}{excluded}"), generated: Vec::new() };

            // Execute
            let size = change.size(&["**/*.md".to_owned()]);

            // Assert
            prop_assert_eq!(size, ChangeSize { code: kept_lines, all: kept_lines + excluded_lines });
        }
    }
}
