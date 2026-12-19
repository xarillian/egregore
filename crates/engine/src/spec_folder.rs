//! Markdown spec files kept in each issue's worktree.

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::IssueId;
use egregore_domain::spec::{is_spec_file_of, spec_file_name};

use crate::time::epoch_secs_to_iso;

/// A spec read back from its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecFile {
    pub path: PathBuf,
    pub text: String,
}

/// The directory holding an issue's spec file inside its worktree.
#[derive(Debug, Clone)]
pub struct SpecFolder {
    worktree: PathBuf,
    relative_dir: PathBuf,
    dir: PathBuf,
}

impl SpecFolder {
    /// Opens the folder at `dir` inside `worktree`.
    #[must_use]
    pub fn new(worktree: &Path, dir: &Path) -> Self {
        Self { worktree: worktree.to_path_buf(), relative_dir: dir.to_path_buf(), dir: worktree.join(dir) }
    }

    /// Returns the directory the spec file sits in.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Writes `spec` to `issue`'s file in its worktree and returns its path. An issue that already has a file keeps
    /// it, rewritten, so a second submission never leaves two files; otherwise a new one is named for `title` and the
    /// day of `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `worktree` does not exist, [`Error::Git`] if configuring git ignore rules
    /// fails, or I/O errors from reading the folder or writing the file.
    pub fn write(&self, issue: &IssueId, title: &str, now_epoch_secs: u64, spec: &str) -> Result<PathBuf> {
        if !self.worktree.is_dir() {
            return Err(Error::Validation(format!("no worktree exists for {issue} at {}", self.worktree.display())));
        }
        let path = match self.find(issue)? {
            Some(existing) => existing,
            None => self.dir.join(spec_file_name(&day_of(now_epoch_secs), issue, title)),
        };
        fs::create_dir_all(&self.dir)?;
        fs::write(&path, format!("{}\n", spec.trim()))?;
        if let Some(file_name) = path.file_name() {
            ensure_git_ignored(&self.worktree, &self.relative_dir, file_name)?;
        }
        Ok(path)
    }

    /// Reads `issue`'s spec from its file, or returns `None` when it has no file or the file is blank.
    ///
    /// # Errors
    ///
    /// Returns I/O errors from reading the folder or the file.
    pub fn read(&self, issue: &IssueId) -> Result<Option<SpecFile>> {
        let Some(path) = self.find(issue)? else {
            return Ok(None);
        };
        let text = fs::read_to_string(&path)?.trim().to_owned();
        Ok((!text.is_empty()).then_some(SpecFile { path, text }))
    }

    /// Finds `issue`'s newest file by name, so the latest date wins if several exist.
    fn find(&self, issue: &IssueId) -> Result<Option<PathBuf>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let mut names = Vec::new();
        for entry in entries {
            let name = entry?.file_name();
            if name.to_str().is_some_and(|name| is_spec_file_of(name, issue)) {
                names.push(name);
            }
        }
        Ok(names.into_iter().max().map(|name| self.dir.join(name)))
    }
}

/// Ensures git ignores the written spec file so it stays untracked and never alters `run_stop` hashes.
fn ensure_git_ignored(worktree: &Path, relative_dir: &Path, file_name: &OsStr) -> Result<()> {
    if !worktree.join(".git").exists() {
        return Ok(());
    }
    let rel_file = relative_dir.join(file_name);
    let check = Command::new("git")
        .arg("check-ignore")
        .arg("-q")
        .arg("--")
        .arg(&rel_file)
        .current_dir(worktree)
        .status()
        .map_err(|err| Error::Git(format!("failed to run git check-ignore: {err}")))?;
    match check.code() {
        Some(0) => return Ok(()),
        Some(1) => {}
        other => {
            return Err(Error::Git(format!("git check-ignore failed with exit code {other:?}")));
        }
    }

    let common_out = Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(worktree)
        .output()
        .map_err(|err| Error::Git(format!("failed to run git rev-parse: {err}")))?;
    if !common_out.status.success() {
        let stderr = String::from_utf8_lossy(&common_out.stderr);
        return Err(Error::Git(format!("git rev-parse --git-common-dir failed: {}", stderr.trim())));
    }
    let common_dir = PathBuf::from(String::from_utf8_lossy(&common_out.stdout).trim());
    let segments: Vec<String> = relative_dir
        .components()
        .filter_map(|part| match part {
            Component::Normal(segment) => Some(segment.to_string_lossy().into_owned()),
            Component::Prefix(_) | Component::RootDir | Component::CurDir | Component::ParentDir => None,
        })
        .collect();
    if segments.is_empty() {
        return Ok(());
    }
    let pattern = format!("/{}/", segments.join("/"));
    let info_dir = common_dir.join("info");
    let exclude_path = info_dir.join("exclude");
    let existing = match fs::read_to_string(&exclude_path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err.into()),
    };
    if existing.lines().any(|line| line.trim() == pattern) {
        return Ok(());
    }
    fs::create_dir_all(&info_dir)?;
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&pattern);
    updated.push('\n');
    fs::write(&exclude_path, updated)?;
    Ok(())
}

/// Returns the UTC date of `epoch_secs` as `YYYY-MM-DD`.
fn day_of(epoch_secs: u64) -> String {
    epoch_secs_to_iso(epoch_secs).chars().take(10).collect()
}
