//! When a pass repairs a pull request whose heads keep failing CI, and what the log says while the repair waits.

use egregore_factory_rules::ports::RunOutcome;
use egregore_factory_workflows::daemon::{PassContext, ReadPolicy};

use crate::world::{Factory, TestResult};

/// The default `[ci] repair_delay_minutes`, in seconds.
const DELAY: u64 = 600;
const FIRST_FAILURE: u64 = 2_000;
const SECOND_FAILURE: u64 = 2_500;

/// Opens a factory where a resting agent's pull request 7 for #42 failed CI at [`FIRST_FAILURE`], and returns the
/// agent's name.
fn failed_once() -> TestResult<(Factory, String)> {
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
    factory.app.open_pull_request(7, 42);
    factory.app.mark_all(&fingerprint.marker());
    factory.herdr.turn(&agent, "idle");
    factory.app.forge.finish_run(RunOutcome::Failed, FIRST_FAILURE);
    Ok((factory, agent))
}

/// Returns how many repairs `agent` heard of in a pass at `now`.
fn repairs_at(factory: &Factory, agent: &str, now: u64) -> TestResult<usize> {
    factory.pass(now)?;
    Ok(factory.herdr.take_sent(agent).iter().filter(|text| text.contains("https://ci.example/runs/7")).count())
}

fn waits_logged(factory: &Factory) -> Vec<String> {
    factory.log.with("CI repair: waits until")
}

#[test]
fn a_second_failing_head_is_repaired_once_the_first_failure_outlived_the_delay() -> TestResult {
    // Setup
    let (factory, agent) = failed_once()?;
    factory.app.forge.push_all("def5678");
    factory.app.forge.finish_run(RunOutcome::Failed, SECOND_FAILURE);

    // Execute
    let before = repairs_at(&factory, &agent, FIRST_FAILURE + DELAY - 1)?;
    let after = repairs_at(&factory, &agent, FIRST_FAILURE + DELAY)?;

    // Assert
    assert_eq!((before, after), (0, 1));
    Ok(())
}

#[test]
fn a_pass_between_two_failing_heads_starts_the_delay_again() -> TestResult {
    // Setup
    let (factory, agent) = failed_once()?;
    factory.app.forge.push_all("def5678");
    factory.app.forge.finish_run(RunOutcome::Passed, FIRST_FAILURE + 200);
    factory.app.forge.push_all("9abcdef");
    factory.app.forge.finish_run(RunOutcome::Failed, SECOND_FAILURE);

    // Execute
    let after_first = repairs_at(&factory, &agent, FIRST_FAILURE + DELAY)?;
    let before_second = repairs_at(&factory, &agent, SECOND_FAILURE + DELAY - 1)?;
    let after_second = repairs_at(&factory, &agent, SECOND_FAILURE + DELAY)?;

    // Assert
    assert_eq!((after_first, before_second, after_second), (0, 0, 1));
    Ok(())
}

#[test]
fn an_unfinished_run_on_the_second_head_holds_the_repair_past_the_delay_until_it_ends() -> TestResult {
    // Setup
    let (factory, agent) = failed_once()?;
    factory.app.forge.push_all("def5678");

    // Execute
    let unfinished = repairs_at(&factory, &agent, FIRST_FAILURE + DELAY + 100)?;
    factory.app.forge.finish_run(RunOutcome::Failed, FIRST_FAILURE + DELAY + 150);
    let ended = repairs_at(&factory, &agent, FIRST_FAILURE + DELAY + 200)?;

    // Assert
    assert_eq!((unfinished, ended), (0, 1));
    assert!(waits_logged(&factory).is_empty(), "the repair waited for the run and never for the delay");
    Ok(())
}

#[test]
fn a_waiting_repair_is_logged_once_per_head() -> TestResult {
    // Setup
    let (factory, _) = failed_once()?;

    // Execute
    factory.pass(FIRST_FAILURE + 60)?;
    factory.pass(FIRST_FAILURE + 120)?;
    let on_first_head = waits_logged(&factory);
    factory.app.forge.push_all("def5678");
    factory.app.forge.finish_run(RunOutcome::Failed, SECOND_FAILURE);
    factory.pass(SECOND_FAILURE + 10)?;
    factory.pass(SECOND_FAILURE + 20)?;

    // Assert
    let line = "PR 7             CI repair: waits until 2600 (CI failing since 2000) [app]";
    assert_eq!(on_first_head, [line]);
    assert_eq!(waits_logged(&factory), [line, line]);
    Ok(())
}

#[test]
fn a_failed_history_read_records_a_fault_and_counts_the_delay_from_the_heads_own_failure() -> TestResult {
    // Setup
    let (factory, agent) = failed_once()?;
    factory.app.forge.push_all("def5678");
    factory.app.forge.finish_run(RunOutcome::Failed, SECOND_FAILURE);
    factory.app.forge.fail_run_listing_with("HTTP 502");
    let best_effort = PassContext { policy: ReadPolicy::BestEffort, ..PassContext::default() };

    // Execute
    factory.pass_with(FIRST_FAILURE + DELAY, &best_effort)?;
    let after_first = factory.herdr.take_sent(&agent);
    factory.pass_with(SECOND_FAILURE + DELAY, &best_effort)?;
    let after_second = factory.herdr.take_sent(&agent);

    // Assert
    assert_eq!((after_first.len(), after_second.len()), (0, 1), "{after_first:?} {after_second:?}");
    let faults = factory.log.with("read CI run history");
    assert!(faults.iter().any(|line| line.contains("HTTP 502")), "{faults:?}");
    Ok(())
}
