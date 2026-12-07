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

/// Formats Unix epoch seconds as an RFC 3339 UTC date-time, such as `2026-12-04T12:00:00Z`.
pub(crate) fn format_rfc3339_utc(epoch_secs: u64) -> egregore_domain::error::Result<String> {
    use egregore_domain::error::Error;
    let secs = i64::try_from(epoch_secs).map_err(|err| Error::Validation(format!("time out of range: {err}")))?;
    let timestamp =
        jiff::Timestamp::from_second(secs).map_err(|err| Error::Validation(format!("time out of range: {err}")))?;
    Ok(timestamp.to_string())
}

/// Parses an RFC 3339 / ISO-8601 UTC date-time prefix (`YYYY-MM-DDTHH:MM:SS...`) into Unix epoch seconds.
pub(crate) fn parse_rfc3339_epoch_secs(iso: &str) -> Option<u64> {
    let year: i64 = iso.get(0..4)?.parse().ok()?;
    let month: i64 = iso.get(5..7)?.parse().ok()?;
    let day: i64 = iso.get(8..10)?.parse().ok()?;
    let hour: i64 = iso.get(11..13)?.parse().ok()?;
    let minute: i64 = iso.get(14..16)?.parse().ok()?;
    let second: i64 = iso.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let adj_year = year - i64::from(month <= 2);
    let era = adj_year.div_euclid(400);
    let yoe = adj_year.rem_euclid(400);
    let adj_month = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * adj_month + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second).ok()
}
