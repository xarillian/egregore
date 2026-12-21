//! The clock and the day arithmetic behind memory's RFC 3339 timestamps.

use std::time::{SystemTime, UNIX_EPOCH};

use egregore_contracts::time::rfc3339_utc;

use crate::error::{Error, Result};

const SECS_PER_DAY: i64 = 86_400;

/// Returns the current Unix timestamp in seconds.
///
/// # Errors
///
/// Returns [`Error::Validation`] if system time is before the Unix epoch or exceeds `i64::MAX`.
pub fn now_epoch_secs() -> Result<i64> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| Error::Validation(format!("system clock before epoch: {err}")))?
        .as_secs();
    i64::try_from(secs).map_err(|err| Error::Validation(format!("timestamp overflow: {err}")))
}

/// Formats the current UTC time as `YYYY-MM-DDTHH:MM:SSZ`.
///
/// # Errors
///
/// Returns [`Error::Validation`] if the system clock is out of range.
pub fn now_iso() -> Result<String> {
    Ok(rfc3339_utc(now_epoch_secs()?)?)
}

/// Formats `epoch_secs` shifted by `days` (`f64`, fractional days supported) as `YYYY-MM-DDTHH:MM:SSZ`.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `days` is non-finite or the resulting timestamp overflows.
pub fn iso_offset_days(epoch_secs: i64, days: f64) -> Result<String> {
    if !days.is_finite() || days <= 0.0 {
        return Err(Error::Validation("--expires must be a positive number of days".to_owned()));
    }
    let delta_secs_f = (days * 86_400.0).round();
    if !delta_secs_f.is_finite() || delta_secs_f > 3_153_600_000_000.0 {
        return Err(Error::Validation("--expires duration is out of range".to_owned()));
    }
    #[expect(clippy::as_conversions, reason = "delta_secs_f is finite, positive, rounded, and bounded within i64")]
    let delta_secs = delta_secs_f as i64;
    let target =
        epoch_secs.checked_add(delta_secs).ok_or_else(|| Error::Validation("timestamp overflow".to_owned()))?;
    Ok(rfc3339_utc(target)?)
}

/// Formats `epoch_secs` shifted backward by `days` (`i64`) as `YYYY-MM-DDTHH:MM:SSZ`.
///
/// # Errors
///
/// Returns [`Error::Validation`] on timestamp underflow or out-of-range calendar conversion.
pub fn iso_days_ago(epoch_secs: i64, days: i64) -> Result<String> {
    let delta = days.saturating_mul(SECS_PER_DAY);
    Ok(rfc3339_utc(epoch_secs.saturating_sub(delta))?)
}

/// Formats an ISO-8601 timestamp slice down to `YYYY-MM-DD`.
#[must_use]
pub fn format_date(ts: Option<&str>) -> &str {
    ts.and_then(|s| s.get(..10)).unwrap_or("unknown")
}
