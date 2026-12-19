//! Timestamp formatting and local-hour helpers shared across engine workflows.

/// Converts Unix epoch seconds to an RFC 3339 UTC timestamp string.
#[must_use]
pub fn epoch_secs_to_iso(epoch_secs: u64) -> String {
    let secs_i = i64::try_from(epoch_secs).unwrap_or(0);
    let days = secs_i.div_euclid(86_400);
    let secs_of_day = secs_i.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Returns the local hour (`0..24`) in `America/Regina` (UTC-6) for `epoch_secs`.
#[must_use]
pub fn regina_hour(epoch_secs: u64) -> u8 {
    u8::try_from((epoch_secs.saturating_sub(6 * 3600) / 3600) % 24).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{epoch_secs_to_iso, regina_hour};

    #[test]
    fn epoch_secs_to_iso_formats_epoch_target_date_and_leap_day() {
        assert_eq!(epoch_secs_to_iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(epoch_secs_to_iso(1_796_601_600), "2026-12-07T00:00:00Z");
        assert_eq!(epoch_secs_to_iso(1_709_210_096), "2024-02-29T12:34:56Z");
    }

    #[test]
    fn regina_hour_subtracts_six_hours_from_utc() {
        // 2026-12-07T00:00:00Z is 18:00 on 2026-12-06 in America/Regina.
        assert_eq!(regina_hour(1_796_601_600), 18);
    }
}
