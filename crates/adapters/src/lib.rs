#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Concrete adapters implementing `egregore-domain` ports for GitHub, Linear, Jev, local decision models, CLI
//! harnesses, git, and SQLite.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::HeadGuarded;

pub mod betterleaks;
pub mod chorus;
pub mod daemon_log;
pub mod email;
pub mod environment;
pub mod git;
pub mod github;
pub mod gitlab;
pub mod harness;
pub mod herdr;
pub mod jev;
pub mod ledger;
pub mod linear;
pub mod notify;
pub mod sleep;
pub mod strata;
pub mod worktree;

/// Parses an RFC 3339 timestamp with UTC `Z` or numeric offset into Unix epoch seconds.
pub(crate) fn parse_rfc3339_epoch_secs(iso: &str) -> Option<u64> {
    let ts: jiff::Timestamp = iso.trim().parse().ok()?;
    u64::try_from(ts.as_second()).ok()
}

/// Parses the RFC 3339 time the forge wrote on `what` into Unix epoch seconds.
///
/// # Errors
///
/// Returns [`Error::Forge`] naming `what` when the time is unreadable.
pub(crate) fn forge_epoch_secs(what: &dyn std::fmt::Display, iso: &str) -> Result<u64> {
    parse_rfc3339_epoch_secs(iso).ok_or_else(|| Error::Forge(format!("{what} has an unreadable time {iso}")))
}

/// Formats `epoch_secs` (Unix epoch seconds) as an RFC 3339 UTC timestamp string.
pub(crate) fn format_rfc3339_utc(epoch_secs: u64) -> Result<String> {
    let secs = i64::try_from(epoch_secs).map_err(|err| Error::Validation(format!("time out of range: {err}")))?;
    let ts =
        jiff::Timestamp::from_second(secs).map_err(|err| Error::Validation(format!("time out of range: {err}")))?;
    Ok(ts.to_string())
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

/// Quotes `text` as one POSIX shell word, so nothing in it runs as shell code.
pub(crate) fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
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

/// Replaces the file at `path` with `text` in one rename, creating its directory.
pub(crate) fn write_atomically(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // Name the staging file per process and call, so concurrent launches never write into one another's.
    static STAGED: AtomicU64 = AtomicU64::new(0);
    let staged =
        path.with_extension(format!("egregore-tmp-{}-{}", process::id(), STAGED.fetch_add(1, Ordering::Relaxed)));
    fs::write(&staged, text)?;
    fs::rename(&staged, path)?;
    Ok(())
}

/// Writes `value` as JSON to `path` atomically with mode `0600` on Unix so cached tokens stay private.
pub(crate) fn write_private_json<T: Serialize>(path: &Path, value: &T, label: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            Error::Forge(format!("failed to create directory for {label} {}: {err}", parent.display()))
        })?;
    }
    let payload =
        serde_json::to_vec(value).map_err(|err| Error::Forge(format!("failed to serialize {label}: {err}")))?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let tmp_name = format!(
        ".{}.tmp.{}.{nanos}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("cache.json"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut file = open_private_file(&tmp_path, label)?;
    file.write_all(&payload)
        .map_err(|err| Error::Forge(format!("failed to write {label} {}: {err}", tmp_path.display())))?;
    file.sync_all().map_err(|err| Error::Forge(format!("failed to sync {label} {}: {err}", tmp_path.display())))?;
    drop(file);
    fs::rename(&tmp_path, path).map_err(|err| {
        let _cleanup = fs::remove_file(&tmp_path);
        Error::Forge(format!("failed to move {label} into {}: {err}", path.display()))
    })
}

#[cfg(unix)]
fn open_private_file(path: &Path, label: &str) -> Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|err| Error::Forge(format!("failed to create private {label} {}: {err}", path.display())))
}

#[cfg(not(unix))]
fn open_private_file(path: &Path, label: &str) -> Result<fs::File> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|err| Error::Forge(format!("failed to create private {label} {}: {err}", path.display())))
}

/// Returns the first open pull request in `newest_first`, or else the newest one.
pub(crate) fn open_or_newest<T>(newest_first: Vec<T>, is_open: impl Fn(&T) -> bool) -> Option<T> {
    let index = newest_first.iter().position(is_open).unwrap_or(0);
    newest_first.into_iter().nth(index)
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

/// Sends `payload` with `request`, a `PUT` to `path` that may name the head SHA it expects, and reads the forge's
/// answer. `moved_status` is the status the forge answers when the branch moved first, or `None` when the write
/// names no head.
pub(crate) fn put_head_guarded(
    request: ureq::RequestBuilder<ureq::typestate::WithBody>,
    path: &str,
    payload: &serde_json::Value,
    moved_status: Option<u16>,
) -> Result<HeadGuarded> {
    let mut response = request.send_json(payload).map_err(|err| Error::Http(err.to_string()))?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        Ok(HeadGuarded::Applied)
    } else if moved_status == Some(status) {
        Ok(HeadGuarded::HeadMoved)
    } else {
        let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
        Err(Error::Forge(format!("PUT {path} failed with HTTP {status}: {body}")))
    }
}

/// Number of items a forge list asks for per page, the largest GitHub and GitLab both serve.
pub(crate) const PAGE_SIZE: usize = 100;

/// Reads pages 1, 2, and on from `fetch_page` until one comes back short of [`PAGE_SIZE`].
pub(crate) fn read_all_pages<T>(mut fetch_page: impl FnMut(u32) -> Result<Vec<T>>) -> Result<Vec<T>> {
    let mut all = Vec::new();
    let mut page = 1_u32;
    loop {
        let items = fetch_page(page)?;
        let full = items.len() == PAGE_SIZE;
        all.extend(items);
        if !full {
            return Ok(all);
        }
        page = page.saturating_add(1);
    }
}

/// Returns the answer `cache` holds for `key`, resolving and keeping it the first time `key` comes up.
pub(crate) fn cached<K: Ord + Clone, V: Copy>(
    cache: &mut BTreeMap<K, V>,
    key: &K,
    resolve: impl FnOnce(&K) -> Result<V>,
) -> Result<V> {
    if let Some(&known) = cache.get(key) {
        return Ok(known);
    }
    let resolved = resolve(key)?;
    cache.insert(key.clone(), resolved);
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::{encode_path_segment, format_rfc3339_utc, open_or_newest, parse_rfc3339_epoch_secs};

    #[test]
    fn an_open_pull_request_wins_over_newer_closed_ones_and_the_newest_wins_otherwise() {
        let is_open = |state: &&str| *state == "open";

        assert_eq!(open_or_newest(vec!["closed", "open", "merged"], is_open), Some("open"));
        assert_eq!(open_or_newest(vec!["merged", "closed"], is_open), Some("merged"));
        assert_eq!(open_or_newest(Vec::<&str>::new(), is_open), None);
    }

    #[test]
    fn parses_and_formats_rfc3339_timestamps() {
        assert_eq!(parse_rfc3339_epoch_secs("2026-12-07T00:00:00Z"), Some(1_796_601_600));
        assert_eq!(parse_rfc3339_epoch_secs("2026-12-06T18:00:00-06:00"), Some(1_796_601_600));
        assert_eq!(parse_rfc3339_epoch_secs("not-a-timestamp"), None);
        assert_eq!(format_rfc3339_utc(1_796_601_600).expect("format"), "2026-12-07T00:00:00Z");
    }

    #[test]
    fn encodes_colon_and_spaces_for_path_segments() {
        assert_eq!(encode_path_segment("egregore:triage"), "egregore%3Atriage");
        assert_eq!(encode_path_segment("area: parity"), "area%3A%20parity");
        assert_eq!(encode_path_segment("acme/platform/payments"), "acme%2Fplatform%2Fpayments");
    }
}
