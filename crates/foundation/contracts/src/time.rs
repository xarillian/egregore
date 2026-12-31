//! Undo times and the clock that they end by, and RFC 3339 timestamps, the form the ledger, the board, and memory store
//! times in.

use std::fmt::Display;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;

use crate::error::{Error, Result};

/// Returns the time now, in milliseconds since the Unix epoch, or 0 on a clock before 1970.
#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, as_ms)
}

/// Returns `length` in whole milliseconds, or `u64::MAX` when it is longer than that.
#[must_use]
pub fn as_ms(length: Duration) -> u64 {
    u64::try_from(length.as_millis()).unwrap_or(u64::MAX)
}

/// The time in which a change can be undone, in milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndoTime {
    pub from_ms: u64,
    pub length_ms: u64,
}

impl UndoTime {
    /// Returns an undo time of `length` that starts now.
    #[must_use]
    pub fn starting_now(length: Duration) -> Self {
        Self { from_ms: now_ms(), length_ms: as_ms(length) }
    }

    /// Returns the undo time of a stored change, which has its end and its length.
    #[must_use]
    pub const fn ending_at(until_ms: u64, length_ms: u64) -> Self {
        Self { from_ms: until_ms.saturating_sub(length_ms), length_ms }
    }

    #[must_use]
    pub const fn until_ms(self) -> u64 {
        self.from_ms.saturating_add(self.length_ms)
    }

    /// Returns when the change is made, in Unix epoch seconds.
    #[must_use]
    pub const fn from_secs(self) -> u64 {
        self.from_ms / 1_000
    }
}

/// Returns the first whole second, since the Unix epoch, at which an undo time that ends at `until_ms` is over.
#[must_use]
pub const fn undo_over_at_secs(until_ms: u64) -> u64 {
    until_ms.div_ceil(1_000)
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

/// Returns the date and time of day at `epoch_secs` (Unix epoch seconds) in `zone`.
///
/// # Errors
///
/// Returns [`Error::Validation`] when the time is too late for a calendar date.
pub fn local_datetime(epoch_secs: u64, zone: &TimeZone) -> Result<DateTime> {
    i64::try_from(epoch_secs)
        .ok()
        .and_then(|secs| Timestamp::from_second(secs).ok())
        .map(|timestamp| zone.to_datetime(timestamp))
        .ok_or_else(|| Error::Validation(format!("time {epoch_secs} is out of range")))
}

/// Parses an RFC 3339 timestamp with UTC `Z` or numeric offset into Unix epoch seconds. Returns `None` for any other
/// text and for a time before 1970.
#[must_use]
pub fn parse_rfc3339_epoch_secs(iso: &str) -> Option<u64> {
    let timestamp: Timestamp = iso.trim().parse().ok()?;
    u64::try_from(timestamp.as_second()).ok()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use jiff::Timestamp;
    use jiff::civil::date;
    use jiff::tz::{TimeZone, offset};
    use proptest::prelude::*;

    use super::{UndoTime, as_ms, local_datetime, now_ms, parse_rfc3339_epoch_secs, rfc3339_utc, undo_over_at_secs};

    proptest! {
        #[test]
        fn a_formatted_time_parses_back_to_its_seconds(secs in 0_u64..=253_402_300_799) {
            let formatted = rfc3339_utc(secs).expect("in range");

            prop_assert_eq!(parse_rfc3339_epoch_secs(&formatted), Some(secs));
        }
    }

    #[test]
    fn an_undo_time_starts_in_the_second_of_its_change_and_is_over_in_the_second_after_its_end() {
        // Setup
        let undo = UndoTime { from_ms: 900_500, length_ms: 10_000 };

        // Execute
        let times = (undo.from_secs(), undo.until_ms(), undo_over_at_secs(undo.until_ms()));
        let stored = UndoTime::ending_at(undo.until_ms(), undo.length_ms);

        // Assert
        assert_eq!(times, (900, 910_500, 911));
        assert_eq!(undo_over_at_secs(910_000), 910);
        assert_eq!(stored, undo);
    }

    #[test]
    fn a_length_is_counted_in_whole_milliseconds_up_to_the_highest_count() {
        // Setup
        let lengths = [Duration::from_micros(2_999), Duration::from_secs(90), Duration::MAX];

        // Execute
        let counted = lengths.map(as_ms);

        // Assert
        assert_eq!(counted, [2, 90_000, u64::MAX]);
    }

    #[test]
    fn the_time_now_is_the_time_of_the_system_clock() {
        // Setup
        let before = Timestamp::now().as_millisecond();

        // Execute
        let now = i64::try_from(now_ms()).expect("a time that fits");

        // Assert
        assert!((before..=Timestamp::now().as_millisecond()).contains(&now), "{now} is not after {before}");
    }

    #[test]
    fn a_time_with_an_offset_is_read_in_utc_and_text_or_a_time_before_1970_is_none() {
        // Setup
        let times = [
            "2026-12-07T00:00:00Z",
            " 2026-12-07T02:30:00+02:30\n",
            "2026-12-06T19:00:00-05:00",
            "1969-12-31T23:59:59Z",
            "2026-12-07",
            "tomorrow",
            "",
        ];

        // Execute
        let parsed = times.map(parse_rfc3339_epoch_secs);

        // Assert
        let midnight = Some(1_796_601_600);
        assert_eq!(parsed, [midnight, midnight, midnight, None, None, None, None]);
    }

    #[test]
    fn formats_the_epoch_a_leap_day_and_a_time_of_day() {
        let formatted = [0_i64, 1_796_601_600, 1_709_210_096].map(|secs| rfc3339_utc(secs).expect("in range"));

        assert_eq!(formatted, ["1970-01-01T00:00:00Z", "2026-12-07T00:00:00Z", "2024-02-29T12:34:56Z"]);
    }

    #[test]
    fn a_local_time_has_the_date_and_hour_of_its_zone_and_one_too_late_for_a_date_is_refused() {
        // Setup
        let west = TimeZone::fixed(offset(-5));

        // Execute
        let midnight_in_utc = local_datetime(1_796_601_600, &west).expect("in range");
        let refused = local_datetime(u64::MAX, &west);

        // Assert
        assert_eq!(midnight_in_utc, date(2026, 12, 6).at(19, 0, 0, 0));
        assert!(refused.is_err(), "{refused:?}");
    }

    #[test]
    fn a_time_past_year_9999_is_refused() {
        let refused = rfc3339_utc(253_402_300_800_i64);

        assert!(refused.is_err(), "{refused:?}");
    }
}
