#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Generic supervision loop hosting pluggable [`Controller`] implementations (such as `factory`).

use std::time::Duration;

use egregore_contracts::error::Result;
use egregore_contracts::{DaemonPollingState, SleepInhibitor};
use egregore_swarm_core::InMemorySwarmState;

/// Outcome returned by a single [`Controller::tick`] pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickOutcome {
    /// Work is still active, so the sleep inhibitor should stay engaged.
    Active,
    /// Nothing is active right now, so the sleep inhibitor may be released.
    Idle,
}

/// Pluggable controller hosted by [`run_supervision_loop`].
pub trait Controller {
    /// Returns the human-readable controller name.
    fn name(&self) -> &str;

    /// Runs one controller pass at `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns any fatal error that stops the pass.
    fn tick(&mut self, now_epoch_secs: u64) -> Result<TickOutcome>;
}

/// Timing settings for [`run_supervision_loop`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisionConfig {
    pub interval: Duration,
    pub poll_step: Duration,
    pub standby_step: Duration,
}

impl Default for SupervisionConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            standby_step: Duration::from_secs(2),
        }
    }
}

/// Runs a [`Controller`] repeatedly according to `state.polling_state()`, holding `inhibitor` while active.
///
/// # Errors
///
/// Returns an error if reading the polling state fails.
pub fn run_supervision_loop<C, I, N, S, K>(
    controller: &mut C,
    state: &InMemorySwarmState,
    inhibitor: &mut I,
    config: SupervisionConfig,
    now_epoch_secs: N,
    sleep_fn: S,
    keep_running: K,
) -> Result<()>
where
    C: Controller,
    I: SleepInhibitor,
    N: Fn() -> u64,
    S: Fn(Duration),
    K: Fn() -> bool,
{
    let mut waited = config.interval;
    while keep_running() {
        let polling = state.polling_state()?;
        if polling == DaemonPollingState::Paused {
            if inhibitor.is_active() {
                drop(inhibitor.release());
            }
            sleep_fn(config.standby_step);
            continue;
        }
        if waited >= config.interval {
            waited = Duration::ZERO;
            if let Ok(outcome) = controller.tick(now_epoch_secs()) {
                match outcome {
                    TickOutcome::Active => drop(inhibitor.acquire(controller.name())),
                    TickOutcome::Idle if inhibitor.is_active() => drop(inhibitor.release()),
                    TickOutcome::Idle => {}
                }
            }
        }
        let step = config.poll_step.min(config.interval.saturating_sub(waited));
        sleep_fn(step);
        waited = waited.saturating_add(step);
    }
    if inhibitor.is_active() {
        drop(inhibitor.release());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use egregore_contracts::error::Result;
    use egregore_contracts::{DaemonPollingState, SleepInhibitor};
    use egregore_swarm_core::InMemorySwarmState;

    use super::{Controller, SupervisionConfig, TickOutcome, run_supervision_loop};

    struct FakeController {
        ticks: usize,
        outcome: TickOutcome,
    }

    impl Controller for FakeController {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn tick(&mut self, _now: u64) -> Result<TickOutcome> {
            self.ticks += 1;
            Ok(self.outcome)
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
    fn paused_state_skips_ticks_and_releases_inhibitor() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_polling_state(DaemonPollingState::Paused).expect("pause");
        let mut controller = FakeController { ticks: 0, outcome: TickOutcome::Active };
        let mut inhibitor = FakeInhibitor(true);
        let loops = Cell::new(0);

        // Execute
        run_supervision_loop(
            &mut controller,
            &state,
            &mut inhibitor,
            SupervisionConfig::default(),
            || 100,
            |_| {},
            || {
                let n = loops.get();
                loops.set(n + 1);
                n < 2
            },
        )
        .expect("run");

        // Assert
        assert_eq!(controller.ticks, 0);
        assert!(!inhibitor.is_active());
    }

    #[test]
    fn polling_state_ticks_controller_and_engages_inhibitor_until_shutdown() {
        // Setup
        let state = InMemorySwarmState::new();
        let mut controller = FakeController { ticks: 0, outcome: TickOutcome::Active };
        let mut inhibitor = FakeInhibitor(false);
        let loops = Cell::new(0);
        let config = SupervisionConfig {
            interval: Duration::from_secs(10),
            poll_step: Duration::from_secs(5),
            standby_step: Duration::from_secs(1),
        };

        // Execute
        run_supervision_loop(
            &mut controller,
            &state,
            &mut inhibitor,
            config,
            || 100,
            |_| {},
            || {
                let n = loops.get();
                loops.set(n + 1);
                n < 3
            },
        )
        .expect("run");

        // Assert
        assert_eq!(controller.ticks, 2);
        assert!(!inhibitor.is_active(), "inhibitor releases when loop exits");
    }
}
