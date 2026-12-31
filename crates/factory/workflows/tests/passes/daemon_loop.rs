//! The daemon's loop around its passes: faults, rests, pauses, and stops.

use std::cell::Cell;
use std::path::PathBuf;
use std::time::Duration;

use egregore_contracts::work::{Step, WorkPullRequest};
use egregore_contracts::{Controller, DaemonPollingState, KeepAwake, SleepInhibitor as _, Slept};
use egregore_factory_rules::daemon::effect::{CONTINUE_MESSAGE, STOP_REQUEST_MESSAGE};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::labels::Priority;
use egregore_factory_rules::ports::{
    AnswerFrom, BlockingRequest, Checkout, HarnessLauncher as _, LedgerStore, OpenRequest, RequestKind, Stage,
};
use egregore_factory_workflows::daemon::{
    ControllerOptions, DaemonDeps, FactoryController, FixedRoster, PassContext, ReadPolicy, run_once, run_pass,
};
use egregore_factory_workflows::stop::{ask_agents_to_stop, resume_agent};

use crate::published::Published;
use crate::world::{ActsOnceDue, Factory, Inhibitor, TestResult, question, red};

/// Runs `drive` on the controller of `factory`, whose clock moves a minute with each reading, and returns what it
/// wrote to stderr.
fn driven(factory: &Factory, drive: impl FnOnce(&mut dyn Controller)) -> TestResult<String> {
    driven_with(factory, &PassContext::default(), drive)
}

/// Runs `drive` as [`driven`] does, with a controller whose passes and observations take `context`.
pub(crate) fn driven_with(
    factory: &Factory,
    context: &PassContext<'_>,
    drive: impl FnOnce(&mut dyn Controller),
) -> TestResult<String> {
    let mut now = 1_000;
    let minute_per_reading = || {
        now += 60;
        now
    };
    driven_by(factory, context, minute_per_reading, drive)
}

/// Runs `drive` on the controller of `factory`, which reads the clock `now_epoch_secs` and has a one-minute interval,
/// and returns what it wrote to stderr.
fn driven_by(
    factory: &Factory,
    context: &PassContext<'_>,
    now_epoch_secs: impl FnMut() -> u64,
    drive: impl FnOnce(&mut dyn Controller),
) -> TestResult<String> {
    let handles = factory.projects();
    let mut projects = FixedRoster { config: &factory.config, projects: &handles };
    let deps = factory.deps();
    let mut stderr = Vec::new();
    let options = ControllerOptions {
        interval_override: Some(Duration::from_secs(60)),
        poll_step: Duration::from_secs(5),
        now_epoch_secs,
        stderr: &mut stderr,
    };
    drive(&mut FactoryController::new(&mut projects, &deps, context, options));
    Ok(String::from_utf8(stderr)?)
}

/// Runs `drive` as [`driven`] does, and returns the first error it meets.
fn stepped(factory: &Factory, drive: impl FnOnce(&mut dyn Controller) -> Result<()>) -> TestResult {
    let mut outcome = Ok(());
    driven(factory, |controller| outcome = drive(controller))?;
    Ok(outcome?)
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
        &PassContext::default(),
    )?;

    // Assert
    assert_eq!(summary.active_runs, 1);
    assert!(inhibitor.is_active());
    assert!(factory.changes()?.iter().any(|change| change.starts_with("#42")), "the issue's claim is recorded");
    Ok(())
}

#[test]
fn a_paused_or_stopped_factory_with_work_ready_does_none_of_it_and_only_a_paused_one_gives_the_aeon_its_mail()
-> TestResult {
    for (standby, mailed) in [(DaemonPollingState::Paused, vec!["send t-aeon"]), (DaemonPollingState::Stopped, vec![])]
    {
        // Setup
        let factory = Factory::new("[aeon]\n", "[review]\nauto_merge = \"squash\"\n")?;
        factory.app.file(42, "Load the manifest");
        factory.app.open_pull_request(7, 41);
        factory.app.forge.finish_ci(&red());
        factory.app.open_pull_request(8, 40);
        factory.app.forge.approve(8);
        factory.specs.set_open_requests(vec![question("implement-41", 1_000)])?;
        factory.ledger.set_daemon_polling_state(standby, 1_000)?;
        let mut inhibitor = Inhibitor::default();
        let mut on_standby = None;

        // Execute
        stepped(&factory, |controller| {
            controller.polling_changed(standby, &mut inhibitor);
            controller.stand_by();
            controller.stand_by();
            on_standby = Some((factory.writes(), factory.worktrees.take_journal(), factory.herdr.namings()));
            assert_eq!(factory.log.with(" fault "), Vec::<String>::new());
            set_polling(&factory, controller, DaemonPollingState::Polling)?;
            controller.tick(&mut inhibitor);
            Ok(())
        })?;

        // Assert
        let (writes_on_standby, journal_on_standby, namings) = on_standby.ok_or("the controller stood by")?;
        assert_eq!((writes_on_standby, namings), (Vec::new(), 0), "{standby:?}");
        assert_eq!(journal_on_standby, mailed, "{standby:?}");
        let (writes, journal) = (factory.writes(), factory.worktrees.take_journal());
        for write in ["claim_issue", "merge_pull_request"] {
            assert!(writes.iter().any(|call| call == write), "{standby:?}, {write} was ready: {writes:?}");
        }
        assert!(journal.iter().any(|entry| entry == "launch implement"), "{standby:?}: {journal:?}");
        let is_mailed_now = journal.iter().any(|entry| entry == "send t-aeon");
        assert_eq!(is_mailed_now, mailed.is_empty(), "{standby:?}, the aeon has news once: {journal:?}");
    }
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
    driven(&factory, |controller| controller.stand_by())?;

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
        controller.stand_by();
        factory.app.merge_all(1_100);
        controller.stand_by();
        controller.stand_by();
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
        controller.stand_by();
        factory.app.abandon_all(1_100);
        controller.stand_by();
        controller.stand_by();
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
fn a_pull_request_closed_unmerged_while_no_daemon_ran_returns_its_issue_once_a_daemon_that_starts_paused_resumes()
-> TestResult {
    // Setup
    let mut factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.stage = Stage::InProgress);
    factory.app.open_pull_request(7, 42);
    factory.pass(900)?;
    factory.app.abandon_all(1_000);
    factory.restart();
    let mut inhibitor = Inhibitor::default();
    let mut while_paused = None;

    // Execute
    driven(&factory, |controller| {
        controller.stand_by();
        controller.stand_by();
        while_paused = Some(factory.writes());
        controller.tick(&mut inhibitor);
    })?;

    // Assert
    assert_eq!(while_paused, Some(Vec::new()));
    assert_eq!(factory.writes(), ["set_stage"]);
    Ok(())
}

#[test]
fn a_pull_request_closed_unmerged_while_no_daemon_ran_returns_its_issue_after_a_first_pass_that_could_not() -> TestResult
{
    // Setup
    let mut factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.stage = Stage::InProgress);
    factory.app.open_pull_request(7, 42);
    factory.pass(900)?;
    factory.app.abandon_all(1_000);
    factory.restart();

    // Execute
    factory.app.tracker.refuse_moves(Some("HTTP 502"));
    factory.pass(1_100)?;
    let after_refusal = factory.writes();
    factory.app.tracker.refuse_moves(None);
    factory.pass(1_200)?;

    // Assert
    assert_eq!(after_refusal, Vec::<String>::new());
    assert_eq!(factory.writes(), ["set_stage"]);
    Ok(())
}

#[test]
fn a_first_pass_that_fails_for_a_project_keeps_its_cursor_at_the_oldest_close_or_else_at_the_time_of_the_read()
-> TestResult {
    // Setup
    let mut with_a_close = Factory::new("", "")?;
    with_a_close.app.file(42, "Load the manifest");
    with_a_close.app.tracker.change(42, |issue| issue.stage = Stage::InProgress);
    with_a_close.app.open_pull_request(7, 42);
    with_a_close.pass(900)?;
    with_a_close.app.abandon_all(1_000);
    with_a_close.restart();
    with_a_close.app.tracker.refuse_moves(Some("HTTP 502"));
    let without_a_close = Factory::new("", "")?;
    without_a_close.app.file(43, "Save the manifest");
    without_a_close.app.tracker.refuse_claims(Some("HTTP 502"));

    // Execute
    with_a_close.pass(1_100)?;
    without_a_close.pass(1_100)?;

    // Assert
    assert_eq!(with_a_close.closed_prs_cursor()?, Some(1_000));
    assert_eq!(without_a_close.closed_prs_cursor()?, Some(1_100));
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
        controller.stand_by();
        factory.app.tracker.change(42, |issue| issue.labels.push("needs-design".to_owned()));
        controller.stand_by();
        controller.stand_by();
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
        controller.stand_by();
        factory.app.forge.fail_with(Some("HTTP 502"));
        factory.app.tracker.change(42, |issue| issue.labels.push("needs-design".to_owned()));
        controller.stand_by();
        controller.stand_by();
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
        controller.stand_by();
        controller.stand_by();
        factory.app.forge.fail_with(None);
        controller.stand_by();
    })?;

    // Assert
    assert_eq!(factory.log.with("HTTP 502").len(), 1, "{:?}", factory.log.with(""));
    let changes = factory.changes()?;
    assert!(changes.contains(&"PR 7 state open".to_owned()), "{changes:?}");
    Ok(())
}

/// Returns the question of `agent`, which the aeon has put before the operator.
fn question_with_operator(agent: &str) -> OpenRequest {
    let mut asked = question(agent, 1_000);
    if let RequestKind::Question(question) = &mut asked.kind {
        question.with = AnswerFrom::Operator;
    }
    asked
}

#[test]
fn a_pass_and_an_observation_while_paused_tell_the_board_which_requests_hold_work() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agents = implementing(&factory, &[42])?;
    factory.herdr.turn(&agents[0], "idle");
    factory.specs.set_open_requests(vec![question_with_operator(&agents[0])])?;
    let before = factory.recorded_blocking().len();

    // Execute
    factory.pass(1_060)?;
    driven(&factory, |controller| controller.stand_by())?;

    // Assert
    let recorded = factory.recorded_blocking().split_off(before);
    let asked = [BlockingRequest::Question("q-1".to_owned())];
    assert_eq!(recorded, [asked.clone(), asked]);
    Ok(())
}

#[test]
fn a_pass_that_could_not_read_a_project_tells_the_board_nothing() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.forge.fail_with(Some("HTTP 502"));

    // Execute
    driven(&factory, |controller| {
        controller.stand_by();
        factory.app.forge.fail_with(None);
        controller.stand_by();
    })?;

    // Assert
    assert_eq!(factory.recorded_blocking(), [Vec::new()]);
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
        &PassContext::default(),
        || now.get(),
        |controller| {
            controller.stand_by();
            factory.app.open_pull_request(7, 42);
            now.set(1_059);
            controller.stand_by();
            early = Some(factory.changes());
            now.set(1_060);
            controller.stand_by();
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
fn a_paused_factory_observes_at_its_next_step_once_it_is_asked_to() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;

    // Execute
    driven_by(
        &factory,
        &PassContext::default(),
        || 1_000,
        |controller| {
            controller.stand_by();
            factory.app.open_pull_request(7, 42);
            controller.observe_next();
            controller.stand_by();
        },
    )?;

    // Assert
    let changes = factory.changes()?;
    assert!(changes.contains(&"PR 7 state open".to_owned()), "{changes:?}");
    Ok(())
}

#[test]
fn a_pull_request_observed_while_paused_stays_on_its_branch_when_the_forge_fails() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.open_pull_request(7, 42);

    // Execute
    driven(&factory, |controller| {
        controller.stand_by();
        factory.app.forge.fail_with(Some("HTTP 502"));
        controller.stand_by();
        controller.stand_by();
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
    let stderr = driven(&factory, |controller| controller.stand_by())?;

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
    let stderr = driven(&factory, |controller| controller.stand_by())?;

    // Assert
    assert!(stderr.starts_with("Daemon log write failed: "), "{stderr}");
    assert!(stderr.contains("the disk is full"), "{stderr}");
    Ok(())
}

/// Launches an agent for each of `issues` and returns their names, then forgets what the launches did.
fn implementing(factory: &Factory, issues: &[u64]) -> TestResult<Vec<String>> {
    let mut agents = Vec::new();
    for issue in issues {
        factory.app.file(*issue, "Load the manifest");
        factory.pass(1_000)?;
        let launched = factory.herdr.list_terminals()?;
        let name = launched.iter().filter_map(|t| t.name.clone()).find(|name| !agents.contains(name));
        agents.push(name.ok_or("no agent launched")?);
    }
    factory.worktrees.take_journal();
    Ok(agents)
}

/// Sets `state` in the ledger and tells the controller, as `daemon pause`, `stop`, and `run` do.
fn set_polling(factory: &Factory, controller: &mut dyn Controller, state: DaemonPollingState) -> Result<()> {
    factory.ledger.set_daemon_polling_state(state, 1_000)?;
    controller.polling_changed(state, &mut Inhibitor::default());
    Ok(())
}

#[test]
fn stop_asks_a_working_agent_once_and_shows_it_stopping_then_stopped_without_closing_it() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agent = implementing(&factory, &[42])?.remove(0);

    // Execute
    stepped(&factory, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        controller.stand_by();
        factory.herdr.turn(&agent, "done");
        controller.stand_by();
        Ok(())
    })?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), [STOP_REQUEST_MESSAGE]);
    assert_eq!(factory.worktrees.take_journal(), [format!("send t-{agent}")]);
    let changes = factory.changes()?;
    for shown in ["stopping", "stopped"] {
        let recorded = |change: &String| change.contains(&agent) && change.ends_with(shown);
        assert!(changes.iter().any(recorded), "{shown}: {changes:?}");
    }
    Ok(())
}

#[test]
fn an_agent_resting_at_stop_gets_no_message_then_or_after_play() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agent = implementing(&factory, &[42])?.remove(0);
    factory.herdr.turn(&agent, "done");

    // Execute
    stepped(&factory, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        set_polling(&factory, controller, DaemonPollingState::Polling)?;
        controller.tick(&mut Inhibitor::default());
        Ok(())
    })?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), Vec::<String>::new());
    Ok(())
}

#[test]
fn play_closes_a_stopped_agent_whose_pull_request_merged_instead_of_telling_it_to_continue() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agent = implementing(&factory, &[42])?.remove(0);
    factory.app.open_pull_request(7, 42);
    factory.worktrees.hold(Checkout {
        path: PathBuf::from("/worktrees/issue-42"),
        branch: "egregore/issue-42".to_owned(),
        head: "abc1234".to_owned(),
        fingerprint: None,
    });

    // Execute
    stepped(&factory, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        factory.herdr.turn(&agent, "done");
        factory.app.merge_all(1_000);
        set_polling(&factory, controller, DaemonPollingState::Polling)?;
        controller.tick(&mut Inhibitor::default());
        Ok(())
    })?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), [STOP_REQUEST_MESSAGE]);
    assert_eq!(factory.herdr.list_terminals()?, Vec::new());
    Ok(())
}

#[test]
fn a_stop_message_an_agent_refuses_is_sent_again_at_the_next_sweep() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agent = implementing(&factory, &[42])?.remove(0);
    factory.herdr.refuse_sends_to(Some(&agent));

    // Execute
    stepped(&factory, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        factory.herdr.refuse_sends_to(None);
        controller.stand_by();
        Ok(())
    })?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), [STOP_REQUEST_MESSAGE]);
    Ok(())
}

#[test]
fn a_sweep_whose_stop_is_undone_midway_takes_back_its_last_ask_and_asks_no_further_agent() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agents = implementing(&factory, &[42, 43])?;
    factory.ledger.set_daemon_polling_state(DaemonPollingState::Stopped, 1_000)?;
    let pause = || factory.ledger.set_daemon_polling_state(DaemonPollingState::Paused, 1_001).expect("pause");
    // A sweep writes its first line once it asked an agent.
    let log = ActsOnceDue { is_due: &|_| true, act: &pause };

    // Execute
    ask_agents_to_stop(&factory.herdr, &factory.ledger, &log, 1_000)?;

    // Assert
    let sent: Vec<String> = agents.iter().flat_map(|agent| factory.herdr.take_sent(agent)).collect();
    assert_eq!(sent, [STOP_REQUEST_MESSAGE, CONTINUE_MESSAGE]);
    assert_eq!(factory.ledger.stop_requests()?, []);
    Ok(())
}

#[test]
fn a_pause_right_after_a_launch_still_claims_the_issue_and_starts_no_further_agent() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.app.file(43, "Draw the graph");
    let pause = || factory.ledger.set_daemon_polling_state(DaemonPollingState::Paused, 1_001).expect("pause");
    let has_launched = |_: &DaemonEvent<'_>| !factory.herdr.launched_issues().is_empty();
    let log = ActsOnceDue { is_due: &has_launched, act: &pause };
    let deps = DaemonDeps { log: &log, ..factory.deps() };

    // Execute
    run_pass(&factory.config, &factory.projects(), &deps, 14, 1_000, &PassContext::default())?;

    // Assert
    assert_eq!(factory.herdr.launched_issues(), [Some("#42".to_owned())]);
    assert_eq!(factory.writes().iter().filter(|call| *call == "claim_issue").count(), 1);
    Ok(())
}

#[test]
fn an_agent_that_gets_busy_after_the_first_sweep_is_asked_at_the_next() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agent = implementing(&factory, &[42])?.remove(0);
    factory.herdr.turn(&agent, "done");

    // Execute
    stepped(&factory, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        factory.herdr.turn(&agent, "working");
        controller.stand_by();
        Ok(())
    })?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), [STOP_REQUEST_MESSAGE]);
    Ok(())
}

#[test]
fn play_tells_a_stopped_agent_to_continue_in_its_terminal_and_a_later_stop_asks_it_again() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agent = implementing(&factory, &[42])?.remove(0);
    let mut after_play = None;

    // Execute
    stepped(&factory, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        factory.herdr.turn(&agent, "done");
        set_polling(&factory, controller, DaemonPollingState::Polling)?;
        controller.tick(&mut Inhibitor::default());
        after_play = Some((factory.herdr.take_sent(&agent), factory.ledger.stop_requests()));
        factory.herdr.turn(&agent, "working");
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        Ok(())
    })?;

    // Assert
    let (sent, requests) = after_play.ok_or("the loop never ran")?;
    assert_eq!(sent, [STOP_REQUEST_MESSAGE, CONTINUE_MESSAGE]);
    assert_eq!(requests?, Vec::new());
    assert_eq!(factory.herdr.take_sent(&agent), [STOP_REQUEST_MESSAGE]);
    let journal = factory.worktrees.take_journal();
    assert!(journal.iter().all(|entry| entry == &format!("send t-{agent}")), "{journal:?}");
    Ok(())
}

#[test]
fn stopped_agents_get_free_slots_before_new_issues_and_the_rest_stay_stopped() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agents = implementing(&factory, &[42, 43])?;

    // Execute
    stepped(&factory, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        agents.iter().for_each(|agent| factory.herdr.turn(agent, "done"));
        factory.herdr.seed_bystander();
        factory.app.file(44, "Draw the graph");
        set_polling(&factory, controller, DaemonPollingState::Polling)?;
        controller.tick(&mut Inhibitor::default());
        Ok(())
    })?;

    // Assert
    let mut told: Vec<Vec<String>> = agents.iter().map(|agent| factory.herdr.take_sent(agent)).collect();
    told.sort_by_key(Vec::len);
    assert_eq!(told, [vec![STOP_REQUEST_MESSAGE], vec![STOP_REQUEST_MESSAGE, CONTINUE_MESSAGE]]);
    assert_eq!(factory.ledger.stop_requests()?.len(), 1);
    let journal = factory.worktrees.take_journal();
    assert!(journal.iter().all(|entry| !entry.starts_with("launch")), "{journal:?}");
    Ok(())
}

#[test]
fn an_agent_resumed_while_stopped_is_left_alone_until_the_next_stop() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agent = implementing(&factory, &[42])?.remove(0);
    let mut while_stopped = None;

    // Execute
    stepped(&factory, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        resume_agent(&factory.herdr, &factory.ledger, &factory.log, &agent, 1_050)?;
        controller.stand_by();
        while_stopped = Some(factory.herdr.take_sent(&agent));
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        Ok(())
    })?;

    // Assert
    assert_eq!(while_stopped, Some(vec![STOP_REQUEST_MESSAGE.to_owned(), CONTINUE_MESSAGE.to_owned()]));
    assert_eq!(factory.herdr.take_sent(&agent), [STOP_REQUEST_MESSAGE]);
    Ok(())
}

#[test]
fn a_stopped_factory_sends_the_aeon_nothing_and_leaves_it_open() -> TestResult {
    // Setup
    let factory = Factory::new("[aeon]\n", "")?;
    factory.specs.set_open_requests(vec![question("implement-41", 1_000)])?;

    // Execute
    stepped(&factory, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        for _ in 0..5 {
            controller.stand_by();
        }
        Ok(())
    })?;

    // Assert
    assert_eq!(factory.worktrees.take_journal(), Vec::<String>::new());
    Ok(())
}

#[test]
fn an_agent_that_continues_after_a_long_stop_gets_a_whole_stall_window() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agent = implementing(&factory, &[42])?.remove(0);
    // The pass after a launch is the first to mark what the agent shows.
    factory.pass(1_100)?;
    stepped(&factory, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        Ok(())
    })?;
    factory.ledger.set_daemon_polling_state(DaemonPollingState::Polling, 10_000)?;

    // Execute
    factory.pass(10_000)?;
    factory.pass(10_300)?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), [STOP_REQUEST_MESSAGE, CONTINUE_MESSAGE]);
    Ok(())
}

#[test]
fn a_pass_already_under_way_at_stop_holds_the_aeons_mail() -> TestResult {
    // Setup
    let factory = Factory::new("[aeon]\n", "")?;
    factory.specs.set_open_requests(vec![question("implement-41", 1_000)])?;
    factory.ledger.set_daemon_polling_state(DaemonPollingState::Stopped, 1_000)?;

    // Execute
    factory.pass(1_000)?;
    let while_stopped = factory.worktrees.take_journal();
    factory.ledger.set_daemon_polling_state(DaemonPollingState::Polling, 1_100)?;
    factory.pass(1_100)?;

    // Assert
    assert_eq!(while_stopped, Vec::<String>::new());
    assert_eq!(factory.worktrees.take_journal(), ["send t-aeon"]);
    Ok(())
}

/// Runs `drive` as [`stepped`] does, on a controller whose clock reads `now`.
fn stepped_at(factory: &Factory, now: &Cell<u64>, drive: impl FnOnce(&mut dyn Controller) -> Result<()>) -> TestResult {
    let mut outcome = Ok(());
    driven_by(factory, &PassContext::default(), || now.get(), |controller| outcome = drive(controller))?;
    Ok(outcome?)
}

#[test]
fn a_stopped_daemon_looks_for_agents_to_ask_only_once_in_each_poll_step() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agent = implementing(&factory, &[42])?.remove(0);
    factory.herdr.turn(&agent, "done");
    let now = Cell::new(1_000);
    let mut sent = Vec::new();

    // Execute
    stepped_at(&factory, &now, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        factory.herdr.turn(&agent, "working");
        for later in [1_004, 1_005] {
            now.set(later);
            controller.stand_by();
            sent.push(factory.herdr.take_sent(&agent));
        }
        Ok(())
    })?;

    // Assert
    assert_eq!(sent, [Vec::new(), vec![STOP_REQUEST_MESSAGE.to_owned()]]);
    Ok(())
}

#[test]
fn stop_pressed_again_asks_at_once_without_waiting_for_the_poll_step() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agent = implementing(&factory, &[42])?.remove(0);
    factory.herdr.turn(&agent, "done");
    let now = Cell::new(1_000);

    // Execute
    stepped_at(&factory, &now, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        factory.herdr.turn(&agent, "working");
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        Ok(())
    })?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), [STOP_REQUEST_MESSAGE]);
    Ok(())
}

#[test]
fn resuming_an_agent_that_was_not_asked_to_stop_sends_nothing_and_fails() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agents = implementing(&factory, &[42, 43])?;
    factory.herdr.turn(&agents[1], "done");
    stepped(&factory, |controller| {
        set_polling(&factory, controller, DaemonPollingState::Stopped)?;
        controller.stand_by();
        Ok(())
    })?;
    let asked = factory.herdr.take_sent(&agents[0]);

    // Execute
    let resumed = resume_agent(&factory.herdr, &factory.ledger, &factory.log, &agents[1], 1_050);

    // Assert
    assert_eq!(asked, [STOP_REQUEST_MESSAGE]);
    assert!(resumed.is_err());
    let sent: Vec<Vec<String>> = agents.iter().map(|agent| factory.herdr.take_sent(agent)).collect();
    assert_eq!(sent, [Vec::<String>::new(), Vec::new()]);
    Ok(())
}

#[test]
fn a_pass_publishes_the_step_links_and_agents_of_each_issue() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(41, "Name the store");
    factory.app.open_pull_request(7, 41);
    factory.app.file(42, "Load the manifest");
    let published = Published::new("work-links");

    // Execute
    factory.pass_with(1_000, &published.context())?;
    factory.pass_with(1_060, &published.context())?;

    // Assert
    let find =
        |id| published.work.find(id, &Published::reading(DaemonPollingState::Polling)).flatten().ok_or("not published");
    let (reviewed, implemented) = (find("acme/app#41")?, find("acme/app#42")?);
    assert_eq!(reviewed.issue.step, Step::PullRequest);
    assert_eq!(reviewed.issue.url.as_deref(), Some("https://tracker.example/acme/app/#41"));
    let page = "https://forge.example/acme/app/pull/7".to_owned();
    assert_eq!(reviewed.pull_request, Some(WorkPullRequest { number: 7, url: page }));
    assert_eq!(implemented.issue.step, Step::Implementation);
    assert_eq!(implemented.issue.url.as_deref(), Some("https://tracker.example/acme/app/#42"));
    assert_eq!(implemented.issue.priority.as_deref(), Some("p1"));
    let stages: Vec<_> = implemented.agents.iter().map(|agent| (agent.stage.as_deref(), &*agent.harness)).collect();
    assert_eq!(stages, [(Some("implement"), "claude")]);
    Ok(())
}

#[test]
fn a_published_issue_has_a_unique_key_only_where_one_system_numbers_issues_and_pull_requests() -> TestResult {
    // Setup
    let mut factory = Factory::new("", "")?;
    factory.app.file(41, "Name the store");
    let published = Published::new("work-unique-keys");
    let unique =
        || published.work.issues(&Published::reading(DaemonPollingState::Polling)).map(|issues| issues[0].unique_key);

    // Execute
    factory.pass_with(1_000, &published.context())?;
    let with_gitlab_issues = unique();
    factory.app.triage_in_the_queue();
    factory.pass_with(1_060, &published.context())?;

    // Assert
    assert_eq!((with_gitlab_issues, unique()), (Some(false), Some(true)));
    Ok(())
}

#[test]
fn a_published_issue_names_its_priority_as_the_project_does() -> TestResult {
    // Setup
    let factory = Factory::new("", "[labels]\npriority = [\"urgent\", \"soon\"]\n")?;
    factory.app.file(41, "Name the store");
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.priority = Priority::Unset);
    let published = Published::new("work-priority");

    // Execute
    factory.pass_with(1_000, &published.context())?;

    // Assert
    let issues =
        published.work.issues(&Published::reading(DaemonPollingState::Polling)).ok_or("nothing was published")?;
    let priorities: Vec<_> = issues.into_iter().map(|issue| (issue.id, issue.priority)).collect();
    assert_eq!(priorities, [("acme/app#41".to_owned(), Some("soon".to_owned())), ("acme/app#42".to_owned(), None)]);
    Ok(())
}

#[test]
fn a_published_issue_has_the_labels_of_its_tracker() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.labels = vec!["bug".to_owned(), "ui".to_owned()]);
    let published = Published::new("work-labels");

    // Execute
    factory.pass_with(1_000, &published.context())?;

    // Assert
    let item = published
        .work
        .find("acme/app#42", &Published::reading(DaemonPollingState::Polling))
        .flatten()
        .ok_or("not published")?;
    assert_eq!(item.issue.labels, ["bug", "ui"]);
    Ok(())
}

#[test]
fn a_daemon_paused_before_its_first_pass_publishes_at_each_observation() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    let published = Published::new("work-paused");
    let mut inhibitor = Inhibitor::default();
    let (mut first, mut second) = (None, None);

    // Execute
    driven_with(&factory, &published.context(), |controller| {
        controller.polling_changed(DaemonPollingState::Paused, &mut inhibitor);
        controller.stand_by();
        first = Some(published.issues(DaemonPollingState::Paused));
        factory.app.file(43, "Draw the graph");
        controller.stand_by();
        second = Some(published.issues(DaemonPollingState::Paused));
    })?;

    // Assert
    let waits = |id: &str, title: &str| (id.to_owned(), title.to_owned(), vec!["polling_paused".to_owned()]);
    let manifest = waits("acme/app#42", "Load the manifest");
    assert_eq!(first.ok_or("the controller never ran")??, std::slice::from_ref(&manifest));
    assert_eq!(second.ok_or("the controller never ran")??, [manifest, waits("acme/app#43", "Draw the graph")]);
    let graph = published.graphs.get("acme/app").ok_or("no graph was published")?;
    assert_eq!(graph.nodes.len(), 2);
    Ok(())
}

#[test]
fn a_stopped_daemon_publishes_that_an_agent_still_in_its_turn_is_implementing_and_a_rested_one_waits() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let agents = implementing(&factory, &[42, 43])?;
    let published = Published::new("work-stopped");
    let mut read = Ok(Vec::new());

    // Execute
    driven_with(&factory, &published.context(), |controller| {
        read = set_polling(&factory, controller, DaemonPollingState::Stopped).map_err(Into::into).and_then(|()| {
            controller.stand_by();
            factory.herdr.turn(&agents[0], "done");
            controller.stand_by();
            published.issues(DaemonPollingState::Stopped)
        });
    })?;

    // Assert
    let conditions: Vec<(String, Vec<String>)> = read?.into_iter().map(|(id, _, names)| (id, names)).collect();
    let waits = |id: &str, name: &str| (id.to_owned(), vec![name.to_owned()]);
    assert_eq!(conditions, [waits("acme/app#42", "polling_paused"), waits("acme/app#43", "implementing")]);
    Ok(())
}

#[test]
fn published_work_covers_every_polled_project_and_drops_one_no_longer_polled() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.other().file(3, "Draw the graph");
    let published = Published::new("work-projects");
    let context = published.context();

    // Execute
    factory.pass_with(1_000, &context)?;
    let both = published.ids()?;
    run_pass(&factory.config, &factory.projects()[..1], &factory.deps(), 14, 1_060, &context)?;

    // Assert
    assert_eq!(both, ["acme/app#42", "acme/other#3"]);
    assert_eq!(published.ids()?, ["acme/app#42"]);
    Ok(())
}

#[test]
fn a_project_whose_pull_requests_cannot_be_read_keeps_what_it_last_published() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    let published = Published::new("work-unread");
    let context = PassContext { policy: ReadPolicy::BestEffort, ..published.context() };
    factory.pass_with(1_000, &context)?;
    factory.app.forge.fail_with(Some("HTTP 502"));
    factory.app.file(43, "Draw the graph");

    // Execute
    factory.pass_with(1_060, &context)?;

    // Assert
    assert_eq!(published.ids()?, ["acme/app#42"]);
    Ok(())
}

#[test]
fn a_project_whose_closed_pull_requests_cannot_be_read_keeps_what_it_last_published() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    let published = Published::new("work-unread-closed");
    let context = PassContext { policy: ReadPolicy::BestEffort, ..published.context() };
    factory.pass_with(1_000, &context)?;
    factory.app.forge.fail_closed_listing_with("HTTP 502");
    factory.app.file(43, "Draw the graph");

    // Execute
    factory.pass_with(1_060, &context)?;

    // Assert
    assert_eq!(published.ids()?, ["acme/app#42"]);
    Ok(())
}

#[test]
fn an_issue_the_tracker_stops_listing_keeps_the_title_and_link_it_last_published() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(41, "Name the store");
    factory.app.open_pull_request(7, 41);
    let published = Published::new("work-unlisted");
    factory.pass_with(1_000, &published.context())?;
    factory.app.tracker.remove(41);

    // Execute
    factory.pass_with(1_060, &published.context())?;

    // Assert
    let issues =
        published.work.issues(&Published::reading(DaemonPollingState::Polling)).ok_or("nothing was published")?;
    let kept: Vec<_> = issues.iter().map(|issue| (issue.title.as_deref(), issue.url.as_deref())).collect();
    assert_eq!(kept, [(Some("Name the store"), Some("https://tracker.example/acme/app/#41"))]);
    Ok(())
}

/// Returns the prompt of the implementing agent that a pass launches on pi, with `machine` added to the machine config.
fn pi_kickoff(machine: &str, manifest: &str) -> TestResult<String> {
    let pi = "[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"llama.cpp/qwen\"\n\
              [[role_slots]]\nrole = \"implementation\"\nharness = \"pi\"\ndaytime_slots = 1\nnighttime_slots = 1\n";
    let factory = Factory::new(&format!("{pi}{machine}"), manifest)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let kickoff = factory.herdr.prompts().into_iter().find(|prompt| prompt.starts_with("# Implement #42"));
    Ok(kickoff.ok_or("no implementing agent launched")?)
}

#[test]
fn an_implementing_agent_gets_only_the_steps_of_its_own_harness_with_and_without_an_aeon() -> TestResult {
    // Setup
    let manifest = "[review.passes]\nclaude = [\"/for-claude\"]\nantigravity = [\"For antigravity.\"]\n\
                    pi = [\"For pi.\", \"/for-pi\"]\n";

    // Execute
    let prompts = [pi_kickoff("", manifest)?, pi_kickoff("[aeon]\n", manifest)?];

    // Assert
    for prompt in prompts {
        assert!(prompt.contains("- For pi.\n- `/for-pi`\n"), "{prompt}");
        assert!(!prompt.contains("/for-claude") && !prompt.contains("For antigravity."), "{prompt}");
    }
    Ok(())
}

#[test]
fn an_implementing_agent_gets_no_self_review_section_while_self_review_is_off() -> TestResult {
    // Execute
    let prompt = pi_kickoff("", "[review]\nself = false\npasses.pi = [\"For pi.\"]\n")?;

    // Assert
    assert!(!prompt.contains("## Self-review") && !prompt.contains("For pi."), "{prompt}");
    assert!(prompt.contains("## Issue description"), "{prompt}");
    Ok(())
}
