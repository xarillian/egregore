//! The daemon's loop around its passes: faults, rests, and pauses.

use std::cell::Cell;
use std::time::Duration;

use egregore_contracts::{Controller, DaemonPollingState, KeepAwake, SleepInhibitor as _, Slept};
use egregore_factory_rules::ports::Stage;
use egregore_factory_workflows::daemon::{ControllerOptions, FactoryController, FixedRoster, PassContext, run_once};
use egregore_factory_workflows::digest::DigestDelivery;

use crate::world::{Factory, Inhibitor, TestResult, question, red};

/// Runs `drive` on the controller of `factory`, whose clock moves a minute with each reading, and returns what it
/// wrote to stderr.
fn driven(factory: &Factory, drive: impl FnOnce(&mut dyn Controller)) -> TestResult<String> {
    let mut now = 1_000;
    let minute_per_reading = || {
        now += 60;
        now
    };
    driven_by(factory, minute_per_reading, drive)
}

/// Runs `drive` on the controller of `factory`, which reads the clock `now_epoch_secs` and has a one-minute interval,
/// and returns what it wrote to stderr.
fn driven_by(
    factory: &Factory,
    now_epoch_secs: impl FnMut() -> u64,
    drive: impl FnOnce(&mut dyn Controller),
) -> TestResult<String> {
    let handles = factory.projects();
    let mut projects = FixedRoster { config: &factory.config, projects: &handles };
    let (deps, context) = (factory.deps(), PassContext::default());
    let mut stderr = Vec::new();
    let options = ControllerOptions {
        interval_override: Some(Duration::from_secs(60)),
        poll_step: Duration::from_secs(5),
        now_epoch_secs,
        connect_digest: || None::<DigestDelivery>,
        stderr: &mut stderr,
    };
    drive(&mut FactoryController::new(&mut projects, &deps, &context, options));
    Ok(String::from_utf8(stderr)?)
}

#[test]
fn a_paused_then_resumed_factory_logs_both_and_runs_one_pass() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let mut inhibitor = Inhibitor::default();

    // Execute
    driven(&factory, |controller| {
        controller.polling_changed(DaemonPollingState::Paused, &mut inhibitor);
        controller.polling_changed(DaemonPollingState::Polling, &mut inhibitor);
        controller.tick(&mut inhibitor);
    })?;

    // Assert
    assert_eq!(factory.log.with("Pass started").len(), 1);
    assert_eq!(factory.herdr.listings(), 1, "only the one active pass polled terminals");
    assert_eq!(factory.log.with("Daemon paused (not polling)").len(), 1);
    assert_eq!(factory.log.with("Daemon polling resumed.").len(), 1);
    Ok(())
}

#[test]
fn a_forge_that_stops_answering_is_one_fault_until_it_answers_again() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let mut inhibitor = Inhibitor::default();

    // Execute
    driven(&factory, |controller| {
        factory.app.forge.fail_with(Some("HTTP 502"));
        controller.tick(&mut inhibitor);
        controller.tick(&mut inhibitor);
        factory.app.forge.fail_with(None);
        controller.tick(&mut inhibitor);
        controller.tick(&mut inhibitor);
    })?;

    // Assert
    assert_eq!(factory.log.with("HTTP 502").len(), 1, "{:?}", factory.log.with(""));
    assert!(factory.log.with("Pass failed").is_empty(), "other projects carry on");
    let cleared: Vec<String> =
        factory.changes()?.into_iter().filter(|change| change.contains("list open pull requests")).collect();
    assert_eq!(cleared.len(), 2, "it failed, then it cleared: {cleared:?}");
    Ok(())
}

#[test]
fn a_rest_with_an_agent_at_work_looks_every_step_until_something_interrupts_it() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    let mut inhibitor = Inhibitor::default();
    let mut naps = Vec::new();

    // Execute
    driven(&factory, |controller| {
        controller.tick(&mut inhibitor);
        controller.rest(&mut inhibitor, &mut |nap| {
            naps.push(nap.as_secs());
            if naps.len() == 3 { Slept::Interrupted } else { Slept::Through }
        });
    })?;

    // Assert
    assert_eq!(naps, [5, 5, 5]);
    assert!(inhibitor.is_active(), "an agent still works");
    Ok(())
}

#[test]
fn keep_awake_off_holds_nothing_while_an_agent_works() -> TestResult {
    // Setup
    let mut factory = Factory::new("", "")?;
    factory.config.keep_awake = KeepAwake::Off;
    factory.app.file(42, "Load the manifest");
    let mut inhibitor = Inhibitor::default();
    let mut naps = 0;

    // Execute
    driven(&factory, |controller| {
        controller.tick(&mut inhibitor);
        controller.rest(&mut inhibitor, &mut |_| {
            naps += 1;
            if naps == 3 { Slept::Interrupted } else { Slept::Through }
        });
    })?;

    // Assert
    assert_eq!(naps, 3, "an agent works, so the rest looks every step");
    assert!(!inhibitor.is_active());
    Ok(())
}

#[test]
fn a_rest_with_nothing_at_work_sleeps_the_whole_interval_at_once() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let mut inhibitor = Inhibitor::default();
    let mut naps = Vec::new();

    // Execute
    driven(&factory, |controller| {
        controller.tick(&mut inhibitor);
        controller.rest(&mut inhibitor, &mut |nap| {
            naps.push(nap.as_secs());
            Slept::Through
        });
    })?;

    // Assert
    assert_eq!(naps, [60]);
    assert!(!inhibitor.is_active(), "nothing works");
    Ok(())
}

#[test]
fn a_failed_pass_holds_the_inhibitor_and_keeps_looking_while_an_agent_works() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    let mut inhibitor = Inhibitor::default();
    let mut naps = Vec::new();

    // Execute
    driven(&factory, |controller| {
        controller.tick(&mut Inhibitor::default());
        factory.runtime.fail_with(Some("runtime down"));
        controller.tick(&mut inhibitor);
        controller.rest(&mut inhibitor, &mut |nap| {
            naps.push(nap.as_secs());
            if naps.len() == 3 { Slept::Interrupted } else { Slept::Through }
        });
    })?;

    // Assert
    assert_eq!(factory.log.with("Pass failed").len(), 1, "{:?}", factory.log.with(""));
    assert!(inhibitor.is_active());
    assert_eq!(naps, [5, 5, 5]);
    Ok(())
}

#[test]
fn a_failed_pass_with_nothing_at_work_sleeps_the_whole_interval_at_once() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.runtime.fail_with(Some("runtime down"));
    let mut inhibitor = Inhibitor::default();
    let mut naps = Vec::new();

    // Execute
    driven(&factory, |controller| {
        controller.tick(&mut inhibitor);
        controller.rest(&mut inhibitor, &mut |nap| {
            naps.push(nap.as_secs());
            Slept::Through
        });
    })?;

    // Assert
    assert_eq!(factory.log.with("Pass failed").len(), 1, "{:?}", factory.log.with(""));
    assert_eq!(naps, [60]);
    Ok(())
}

#[test]
fn a_single_pass_keeps_what_it_did_and_says_when_it_is_over() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    let mut inhibitor = Inhibitor::default();

    // Execute
    let summary = run_once(
        &factory.config,
        &factory.projects(),
        &factory.deps(),
        &mut inhibitor,
        || 1_000,
        || None,
        &PassContext::default(),
    )?;

    // Assert
    assert_eq!(summary.active_runs, 1);
    assert!(inhibitor.is_active());
    assert!(factory.changes()?.iter().any(|change| change.starts_with("#42")), "the issue's claim is recorded");
    Ok(())
}

#[test]
fn a_paused_factory_with_work_ready_writes_to_no_forge_tracker_or_agent() -> TestResult {
    // Setup
    let factory = Factory::new("[aeon]\n", "")?;
    factory.app.file(42, "Load the manifest");
    factory.app.open_pull_request(7, 41);
    factory.app.forge.finish_ci(&red());
    factory.specs.set_open_requests(vec![question("implement-41", 1_000)])?;
    let mut inhibitor = Inhibitor::default();
    let mut while_paused = None;

    // Execute
    driven(&factory, |controller| {
        controller.polling_changed(DaemonPollingState::Paused, &mut inhibitor);
        controller.observe_when_due();
        controller.observe_when_due();
        let asked = (factory.writes(), factory.worktrees.take_journal(), factory.herdr.namings());
        while_paused = Some((asked, factory.log.with(" fault ")));
        controller.polling_changed(DaemonPollingState::Polling, &mut inhibitor);
        controller.tick(&mut inhibitor);
    })?;

    // Assert
    assert_eq!(while_paused, Some(((Vec::new(), Vec::new(), 0), Vec::new())));
    let (writes, journal) = (factory.writes(), factory.worktrees.take_journal());
    assert!(writes.iter().any(|call| call == "claim_issue"), "the issue was ready: {writes:?}");
    assert!(journal.iter().any(|entry| entry == "launch implement"), "{journal:?}");
    assert!(journal.iter().any(|entry| entry == "send t-aeon"), "the aeon had news: {journal:?}");
    Ok(())
}

#[test]
fn a_paused_factory_records_the_agents_and_pull_requests_it_sees() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    factory.app.open_pull_request(7, 42);
    factory.app.file(43, "Draw the graph");
    factory.app.tracker.change(43, |issue| issue.open_blockers = vec!["#41".to_owned()]);

    // Execute
    driven(&factory, |controller| controller.observe_when_due())?;

    // Assert
    let changes = factory.changes()?;
    assert!(changes.contains(&format!("#42/{agent} implement working")), "{changes:?}");
    assert!(changes.contains(&"PR 7 state open".to_owned()), "{changes:?}");
    assert!(factory.waits(&factory.app)?.is_empty(), "only a pass records what waits");
    Ok(())
}

#[test]
fn a_pull_request_that_merges_while_paused_is_recorded_once() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.open_pull_request(7, 42);

    // Execute
    driven(&factory, |controller| {
        controller.observe_when_due();
        factory.app.merge_all(1_100);
        controller.observe_when_due();
        controller.observe_when_due();
    })?;

    // Assert
    let changes = factory.changes()?;
    let merged = changes.iter().filter(|change| *change == "PR 7 state merged").count();
    assert_eq!(merged, 1, "{changes:?}");
    Ok(())
}

#[test]
fn a_pull_request_closed_unmerged_while_paused_returns_its_issue_after_a_resume() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.stage = Stage::InProgress);
    factory.app.open_pull_request(7, 42);
    let mut inhibitor = Inhibitor::default();
    let mut while_paused = None;

    // Execute
    driven(&factory, |controller| {
        controller.observe_when_due();
        factory.app.abandon_all(1_100);
        controller.observe_when_due();
        controller.observe_when_due();
        while_paused = Some(factory.writes());
        controller.tick(&mut inhibitor);
    })?;

    // Assert
    assert_eq!(while_paused, Some(Vec::new()));
    assert_eq!(factory.writes(), ["set_stage"]);
    assert_eq!(factory.log.with("PR 7 closed without merging").len(), 1, "{:?}", factory.log.with(""));
    Ok(())
}

#[test]
fn a_label_changed_while_paused_is_logged_once() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.open_blockers = vec!["#41".to_owned()]);
    let mut inhibitor = Inhibitor::default();

    // Execute
    driven(&factory, |controller| {
        controller.observe_when_due();
        factory.app.tracker.change(42, |issue| issue.labels.push("needs-design".to_owned()));
        controller.observe_when_due();
        controller.observe_when_due();
        controller.tick(&mut inhibitor);
    })?;

    // Assert
    assert_eq!(factory.log.with("needs-design").len(), 1, "{:?}", factory.log.with(""));
    Ok(())
}

#[test]
fn a_label_changed_while_the_forge_fails_is_logged_once() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");

    // Execute
    driven(&factory, |controller| {
        controller.observe_when_due();
        factory.app.forge.fail_with(Some("HTTP 502"));
        factory.app.tracker.change(42, |issue| issue.labels.push("needs-design".to_owned()));
        controller.observe_when_due();
        controller.observe_when_due();
    })?;

    // Assert
    assert_eq!(factory.log.with("needs-design").len(), 1, "{:?}", factory.log.with(""));
    Ok(())
}

#[test]
fn a_forge_that_fails_while_paused_is_one_fault_and_the_next_observation_still_runs() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.open_pull_request(7, 42);

    // Execute
    driven(&factory, |controller| {
        factory.app.forge.fail_with(Some("HTTP 502"));
        controller.observe_when_due();
        controller.observe_when_due();
        factory.app.forge.fail_with(None);
        controller.observe_when_due();
    })?;

    // Assert
    assert_eq!(factory.log.with("HTTP 502").len(), 1, "{:?}", factory.log.with(""));
    let changes = factory.changes()?;
    assert!(changes.contains(&"PR 7 state open".to_owned()), "{changes:?}");
    Ok(())
}

#[test]
fn a_paused_factory_observes_again_only_once_a_whole_interval_has_passed() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let now = Cell::new(1_000);
    let mut early = None;

    // Execute
    driven_by(
        &factory,
        || now.get(),
        |controller| {
            controller.observe_when_due();
            factory.app.open_pull_request(7, 42);
            now.set(1_059);
            controller.observe_when_due();
            early = Some(factory.changes());
            now.set(1_060);
            controller.observe_when_due();
        },
    )?;

    // Assert
    let opened = "PR 7 state open".to_owned();
    let early = early.ok_or("the controller never ran")??;
    assert!(!early.contains(&opened), "{early:?}");
    let changes = factory.changes()?;
    assert!(changes.contains(&opened), "{changes:?}");
    Ok(())
}

#[test]
fn a_pull_request_observed_while_paused_stays_on_its_branch_when_the_forge_fails() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.open_pull_request(7, 42);

    // Execute
    driven(&factory, |controller| {
        controller.observe_when_due();
        factory.app.forge.fail_with(Some("HTTP 502"));
        controller.observe_when_due();
        controller.observe_when_due();
    })?;

    // Assert
    assert_eq!(factory.pull_request_on_branch("egregore/issue-42")?, Some(7));
    Ok(())
}

#[test]
fn an_observation_that_cannot_list_terminals_logs_the_failure_once() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.herdr.fail_with("Herdr is down");

    // Execute
    let stderr = driven(&factory, |controller| controller.observe_when_due())?;

    // Assert
    assert_eq!(factory.log.with("Herdr is down").len(), 1, "{:?}", factory.log.with(""));
    assert!(factory.log.with("observe projects").is_empty(), "{:?}", factory.log.with(""));
    assert_eq!(stderr, "");
    Ok(())
}

#[test]
fn an_observation_the_daemon_log_cannot_record_is_reported_on_stderr() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.open_pull_request(7, 42);
    factory.log.fail_with("the disk is full");

    // Execute
    let stderr = driven(&factory, |controller| controller.observe_when_due())?;

    // Assert
    assert!(stderr.starts_with("Daemon log write failed: "), "{stderr}");
    assert!(stderr.contains("the disk is full"), "{stderr}");
    Ok(())
}
