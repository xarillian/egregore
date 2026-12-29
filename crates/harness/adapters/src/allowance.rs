//! Decodes how much of its allowance a harness says is used. Each decoder skips a limit that is absent, null, or
//! malformed, so that a harness release that changes one limit leaves the others.

use egregore_contracts::usage::{AllowanceLimit, LimitWindow};
use serde_json::Value;

/// The names Claude Code gives its limits.
const CLAUDE_WINDOWS: [(&str, LimitWindow); 3] =
    [("five_hour", LimitWindow::FiveHour), ("seven_day", LimitWindow::Week), ("spend_limit", LimitWindow::Spend)];

/// Returns the limits in `payload`, the input of Claude Code's status line command. A session has none before its first
/// response, and none at all when it runs on an API key.
#[must_use]
pub fn claude_status_line_limits(payload: &Value) -> Vec<AllowanceLimit> {
    claude_limits(payload.get("rate_limits"), |limit| {
        let used_percent = percent(limit.get("used_percentage")?.as_f64()?)?;
        Some((used_percent, limit.get("resets_at").and_then(Value::as_u64)))
    })
}

/// Returns the limits in the `rate_limit_info` of a `rate_limit_event` that `claude -p` streams. Its `unifiedWindows`
/// is undocumented.
pub(crate) fn claude_stream_limits(rate_limit_info: &Value) -> Vec<AllowanceLimit> {
    claude_limits(rate_limit_info.get("unifiedWindows"), |limit| {
        let used_percent = percent(limit.get("utilization")?.as_f64()? * 100.0)?;
        Some((used_percent, limit.get("resetsAt").and_then(Value::as_u64)))
    })
}

fn claude_limits(windows: Option<&Value>, read: impl Fn(&Value) -> Option<(u32, Option<u64>)>) -> Vec<AllowanceLimit> {
    let limit = |(name, window)| {
        let (used_percent, resets_at) = read(windows?.get(name)?)?;
        Some(AllowanceLimit { window, group: None, used_percent, resets_at })
    };
    CLAUDE_WINDOWS.into_iter().filter_map(limit).collect()
}

/// Returns the limits in `reply`, what `agy usage --json` prints. Each group of models has limits of its own.
#[must_use]
pub fn antigravity_limits(reply: &Value) -> Vec<AllowanceLimit> {
    let groups = reply.pointer("/command/data/groups").and_then(Value::as_array);
    groups.into_iter().flatten().flat_map(antigravity_group_limits).collect()
}

fn antigravity_group_limits(group: &Value) -> impl Iterator<Item = AllowanceLimit> + '_ {
    let name = group.get("name").and_then(Value::as_str);
    let buckets = group.get("buckets").and_then(Value::as_array);
    buckets.into_iter().flatten().filter_map(move |bucket| {
        let window = match bucket.get("window")?.as_str()? {
            "5h" => LimitWindow::FiveHour,
            "weekly" => LimitWindow::Week,
            _ => return None,
        };
        let remaining = bucket.get("remaining_fraction")?.as_f64()?;
        Some(AllowanceLimit {
            window,
            group: name.map(str::to_owned),
            used_percent: percent((1.0 - remaining) * 100.0)?,
            resets_at: bucket.get("reset_time").and_then(Value::as_str).and_then(epoch_secs),
        })
    })
}

fn epoch_secs(rfc3339: &str) -> Option<u64> {
    u64::try_from(rfc3339.parse::<jiff::Timestamp>().ok()?.as_second()).ok()
}

/// Rounds `used` to a whole percentage, or returns `None` when it is negative or not a number.
fn percent(used: f64) -> Option<u32> {
    (used >= 0.0).then(|| format!("{:.0}", used.abs()).parse().ok()).flatten()
}

#[cfg(test)]
mod tests {
    use egregore_contracts::usage::{AllowanceLimit, LimitWindow};
    use proptest::prelude::*;
    use serde_json::{Value, json};

    use super::{antigravity_limits, claude_status_line_limits, claude_stream_limits};

    fn limit(window: LimitWindow, used_percent: u32, resets_at: Option<u64>) -> AllowanceLimit {
        AllowanceLimit { window, group: None, used_percent, resets_at }
    }

    #[test]
    fn the_status_line_gives_each_limit_it_carries() {
        // Setup
        let payload = json!({
            "session_id": "c-1",
            "rate_limits": {
                "five_hour": {"used_percentage": 23.5, "resets_at": 1_798_555_800},
                "seven_day": {"used_percentage": 41, "resets_at": 1_798_563_600},
                "spend_limit": {"used_percentage": 130.2, "resets_at": 1_798_761_600}
            }
        });

        // Execute
        let limits = claude_status_line_limits(&payload);

        // Assert
        let expected = [
            limit(LimitWindow::FiveHour, 24, Some(1_798_555_800)),
            limit(LimitWindow::Week, 41, Some(1_798_563_600)),
            limit(LimitWindow::Spend, 130, Some(1_798_761_600)),
        ];
        assert_eq!(limits, expected);
    }

    #[test]
    fn a_captured_rate_limit_event_gives_the_limits_of_its_unified_windows() {
        // Setup
        let info = json!({
            "status": "allowed", "resetsAt": 1_798_555_800, "rateLimitType": "five_hour", "overageStatus": "rejected",
            "unifiedWindows": {
                "five_hour": {"utilization": 0.28, "resetsAt": 1_798_555_800, "status": "allowed"},
                "seven_day": {"utilization": 0.69, "resetsAt": 1_798_563_600, "status": "allowed"}
            }
        });

        // Execute
        let limits = claude_stream_limits(&info);

        // Assert
        let expected =
            [limit(LimitWindow::FiveHour, 28, Some(1_798_555_800)), limit(LimitWindow::Week, 69, Some(1_798_563_600))];
        assert_eq!(limits, expected);
    }

    #[test]
    fn captured_agy_usage_gives_the_limits_of_each_group_and_no_reset_time_for_an_untouched_one() {
        // Setup
        let reply = json!({"command": {"name": "usage", "data": {"groups": [
            {"name": "Gemini Models", "buckets": [
                {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.953_576_326_370_239_3,
                 "reset_time": "2026-12-31T03:54:48Z"},
                {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.840_205_013_751_983_6,
                 "reset_time": "2026-12-29T12:43:05Z"}
            ]},
            {"name": "Claude and GPT models", "buckets": [
                {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 1}
            ]}
        ]}}});

        // Execute
        let limits = antigravity_limits(&reply);

        // Assert
        let grouped = |group: &str, limit: AllowanceLimit| AllowanceLimit { group: Some(group.to_owned()), ..limit };
        let expected = [
            grouped("Gemini Models", limit(LimitWindow::Week, 5, Some(1_798_689_288))),
            grouped("Gemini Models", limit(LimitWindow::FiveHour, 16, Some(1_798_548_185))),
            grouped("Claude and GPT models", limit(LimitWindow::Week, 0, None)),
        ];
        assert_eq!(limits, expected);
    }

    #[test]
    fn a_negative_or_unreadable_share_gives_no_limit() {
        // Setup
        let used = [json!(-1), json!("12"), Value::Null, json!(1e300)];

        // Execute
        let read = used.map(|used| {
            claude_status_line_limits(&json!({"rate_limits": {"five_hour": {"used_percentage": used}}})).len()
        });

        // Assert
        assert_eq!(read, [0, 0, 0, 0]);
    }

    /// A field as a harness may send it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Field {
        Present,
        Null,
        Missing,
    }

    impl Field {
        fn put(self, object: &mut Value, name: &str, value: Value) {
            match self {
                Self::Present => object[name] = value,
                Self::Null => object[name] = Value::Null,
                Self::Missing => {}
            }
        }
    }

    fn field() -> impl Strategy<Value = Field> {
        prop::sample::select(vec![Field::Present, Field::Null, Field::Missing])
    }

    /// The states of one limit: the limit itself, its share, and its reset time.
    fn limit_fields() -> impl Strategy<Value = [Field; 3]> {
        [field(), field(), field()]
    }

    /// Returns an object with a limit of each name, built from `fields` in order.
    fn windows(names: &[&str], share: &(&str, Value), reset: &(&str, Value), fields: &[[Field; 3]]) -> Value {
        let mut windows = json!({});
        for (name, [whole, used, resets]) in names.iter().zip(fields) {
            let mut one = json!({});
            used.put(&mut one, share.0, share.1.clone());
            resets.put(&mut one, reset.0, reset.1.clone());
            whole.put(&mut windows, name, one);
        }
        windows
    }

    /// Returns the reset time each readable limit of `fields` has.
    fn readable(fields: &[[Field; 3]], resets_at: u64) -> Vec<Option<u64>> {
        fields
            .iter()
            .filter(|[whole, used, _]| (*whole, *used) == (Field::Present, Field::Present))
            .map(|[_, _, resets]| (*resets == Field::Present).then_some(resets_at))
            .collect()
    }

    fn reset_times(limits: &[AllowanceLimit]) -> Vec<Option<u64>> {
        limits.iter().map(|limit| limit.resets_at).collect()
    }

    proptest! {
        #[test]
        fn claude_decoders_read_every_limit_that_has_a_share(
            status_line in [limit_fields(), limit_fields(), limit_fields()],
            stream in [limit_fields(), limit_fields()],
        ) {
            // Setup
            let shown = windows(
                &["five_hour", "seven_day", "spend_limit"],
                &("used_percentage", json!(12.5)),
                &("resets_at", json!(90)),
                &status_line,
            );
            let streamed =
                windows(&["five_hour", "seven_day"], &("utilization", json!(0.5)), &("resetsAt", json!(90)), &stream);

            // Execute
            let shown = claude_status_line_limits(&json!({"rate_limits": shown}));
            let streamed = claude_stream_limits(&json!({"unifiedWindows": streamed}));

            // Assert
            prop_assert_eq!(reset_times(&shown), readable(&status_line, 90));
            prop_assert_eq!(reset_times(&streamed), readable(&stream, 90));
        }

        #[test]
        fn the_agy_decoder_reads_every_bucket_that_has_a_window_and_a_share(
            buckets in prop::collection::vec(limit_fields(), 0..4),
        ) {
            // Setup
            let written: Vec<Value> = buckets
                .iter()
                .map(|[window, remaining, reset]| {
                    let mut bucket = json!({});
                    window.put(&mut bucket, "window", json!("weekly"));
                    remaining.put(&mut bucket, "remaining_fraction", json!(0.25));
                    reset.put(&mut bucket, "reset_time", json!("1970-01-01T00:01:30Z"));
                    bucket
                })
                .collect();
            let reply = json!({"command": {"data": {"groups": [{"name": "Gemini Models", "buckets": written}]}}});

            // Execute
            let limits = antigravity_limits(&reply);

            // Assert
            prop_assert_eq!(reset_times(&limits), readable(&buckets, 90));
        }
    }
}
