//! Minimal UTC ISO-8601 timestamp helpers without external date crates.

use std::time::{SystemTime, UNIX_EPOCH};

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
    format_epoch_secs(now_epoch_secs()?)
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
    format_epoch_secs(target)
}

/// Formats `epoch_secs` shifted backward by `days` (`i64`) as `YYYY-MM-DDTHH:MM:SSZ`.
///
/// # Errors
///
/// Returns [`Error::Validation`] on timestamp underflow or out-of-range calendar conversion.
pub fn iso_days_ago(epoch_secs: i64, days: i64) -> Result<String> {
    let delta = days.saturating_mul(SECS_PER_DAY);
    format_epoch_secs(epoch_secs.saturating_sub(delta))
}

/// Formats a Unix timestamp in seconds as `YYYY-MM-DDTHH:MM:SSZ`.
///
/// # Errors
///
/// Returns [`Error::Validation`] if calendar arithmetic overflows.
pub fn format_epoch_secs(epoch_secs: i64) -> Result<String> {
    let days = epoch_secs.div_euclid(SECS_PER_DAY);
    let secs_of_day = epoch_secs.rem_euclid(SECS_PER_DAY);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let (year, month, day) = civil_from_days(days)?;
    Ok(format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"))
}

/// Formats an ISO-8601 timestamp slice down to `YYYY-MM-DD`.
#[must_use]
pub fn format_date(ts: Option<&str>) -> &str {
    ts.and_then(|s| s.get(..10)).unwrap_or("unknown")
}

/// Howard Hinnant's civil-from-days conversion mapping `days` since `1970-01-01` to `(year, month, day)`.
fn civil_from_days(days_since_epoch: i64) -> Result<(i64, i64, i64)> {
    let z = days_since_epoch.checked_add(719_468).ok_or_else(|| Error::Validation("date overflow".to_owned()))?;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    Ok((year, m, d))
}
