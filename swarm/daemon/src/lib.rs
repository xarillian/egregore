#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Generic supervision loop hosting a [`Controller`] such as the factory.

use std::time::Duration;

use egregore_contracts::error::Result;
use egregore_contracts::{Controller, DaemonPollingState, SleepInhibitor, Slept};
use egregore_swarm_core::InMemorySwarmState;

/// Runs `controller` until `keep_running` returns `false`: a pass, then a rest, for as long as the swarm polls.
///
/// The polling state lives in `state`, which `DaemonControl` updates. While paused, the loop checks it every
/// `standby_step`. A rest that ends with the state changed or a pass requested reports [`Slept::Interrupted`], so a
/// `sleep_fn` that wakes on either, as the daemon's does, brings it to the controller at once.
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
        let polling = state.polling_state()?;
        if polling != seen {
            controller.polling_changed(polling, inhibitor);
            seen = polling;
        }
        if polling == DaemonPollingState::Paused {
            sleep_fn(standby_step);
            continue;
        }
        state.start_requested_pass()?;
        controller.tick(inhibitor);
        if !keep_running() {
            break;
        }
        let undisturbed = || {
            state.polling_state().is_ok_and(|now| now == polling)
                && state.pass_requested().is_ok_and(|requested| !requested)
        };
        controller.rest(inhibitor, &mut |duration| {
            // A change during the pass woke no sleep, so look before sleeping as well as after.
            if undisturbed() {
                sleep_fn(duration);
            }
            if undisturbed() { Slept::Through } else { Slept::Interrupted }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use egregore_contracts::error::Result;
    use egregore_contracts::{Controller, DaemonPollingState, SleepInhibitor, Slept};
    use egregore_swarm_core::InMemorySwarmState;

    use super::run_supervision_loop;

    /// Records what the loop asked of it, in order.
    #[derive(Default)]
    struct FakeController {
        calls: Vec<String>,
    }

    impl Controller for FakeController {
        fn tick(&mut self, inhibitor: &mut dyn SleepInhibitor) {
            self.calls.push("tick".to_owned());
            drop(inhibitor.acquire("fake work"));
        }

        fn rest(&mut self, _inhibitor: &mut dyn SleepInhibitor, sleep: &mut dyn FnMut(Duration) -> Slept) {
            let slept = sleep(Duration::from_secs(300));
            self.calls.push(format!("rest {slept:?}"));
        }

        fn polling_changed(&mut self, state: DaemonPollingState, inhibitor: &mut dyn SleepInhibitor) {
            self.calls.push(format!("{state:?}"));
            drop(inhibitor.release());
        }
    }

    struct FakeInhibitor(bool);

    impl SleepInhibitor for FakeInhibitor {
        fn acquire(&mut self, _reason: &str) -> Result<()> {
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
        assert_eq!(controller.calls, ["Paused"]);
        assert_eq!(sleeps, [Duration::from_secs(2); 3]);
        assert!(!inhibitor.is_active());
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
        assert_eq!(controller.calls, ["Paused", "Polling", "tick"]);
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
        assert_eq!(controller.calls, ["tick", "rest Interrupted", "Paused"]);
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
        assert_eq!(controller.calls, ["tick", "rest Interrupted", "Paused"]);
        assert_eq!(naps, [Duration::from_secs(2)], "only the paused loop's standby sleep ran");
    }
}
