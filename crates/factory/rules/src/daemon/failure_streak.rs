//! The consecutive failures of a workflow on a pull request, which decide when the delay before a CI repair starts.

use crate::config::CiConfig;
use crate::ports::{CiFailure, FinishedRun, RunOutcome};

/// Returns when the consecutive failures that end in `failure` began (Unix epoch seconds), given the `runs` of its
/// workflow on every head of the pull request.
///
/// Every run that failed after the last run that passed counts. Runs are ordered by creation, because a slow run of an
/// old head can pass after the current head failed. Returns the time of `failure` when no run failed earlier.
#[must_use]
pub fn failing_since(failure: &CiFailure, runs: &[FinishedRun]) -> u64 {
    let created_at =
        |outcome| runs.iter().filter(move |run| run.outcome == outcome).map(|run| run.created_at_epoch_secs);
    let last_pass = created_at(RunOutcome::Passed).max();
    runs.iter()
        .filter(|run| run.outcome == RunOutcome::Failed && Some(run.created_at_epoch_secs) > last_pass)
        .map(|run| run.finished_at_epoch_secs)
        .fold(failure.failed_at_epoch_secs, u64::min)
}

/// Returns when the repair of a check that fails since `failing_since_epoch_secs` starts (Unix epoch seconds).
pub(crate) fn repair_starts_at(ci: &CiConfig, failing_since_epoch_secs: u64) -> u64 {
    failing_since_epoch_secs.saturating_add(ci.repair_delay_minutes.saturating_mul(60))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::failing_since;
    use crate::ports::{CiFailure, FinishedRun, RunOutcome};

    fn failure(failed_at_epoch_secs: u64) -> CiFailure {
        CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: "https://ci.example/1".to_owned(),
            run_id: None,
            failed_at_epoch_secs,
            has_newer_run: false,
        }
    }

    fn run(outcome: RunOutcome, created_at_epoch_secs: u64, finished_at_epoch_secs: u64) -> FinishedRun {
        FinishedRun { outcome, created_at_epoch_secs, finished_at_epoch_secs }
    }

    #[test]
    fn two_failures_in_a_row_count_from_the_first() {
        // Setup
        let runs = [run(RunOutcome::Failed, 500, 600), run(RunOutcome::Failed, 100, 200)];

        // Execute
        let since = failing_since(&failure(600), &runs);

        // Assert
        assert_eq!(since, 200);
    }

    #[test]
    fn a_pass_between_two_failures_makes_the_delay_count_from_the_second() {
        // Setup
        let runs =
            [run(RunOutcome::Failed, 100, 200), run(RunOutcome::Passed, 300, 400), run(RunOutcome::Failed, 500, 600)];

        // Execute
        let since = failing_since(&failure(600), &runs);

        // Assert
        assert_eq!(since, 600);
    }

    #[test]
    fn a_run_of_an_old_head_that_passes_after_a_newer_run_failed_does_not_end_the_streak() {
        // Setup
        let runs =
            [run(RunOutcome::Passed, 100, 900), run(RunOutcome::Failed, 200, 300), run(RunOutcome::Failed, 500, 600)];

        // Execute
        let since = failing_since(&failure(600), &runs);

        // Assert
        assert_eq!(since, 300);
    }

    fn any_run() -> impl Strategy<Value = FinishedRun> {
        let outcome = prop_oneof![Just(RunOutcome::Passed), Just(RunOutcome::Failed)];
        (outcome, 0..1_000_u64, 0..1_000_u64).prop_map(|(outcome, created, took)| run(outcome, created, created + took))
    }

    proptest! {
        #[test]
        fn a_streak_never_starts_after_the_heads_failure_and_does_not_depend_on_run_order(
            (runs, shuffled) in prop::collection::vec(any_run(), 0..8)
                .prop_flat_map(|runs| (Just(runs.clone()), Just(runs).prop_shuffle())),
            failed_at in 0..2_000_u64,
        ) {
            let since = failing_since(&failure(failed_at), &runs);

            prop_assert!(since <= failed_at);
            prop_assert_eq!(since, failing_since(&failure(failed_at), &shuffled));
        }

        #[test]
        fn a_pass_created_after_every_failed_run_leaves_the_heads_own_failure(
            mut runs in prop::collection::vec(any_run(), 0..8),
            failed_at in 0..2_000_u64,
        ) {
            runs.push(run(RunOutcome::Passed, 1_000, 1_100));

            prop_assert_eq!(failing_since(&failure(failed_at), &runs), failed_at);
        }
    }
}
