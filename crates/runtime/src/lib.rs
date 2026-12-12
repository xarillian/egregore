#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Process and host runtime adapters: Herdr terminals and panes, Strata local model servers, git, worktrees,
//! Docker Compose projects, daemon logging, notifications, email, sleep inhibition, secret scanning, the secrets file
//! and credential socket, and the build stamp that tells which build the daemon runs.

pub mod betterleaks;
pub mod build_stamp;
pub mod daemon_log;
pub mod docker;
pub mod email;
pub mod git;
pub mod herdr;
mod logged_command;
pub mod notify;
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

use egregore_domain::error::{Error, Result};

/// Parses an RFC 3339 timestamp with UTC `Z` or numeric offset into Unix epoch seconds.
pub(crate) fn parse_rfc3339_epoch_secs(iso: &str) -> Option<u64> {
    let ts: jiff::Timestamp = iso.trim().parse().ok()?;
    u64::try_from(ts.as_second()).ok()
}

/// Resolves `$<env_var>/egregore/<leaf>`, falling back to `$HOME/<fallback_under_home...>/egregore/<leaf>`.
pub(crate) fn xdg_path(env_var: &str, fallback_under_home: &[&str], leaf: &str, purpose: &str) -> Result<PathBuf> {
    if let Ok(xdg) = std::env::var(env_var)
        && !xdg.is_empty()
    {
        return Ok(PathBuf::from(xdg).join("egregore").join(leaf));
    }
    let home = std::env::var("HOME")
        .map_err(|err| Error::Config(format!("neither {env_var} nor HOME is set for {purpose}: {err}")))?;
    let mut path = PathBuf::from(home);
    for segment in fallback_under_home {
        path.push(segment);
    }
    Ok(path.join("egregore").join(leaf))
}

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

/// A file's new text, written beside the file and waiting to replace it in one rename. Dropping it before
/// [`StagedFile::replace`] removes the staged copy and leaves the file as it was.
#[must_use]
#[derive(Debug)]
pub struct StagedFile {
    staged: PathBuf,
    target: PathBuf,
}

impl StagedFile {
    /// Writes `text` beside `target`, creating its directory. The staged copy takes the permissions of the file it
    /// will replace.
    fn new(target: &Path, text: &str) -> Result<Self> {
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)?;
        }
        // Name the staging file per process and call, so concurrent launches never write into one another's.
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
    /// Removes a staged copy that never replaced its file. Removal is best effort, since a drop cannot report it.
    fn drop(&mut self) {
        if self.staged.exists() {
            drop(fs::remove_file(&self.staged));
        }
    }
}

/// Writes `text` beside the file at `path`, for [`StagedFile::replace`] to put in its place with the file's
/// permissions. When `path` is a symlink, stages beside the file the link points to, so a file kept in a dotfiles
/// repository stays linked.
///
/// # Errors
///
/// Returns [`Error::Io`] when the directory cannot be created or the staged copy cannot be written.
pub fn stage_through_links(path: &Path, text: &str) -> Result<StagedFile> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    StagedFile::new(&target, text)
}

/// Replaces the file at `path` with `text` in one rename, keeping its permissions. When `path` is a symlink, replaces
/// the file the link points to, so a file kept in a dotfiles repository stays linked.
///
/// # Errors
///
/// Returns [`Error::Io`] when the directory cannot be created or the file cannot be written or renamed.
pub fn write_through_links(path: &Path, text: &str) -> Result<()> {
    stage_through_links(path, text)?.replace()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::{stage_through_links, write_through_links};

    #[test]
    fn writing_through_a_link_replaces_the_linked_file_and_keeps_the_link_and_its_mode() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-write-through-links-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("dir");
        let kept = dir.join("dotfiles-config.toml");
        let link = dir.join("config.toml");
        fs::write(&kept, "old = true\n").expect("kept file");
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o600)).expect("mode");
        symlink(&kept, &link).expect("link");

        // Execute
        write_through_links(&link, "new = true\n").expect("write");

        // Assert
        assert!(fs::symlink_metadata(&link).expect("link metadata").file_type().is_symlink());
        assert_eq!(fs::read_to_string(&kept).expect("kept file"), "new = true\n");
        assert_eq!(fs::metadata(&kept).expect("kept metadata").permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn a_staged_file_dropped_before_replacing_leaves_the_file_and_no_staged_copy() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-staged-file-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("dir");
        let kept = dir.join("kept.toml");
        let replaced = dir.join("replaced.toml");
        fs::write(&kept, "old = true\n").expect("kept file");
        fs::write(&replaced, "old = true\n").expect("replaced file");

        // Execute
        let dropped = stage_through_links(&kept, "new = true\n").expect("stage kept");
        stage_through_links(&replaced, "new = true\n").expect("stage replaced").replace().expect("replace");
        drop(dropped);

        // Assert
        assert_eq!(fs::read_to_string(&kept).expect("kept file"), "old = true\n");
        assert_eq!(fs::read_to_string(&replaced).expect("replaced file"), "new = true\n");
        assert_eq!(fs::read_dir(&dir).expect("dir").count(), 2, "no staged copy is left behind");
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
