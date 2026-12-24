//! Fuzzes the search for a usage-limit notice on an agent's screen.

#![no_main]

use egregore_harness_env::usage_limit::usage_limit_on_screen;
use jiff::tz::TimeZone;
use libfuzzer_sys::fuzz_target;

/// 2026-12-10 12:00 UTC.
const RESTED_AT: u64 = 1_796_904_000;

fuzz_target!(|screen: &str| {
    if let Some(limit) = usage_limit_on_screen(screen, RESTED_AT, &TimeZone::UTC) {
        assert!(screen.contains(&limit.notice), "{:?} is not on the screen", limit.notice);
        assert!(limit.resets_at.is_none_or(|reset| reset >= RESTED_AT), "{limit:?} resets before the agent rested");
    }
});
