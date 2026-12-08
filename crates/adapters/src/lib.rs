#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Concrete adapters implementing `egregore-domain` ports for GitHub, Linear, Jev, local decision models, CLI
//! harnesses, git, and SQLite.

use std::fmt::Write as _;
use std::path::PathBuf;

use egregore_domain::error::{Error, Result};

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

/// Parses an RFC 3339 timestamp into Unix epoch seconds.
pub(crate) fn parse_rfc3339_epoch_secs(iso: &str) -> Option<u64> {
    let ts: jiff::Timestamp = iso.parse().ok()?;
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

#[cfg(test)]
mod tests {
    use super::{encode_path_segment, parse_rfc3339_epoch_secs};

    #[test]
    fn parses_rfc3339_timestamps_with_utc_or_numeric_offsets() {
        assert_eq!(parse_rfc3339_epoch_secs("2023-11-14T22:13:20Z"), Some(1_700_000_000));
        assert_eq!(parse_rfc3339_epoch_secs("2023-11-14T16:13:20-06:00"), Some(1_700_000_000));
        assert_eq!(parse_rfc3339_epoch_secs("not-a-timestamp"), None);
    }

    #[test]
    fn encodes_colon_and_spaces_for_path_segments() {
        assert_eq!(encode_path_segment("egregore:triage"), "egregore%3Atriage");
        assert_eq!(encode_path_segment("area: parity"), "area%3A%20parity");
        assert_eq!(encode_path_segment("acme/platform/payments"), "acme%2Fplatform%2Fpayments");
    }
}
