//! The sandbox step: commits the guarded files the host brought, then merges, without writing a guarded file.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::files::unique_name;

use super::{Class, Merge, TAKE_SUBJECT, contains, merge_under_way};
use crate::git::{commit_of, current_branch, git_failure, git_output, run_git};

/// The merge driver that always fails, so git reports a conflict and leaves the worktree's file as it is.
const DRIVER: &str = "egregore-contested";

/// How merging the default branch ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    AlreadyContained,
    Merged,
    /// The merge is waiting for the caller to resolve `unmerged` and commit.
    Stopped {
        unmerged: Vec<String>,
        /// The unmerged files that are guarded, whose merged content needs an approval.
        contested: Vec<String>,
        /// What git printed, such as the refusal of a hook.
        report: String,
    },
}

/// Merges `commit` of `default_branch` into the branch checked out in `worktree`, after committing the guarded files
/// [`super::bring_guarded_files`] wrote there. Neither step writes a guarded file.
///
/// # Errors
///
/// Returns [`Error::Validation`] when the merge cannot start without writing a guarded file or losing work: a merge is
/// under way, a guarded file was not brought, a tracked file has uncommitted changes, or git would have to replace a
/// guarded file. Returns [`Error::Git`] when git fails, after removing the files the merge created.
pub fn merge_default(worktree: &Path, default_branch: &str, commit: &str) -> Result<MergeOutcome> {
    let commit = fetched(worktree, default_branch, commit)?;
    if merge_under_way(worktree)? {
        return Err(Error::Validation("a merge is already under way. Commit it or abort it first".to_owned()));
    }
    if contains(worktree, &commit)? {
        return Ok(MergeOutcome::AlreadyContained);
    }
    let merge = Merge::new(worktree, worktree, &commit)?;
    let (brought, contested) = sort(&merge)?;
    refuse_uncommitted(worktree, &brought)?;
    let short = run_git(worktree, &["rev-parse", "--short", &commit])?.trim().to_owned();
    take(worktree, &brought, &format!("{TAKE_SUBJECT}{default_branch} at {short}"))?;
    let contested_attributes = Attributes::write(&contested)?;
    let options = contested_attributes.options();
    rehearse(&merge, &options)?;
    let message = format!("Merge {default_branch} at {short} into {}", current_branch(worktree)?);
    run_merge(&merge, &options, &message, &contested)
}

/// Returns the full name of `commit`, fetching the default branch first when the repository does not hold it yet.
fn fetched(worktree: &Path, default_branch: &str, commit: &str) -> Result<String> {
    if let Ok(found) = commit_of(worktree, commit) {
        return Ok(found);
    }
    run_git(worktree, &["fetch", "--quiet", "origin", default_branch])?;
    commit_of(worktree, commit).map_err(|err| {
        Error::Validation(format!("no commit {commit} in this repository, even after fetching {default_branch}: {err}"))
    })
}

/// Returns the guarded files already brought and those that are contested, refusing any that still need bringing.
fn sort(merge: &Merge<'_>) -> Result<(Vec<String>, Vec<String>)> {
    let (mut brought, mut contested, mut missing) = (Vec::new(), Vec::new(), Vec::new());
    for (path, guarded) in merge.guarded()? {
        match guarded.class {
            Class::Brought => brought.push(path),
            Class::Contested => contested.push(path),
            Class::Bring(_) => missing.push(path),
        }
    }
    if missing.is_empty() {
        return Ok((brought, contested));
    }
    Err(Error::Validation(format!(
        "the daemon has not brought {}'s version of these guarded files: {}. Merge the commit its conflict message named",
        merge.tip,
        missing.join(", ")
    )))
}

fn refuse_uncommitted(worktree: &Path, brought: &[String]) -> Result<()> {
    let status = run_git(worktree, &["status", "--porcelain", "-z", "--untracked-files=no", "--no-renames"])?;
    let changed: Vec<&str> = status
        .split('\0')
        .filter_map(|line| line.get(3..))
        .filter(|path| !brought.iter().any(|taken| taken == path))
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    Err(Error::Validation(format!("commit your work first. Uncommitted changes: {}", changed.join(", "))))
}

/// Commits the brought files alone. The project's hooks do not run, since the commit holds only what the default
/// branch already holds, and they run on the finished merge.
fn take(worktree: &Path, brought: &[String], message: &str) -> Result<()> {
    if brought.is_empty() {
        return Ok(());
    }
    let mut add = vec!["--literal-pathspecs", "add", "--force", "--all", "--"];
    add.extend(brought.iter().map(String::as_str));
    run_git(worktree, &add)?;
    run_git(worktree, &["commit", "--quiet", "--no-verify", "-m", message])?;
    Ok(())
}

/// A temporary attributes file giving each contested path the failing driver, removed when dropped.
struct Attributes(PathBuf);

impl Attributes {
    fn write(contested: &[String]) -> Result<Self> {
        let file = Self(env::temp_dir().join(format!("egregore-attributes-{}", unique_name())));
        let lines: String =
            contested.iter().map(|path| format!("{} merge={DRIVER}\n", attribute_pattern(path))).collect();
        fs::write(&file.0, lines)?;
        Ok(file)
    }

    /// Returns the `git` options that apply the file to one command.
    fn options(&self) -> [String; 4] {
        [
            "-c".to_owned(),
            format!("core.attributesFile={}", self.0.display()),
            "-c".to_owned(),
            format!("merge.{DRIVER}.driver=false"),
        ]
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // The file is in the sandbox's own temporary directory, so one left behind goes with the sandbox.
        drop(fs::remove_file(&self.0));
    }
}

/// Returns the attributes pattern that matches `path` and nothing else: anchored at the root, its glob characters
/// escaped, and the whole quoted as a C string.
fn attribute_pattern(path: &str) -> String {
    let mut glob = "/".to_owned();
    for character in path.chars() {
        if matches!(character, '*' | '?' | '[' | '\\') {
            glob.push('\\');
        }
        glob.push(character);
    }
    format!("\"{}\"", glob.replace('\\', r"\\").replace('"', r#"\""#))
}

fn with_options<'a>(options: &'a [String], args: &[&'a str]) -> Vec<&'a str> {
    options.iter().map(String::as_str).chain(args.iter().copied()).collect()
}

/// Merges into a tree without touching the worktree, and refuses when the result would change a guarded file.
fn rehearse(merge: &Merge<'_>, options: &[String]) -> Result<()> {
    let args = with_options(options, &["merge-tree", "--write-tree", "HEAD", merge.tip]);
    let output = git_output(merge.worktree, &args)?;
    if !matches!(output.status.code(), Some(0 | 1)) {
        return Err(git_failure(&args, &output));
    }
    let printed = String::from_utf8_lossy(&output.stdout);
    let tree = printed.lines().next().ok_or_else(|| git_failure(&args, &output))?;
    let written = run_git(merge.worktree, &["diff-tree", "-r", "-z", "--no-renames", "--name-only", "HEAD", tree])?;
    let guarded: Vec<&str> =
        written.split('\0').filter(|path| !path.is_empty() && merge.patterns.guard(Path::new(path))).collect();
    if guarded.is_empty() {
        return Ok(());
    }
    Err(Error::Validation(format!(
        "git would have to replace these guarded files, which the sandbox mounts read-only: {}. Ask the operator for \
         help on the board",
        guarded.join(", ")
    )))
}

fn run_merge(merge: &Merge<'_>, options: &[String], message: &str, contested: &[String]) -> Result<MergeOutcome> {
    let created = Created::watch(merge)?;
    let args = with_options(options, &["merge", "--quiet", "-m", message, merge.tip]);
    let output = git_output(merge.worktree, &args)?;
    if output.status.success() {
        return Ok(MergeOutcome::Merged);
    }
    if output.status.code() == Some(1) && merge_under_way(merge.worktree)? {
        let listed = run_git(merge.worktree, &["diff", "-z", "--name-only", "--diff-filter=U"])?;
        let unmerged: Vec<String> = listed.split('\0').filter(|path| !path.is_empty()).map(str::to_owned).collect();
        let contested = unmerged.iter().filter(|path| contested.contains(path)).cloned().collect();
        let printed = [output.stdout, output.stderr].concat();
        let report = String::from_utf8_lossy(&printed).trim().to_owned();
        return Ok(MergeOutcome::Stopped { unmerged, contested, report });
    }
    created.remove(merge.worktree)?;
    Err(git_failure(&args, &output))
}

/// The files a merge would add that the worktree does not hold yet.
struct Created(BTreeSet<PathBuf>);

impl Created {
    fn watch(merge: &Merge<'_>) -> Result<Self> {
        let added = run_git(
            merge.worktree,
            &["diff-tree", "-r", "-z", "--no-renames", "--name-only", "--diff-filter=A", "HEAD", merge.tip],
        )?;
        let absent = added.split('\0').filter(|path| !path.is_empty()).map(|path| merge.worktree.join(path));
        Ok(Self(absent.filter(|path| fs::symlink_metadata(path).is_err()).collect()))
    }

    /// Returns the worktree to `HEAD` and removes whichever of these files the failed merge left.
    fn remove(&self, worktree: &Path) -> Result<()> {
        // A stale timestamp would make the reset rewrite a file whose content matches, a guarded one included.
        run_git(worktree, &["update-index", "-q", "--refresh"])?;
        run_git(worktree, &["reset", "--quiet", "--hard", "HEAD"])?;
        for path in &self.0 {
            if fs::symlink_metadata(path).is_ok() {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}
