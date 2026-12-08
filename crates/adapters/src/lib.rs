#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Concrete adapters implementing `egregore-domain` ports for GitHub, Linear, Jev, local decision models, CLI
//! harnesses, git, and SQLite.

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

use egregore_domain::error::{Error, Result};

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

#[cfg(test)]
mod tests {
    use super::{format_rfc3339_utc, parse_rfc3339_epoch_secs};

    #[test]
    fn parses_and_formats_rfc3339_timestamps() {
        assert_eq!(parse_rfc3339_epoch_secs("2026-12-07T00:00:00Z"), Some(1_796_601_600));
        assert_eq!(parse_rfc3339_epoch_secs("2026-12-06T18:00:00-06:00"), Some(1_796_601_600));
        assert_eq!(parse_rfc3339_epoch_secs("not-a-timestamp"), None);
        assert_eq!(format_rfc3339_utc(1_796_601_600).expect("format"), "2026-12-07T00:00:00Z");
    }
}
