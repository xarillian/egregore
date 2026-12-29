use std::cell::{Cell, RefCell};
use std::fs;
use std::path::Path;
use std::time::Duration;

use egregore_contracts::usage::{AllowanceLimit, LimitWindow};
use egregore_contracts::{LogRecord, StructuredLog};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_swarm_core::InMemorySwarmState;
use egregore_test_support::{temp_socket_dir, write_executable};
use oneironautics::log::open_log;
use oneironautics::usage::RoleOutput;

use super::{UsageWatcher, allowance_within, logged_output};
use crate::live_machine::Live;

const DAY: u64 = 24 * 60 * 60;
/// 2026-12-29T00:00:00Z.
const NOW: u64 = 1_798_502_400;

#[derive(Default)]
struct Lines(RefCell<Vec<String>>);

impl StructuredLog for Lines {
    fn emit(&self, record: &LogRecord) -> egregore_contracts::Result<()> {
        self.0.borrow_mut().push(format!("{} {}", record.verb, record.text));
        Ok(())
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }

    fn path(&self) -> Option<&Path> {
        None
    }
}

fn wrote(harness: &str) -> Vec<RoleOutput> {
    vec![RoleOutput { harness: harness.to_owned(), role: "other".to_owned(), output_tokens: 7 }]
}

fn weekly(used_percent: u32) -> Vec<AllowanceLimit> {
    vec![AllowanceLimit { window: LimitWindow::Week, group: None, used_percent, resets_at: None }]
}

/// What a watch left behind, and the minutes in which it asked for the allowance.
struct Watched {
    output: Vec<RoleOutput>,
    allowance: Vec<AllowanceLimit>,
    lines: Vec<String>,
    asked: Vec<u64>,
}

/// Watches for `rounds` minutes on a machine that configures no harness, with reads that are given the minute.
fn watch(
    rounds: u64,
    read_output: impl Fn(u64) -> Result<Vec<RoleOutput>>,
    read_allowance: impl Fn(u64) -> Result<Vec<AllowanceLimit>>,
) -> Watched {
    let (config, state) = (Live::new(DaemonConfig::parse("").expect("config")), InMemorySwarmState::new());
    let (output, log) = (Live::new(Vec::new()), Lines::default());
    let (minute, asked) = (Cell::new(0), RefCell::new(Vec::new()));
    UsageWatcher { config: &config, state: &state, output: &output, log: &log }.watch(
        |since| {
            assert_eq!(since, NOW + minute.get() * 60 - 7 * DAY);
            read_output(minute.get())
        },
        || {
            asked.borrow_mut().push(minute.get());
            read_allowance(minute.get()).map(Some)
        },
        |slept| minute.set(minute.get() + slept.as_secs() / 60),
        || minute.get() < rounds,
        || NOW + minute.get() * 60,
    );
    Watched {
        output: output.current().to_vec(),
        allowance: state.allowance("antigravity", NOW).expect("allowance"),
        lines: log.0.into_inner(),
        asked: asked.into_inner(),
    }
}

#[test]
fn antigravity_is_asked_every_fifth_minute_and_only_when_it_is_used() {
    // Execute
    let used = watch(11, |_| Ok(wrote("antigravity")), |_| Ok(weekly(40)));
    let unused = watch(11, |_| Ok(wrote("claude")), |_| Ok(weekly(40)));

    // Assert
    assert_eq!(used.asked, [0, 5, 10]);
    assert_eq!(used.allowance, weekly(40));
    assert!(unused.asked.is_empty(), "{:?}", unused.asked);
}

#[test]
fn a_failed_read_keeps_the_last_reading_and_is_logged_once_until_its_error_changes() {
    // Setup
    let fails_after_the_first = |minute: u64| match minute {
        0 => None,
        1..=5 => Some(Error::Config("locked".to_owned())),
        _ => Some(Error::Config("gone".to_owned())),
    };

    // Execute
    let watched = watch(
        11,
        |minute| fails_after_the_first(minute).map_or_else(|| Ok(wrote("antigravity")), Err),
        |minute| fails_after_the_first(minute).map_or_else(|| Ok(weekly(40)), Err),
    );

    // Assert
    assert_eq!((watched.output, watched.allowance), (wrote("antigravity"), weekly(40)));
    let said = |error: &str| watched.lines.iter().filter(|line| line.contains(error)).count();
    assert_eq!((said("locked"), said("gone")), (2, 2), "{:?}", watched.lines);
}

#[test]
fn the_memory_log_counts_requests_since_a_time_and_a_missing_log_counts_none() {
    // Setup
    let dir = temp_socket_dir("usage-log");
    let path = dir.join("memory.db");
    fs::create_dir_all(&dir).expect("scratch");
    let missing = logged_output(&path, NOW - 7 * DAY);
    let log = open_log(&path).expect("log");
    log.execute_batch(
        "INSERT INTO sessions (id, harness, project, cwd, role) VALUES ('s1', 'claude', '/p', '/p', 'spec');
         INSERT INTO requests (session_id, request_key, at, model, input_tokens, cache_read_tokens, cache_write_tokens,
                               output_tokens)
         VALUES ('s1', 'old', '2026-12-21T23:59:59Z', 'm', 0, 0, 0, 1000),
                ('s1', 'new', '2026-12-22T00:00:01.500Z', 'm', 0, 0, 0, 20),
                ('s1', 'newer', '2026-12-28T10:00:00Z', 'm', 0, 0, 0, 3);",
    )
    .expect("requests");

    // Execute
    let output = logged_output(&path, NOW - 7 * DAY);

    // Assert
    assert_eq!(missing.expect("no log"), []);
    let spec = RoleOutput { harness: "claude".to_owned(), role: "spec".to_owned(), output_tokens: 23 };
    assert_eq!(output.expect("output"), [spec]);
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn agy_gives_its_limits_or_says_why_it_gave_none_and_a_stopping_daemon_does_not_wait_for_it() {
    // Setup
    let dir = temp_socket_dir("usage-agy");
    let reply = r#"{"command":{"data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"weekly","remaining_fraction":0.6}]}]}}}"#;
    let agy = |name: &str, body: &str| {
        let path = dir.join(name);
        write_executable(&path, &format!("#!/bin/sh\n{body}\n")).expect("stand-in");
        path.display().to_string()
    };
    let answers = agy("answers", &format!("[ \"$*\" = 'usage --json' ] && echo '{reply}'"));
    let fails = agy("fails", "echo 'not logged in' >&2; exit 3");
    let empty = agy("empty", "echo '{}'");
    let hangs = agy("hangs", "exec sleep 30");
    let (long, short) = (Duration::from_secs(20), Duration::from_millis(100));

    // Execute
    let limits = allowance_within(&answers, long, || true);
    let errors = [(&fails, long), (&empty, long), (&hangs, short)]
        .map(|(agy, within)| allowance_within(agy, within, || true).expect_err("no limits").to_string());
    let stopped = allowance_within(&hangs, long, || false);

    // Assert
    let used: Vec<u32> = limits.expect("ran").expect("limits").iter().map(|limit| limit.used_percent).collect();
    assert_eq!(used, [40]);
    assert!(errors[0].contains("exit status: 3") && errors[0].contains("not logged in"), "{errors:?}");
    assert!(errors[1].contains("printed no limits") && errors[2].contains("gave no answer"), "{errors:?}");
    assert_eq!(stopped.expect("stopped"), None);
    drop(fs::remove_dir_all(&dir));
}
