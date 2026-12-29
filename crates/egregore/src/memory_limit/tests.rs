use std::cell::Cell;

use egregore_contracts::SwarmRuntimeState as _;
use egregore_factory_rules::error::Error;
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_runtime::agent_slice::SliceMemory;

use super::MemoryLimitWatcher;
use crate::logged_lines::Lines;

const GIB: u64 = 1 << 30;

/// Returns a reading of a slice with a limit of 10 GiB, where `oom` allocations have failed.
const fn reading(used_gib: u64, oom: u64) -> SliceMemory {
    SliceMemory { unreclaimable: used_gib * GIB, limit: Some(10 * GIB), oom }
}

const FULL: SliceMemory = reading(9, 0);
const LOW: SliceMemory = reading(2, 0);

/// Runs a round for each reading and its time, and returns the state after each, with the lines that were logged.
fn after_each(readings: &[(Option<SliceMemory>, u64)]) -> (Vec<Option<u64>>, Vec<String>) {
    let (state, log) = (InMemorySwarmState::new(), Lines::default());
    let mut watcher = MemoryLimitWatcher::new(&state, &log);
    let states = readings
        .iter()
        .map(|(memory, now)| {
            watcher.round(Ok(*memory), *now);
            state.memory_limit_since().expect("state")
        })
        .collect();
    (states, log.0.into_inner())
}

#[test]
fn agents_that_stay_at_the_limit_are_logged_once_and_keep_the_time_it_began() {
    // Execute
    let (states, lines) = after_each(&[(Some(LOW), 100), (Some(FULL), 105), (Some(FULL), 110), (Some(FULL), 300)]);

    // Assert
    assert_eq!(states, [None, Some(105), Some(105), Some(105)]);
    let reached =
        "memory-limit Agents reached their shared memory limit of 10.0 GiB. No agent starts until memory is free.";
    assert_eq!(lines, [reached]);
}

#[test]
fn the_limit_ends_a_minute_after_the_last_reading_at_it() {
    // Execute
    let (states, lines) = after_each(&[
        (Some(FULL), 100),
        (Some(LOW), 150),
        (Some(FULL), 220),
        (Some(LOW), 279),
        (None, 280),
        (None, 285),
    ]);

    // Assert
    assert_eq!(states, [Some(100), Some(100), Some(100), Some(100), None, None]);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1], "memory-limit Agents are below their shared memory limit again after 3m.");
}

#[test]
fn a_process_stopped_between_two_low_readings_counts_as_the_limit() {
    // Execute
    let (states, lines) = after_each(&[(Some(reading(2, 1)), 100), (Some(reading(2, 2)), 105)]);

    // Assert
    assert_eq!(states, [None, Some(105)]);
    assert_eq!(lines.len(), 1, "{lines:?}");
}

#[test]
fn a_process_stopped_before_the_first_reading_counts_only_if_the_slice_started_under_the_watcher() {
    // Setup
    let stopped = Some(reading(2, 1));

    // Execute
    let (started_since, _) = after_each(&[(None, 100), (stopped, 105)]);
    let (ran_before, _) = after_each(&[(stopped, 100), (stopped, 105)]);

    // Assert
    assert_eq!((started_since, ran_before), (vec![None, Some(105)], vec![None, None]));
}

#[test]
fn readings_that_keep_failing_leave_the_state_as_it_is_and_are_logged_once() {
    // Setup
    let (state, log) = (InMemorySwarmState::new(), Lines::default());
    let mut watcher = MemoryLimitWatcher::new(&state, &log);
    watcher.round(Ok(Some(FULL)), 100);
    let rounds = Cell::new(0);

    // Execute
    watcher.watch(
        || Err(Error::Config("systemctl failed".to_owned())),
        |_| rounds.set(rounds.get() + 1),
        || rounds.get() < 4,
        || 1_000,
    );

    // Assert
    assert_eq!(state.memory_limit_since().expect("state"), Some(100));
    let lines = log.0.borrow();
    let failures = lines.iter().filter(|line| line.contains("systemctl failed")).count();
    assert_eq!((lines.len(), failures), (2, 1), "{lines:?}");
}
