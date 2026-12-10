//! The Markdown files a project keeps its specs in when its `[spec]` destination is `file` or `both`.

use std::fs;
use std::path::{Path, PathBuf};

use egregore_domain::error::Result;
use egregore_domain::ports::IssueId;
use egregore_domain::spec::{is_spec_file_of, spec_file_name};

use crate::digest::epoch_secs_to_iso;

/// A spec read back from its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecFile {
    pub path: PathBuf,
    pub text: String,
}

/// The directory holding a project's spec files, one per issue.
#[derive(Debug, Clone)]
pub struct SpecFolder {
    dir: PathBuf,
}

impl SpecFolder {
    /// Opens the folder at `dir` under the project's main checkout, `checkout`.
    #[must_use]
    pub fn new(checkout: &Path, dir: &Path) -> Self {
        Self { dir: checkout.join(dir) }
    }

    /// Returns the directory the spec files sit in.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Writes `spec` to `issue`'s file and returns its path. An issue that already has a file keeps it, rewritten,
    /// so a second submission never leaves two files; otherwise a new one is named for `title` and the day of
    /// `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns I/O errors from reading the folder or writing the file.
    pub fn write(&self, issue: &IssueId, title: &str, now_epoch_secs: u64, spec: &str) -> Result<PathBuf> {
        let path = match self.find(issue)? {
            Some(existing) => existing,
            None => self.dir.join(spec_file_name(&day_of(now_epoch_secs), issue, title)),
        };
        fs::create_dir_all(&self.dir)?;
        fs::write(&path, format!("{}\n", spec.trim()))?;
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
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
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

/// Returns the UTC date of `epoch_secs` as `YYYY-MM-DD`.
fn day_of(epoch_secs: u64) -> String {
    epoch_secs_to_iso(epoch_secs).chars().take(10).collect()
}
