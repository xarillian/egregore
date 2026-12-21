//! RFC 3339 timestamps, the form the ledger, the board, and memory store times in.

use std::fmt::Display;

use jiff::Timestamp;

use crate::error::{Error, Result};

/// Returns the greatest Unix epoch second that [`rfc3339_utc`] accepts.
pub fn max_rfc3339_secs() -> i64 {
    Timestamp::MAX.as_second()
}

/// Formats `epoch_secs` (Unix epoch seconds) as an RFC 3339 UTC timestamp, `YYYY-MM-DDTHH:MM:SSZ`.
///
/// # Errors
///
/// Returns [`Error::Validation`] when the time falls outside the years 0001 to 9999 that the format can hold.
pub fn rfc3339_utc<T: TryInto<i64> + Copy + Display>(epoch_secs: T) -> Result<String> {
    epoch_secs
        .try_into()
        .ok()
        .and_then(|secs| Timestamp::from_second(secs).ok())
        .map(|timestamp| timestamp.to_string())
        .ok_or_else(|| Error::Validation(format!("time {epoch_secs} is out of range")))
}

#[cfg(test)]
mod tests {
    use super::rfc3339_utc;

    #[test]
    fn formats_the_epoch_a_leap_day_and_a_time_of_day() {
        let formatted = [0_i64, 1_796_601_600, 1_709_210_096].map(|secs| rfc3339_utc(secs).expect("in range"));

        assert_eq!(formatted, ["1970-01-01T00:00:00Z", "2026-12-07T00:00:00Z", "2024-02-29T12:34:56Z"]);
    }

    #[test]
    fn a_time_past_year_9999_is_refused() {
        let refused = rfc3339_utc(u64::MAX);

        assert!(refused.is_err(), "{refused:?}");
    }

    #[test]
    fn the_maximum_epoch_is_the_last_second_rfc3339_utc_accepts() {
        let max = super::max_rfc3339_secs();

        assert!(rfc3339_utc(max).is_ok());
        assert!(rfc3339_utc(max + 1).is_err());
    }
}
