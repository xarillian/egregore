#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Process and host runtime adapters: Herdr terminals and panes, Strata local model servers, git, worktrees,
//! daemon logging, notifications, email, sleep inhibition, secret scanning, and the secrets file and credential
//! socket.

pub mod betterleaks;
pub mod daemon_log;
pub mod email;
pub mod git;
pub mod herdr;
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

/// Replaces the file at `path` with `text` in one rename, creating its directory. A replaced file keeps its
/// permissions.
pub(crate) fn write_atomically(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // Name the staging file per process and call, so concurrent launches never write into one another's.
    static STAGED: AtomicU64 = AtomicU64::new(0);
    let staged =
        path.with_extension(format!("egregore-tmp-{}-{}", process::id(), STAGED.fetch_add(1, Ordering::Relaxed)));
    fs::write(&staged, text)?;
    if let Ok(replaced) = fs::metadata(path) {
        fs::set_permissions(&staged, replaced.permissions())?;
    }
    fs::rename(&staged, path)?;
    Ok(())
}

/// Replaces the file at `path` with `text` in one rename, keeping its permissions. When `path` is a symlink, replaces
/// the file the link points to, so a file kept in a dotfiles repository stays linked.
///
/// # Errors
///
/// Returns [`Error::Io`] when the directory cannot be created or the file cannot be written or renamed.
pub fn write_through_links(path: &Path, text: &str) -> Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    write_atomically(&target, text)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::write_through_links;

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
}
