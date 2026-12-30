//! Reminders, which keep a thread out of the Inbox until a time or a change.

use egregore_contracts::error::{Error, Result};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::persisted::persisted_enum;

const HOUR_SECS: u64 = 3600;
const MORNING_HOUR: i8 = 9;

persisted_enum! {
    /// When the operator wants a thread back.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RemindWhen: "reminder time" {
        InAnHour = "in_an_hour",
        /// 9:00 on the next calendar day.
        TomorrowMorning = "tomorrow_morning",
        /// A reply, a new version of the spec or file the thread asks about, or the thread starting to block work.
        WhenSomethingChanges = "when_something_changes",
    }
}

impl RemindWhen {
    /// Returns when a reminder set at `now` is due, both in seconds since the epoch, or `None` when a change ends it.
    /// `zone` decides which day is tomorrow and when its morning is.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `now` is too late for a calendar date.
    pub fn due_at(self, now: u64, zone: &TimeZone) -> Result<Option<u64>> {
        match self {
            Self::InAnHour => Ok(Some(now.saturating_add(HOUR_SECS))),
            Self::TomorrowMorning => tomorrow_morning(now, zone).map(Some),
            Self::WhenSomethingChanges => Ok(None),
        }
    }
}

fn tomorrow_morning(now: u64, zone: &TimeZone) -> Result<u64> {
    let out_of_range = |err: &dyn std::fmt::Display| Error::Validation(format!("no morning follows {now}: {err}"));
    let now = i64::try_from(now).map_err(|err| out_of_range(&err))?;
    let today = zone.to_datetime(Timestamp::from_second(now).map_err(|err| out_of_range(&err))?).date();
    let morning = today
        .tomorrow()
        .and_then(|tomorrow| zone.to_timestamp(tomorrow.at(MORNING_HOUR, 0, 0, 0)))
        .map_err(|err| out_of_range(&err))?;
    u64::try_from(morning.as_second()).map_err(|err| out_of_range(&err))
}

/// A reminder that stands on a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reminder {
    /// When the thread returns, in seconds since the epoch, or `None` when it returns on a change.
    pub due_at: Option<u64>,
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use jiff::civil::{Date, date, time};
    use jiff::tz::TimeZone;
    use proptest::prelude::*;

    use super::RemindWhen;

    /// Central Time of the United States, where summer time starts on 14 March 2027 and ends on 7 November 2027.
    const CHICAGO: &str = "CST6CDT,M3.2.0,M11.1.0";

    fn zone(posix: &str) -> TimeZone {
        TimeZone::posix(posix).expect("time zone")
    }

    fn epoch_secs(day: Date, hour: i8, minute: i8, zone: &TimeZone) -> u64 {
        let timestamp = zone.to_timestamp(day.at(hour, minute, 0, 0)).expect("timestamp");
        u64::try_from(timestamp.as_second()).expect("after the epoch")
    }

    #[test]
    fn an_hour_is_3600_seconds_and_a_change_has_no_time() {
        // Setup
        let now = 1_000;

        // Execute
        let due = [RemindWhen::InAnHour, RemindWhen::WhenSomethingChanges]
            .map(|when| when.due_at(now, &TimeZone::UTC).expect("due"));

        // Assert
        assert_eq!(due, [Some(4_600), None]);
    }

    #[test]
    fn tomorrow_morning_is_nine_on_the_next_calendar_day_of_the_zone() {
        // Setup
        let zone = zone(CHICAGO);
        let days = [
            ("an afternoon", date(2026, 12, 28), 15, date(2026, 12, 29)),
            ("just after midnight", date(2026, 12, 28), 0, date(2026, 12, 29)),
            ("the last day of a month", date(2027, 4, 30), 15, date(2027, 5, 1)),
            ("the last day of a year", date(2026, 12, 31), 15, date(2027, 1, 1)),
            ("the night summer time starts", date(2027, 3, 13), 22, date(2027, 3, 14)),
            ("the night summer time ends", date(2027, 11, 6), 22, date(2027, 11, 7)),
        ];

        // Execute
        let due = days.map(|(name, day, hour, tomorrow)| {
            let now = epoch_secs(day, hour, 30, &zone);
            (name, RemindWhen::TomorrowMorning.due_at(now, &zone).expect("due"), epoch_secs(tomorrow, 9, 0, &zone))
        });

        // Assert
        for (name, due, expected) in due {
            assert_eq!(due, Some(expected), "{name}");
        }
    }

    #[test]
    fn a_time_past_the_calendar_is_refused() {
        // Setup
        let now = u64::MAX;

        // Execute
        let due = RemindWhen::TomorrowMorning.due_at(now, &TimeZone::UTC);

        // Assert
        assert!(due.is_err());
    }

    proptest! {
        #[test]
        fn tomorrow_morning_is_later_than_now_and_reads_nine_on_the_day_after(
            now in 0_u64..4_000_000_000,
            posix in prop::sample::select(vec![CHICAGO, "UTC0", "<+14>-14", "<-12>12", "<+0545>-5:45", "CET-1CEST,M3.5.0,M10.5.0/3"]),
        ) {
            // Setup
            let zone = zone(posix);
            let read = |at: u64| {
                let at = i64::try_from(at).expect("time");
                zone.to_datetime(Timestamp::from_second(at).expect("timestamp"))
            };

            // Execute
            let due = RemindWhen::TomorrowMorning.due_at(now, &zone).expect("due").expect("a time");

            // Assert
            prop_assert!(due > now);
            prop_assert_eq!(read(due).time(), time(9, 0, 0, 0));
            prop_assert_eq!(read(due).date(), read(now).date().tomorrow().expect("tomorrow"));
        }
    }
}
