#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Concrete adapters implementing `egregore-domain` ports for GitHub, Linear, Jev, local decision models, CLI
//! harnesses, git, and SQLite.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::HeadGuarded;

pub mod chorus;
pub mod daemon_log;
pub mod email;
pub mod git;
pub mod github;
pub mod gitlab;
pub mod harness;
pub mod herdr;
pub mod jev;
pub mod ledger;
pub mod linear;
pub mod sleep;
pub mod worktree;

/// Parses an RFC 3339 timestamp with UTC `Z` or numeric offset into Unix epoch seconds.
pub(crate) fn parse_rfc3339_epoch_secs(iso: &str) -> Option<u64> {
    let ts: jiff::Timestamp = iso.trim().parse().ok()?;
    u64::try_from(ts.as_second()).ok()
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

/// Reads the forge's answer to `call`, a write that may name the head SHA it expects. `moved_status` is the status
/// the forge answers when the branch moved first, or `None` when the write names no head.
pub(crate) fn head_guarded(call: &str, status: u16, body: &str, moved_status: Option<u16>) -> Result<HeadGuarded> {
    if (200..300).contains(&status) {
        Ok(HeadGuarded::Applied)
    } else if moved_status == Some(status) {
        Ok(HeadGuarded::HeadMoved)
    } else {
        Err(Error::Forge(format!("{call} failed with HTTP {status}: {body}")))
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
