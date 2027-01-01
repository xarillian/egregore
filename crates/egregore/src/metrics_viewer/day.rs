//! Local calendar day formatting with a per-UTC-hour cache for bulk timestamp scans.

use std::cell::RefCell;
use std::collections::HashMap;

use egregore_contracts::time::parse_rfc3339_epoch_secs;
use jiff::Timestamp;
use jiff::tz::TimeZone;

use super::rows::day;

/// Upper bound on cached UTC hours so a long-history log keeps cache memory bounded.
const MAX_CACHED_HOURS: usize = 8_192;

/// Number of seconds from `:00:00` to `:59:59` within one hour.
const SECONDS_IN_HOUR_SPAN: u64 = 3_599;

/// What a cached 13-byte `YYYY-MM-DDTHH` UTC hour prefix resolves to in one time zone.
#[derive(Debug, Clone)]
enum CachedUtcHour {
    /// Every valid `:MM:SS(.frac)?Z` timestamp in this UTC hour maps to this local calendar day.
    SameDay(String),
    /// The hour is invalid, spans a local midnight, or contains an offset transition; parse each timestamp directly.
    Boundary,
}

/// Maps RFC 3339 timestamps to local `YYYY-MM-DD` calendar days in `zone`, caching uniform UTC hours.
///
/// The result matches `day(parse_rfc3339_epoch_secs(time)?, &zone).ok()` for every input and time zone.
#[derive(Debug)]
pub(super) struct LocalDayCache {
    zone: TimeZone,
    hours: RefCell<HashMap<[u8; 13], CachedUtcHour>>,
}

impl LocalDayCache {
    pub(super) fn new(zone: TimeZone) -> Self {
        Self { zone, hours: RefCell::new(HashMap::new()) }
    }

    /// Returns the local calendar day of `time`, or `None` when `time` is not a valid post-1970 RFC 3339 timestamp.
    pub(super) fn day_of(&self, time: &str) -> Option<String> {
        let Some(prefix) = utc_hour_prefix(time) else {
            return exact_day(time, &self.zone);
        };
        if let Some(cached) = self.hours.borrow().get(&prefix) {
            return match cached {
                CachedUtcHour::SameDay(day) => Some(day.clone()),
                CachedUtcHour::Boundary => exact_day(time, &self.zone),
            };
        }
        let classified = classify_utc_hour(prefix, &self.zone);
        let result = match &classified {
            CachedUtcHour::SameDay(day) => Some(day.clone()),
            CachedUtcHour::Boundary => exact_day(time, &self.zone),
        };
        let mut hours = self.hours.borrow_mut();
        if hours.len() < MAX_CACHED_HOURS {
            hours.insert(prefix, classified);
        }
        result
    }
}

fn exact_day(time: &str, zone: &TimeZone) -> Option<String> {
    day(parse_rfc3339_epoch_secs(time)?, zone).ok()
}

/// Returns the `YYYY-MM-DDTHH` prefix when `time` is a strict UTC RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS(.frac)?Z`)
/// with up to 9 fractional digits and a year before 9999.
fn utc_hour_prefix(time: &str) -> Option<[u8; 13]> {
    let bytes = time.as_bytes();
    if bytes.len() < 20 || bytes.len() > 30 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[bytes.len() - 1] != b'Z'
    {
        return None;
    }
    let minute = two_digits(bytes[14], bytes[15])?;
    let second = two_digits(bytes[17], bytes[18])?;
    if minute > 59 || second > 59 {
        return None;
    }
    let frac = &bytes[19..bytes.len() - 1];
    if !frac.is_empty() && (frac.len() < 2 || frac[0] != b'.' || !frac[1..].iter().all(u8::is_ascii_digit)) {
        return None;
    }
    let prefix: [u8; 13] = bytes[..13].try_into().ok()?;
    let digit_positions = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12];
    if !digit_positions.iter().all(|&index| prefix[index].is_ascii_digit()) || &prefix[..4] == b"9999" {
        return None;
    }
    Some(prefix)
}

const fn two_digits(tens: u8, ones: u8) -> Option<u8> {
    if !tens.is_ascii_digit() || !ones.is_ascii_digit() {
        return None;
    }
    Some((tens - b'0') * 10 + (ones - b'0'))
}

/// Checks whether every second of the UTC hour `prefix` maps to one constant-offset local calendar day in `zone`.
fn classify_utc_hour(prefix: [u8; 13], zone: &TimeZone) -> CachedUtcHour {
    let Some(start) = parse_hour_bound(prefix, b":00:00Z") else {
        return CachedUtcHour::Boundary;
    };
    let Some(end) = parse_hour_bound(prefix, b":59:59Z") else {
        return CachedUtcHour::Boundary;
    };
    if end.checked_sub(start) != Some(SECONDS_IN_HOUR_SPAN) {
        return CachedUtcHour::Boundary;
    }
    let Some(start_ts) = i64::try_from(start).ok().and_then(|secs| Timestamp::from_second(secs).ok()) else {
        return CachedUtcHour::Boundary;
    };
    let Some(end_ts) = i64::try_from(end).ok().and_then(|secs| Timestamp::from_second(secs).ok()) else {
        return CachedUtcHour::Boundary;
    };
    if zone.following(start_ts).next().is_some_and(|transition| transition.timestamp() <= end_ts) {
        return CachedUtcHour::Boundary;
    }
    match (day(start, zone).ok(), day(end, zone).ok()) {
        (Some(start_day), Some(end_day)) if start_day == end_day => CachedUtcHour::SameDay(start_day),
        _ => CachedUtcHour::Boundary,
    }
}

fn parse_hour_bound(prefix: [u8; 13], suffix: &[u8; 7]) -> Option<u64> {
    let mut buffer = [0_u8; 20];
    buffer[..13].copy_from_slice(&prefix);
    buffer[13..].copy_from_slice(suffix);
    let text = std::str::from_utf8(&buffer).ok()?;
    parse_rfc3339_epoch_secs(text)
}

#[cfg(test)]
mod tests {
    use jiff::tz::{Offset, TimeZone, offset};
    use proptest::prelude::*;

    use super::{LocalDayCache, exact_day};

    fn test_zones() -> Vec<TimeZone> {
        let half_hour = Offset::from_seconds(5 * 3600 + 30 * 60).expect("+05:30");
        let mut zones = vec![TimeZone::UTC, TimeZone::fixed(offset(-5)), TimeZone::fixed(half_hour)];
        for name in ["America/New_York", "Asia/Kolkata", "Pacific/Chatham", "Australia/Lord_Howe"] {
            if let Ok(zone) = TimeZone::get(name) {
                zones.push(zone);
            }
        }
        zones
    }

    proptest! {
        #[test]
        fn cached_day_matches_direct_parsing_for_valid_utc_timestamps(
            year in 1970_u16..=2035,
            month in 1_u8..=12,
            day_num in 1_u8..=31,
            hour in 0_u8..=23,
            minute in 0_u8..=59,
            second in 0_u8..=59,
            frac in prop::option::of("[0-9]{1,9}"),
        ) {
            // Setup
            let timestamp = match frac {
                Some(frac) => format!("{year:04}-{month:02}-{day_num:02}T{hour:02}:{minute:02}:{second:02}.{frac}Z"),
                None => format!("{year:04}-{month:02}-{day_num:02}T{hour:02}:{minute:02}:{second:02}Z"),
            };

            // Execute & Assert
            for zone in test_zones() {
                let cache = LocalDayCache::new(zone.clone());
                let expected = exact_day(&timestamp, &zone);
                prop_assert_eq!(cache.day_of(&timestamp), expected.clone());
                // Exercise the warm cache path on the same UTC hour.
                prop_assert_eq!(cache.day_of(&timestamp), expected);
            }
        }

        #[test]
        fn cached_day_matches_direct_parsing_for_arbitrary_strings(input in ".*") {
            // Setup
            let zone = TimeZone::fixed(offset(-5));
            let cache = LocalDayCache::new(zone.clone());

            // Execute
            let first = cache.day_of(&input);
            let second = cache.day_of(&input);

            // Assert
            let expected = exact_day(&input, &zone);
            prop_assert_eq!(first, expected.clone());
            prop_assert_eq!(second, expected);
        }
    }

    #[test]
    fn edge_case_timestamps_match_direct_parsing_across_dst_and_half_hour_zones() {
        // Setup
        let inputs = [
            "1969-12-31T23:59:59Z",
            "1970-01-01T00:00:00Z",
            "1970-01-01T00:59:59.999999999Z",
            "2026-02-29T12:00:00Z",
            "2026-03-08T06:59:59Z",
            "2026-03-08T07:00:00Z",
            "2026-03-08T07:30:00Z",
            "2026-11-01T05:30:00Z",
            "2026-11-01T06:30:00Z",
            "2026-12-22T18:29:59Z",
            "2026-12-22T18:30:00Z",
            "2026-12-22T18:59:59Z",
            "2026-12-22T10:00:00+05:30",
            " 2026-12-22T10:00:00Z ",
            "2026-12-22T10:00:00z",
            "2026-12-22T10:00:00.Z",
            "2026-12-22T10:60:00Z",
            "9999-12-31T23:59:59Z",
            "",
        ];

        // Execute & Assert
        for zone in test_zones() {
            let cache = LocalDayCache::new(zone.clone());
            for input in inputs {
                let expected = exact_day(input, &zone);
                assert_eq!(cache.day_of(input), expected, "first call for {input:?} in {zone:?}");
                assert_eq!(cache.day_of(input), expected, "cached call for {input:?} in {zone:?}");
            }
        }
    }
}
