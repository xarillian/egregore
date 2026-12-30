use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use egregore_contracts::{PressureSpan, SwarmRuntimeState as _};
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_runtime::agent_slice::{Agent, MemoryStall};

use super::MemoryPressureWatcher;
use crate::fake_terminals::FakeTerminals;
use crate::logged_lines::Lines;

const SEC: u64 = 1_000_000;

fn stall(agent: Agent<'_>, total_micros: u64) -> MemoryStall {
    MemoryStall { unit: format!("{}1a.scope", agent.unit_prefix()), total_micros }
}

const fn span(from: u64, until: u64) -> PressureSpan {
    PressureSpan { from, until }
}

/// Runs a round for each time and its scopes, and returns the pressure on each agent after the last one.
fn after(launcher: &FakeTerminals, rounds: &[(u64, Vec<MemoryStall>)]) -> BTreeMap<String, Vec<PressureSpan>> {
    let (state, log) = (InMemorySwarmState::new(), Lines::default());
    let mut watcher = MemoryPressureWatcher::new(launcher, &state, &log);
    for (now, stalls) in rounds {
        watcher.round(stalls.clone(), *now).expect("round");
    }
    state.agent_readings().expect("readings").pressure
}

/// Runs a round for each time and total of the one agent `ldthmrgp`, and returns the pressure on it.
fn spans_after(rounds: &[(u64, u64)]) -> Vec<PressureSpan> {
    let launcher = FakeTerminals::holding(&[("ldthmrgp", "working")]);
    let rounds: Vec<_> =
        rounds.iter().map(|(now, total)| (*now, vec![stall(Agent::Terminal("ldthmrgp"), *total)])).collect();
    after(&launcher, &rounds).remove("ldthmrgp").unwrap_or_default()
}

#[test]
fn a_round_held_back_for_half_its_time_is_a_span_and_one_below_half_is_not() {
    // Execute
    let half = spans_after(&[(100, 7 * SEC), (110, 12 * SEC)]);
    let below = spans_after(&[(100, 7 * SEC), (110, 12 * SEC - 1)]);

    // Assert
    assert_eq!(half, [span(100, 110)]);
    assert_eq!(below, []);
}

#[test]
fn rounds_that_touch_join_and_a_round_without_pressure_starts_a_new_span() {
    // Execute
    let spans = spans_after(&[(100, 0), (105, 5 * SEC), (110, 10 * SEC), (115, 10 * SEC), (120, 15 * SEC)]);

    // Assert
    assert_eq!(spans, [span(100, 110), span(115, 120)]);
}

#[test]
fn the_first_reading_and_a_total_that_went_down_add_nothing() {
    // Execute
    let first = spans_after(&[(100, 900 * SEC)]);
    let restarted = spans_after(&[(100, 900 * SEC), (105, 5 * SEC), (110, 10 * SEC)]);

    // Assert
    assert_eq!(first, []);
    assert_eq!(restarted, [span(105, 110)]);
}

#[test]
fn each_agent_gets_the_spans_of_its_own_scope_until_the_scope_ends_and_an_archon_gets_none() {
    // Setup
    let launcher = FakeTerminals::holding(&[("issue.830", "working"), ("other", "working"), ("smith", "working")]);
    let scopes = |total| {
        vec![
            stall(Agent::Terminal("issue.830"), total),
            stall(Agent::Terminal("other"), 0),
            stall(Agent::Archon("smith"), total),
        ]
    };
    let held_back = [(100, scopes(0)), (105, scopes(5 * SEC))];
    let ended = [held_back.to_vec(), vec![(110, vec![stall(Agent::Terminal("other"), 0)])]].concat();

    // Execute
    let running = after(&launcher, &held_back);
    let gone = after(&launcher, &ended);

    // Assert
    assert_eq!(running, BTreeMap::from([("issue.830".to_owned(), vec![span(100, 105)])]));
    assert_eq!(gone, BTreeMap::new());
}

#[test]
fn the_terminals_are_listed_once_for_a_scope_and_again_only_after_a_list_that_failed() {
    // Setup
    let launcher = FakeTerminals::holding(&[("ldthmrgp", "working")]);
    let (state, log) = (InMemorySwarmState::new(), Lines::default());
    let (rounds, total) = (Cell::new(0_u64), Cell::new(0));
    launcher.down.store(true, Ordering::Relaxed);

    // Execute
    MemoryPressureWatcher::new(&launcher, &state, &log).watch(
        || {
            total.set(total.get() + 5 * SEC);
            Ok(vec![stall(Agent::Terminal("ldthmrgp"), total.get()), stall(Agent::Terminal("closed"), total.get())])
        },
        |_| {
            rounds.set(rounds.get() + 1);
            launcher.down.store(rounds.get() < 4, Ordering::Relaxed);
        },
        || rounds.get() < 8,
        || 100 + 5 * rounds.get(),
    );

    // Assert
    assert_eq!(launcher.listed.load(Ordering::Relaxed), 3);
    let pressure = state.agent_readings().expect("readings").pressure;
    assert_eq!(pressure, BTreeMap::from([("ldthmrgp".to_owned(), vec![span(105, 135)])]));
    let lines = log.0.borrow();
    assert_eq!(lines.len(), 1, "{lines:?}");
}

#[test]
fn a_scope_whose_terminal_was_not_listed_yet_gets_its_whole_pressure_a_minute_later() {
    // Setup
    let (before, listed) = (FakeTerminals::holding(&[]), FakeTerminals::holding(&[("ldthmrgp", "working")]));
    let (state, log) = (InMemorySwarmState::new(), Lines::default());
    let mut watcher = MemoryPressureWatcher::new(&before, &state, &log);
    let pressure_at = |watcher: &mut MemoryPressureWatcher<'_, _, _>, now: u64| {
        watcher.round(vec![stall(Agent::Terminal("ldthmrgp"), now * SEC)], now).expect("round");
        state.agent_readings().expect("readings").pressure.remove("ldthmrgp")
    };
    pressure_at(&mut watcher, 100);
    let missed = pressure_at(&mut watcher, 105);
    watcher.launcher = &listed;

    // Execute
    let within_a_minute = pressure_at(&mut watcher, 164);
    let after_a_minute = pressure_at(&mut watcher, 165);

    // Assert
    assert_eq!((missed, within_a_minute), (None, None));
    assert_eq!(after_a_minute, Some(vec![span(100, 165)]));
    assert_eq!(before.listed.load(Ordering::Relaxed), 1);
}
