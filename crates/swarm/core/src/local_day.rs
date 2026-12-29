//! Calendar-day boundaries in a time zone, honoring daylight saving transitions.

use egregore_contracts::{Error, Result};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

/// Epoch-second bounds `[start, next_start)` for one calendar day in a time zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalDay {
    /// First instant of the local day, inclusive.
    pub start: u64,
    /// First instant of the next local day, exclusive.
    pub next_start: u64,
}

impl LocalDay {
    /// Returns the local calendar day containing `epoch_secs` in `tz`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `epoch_secs` is out of range for `jiff::Timestamp`, the next date overflows, or
    /// either day boundary falls before the Unix epoch.
    pub fn containing(epoch_secs: u64, tz: &TimeZone) -> Result<Self> {
        let secs = i64::try_from(epoch_secs)
            .map_err(|err| Error::Validation(format!("timestamp `{epoch_secs}` exceeds i64::MAX: {err}")))?;
        let ts = Timestamp::from_second(secs)
            .map_err(|err| Error::Validation(format!("invalid timestamp `{epoch_secs}`: {err}")))?;
        let date = tz.to_datetime(ts).date();
        let next_date =
            date.tomorrow().map_err(|err| Error::Validation(format!("date after `{date}` is out of range: {err}")))?;
        Ok(Self { start: day_start_epoch(date, tz)?, next_start: day_start_epoch(next_date, tz)? })
    }
}

fn day_start_epoch(date: Date, tz: &TimeZone) -> Result<u64> {
    let start = tz
        .to_ambiguous_timestamp(date.at(0, 0, 0, 0))
        .compatible()
        .map_err(|err| Error::Validation(format!("could not resolve start of `{date}`: {err}")))?;
    u64::try_from(start.as_second())
        .map_err(|err| Error::Validation(format!("start of `{date}` precedes the Unix epoch: {err}")))
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use jiff::tz::TimeZone;
    use proptest::prelude::*;

    use super::LocalDay;

    #[test]
    fn spring_forward_and_fall_back_days_use_wall_clock_midnights_not_86400_seconds() {
        // Setup
        let ny = TimeZone::get("America/New_York").expect("America/New_York");
        // 2026-03-08T12:00:00Z is inside a 23-hour DST spring-forward day in New York.
        let spring =
            u64::try_from(Timestamp::from_second(1_772_971_200).expect("spring ts").as_second()).expect("positive");
        // 2026-11-01T12:00:00Z is inside a 25-hour DST fall-back day in New York.
        let fall =
            u64::try_from(Timestamp::from_second(1_793_534_400).expect("fall ts").as_second()).expect("positive");

        // Execute
        let spring_day = LocalDay::containing(spring, &ny).expect("spring day");
        let fall_day = LocalDay::containing(fall, &ny).expect("fall day");

        // Assert
        assert_eq!(spring_day.next_start - spring_day.start, 23 * 3_600);
        assert_eq!(fall_day.next_start - fall_day.start, 25 * 3_600);
    }

    proptest! {
        #[test]
        fn local_day_bounds_contain_instant_and_land_on_first_instant_of_each_day(
            instant in 86_400_u64..4_102_444_800_u64,
            zone_name in prop::sample::select(vec![
                "UTC",
                "America/Regina",
                "America/New_York",
                "America/Sao_Paulo",
                "America/Havana",
                "Europe/London",
                "Asia/Tokyo",
                "Pacific/Auckland",
            ]),
        ) {
            // Setup
            let tz = TimeZone::get(zone_name).expect("known zone");

            // Execute
            let day = LocalDay::containing(instant, &tz).expect("local day");
            let start_ts = Timestamp::from_second(i64::try_from(day.start).expect("i64")).expect("start ts");
            let next_ts = Timestamp::from_second(i64::try_from(day.next_start).expect("i64")).expect("next ts");
            let instant_ts = Timestamp::from_second(i64::try_from(instant).expect("i64")).expect("instant ts");
            let before_start = Timestamp::from_second(start_ts.as_second() - 1).expect("before start");
            let before_next = Timestamp::from_second(next_ts.as_second() - 1).expect("before next");

            // Assert
            prop_assert!(day.start <= instant && instant < day.next_start);
            let instant_date = tz.to_datetime(instant_ts).date();
            prop_assert_eq!(tz.to_datetime(start_ts).date(), instant_date);
            prop_assert_ne!(tz.to_datetime(before_start).date(), instant_date);
            let next_date = tz.to_datetime(next_ts).date();
            prop_assert_eq!(next_date, instant_date.tomorrow().expect("tomorrow"));
            prop_assert_eq!(tz.to_datetime(before_next).date(), instant_date);
        }
    }
}
