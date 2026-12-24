//! Harness rate and usage limits: in `hc` launch output, and as a notice on the screen of an agent that rests at its
//! harness's usage limit.

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

use egregore_harness_core::UsageLimit;

/// Words that name a rate or usage limit in a harness's output.
const RATE_LIMIT_MARKERS: [&str; 10] = [
    "rate limit",
    "rate_limit",
    "429",
    "quota",
    "usage limit",
    "usage allowance",
    "overloaded",
    "hit your limit",
    "out of extra usage",
    "resource_exhausted",
];

/// Claude Code's input box and status bar take 5 lines, so 12 cover the last few transcript lines and leave out older
/// output, such as a kickoff prompt that quotes a notice.
const NOTICE_TAIL_LINES: usize = 12;

/// Words a harness may put before the marker that opens its notice.
const LEAD_INS: [&str; 6] = ["api error: ", "you've ", "you have ", "claude ai ", "claude ", "individual "];

/// How Claude Code opens the line it prints once a limit has reset: the first when it resumes by itself, the second when
/// it waits for enter.
const RESET_LINES: [&str; 2] = ["usage limit reset", "usage limit has reset"];

/// Words that come right before a reset countdown, such as `resets in 50m29s`.
const COUNTDOWN_CUE: &str = "resets in ";

/// Words that come right before a reset clock time, such as `resets 7pm`. A longer cue precedes any cue it contains.
const CLOCK_CUES: [&str; 4] = ["automatically at ", "resets at ", "reset at ", "resets "];

/// Returns whether launch output or a launch error names a rate or usage limit anywhere in it.
pub fn looks_rate_limited(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    RATE_LIMIT_MARKERS.iter().any(|marker| lower.contains(marker))
}

/// Returns the usage-limit notice at the bottom of a resting agent's `screen`, with its reset time resolved against
/// `rested_at`, when the agent rested (Unix epoch seconds), in `zone` unless the notice names its own.
///
/// Only a notice that opens a line in the screen's last lines counts, so an agent's prose about limits does not pause
/// it. The bottom-most notice or reset line wins, since a resumed harness leaves its old notice on screen.
pub fn usage_limit_on_screen(screen: &str, rested_at: u64, zone: &TimeZone) -> Option<UsageLimit> {
    let notice = last_limit_notice(screen)?.trim();
    let resets_at = reset_time(&notice.to_lowercase(), rested_at, zone);
    Some(UsageLimit { notice: notice.to_owned(), resets_at })
}

fn last_limit_notice(screen: &str) -> Option<&str> {
    let tail = screen.lines().rev().filter(|line| !line.trim().is_empty()).take(NOTICE_TAIL_LINES);
    for line in tail {
        let words = line.trim_start_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        if opens_with_reset_line(&words) {
            return None;
        }
        if opens_with_marker(&words) {
            return Some(line);
        }
    }
    None
}

/// Returns whether a lowercase line says the limit has reset, rather than when it `resets`.
fn opens_with_reset_line(words: &str) -> bool {
    RESET_LINES.iter().filter_map(|line| words.strip_prefix(line)).any(|rest| !rest.starts_with(char::is_alphanumeric))
}

fn opens_with_marker(words: &str) -> bool {
    let after_lead_in = LEAD_INS.iter().filter_map(|lead_in| words.strip_prefix(lead_in));
    std::iter::once(words).chain(after_lead_in).any(|rest| RATE_LIMIT_MARKERS.iter().any(|m| rest.starts_with(m)))
}

/// Resolves the reset time a lowercase notice shows, or returns `None` for a notice with none or with a form this
/// parser does not know, such as a date.
fn reset_time(notice: &str, rested_at: u64, zone: &TimeZone) -> Option<u64> {
    if let Some(countdown) = after(notice, COUNTDOWN_CUE) {
        return rested_at.checked_add(countdown_secs(countdown)?);
    }
    let clock = CLOCK_CUES.iter().find_map(|cue| after(notice, cue))?;
    let (time, rest) = clock_time(clock)?;
    let (named_zone, rest) = zone_name(rest);
    if rest.trim_start().starts_with(char::is_alphanumeric) {
        return None;
    }
    let zone = named_zone.and_then(|name| TimeZone::get(name).ok()).unwrap_or_else(|| zone.clone());
    first_after(rested_at, time, &zone)
}

fn after<'a>(text: &'a str, cue: &str) -> Option<&'a str> {
    text.split_once(cue).map(|(_, rest)| rest)
}

/// Reads a countdown such as `50m29s` or `2h`, up to the space or full stop after it.
fn countdown_secs(text: &str) -> Option<u64> {
    let countdown = text.split([' ', '.']).next()?;
    u64::try_from(countdown.parse::<SignedDuration>().ok()?.as_secs()).ok()
}

/// Reads a clock time, `7pm`, `7 pm`, `7:30pm`, or 24-hour `19:00`, and returns it with the text after it.
fn clock_time(text: &str) -> Option<(Time, &str)> {
    let (hour, rest) = leading_number(text)?;
    let (minute, rest) = match rest.strip_prefix(':') {
        Some(minutes) => leading_number(minutes).map(|(minute, rest)| (Some(minute), rest))?,
        None => (None, rest),
    };
    let meridiem = rest.trim_start_matches(' ');
    let (hour, rest) = if let Some(rest) = meridiem.strip_prefix("am") {
        (twelve_hour(hour)?, rest)
    } else if let Some(rest) = meridiem.strip_prefix("pm") {
        (twelve_hour(hour)? + 12, rest)
    } else if minute.is_some() {
        (hour, rest)
    } else {
        return None;
    };
    let time = Time::new(i8::try_from(hour).ok()?, i8::try_from(minute.unwrap_or(0)).ok()?, 0, 0).ok()?;
    Some((time, rest))
}

/// Maps a 12-hour clock's hour to the hours after midnight or noon, so `12am` is 0:00 and `12pm` is 12:00.
fn twelve_hour(hour: u64) -> Option<u64> {
    (1..=12).contains(&hour).then_some(hour % 12)
}

fn leading_number(text: &str) -> Option<(u64, &str)> {
    let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let number = text.strip_suffix(rest)?;
    Some((number.parse().ok()?, rest))
}

/// Splits an optional ` (Area/City)` off the front of `text`.
fn zone_name(text: &str) -> (Option<&str>, &str) {
    match text.trim_start().strip_prefix('(').and_then(|inner| inner.split_once(')')) {
        Some((name, rest)) => (Some(name), rest),
        None => (None, text),
    }
}

/// Returns the first instant after `rested_at` when `zone`'s clock reads `time`. Anchoring on the rest time keeps a
/// notice still on screen after its reset in the past, rather than moving it to the next day.
fn first_after(rested_at: u64, time: Time, zone: &TimeZone) -> Option<u64> {
    let rested = Timestamp::from_second(i64::try_from(rested_at).ok()?).ok()?;
    let rest_day = zone.to_datetime(rested).date();
    let on = |day: jiff::civil::Date| zone.to_timestamp(day.to_datetime(time)).ok();
    let same_day = on(rest_day)?;
    let reset = if same_day > rested { same_day } else { on(rest_day.tomorrow().ok()?)? };
    u64::try_from(reset.as_second()).ok()
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::{self, TimeZone};

    use egregore_harness_core::UsageLimit;

    use super::{looks_rate_limited, usage_limit_on_screen};

    /// The screen of implementing agent t14j on #171, waiting out Claude's usage limit.
    const PAUSED: &str = "\
∷ Usage limit reached · set to continue automatically at 7pm

✻ Crunched for 35s · done 5:21 PM
───────────── (#171) Turn off the review size hold with max_diff_lines = 0 ─
❯
─────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← 1 agent
  ▰▱▱▱▱▱▱▱▱▱ 8%  $1.04  ◈ 91%  ◆ 99% 72%    ~/dev/egregore/.agents/worktrees/issue-171 · egregore/issue-171 · opus-5-5
";

    /// The prompt box and status bar under Claude Code's transcript.
    const PROMPT: &str = "\
───────────── (#171) Turn off the review size hold with max_diff_lines = 0 ─
❯
─────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← 1 agent
  ▰▱▱▱▱▱▱▱▱▱ 8%  $1.04  ◈ 91%  ◆ 99% 72%    ~/dev/egregore/.agents/worktrees/issue-171 · egregore/issue-171 · opus-5-5
";

    fn regina() -> TimeZone {
        TimeZone::fixed(tz::offset(-6))
    }

    /// Returns 2026-12-08 at `hour`:`minute` at -06:00, in Unix epoch seconds.
    fn on_dec_8(hour: i8, minute: i8) -> u64 {
        let at = date(2026, 12, 8).at(hour, minute, 0, 0).to_zoned_datetime(regina()).expect("zoned");
        u64::try_from(at.timestamp().as_second()).expect("after 1970")
    }

    /// Shows `transcript` above Claude Code's prompt box.
    fn screen(transcript: &str) -> String {
        format!("{transcript}\n\n{PROMPT}")
    }

    fn resets_at(notice: &str) -> Option<u64> {
        usage_limit_on_screen(&screen(notice), on_dec_8(17, 21), &regina()).and_then(|limit| limit.resets_at)
    }

    #[test]
    fn a_paused_claude_screen_shows_its_notice_and_resets_at_the_next_7pm() {
        let limit = usage_limit_on_screen(PAUSED, on_dec_8(17, 21), &regina());

        assert_eq!(
            limit,
            Some(UsageLimit {
                notice: "∷ Usage limit reached · set to continue automatically at 7pm".to_owned(),
                resets_at: Some(on_dec_8(19, 0)),
            })
        );
    }

    #[test]
    fn a_reset_line_below_the_old_notice_means_the_harness_resumed() {
        let resumed = screen(
            "∷ Usage limit reached · set to continue automatically at 7pm\n\n✻ Crunched for 35s · done 5:21 PM\n\n\
             ∷ Usage limit reset · Continuing automatically\n\n⏺ Picking up the review size hold where it stopped.",
        );

        assert_eq!(usage_limit_on_screen(&resumed, on_dec_8(17, 21), &regina()), None);
    }

    #[test]
    fn a_line_saying_the_limit_has_reset_is_no_pause_alone_or_below_the_old_notice() {
        let alone = screen("∷ Usage limit has reset · enter to continue");
        let below_notice = screen(
            "∷ Usage limit reached · set to continue automatically at 7pm\n\n\
             ∷ Usage limit has reset · enter to continue",
        );

        let limits = [alone, below_notice].map(|shown| usage_limit_on_screen(&shown, on_dec_8(17, 21), &regina()));

        assert_eq!(limits, [None, None]);
    }

    #[test]
    fn a_new_notice_below_a_has_reset_line_is_a_pause() {
        let limited_again = screen(
            "∷ Usage limit has reset · enter to continue\n\n\
             ∷ Usage limit reached · set to continue automatically at 7pm",
        );

        let limit = usage_limit_on_screen(&limited_again, on_dec_8(17, 21), &regina());

        assert_eq!(limit.and_then(|limit| limit.resets_at), Some(on_dec_8(19, 0)));
    }

    #[test]
    fn a_notice_that_says_the_limit_resets_is_a_pause_rather_than_a_resume() {
        let limit = usage_limit_on_screen(&screen("⎿ Usage limit resets at 7pm"), on_dec_8(17, 21), &regina());

        assert_eq!(limit.and_then(|limit| limit.resets_at), Some(on_dec_8(19, 0)));
    }

    #[test]
    fn an_agent_writing_about_usage_limits_mid_sentence_is_not_paused() {
        let summary = screen(
            "⏺ Opened PR #218: recognise agents paused at a usage limit.\n  \
             The stall watch now waits out a quota or rate limit until its reset time.",
        );

        assert_eq!(usage_limit_on_screen(&summary, on_dec_8(17, 21), &regina()), None);
    }

    #[test]
    fn a_notice_above_the_last_twelve_lines_is_old_output() {
        let below_notice = |steps: usize| {
            let work = (1..=steps).map(|n| format!("⏺ Step {n} done.")).collect::<Vec<_>>().join("\n");
            screen(&format!("∷ Usage limit reached · set to continue automatically at 7pm\n{work}"))
        };
        let (scrolled, just_inside) = (below_notice(7), below_notice(6));

        assert_eq!(usage_limit_on_screen(&scrolled, on_dec_8(17, 21), &regina()), None);
        assert!(usage_limit_on_screen(&just_inside, on_dec_8(17, 21), &regina()).is_some());
    }

    #[test]
    fn a_limit_hit_after_its_clock_time_resets_the_next_day() {
        let limit = usage_limit_on_screen(PAUSED, on_dec_8(19, 30), &regina());

        assert_eq!(limit.and_then(|limit| limit.resets_at), Some(on_dec_8(19, 0) + 86_400));
    }

    #[test]
    fn clock_times_resolve_to_the_first_instant_after_the_rest() {
        let next_midnight = on_dec_8(0, 0) + 86_400;

        assert_eq!(
            resets_at("∷ Usage limit reached · set to continue automatically at 7:30pm"),
            Some(on_dec_8(19, 30))
        );
        assert_eq!(resets_at("∷ Usage limit reached · set to continue automatically at 7 pm"), Some(on_dec_8(19, 0)));
        assert_eq!(resets_at("⎿ You've hit your limit · resets 12am"), Some(next_midnight));
        assert_eq!(resets_at("⎿ You've hit your limit · resets 12pm"), Some(on_dec_8(12, 0) + 86_400));
        assert_eq!(resets_at("⎿ You've hit your limit · resets at 19:00"), Some(on_dec_8(19, 0)));
        assert_eq!(
            resets_at("⎿ Claude usage limit reached. Your limit will reset at 8:15 am."),
            Some(on_dec_8(8, 15) + 86_400)
        );
    }

    #[test]
    fn a_named_zone_overrides_the_adapter_zone() {
        let screen = screen("⎿ You've hit your limit · resets 7pm (America/Regina)");

        let limit = usage_limit_on_screen(&screen, on_dec_8(17, 21), &TimeZone::UTC);

        assert_eq!(limit.and_then(|limit| limit.resets_at), Some(on_dec_8(19, 0)));
    }

    #[test]
    fn a_notice_without_a_clock_time_it_knows_is_paused_with_no_reset_time() {
        for notice in [
            "⎿ You've hit your limit",
            "⎿ Usage limit reached · resets Dec 15 at 7pm",
            "⎿ Usage limit reached · resets 7pm on Monday",
            "⎿ Usage limit reached · resets 12 Dec",
        ] {
            let limit = usage_limit_on_screen(&screen(notice), on_dec_8(17, 21), &regina());

            assert_eq!(limit.map(|limit| limit.resets_at), Some(None), "{notice}");
        }
    }

    #[test]
    fn an_antigravity_countdown_resets_that_long_after_the_rest() {
        let rested_at = on_dec_8(22, 50);
        let quota = |countdown: &str| {
            let notice = format!(
                "Individual quota reached. Please upgrade your subscription to increase your limits. Resets in {countdown}."
            );
            usage_limit_on_screen(&screen(&notice), rested_at, &regina()).and_then(|limit| limit.resets_at)
        };

        assert_eq!(quota("50m29s"), Some(rested_at + 3029));
        assert_eq!(quota("2h"), Some(rested_at + 7200));
        assert_eq!(quota("45s"), Some(rested_at + 45));
        assert_eq!(quota("a while"), None);
    }

    #[test]
    fn launch_output_naming_a_limit_anywhere_looks_rate_limited() {
        for text in ["429 rate limit exceeded", "hit your limit / usage allowance", "RESOURCE_EXHAUSTED: quota"] {
            assert!(looks_rate_limited(text), "{text}");
        }
        assert!(!looks_rate_limited("terminal t7 did not start"));
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::{TimeZone, usage_limit_on_screen};

    const DAY_SECS: u64 = 86_400;

    fn resets_at(notice: &str, rested_at: u64) -> Option<u64> {
        usage_limit_on_screen(notice, rested_at, &TimeZone::UTC).and_then(|limit| limit.resets_at)
    }

    proptest! {
        #[test]
        fn a_clock_notice_resets_at_that_time_within_a_day_after_the_rest(
            rested_at in 0..4_000_000_000_u64,
            hour in 0..24_u64,
            minute in 0..60_u64,
        ) {
            // Setup
            let notice = format!("You've hit your limit · resets at {hour}:{minute:02}");

            // Execute
            let reset = resets_at(&notice, rested_at).expect("reset time");

            // Assert
            prop_assert!(rested_at < reset && reset <= rested_at + DAY_SECS, "{reset}");
            prop_assert_eq!(reset % DAY_SECS, hour * 3600 + minute * 60);
        }

        #[test]
        fn twelve_hour_and_twenty_four_hour_clocks_agree(rested_at in 0..4_000_000_000_u64, hour in 0..24_u64) {
            // Setup
            let meridiem = if hour < 12 { "am" } else { "pm" };
            let twelve_hour = (hour + 11) % 12 + 1;

            // Execute
            let short = resets_at(&format!("Usage limit reached · resets {twelve_hour}{meridiem}"), rested_at);
            let long = resets_at(&format!("Usage limit reached · resets {hour}:00"), rested_at);

            // Assert
            prop_assert!(short.is_some());
            prop_assert_eq!(short, long);
        }

        #[test]
        fn a_countdown_resets_that_long_after_the_rest(
            rested_at in 0..4_000_000_000_u64,
            hours in 0..200_u64,
            minutes in 0..60_u64,
            seconds in 0..60_u64,
        ) {
            // Setup
            let notice = format!("Individual quota reached. Resets in {hours}h{minutes}m{seconds}s.");

            // Execute
            let reset = resets_at(&notice, rested_at);

            // Assert
            prop_assert_eq!(reset, Some(rested_at + hours * 3600 + minutes * 60 + seconds));
        }
    }
}
