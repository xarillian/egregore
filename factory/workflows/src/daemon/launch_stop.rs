//! When no harness can start an agent, and when the next one can.

use std::collections::BTreeMap;
use std::iter;

use egregore_factory_rules::daemon::{DaemonConfig, HarnessPoolEntry, ScheduleConfig};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::SwarmRuntimeState;

use super::regina_hour;

const HOUR_SECS: u64 = 3_600;

/// Returns when a harness can next start an agent, if every harness with slots at `now` is cooling down. Returns `None`
/// while one of them can start an agent, and when no harness has slots at all.
///
/// A stop recorded in `state` holds until its own end, since its harnesses may close or leave cooldown before then.
/// A cooldown on one model leaves its harness able to start agents.
///
/// # Errors
///
/// Returns an error if `state` cannot be read.
pub fn launch_stop(config: &DaemonConfig, state: &dyn SwarmRuntimeState, now: u64) -> Result<Option<u64>> {
    if let Some(until) = state.launch_stop(now)? {
        return Ok(Some(until));
    }
    let cooling: BTreeMap<String, u64> = state
        .cooldowns(now)?
        .into_iter()
        .filter(|cooldown| cooldown.model.is_none())
        .map(|cooldown| (cooldown.harness, cooldown.until))
        .collect();
    let mut open = config.harnesses.iter().filter(|harness| has_slots(harness, config.schedule, now)).peekable();
    if open.peek().is_none() || open.any(|harness| !cooling.contains_key(&harness.name)) {
        return Ok(None);
    }
    let first_starts = config.harnesses.iter().filter_map(|harness| {
        let cooled = cooling.get(&harness.name).copied().unwrap_or(now);
        first_with_slots(harness, config.schedule, cooled)
    });
    Ok(first_starts.min())
}

fn has_slots(harness: &HarnessPoolEntry, schedule: ScheduleConfig, at: u64) -> bool {
    harness.slot_limit(schedule, regina_hour(at)) > 0
}

/// Returns the first time from `from` on at which `harness` has slots, or `None` when it has none at any hour.
fn first_with_slots(harness: &HarnessPoolEntry, schedule: ScheduleConfig, from: u64) -> Option<u64> {
    // Local hours turn on whole epoch hours, because the zone's offset is a whole number of hours.
    let hours = (1..=24).map(|ahead| (from / HOUR_SECS + ahead) * HOUR_SECS);
    iter::once(from).chain(hours).find(|at| has_slots(harness, schedule, *at))
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::error::Result;
    use egregore_factory_rules::ports::{ActivityMark, Cooldown, HeldMessage, RepoId, SwarmRuntimeState};

    use super::launch_stop;

    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    /// 08:00 on 2026-12-07 in America/Regina, when the daytime window opens.
    const EIGHT: u64 = 1_796_652_000;
    /// When the daytime window closes.
    const TWENTY_TWO: u64 = EIGHT + 14 * HOUR;

    /// Swarm state holding only cooldowns and a recorded stop.
    struct Cooling {
        cooldowns: Vec<Cooldown>,
        stop: Option<u64>,
    }

    impl SwarmRuntimeState for Cooling {
        fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
            Ok(Vec::new())
        }
        fn save_agent_activity(&self, _: &[ActivityMark]) -> Result<()> {
            Ok(())
        }
        fn replace_held_messages(&self, _: &RepoId, _: &[HeldMessage], _: u64) -> Result<()> {
            Ok(())
        }
        fn held_messages(&self, _: &RepoId) -> Result<Vec<(HeldMessage, u64)>> {
            Ok(Vec::new())
        }
        fn is_harness_in_cooldown(&self, _: &str, _: u64) -> Result<bool> {
            Ok(false)
        }
        fn set_harness_cooldown(&self, _: &str, _: u64) -> Result<()> {
            Ok(())
        }
        fn is_model_in_cooldown(&self, _: &str, _: &str, _: u64) -> Result<bool> {
            Ok(false)
        }
        fn set_model_cooldown(&self, _: &str, _: &str, _: u64) -> Result<()> {
            Ok(())
        }
        fn cooldowns(&self, now: u64) -> Result<Vec<Cooldown>> {
            Ok(self.cooldowns.iter().filter(|cooldown| cooldown.until > now).cloned().collect())
        }
        fn set_aeon_limit(&self, _: &str, _: u64) -> Result<()> {
            Ok(())
        }
        fn launch_stop(&self, now: u64) -> Result<Option<u64>> {
            Ok(self.stop.filter(|until| *until > now))
        }
        fn set_launch_stop(&self, _: Option<u64>) -> Result<()> {
            Ok(())
        }
    }

    /// Returns the stop at `now` with `harnesses` as `(name, daytime slots, nighttime slots)`, each harness in
    /// `cooling` cooling down until its time.
    fn stop_at(now: u64, harnesses: &[(&str, usize, usize)], cooling: &[(&str, u64)]) -> Option<u64> {
        let tables: String = harnesses
            .iter()
            .map(|(name, day, night)| format!("[harnesses.{name}]\ndaytime_slots = {day}\nnighttime_slots = {night}\n"))
            .collect();
        let cooldowns = cooling
            .iter()
            .map(|(harness, until)| Cooldown { harness: (*harness).to_owned(), model: None, until: *until })
            .collect();
        let config = DaemonConfig::parse(&tables).expect("config");
        launch_stop(&config, &Cooling { cooldowns, stop: None }, now).expect("stop")
    }

    #[test]
    fn a_stop_ends_when_the_first_cooling_harness_can_start_an_agent() {
        // Setup
        let (soon, later) = (EIGHT + 90 * MINUTE, EIGHT + 5 * HOUR);

        // Execute
        let one = stop_at(EIGHT, &[("claude", 1, 1)], &[("claude", soon)]);
        let two = stop_at(EIGHT, &[("claude", 1, 1), ("pi", 1, 1)], &[("claude", later), ("pi", soon)]);
        let one_free = stop_at(EIGHT, &[("claude", 1, 1), ("pi", 1, 1)], &[("claude", later)]);
        let ended = stop_at(soon, &[("claude", 1, 1)], &[("claude", soon)]);

        // Assert
        assert_eq!((one, two, one_free, ended), (Some(soon), Some(soon), None, None));
    }

    #[test]
    fn a_harness_without_slots_in_this_window_does_not_count_until_its_window_opens() {
        // Setup
        let harnesses = [("claude", 1, 1), ("pi", 0, 1)];
        let (before_night, into_night) = (TWENTY_TWO - 30 * MINUTE, TWENTY_TWO + HOUR);

        // Execute
        let cooled_first = stop_at(EIGHT, &harnesses, &[("claude", before_night)]);
        let opens_first = stop_at(EIGHT, &harnesses, &[("claude", into_night)]);
        let opens_cooling = stop_at(EIGHT, &harnesses, &[("claude", into_night), ("pi", into_night + 1)]);

        // Assert
        assert_eq!(cooled_first, Some(before_night));
        assert_eq!(opens_first, Some(TWENTY_TWO));
        assert_eq!(opens_cooling, Some(into_night));
    }

    #[test]
    fn a_cooldown_that_ends_while_its_harness_has_no_slots_stops_until_its_next_window() {
        // Setup
        let half_past_seven = EIGHT - 30 * MINUTE;
        let half_past_nine = EIGHT + 90 * MINUTE;

        // Execute
        let night_only = stop_at(half_past_seven, &[("claude", 0, 1)], &[("claude", half_past_nine)]);
        let day_only = stop_at(TWENTY_TWO - 1, &[("claude", 1, 0)], &[("claude", TWENTY_TWO)]);

        // Assert
        assert_eq!(night_only, Some(TWENTY_TWO));
        assert_eq!(day_only, Some(EIGHT + 24 * HOUR));
    }

    #[test]
    fn no_stop_starts_without_a_harness_that_has_slots_now() {
        // Setup
        let until = EIGHT + HOUR;

        // Execute
        let unconfigured = stop_at(EIGHT, &[], &[("claude", until)]);
        let closed = stop_at(EIGHT, &[("claude", 0, 1)], &[("claude", until)]);

        // Assert
        assert_eq!((unconfigured, closed), (None, None));
    }

    #[test]
    fn a_model_cooldown_alone_stops_nothing() {
        // Setup
        let config =
            DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n").expect("config");
        let fable = Cooldown { harness: "claude".to_owned(), model: Some("fable".to_owned()), until: EIGHT + HOUR };

        // Execute
        let stop = launch_stop(&config, &Cooling { cooldowns: vec![fable], stop: None }, EIGHT).expect("stop");

        // Assert
        assert_eq!(stop, None);
    }

    #[test]
    fn a_recorded_stop_holds_until_its_time_and_not_after() {
        // Setup
        let config =
            DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n").expect("config");
        let recorded = Cooling { cooldowns: Vec::new(), stop: Some(EIGHT + HOUR) };

        // Execute
        let stops = [EIGHT, EIGHT + HOUR].map(|now| launch_stop(&config, &recorded, now).expect("stop"));

        // Assert
        assert_eq!(stops, [Some(EIGHT + HOUR), None]);
    }
}
