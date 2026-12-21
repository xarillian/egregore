//! The clock and the day arithmetic behind memory's RFC 3339 timestamps.

use std::time::{SystemTime, UNIX_EPOCH};

use egregore_contracts::time::{max_rfc3339_secs, rfc3339_utc};

use crate::error::{Error, Result};

const SECS_PER_DAY: i64 = 86_400;

fn max_offset_secs() -> f64 {
    #[expect(clippy::as_conversions, reason = "jiff timestamps stay well inside f64's exact integer range")]
    let max = max_rfc3339_secs() as f64;
    max
}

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
/// Returns [`Error::Validation`] if `days` is non-finite or non-positive, or if either timestamp falls outside the
/// years 0001 to 9999 that RFC 3339 formatting can hold.
pub fn iso_offset_days(epoch_secs: i64, days: f64) -> Result<String> {
    if !days.is_finite() || days <= 0.0 {
        return Err(Error::Validation("--expires must be a positive number of days".to_owned()));
    }
    rfc3339_utc(epoch_secs).map_err(|err| Error::Validation(format!("timestamp out of range: {err}")))?;
    let delta_secs_f = (days * 86_400.0).round();
    if delta_secs_f > max_offset_secs() {
        return Err(Error::Validation("--expires duration is out of range".to_owned()));
    }
    #[expect(clippy::as_conversions, reason = "delta_secs_f is finite, positive, rounded, and bounded within i64")]
    let delta_secs = delta_secs_f as i64;
    let target = epoch_secs
        .checked_add(delta_secs)
        .filter(|secs| *secs <= max_rfc3339_secs())
        .ok_or_else(|| Error::Validation("--expires duration is out of range".to_owned()))?;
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

#[cfg(test)]
mod tests {
    use super::{
        format_date, iso_days_ago, iso_offset_days, max_offset_secs, max_rfc3339_secs, now_epoch_secs, now_iso,
    };

    #[test]
    fn iso_offset_days_shifts_forward_and_rejects_invalid_inputs() {
        // Setup
        let base = 1_709_164_800; // 2024-02-29T00:00:00Z

        // Execute
        let plus_half_day = iso_offset_days(base, 0.5).expect("half day");
        let zero = iso_offset_days(base, 0.0);
        let negative = iso_offset_days(base, -1.0);
        let nan = iso_offset_days(base, f64::NAN);
        let inf = iso_offset_days(base, f64::INFINITY);
        let huge = iso_offset_days(base, 1.0e12);
        let max_days = max_offset_secs() / 86_400.0;
        let at_max = iso_offset_days(0, max_days);
        let over_max = iso_offset_days(0, max_days + 1.0);
        let past_max = iso_offset_days(max_rfc3339_secs(), 1.0);
        let invalid_epoch = iso_offset_days(i64::MAX, 1.0);

        // Assert
        assert_eq!(plus_half_day, "2024-02-29T12:00:00Z");
        assert!(zero.is_err());
        assert!(negative.is_err());
        assert!(nan.is_err());
        assert!(inf.is_err());
        assert!(huge.expect_err("huge").to_string().contains("--expires duration is out of range"));
        assert!(at_max.expect("at_max").ends_with('Z'));
        assert!(over_max.expect_err("over_max").to_string().contains("--expires duration is out of range"));
        assert!(past_max.expect_err("past_max").to_string().contains("--expires duration is out of range"));
        assert!(invalid_epoch.expect_err("invalid epoch").to_string().contains("timestamp out of range"));
    }

    #[test]
    fn iso_days_ago_shifts_backward_and_format_date_slices_prefix() {
        // Setup
        let base = 1_709_251_200; // 2024-03-01T00:00:00Z

        // Execute
        let two_days_ago = iso_days_ago(base, 2).expect("two days ago");
        let prefix = format_date(Some("2024-03-01T12:34:56Z"));
        let short = format_date(Some("2024"));
        let missing = format_date(None);

        // Assert
        assert_eq!(two_days_ago, "2024-02-28T00:00:00Z");
        assert_eq!(prefix, "2024-03-01");
        assert_eq!(short, "unknown");
        assert_eq!(missing, "unknown");
    }

    #[test]
    fn now_helpers_return_valid_current_utc_timestamp() {
        // Setup / Execute
        let secs = now_epoch_secs().expect("now secs");
        let iso = now_iso().expect("now iso");

        // Assert
        assert!(secs > 1_700_000_000);
        assert_eq!(iso.len(), 20);
        assert!(iso.ends_with('Z'));
    }
}
