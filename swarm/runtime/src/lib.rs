#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Process and host runtime adapters for `swarm`: Herdr terminals and panes, Strata local model servers, git,
//! worktrees, Docker Compose projects, generic structured logging, email, sleep inhibition, the secrets file and
//! credential socket, `tokio::signal` shutdown handling, and build stamps.

pub mod build_stamp;
pub mod daemon_log;
pub mod docker;
pub mod email;
pub mod git;
pub mod herdr;
mod logged_command;
pub mod sandbox;
pub mod secrets;
pub mod shutdown;
pub mod sleep;
pub mod strata;
pub mod worktree;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use egregore_contracts::error::{Error, Result};

/// Parses an RFC 3339 timestamp with UTC `Z` or numeric offset into Unix epoch seconds.
pub(crate) fn parse_rfc3339_epoch_secs(iso: &str) -> Option<u64> {
    let ts: jiff::Timestamp = iso.trim().parse().ok()?;
    u64::try_from(ts.as_second()).ok()
}

pub(crate) use egregore_contracts::xdg_path;

/// Returns the folder dependency graph pages go in: `$XDG_STATE_HOME/egregore/graphs`, or
/// `~/.local/state/egregore/graphs` when it is unset.
///
/// # Errors
///
/// Returns [`Error::Config`] if neither `XDG_STATE_HOME` nor `HOME` is set.
pub fn dependency_graph_dir() -> Result<PathBuf> {
    xdg_path("XDG_STATE_HOME", &[".local", "state"], "graphs", "dependency graph pages")
}

/// Percent-encodes a single URL path segment, leaving unreserved URI characters untouched.
pub(crate) fn encode_path_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _res = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Reads the JSON at `path`, or an empty object when there is no file.
pub(crate) fn read_json(path: &Path) -> Result<serde_json::Value> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|err| Error::Config(format!("{} is not valid JSON: {err}", path.display()))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Value::Object(serde_json::Map::new())),
        Err(err) => Err(err.into()),
    }
}

/// A file's new text, written beside the file and waiting to replace it in one rename.
#[must_use]
#[derive(Debug)]
pub struct StagedFile {
    staged: PathBuf,
    target: PathBuf,
}

impl StagedFile {
    fn new(target: &Path, text: &str) -> Result<Self> {
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)?;
        }
        static STAGED: AtomicU64 = AtomicU64::new(0);
        let staged =
            target.with_extension(format!("egregore-tmp-{}-{}", process::id(), STAGED.fetch_add(1, Ordering::Relaxed)));
        let file = Self { staged, target: target.to_path_buf() };
        fs::write(&file.staged, text)?;
        if let Ok(replaced) = fs::metadata(target) {
            fs::set_permissions(&file.staged, replaced.permissions())?;
        }
        Ok(file)
    }

    /// Renames the staged copy over the file.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the rename fails, which leaves the file as it was.
    pub fn replace(self) -> Result<()> {
        fs::rename(&self.staged, &self.target)?;
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if self.staged.exists() {
            drop(fs::remove_file(&self.staged));
        }
    }
}

/// Writes `text` beside the file at `path`, preserving symlinks when replacing it.
///
/// # Errors
///
/// Returns [`Error::Io`] when the directory cannot be created or the staged copy cannot be written.
pub fn stage_through_links(path: &Path, text: &str) -> Result<StagedFile> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    StagedFile::new(&target, text)
}

/// Replaces the file at `path` with `text` in one rename, keeping its permissions and symlinks.
///
/// # Errors
///
/// Returns [`Error::Io`] when the directory cannot be created or the file cannot be written or renamed.
pub fn write_through_links(path: &Path, text: &str) -> Result<()> {
    stage_through_links(path, text)?.replace()
}
