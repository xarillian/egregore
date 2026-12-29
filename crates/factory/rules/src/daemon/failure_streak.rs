//! The consecutive failures of a workflow on a pull request, which decide when the delay before a CI repair starts.

use crate::config::CiConfig;
use crate::ports::{CiFailure, FinishedRun, RunOutcome};

/// Returns when the consecutive failures that end in `failure` on `head_sha` began (Unix epoch seconds), given the
/// `runs` of its workflow on every head of the pull request.
///
/// Every run that failed after the last run that passed counts. Runs are ordered by their start, because a slow run of
/// an old head can pass after the current head failed. A pass ends the streak of a failure that started with it.
///
/// Returns the time of `failure` when no run failed earlier, or when no run on `head_sha` failed: GitLab and Forgejo
/// report a cancelled head as a failure, and it extends no streak.
#[must_use]
pub fn failing_since(failure: &CiFailure, head_sha: &str, runs: &[FinishedRun]) -> u64 {
    let failed = || runs.iter().filter(|run| run.outcome == RunOutcome::Failed);
    if !failed().any(|run| run.head_sha == head_sha) {
        return failure.failed_at_epoch_secs;
    }
    let passed = runs.iter().filter(|run| run.outcome == RunOutcome::Passed);
    let last_pass = passed.map(|run| run.started_at_epoch_secs).max();
    failed()
        .filter(|run| Some(run.started_at_epoch_secs) > last_pass)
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

    const HEAD: &str = "head";

    fn failure(failed_at_epoch_secs: u64) -> CiFailure {
        CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: "https://ci.example/1".to_owned(),
            run_id: None,
            failed_at_epoch_secs,
            has_newer_run: false,
        }
    }

    fn run(outcome: RunOutcome, head_sha: &str, (started_at, finished_at): (u64, u64)) -> FinishedRun {
        FinishedRun {
            outcome,
            head_sha: head_sha.to_owned(),
            started_at_epoch_secs: started_at,
            finished_at_epoch_secs: finished_at,
        }
    }

    #[test]
    fn two_failures_in_a_row_count_from_the_first() {
        // Setup
        let runs = [run(RunOutcome::Failed, HEAD, (500, 600)), run(RunOutcome::Failed, "first", (100, 200))];

        // Execute
        let since = failing_since(&failure(600), HEAD, &runs);

        // Assert
        assert_eq!(since, 200);
    }

    #[test]
    fn a_pass_between_two_failures_makes_the_delay_count_from_the_second() {
        // Setup
        let runs = [
            run(RunOutcome::Failed, "first", (100, 200)),
            run(RunOutcome::Passed, "second", (300, 400)),
            run(RunOutcome::Failed, HEAD, (500, 600)),
        ];

        // Execute
        let since = failing_since(&failure(600), HEAD, &runs);

        // Assert
        assert_eq!(since, 600);
    }

    #[test]
    fn a_run_of_an_old_head_that_passes_after_a_newer_run_failed_does_not_end_the_streak() {
        // Setup
        let runs = [
            run(RunOutcome::Passed, "first", (100, 900)),
            run(RunOutcome::Failed, "second", (200, 300)),
            run(RunOutcome::Failed, HEAD, (500, 600)),
        ];

        // Execute
        let since = failing_since(&failure(600), HEAD, &runs);

        // Assert
        assert_eq!(since, 300);
    }

    #[test]
    fn a_pass_wins_over_a_failure_that_started_at_the_same_time_and_ends_the_streak() {
        // Setup
        let runs = [
            run(RunOutcome::Failed, "first", (100, 200)),
            run(RunOutcome::Passed, "first", (100, 300)),
            run(RunOutcome::Failed, HEAD, (500, 600)),
        ];

        // Execute
        let since = failing_since(&failure(600), HEAD, &runs);

        // Assert
        assert_eq!(since, 600);
    }

    #[test]
    fn a_head_whose_own_run_did_not_fail_counts_from_its_own_time() {
        // Setup
        let runs = [run(RunOutcome::Failed, "first", (100, 200))];

        // Execute
        let since = failing_since(&failure(600), HEAD, &runs);

        // Assert
        assert_eq!(since, 600);
    }

    fn any_run() -> impl Strategy<Value = FinishedRun> {
        let outcome = prop_oneof![Just(RunOutcome::Passed), Just(RunOutcome::Failed)];
        let head = prop_oneof![Just("first"), Just(HEAD)];
        (outcome, head, 0..1_000_u64, 0..1_000_u64)
            .prop_map(|(outcome, head, started, took)| run(outcome, head, (started, started + took)))
    }

    proptest! {
        #[test]
        fn a_streak_never_starts_after_the_heads_failure_and_does_not_depend_on_run_order(
            (runs, shuffled) in prop::collection::vec(any_run(), 0..8)
                .prop_flat_map(|runs| (Just(runs.clone()), Just(runs).prop_shuffle())),
            failed_at in 0..2_000_u64,
        ) {
            let since = failing_since(&failure(failed_at), HEAD, &runs);

            prop_assert!(since <= failed_at);
            prop_assert_eq!(since, failing_since(&failure(failed_at), HEAD, &shuffled));
        }

        #[test]
        fn a_pass_started_after_every_failed_run_leaves_the_heads_own_failure(
            mut runs in prop::collection::vec(any_run(), 0..8),
            failed_at in 0..2_000_u64,
        ) {
            runs.push(run(RunOutcome::Passed, "last", (1_000, 1_100)));

            prop_assert_eq!(failing_since(&failure(failed_at), HEAD, &runs), failed_at);
        }
    }
}
