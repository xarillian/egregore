#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Generic supervision loop hosting a [`Controller`] such as the factory, plus `aeon` lifecycle supervision.

pub mod aeon;
pub mod wake_router;

use std::time::Duration;

pub use aeon::{
    AEON_BASE_PROMPT, AeonEvent, AeonLaunchPolicy, AeonLaunched, AeonServices, AeonSite, ensure_aeon_running,
    prompt_aeon_watch, render_aeon_standing_prompt,
};
pub use wake_router::{
    PrepareOutcome, PreparedWake, RouteOutcome, SettleTiming, WakeRouter, WakeTurnDelivery, WakeTurnExecutor,
    grants_from_config, spec_from_config, sync_archon_registry,
};

use egregore_contracts::error::Result;
use egregore_contracts::{Controller, DaemonPollingState, Rested, SleepInhibitor, Slept};
use egregore_swarm_core::InMemorySwarmState;

/// Runs `controller` until `keep_running` returns `false`: a pass, then a rest, for as long as the swarm polls.
///
/// The polling state lives in `state`, which `DaemonControl` updates. While paused or stopped, the loop runs no pass,
/// and every `standby_step` it lets the controller do what is due on standby and checks the state again. A requested
/// observation is due at the next step. A rest that
/// ends with the state changed or a pass requested reports [`Slept::Interrupted`], so a `sleep_fn` that wakes on
/// either, as the daemon's does, brings it to the controller at once. A resume while the swarm already polls interrupts
/// the rest too, so the next pass runs at once.
///
/// A controller whose rest is [`Rested::Held`] rests again without a pass between.
///
/// # Errors
///
/// Returns an error if the polling state cannot be read.
pub fn run_supervision_loop<C, S, K>(
    controller: &mut C,
    state: &InMemorySwarmState,
    inhibitor: &mut dyn SleepInhibitor,
    standby_step: Duration,
    mut sleep_fn: S,
    mut keep_running: K,
) -> Result<()>
where
    C: Controller + ?Sized,
    S: FnMut(Duration),
    K: FnMut() -> bool,
{
    let mut seen = DaemonPollingState::Polling;
    while keep_running() {
        let mark = state.polling_mark()?;
        if mark.state != seen {
            controller.polling_changed(mark.state, inhibitor);
            seen = mark.state;
        }
        if mark.state.stands_by() {
            if state.start_requested_observation()? {
                controller.observe_next();
            }
            controller.stand_by();
            // A resume during the read woke no sleep, so look before sleeping.
            if state.polling_mark()? == mark {
                sleep_fn(standby_step);
            }
            continue;
        }
        state.start_requested_pass()?;
        controller.tick(inhibitor);
        if !keep_running() {
            break;
        }
        let undisturbed = || {
            state.polling_mark().is_ok_and(|now| now == mark)
                && state.pass_requested().is_ok_and(|requested| !requested)
        };
        let mut sleep = |duration| {
            // A change during the pass woke no sleep, so look before sleeping as well as after.
            if undisturbed() {
                sleep_fn(duration);
            }
            if undisturbed() { Slept::Through } else { Slept::Interrupted }
        };
        while controller.rest(inhibitor, &mut sleep) == Rested::Held && keep_running() {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use egregore_contracts::error::Result;
    use egregore_contracts::{Controller, DaemonPollingState, KeepAwake, Rested, SleepInhibitor, Slept};
    use egregore_swarm_core::InMemorySwarmState;

    use super::run_supervision_loop;

    /// Records what the loop asked of it, in order.
    #[derive(Default)]
    struct FakeController<'a> {
        calls: Vec<String>,
        /// Uninterrupted rests that hold before one is due.
        held_rests: usize,
        /// The swarm the operator resumes while an observation runs.
        resumed_while_observing: Option<&'a InMemorySwarmState>,
    }

    impl Controller for FakeController<'_> {
        fn tick(&mut self, inhibitor: &mut dyn SleepInhibitor) {
            self.calls.push("tick".to_owned());
            drop(inhibitor.acquire(KeepAwake::Computer, "fake work"));
        }

        fn rest(&mut self, _inhibitor: &mut dyn SleepInhibitor, sleep: &mut dyn FnMut(Duration) -> Slept) -> Rested {
            let slept = sleep(Duration::from_secs(300));
            self.calls.push(format!("rest {slept:?}"));
            if slept == Slept::Interrupted || self.held_rests == 0 {
                return Rested::Due;
            }
            self.held_rests -= 1;
            Rested::Held
        }

        fn polling_changed(&mut self, state: DaemonPollingState, inhibitor: &mut dyn SleepInhibitor) {
            self.calls.push(format!("{state:?}"));
            drop(inhibitor.release());
        }

        fn observe_next(&mut self) {
            self.calls.push("observe next".to_owned());
        }

        fn stand_by(&mut self) {
            self.calls.push("observe".to_owned());
            if let Some(state) = self.resumed_while_observing {
                state.set_polling_state(DaemonPollingState::Polling).expect("resume");
            }
        }
    }

    struct FakeInhibitor(bool);

    impl SleepInhibitor for FakeInhibitor {
        fn acquire(&mut self, _keep_awake: KeepAwake, _reason: &str) -> Result<()> {
            self.0 = true;
            Ok(())
        }
        fn release(&mut self) -> Result<()> {
            self.0 = false;
            Ok(())
        }
        fn is_active(&self) -> bool {
            self.0
        }
    }

    #[test]
    fn a_polling_swarm_alternates_passes_and_rests_until_shutdown() {
        // Setup
        let state = InMemorySwarmState::new();
        let mut controller = FakeController::default();
        let mut inhibitor = FakeInhibitor(false);
        let checks = Cell::new(0);

        // Execute
        run_supervision_loop(
            &mut controller,
            &state,
            &mut inhibitor,
            Duration::from_secs(2),
            |_| {},
            || {
                checks.set(checks.get() + 1);
                checks.get() <= 3
            },
        )
        .expect("run");

        // Assert
        assert_eq!(controller.calls, ["tick", "rest Through", "tick"]);
        assert!(inhibitor.is_active(), "the controller holds the inhibitor while its work runs");
    }

    #[test]
    fn a_paused_swarm_tells_the_controller_once_and_waits_without_passes() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_polling_state(DaemonPollingState::Paused).expect("pause");
        let mut controller = FakeController::default();
        let mut inhibitor = FakeInhibitor(true);
        let mut sleeps = Vec::new();
        let checks = Cell::new(0);

        // Execute
        run_supervision_loop(
            &mut controller,
            &state,
            &mut inhibitor,
            Duration::from_secs(2),
            |d| sleeps.push(d),
            || {
                checks.set(checks.get() + 1);
                checks.get() <= 3
            },
        )
        .expect("run");

        // Assert
        assert_eq!(controller.calls, ["Paused", "observe", "observe", "observe"]);
        assert_eq!(sleeps, [Duration::from_secs(2); 3]);
        assert!(!inhibitor.is_active());
    }

    #[test]
    fn a_requested_observation_is_due_once_at_the_next_standby_step() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_polling_state(DaemonPollingState::Paused).expect("pause");
        state.request_pass().expect("a pass request asks a paused swarm for nothing");
        let mut controller = FakeController::default();
        let checks = Cell::new(0);

        // Execute
        run_supervision_loop(
            &mut controller,
            &state,
            &mut FakeInhibitor(false),
            Duration::from_secs(2),
            |_| {
                if checks.get() == 1 {
                    state.request_observation().expect("request")
                }
            },
            || {
                checks.set(checks.get() + 1);
                checks.get() <= 3
            },
        )
        .expect("run");

        // Assert
        assert_eq!(controller.calls, ["Paused", "observe", "observe next", "observe", "observe"]);
    }

    #[test]
    fn resuming_tells_the_controller_and_runs_a_pass_at_once() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_polling_state(DaemonPollingState::Paused).expect("pause");
        let mut controller = FakeController::default();
        let mut inhibitor = FakeInhibitor(false);
        let checks = Cell::new(0);

        // Execute
        run_supervision_loop(
            &mut controller,
            &state,
            &mut inhibitor,
            Duration::from_secs(2),
            |_| drop(state.set_polling_state(DaemonPollingState::Polling)),
            || {
                checks.set(checks.get() + 1);
                checks.get() <= 2
            },
        )
        .expect("run");

        // Assert
        assert_eq!(controller.calls, ["Paused", "observe", "Polling", "tick"]);
    }

    #[test]
    fn a_pause_during_a_rest_ends_the_rest_and_reaches_the_controller_at_once() {
        // Setup
        let state = InMemorySwarmState::new();
        let mut controller = FakeController::default();
        let mut inhibitor = FakeInhibitor(false);
        let mut naps = Vec::new();
        let checks = Cell::new(0);

        // Execute
        run_supervision_loop(
            &mut controller,
            &state,
            &mut inhibitor,
            Duration::from_secs(2),
            |nap| {
                naps.push(nap);
                state.set_polling_state(DaemonPollingState::Paused).expect("pause");
            },
            || {
                checks.set(checks.get() + 1);
                checks.get() <= 3
            },
        )
        .expect("run");

        // Assert
        assert_eq!(controller.calls, ["tick", "rest Interrupted", "Paused", "observe"]);
        assert_eq!(naps.first(), Some(&Duration::from_secs(300)), "the rest is one sleep");
    }

    #[test]
    fn a_requested_pass_ends_the_rest_once() {
        // Setup
        let state = InMemorySwarmState::new();
        let mut controller = FakeController::default();
        let mut inhibitor = FakeInhibitor(false);
        let mut naps = 0;
        let checks = Cell::new(0);

        // Execute
        run_supervision_loop(
            &mut controller,
            &state,
            &mut inhibitor,
            Duration::from_secs(2),
            |_| {
                naps += 1;
                if naps == 1 {
                    state.request_pass().expect("request");
                }
            },
            || {
                checks.set(checks.get() + 1);
                checks.get() <= 4
            },
        )
        .expect("run");

        // Assert
        assert_eq!(controller.calls, ["tick", "rest Interrupted", "tick", "rest Through"]);
    }

    #[test]
    fn a_pause_during_a_pass_ends_the_rest_before_it_sleeps() {
        // Setup
        let state = InMemorySwarmState::new();
        let mut controller = FakeController::default();
        let mut inhibitor = FakeInhibitor(false);
        let mut naps = Vec::new();
        let checks = Cell::new(0);

        // Execute
        run_supervision_loop(
            &mut controller,
            &state,
            &mut inhibitor,
            Duration::from_secs(2),
            |nap| naps.push(nap),
            || {
                checks.set(checks.get() + 1);
                if checks.get() == 2 {
                    state.set_polling_state(DaemonPollingState::Paused).expect("pause");
                }
                checks.get() <= 3
            },
        )
        .expect("run");

        // Assert
        assert_eq!(controller.calls, ["tick", "rest Interrupted", "Paused", "observe"]);
        assert_eq!(naps, [Duration::from_secs(2)], "only the paused loop's standby sleep ran");
    }

    #[test]
    fn a_requested_pass_starts_nothing_while_paused_and_one_pass_after_a_resume() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_polling_state(DaemonPollingState::Paused).expect("pause");
        let mut controller = FakeController::default();
        let mut inhibitor = FakeInhibitor(false);
        let mut naps = 0;
        let checks = Cell::new(0);

        // Execute
        run_supervision_loop(
            &mut controller,
            &state,
            &mut inhibitor,
            Duration::from_secs(2),
            |_| {
                naps += 1;
                match naps {
                    1 => state.request_pass().expect("request"),
                    3 => state.set_polling_state(DaemonPollingState::Polling).expect("resume"),
                    _ => {}
                }
            },
            || {
                checks.set(checks.get() + 1);
                checks.get() <= 6
            },
        )
        .expect("run");

        // Assert
        assert_eq!(
            controller.calls,
            ["Paused", "observe", "observe", "observe", "Polling", "tick", "rest Through", "tick"]
        );
    }

    #[test]
    fn a_resume_during_an_observation_runs_a_pass_without_a_standby_sleep() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_polling_state(DaemonPollingState::Paused).expect("pause");
        let mut controller = FakeController { resumed_while_observing: Some(&state), ..FakeController::default() };
        let mut inhibitor = FakeInhibitor(false);
        let mut naps = Vec::new();
        let checks = Cell::new(0);

        // Execute
        run_supervision_loop(
            &mut controller,
            &state,
            &mut inhibitor,
            Duration::from_secs(2),
            |nap| naps.push(nap),
            || {
                checks.set(checks.get() + 1);
                checks.get() <= 2
            },
        )
        .expect("run");

        // Assert
        assert_eq!(controller.calls, ["Paused", "observe", "Polling", "tick"]);
        assert_eq!(naps, []);
    }

    /// Runs a controller that holds `held_rests` rests, for `checks` looks at whether to keep running. Calls `on_nap`
    /// with the number of each sleep, and returns what the loop asked of the controller.
    fn held_calls(held_rests: usize, checks: usize, on_nap: impl Fn(&InMemorySwarmState, usize)) -> Vec<String> {
        let state = InMemorySwarmState::new();
        let mut controller = FakeController { held_rests, ..FakeController::default() };
        let (mut naps, mut asked) = (0, 0);
        run_supervision_loop(
            &mut controller,
            &state,
            &mut FakeInhibitor(false),
            Duration::from_secs(2),
            |_| {
                naps += 1;
                on_nap(&state, naps);
            },
            || {
                asked += 1;
                asked <= checks
            },
        )
        .expect("run");
        controller.calls
    }

    #[test]
    fn a_held_rest_repeats_without_a_pass_until_one_is_due() {
        // Setup
        let held_rests = 2;

        // Execute
        let calls = held_calls(held_rests, 5, |_, _| {});

        // Assert
        assert_eq!(calls, ["tick", "rest Through", "rest Through", "rest Through", "tick"]);
    }

    #[test]
    fn a_resume_while_polling_interrupts_a_held_rest_and_runs_one_pass() {
        // Setup
        let resume_on_second_nap = |state: &InMemorySwarmState, nap: usize| {
            if nap == 2 {
                state.set_polling_state(DaemonPollingState::Polling).expect("resume");
            }
        };

        // Execute
        let calls = held_calls(9, 5, resume_on_second_nap);

        // Assert
        assert_eq!(calls, ["tick", "rest Through", "rest Interrupted", "tick", "rest Through"]);
    }

    #[test]
    fn a_requested_pass_interrupts_a_held_rest_and_runs_once() {
        // Setup
        let request_on_second_nap = |state: &InMemorySwarmState, nap: usize| {
            if nap == 2 {
                state.request_pass().expect("request");
            }
        };

        // Execute
        let calls = held_calls(9, 5, request_on_second_nap);

        // Assert
        assert_eq!(calls, ["tick", "rest Through", "rest Interrupted", "tick", "rest Through"]);
    }

    #[test]
    fn a_pause_during_a_held_rest_ends_it_and_no_pass_follows() {
        // Setup
        let pause_on_first_nap = |state: &InMemorySwarmState, nap: usize| {
            if nap == 1 {
                state.set_polling_state(DaemonPollingState::Paused).expect("pause");
            }
        };

        // Execute
        let calls = held_calls(1, 8, pause_on_first_nap);

        // Assert
        assert_eq!(calls[..4], ["tick", "rest Interrupted", "Paused", "observe"]);
        assert!(calls[4..].iter().all(|call| call == "observe"), "{calls:?}");
    }

    #[test]
    fn a_held_rest_ends_at_shutdown_without_another_step() {
        // Setup
        let checks_before_shutdown = 2;

        // Execute
        let calls = held_calls(9, checks_before_shutdown, |_, _| {});

        // Assert
        assert_eq!(calls, ["tick", "rest Through"]);
    }
}
