//! The daemon's loop around its passes: faults, rests, and pauses.

use std::cell::Cell;
use std::path::PathBuf;
use std::time::Duration;

use egregore_contracts::work::{Step, WorkIssue, WorkPullRequest};
use egregore_contracts::{Controller, DaemonPollingState, KeepAwake, SleepInhibitor as _, Slept};
use egregore_factory_graph::GraphRegistry;
use egregore_factory_rules::ports::Stage;
use egregore_factory_workflows::daemon::{
    ControllerOptions, FactoryController, FixedRoster, PassContext, ReadPolicy, run_once, run_pass,
};
use egregore_factory_workflows::digest::DigestDelivery;
use egregore_factory_workflows::work_registry::WorkRegistry;
use egregore_test_support::temp_socket_dir;

use crate::world::{Factory, Inhibitor, TestResult, question, red};

/// Runs `drive` on the controller of `factory`, whose clock moves a minute with each reading, and returns what it
/// wrote to stderr.
fn driven(factory: &Factory, drive: impl FnOnce(&mut dyn Controller)) -> TestResult<String> {
    driven_with(factory, &PassContext::default(), drive)
}

/// Runs `drive` as [`driven`] does, with a controller whose passes and observations take `context`.
fn driven_with(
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
        connect_digest: || None::<DigestDelivery>,
        stderr: &mut stderr,
    };
    drive(&mut FactoryController::new(&mut projects, &deps, context, options));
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
        &PassContext::default(),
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

/// The registries a daemon publishes to, and the folder it draws its graphs in.
struct Published {
    work: WorkRegistry,
    graphs: GraphRegistry,
    drawings: PathBuf,
}

impl Published {
    fn new(label: &str) -> Self {
        Self { work: WorkRegistry::new(), graphs: GraphRegistry::new(), drawings: temp_socket_dir(label) }
    }

    fn context(&self) -> PassContext<'_> {
        PassContext {
            graph_dir: Some(&self.drawings),
            graph_registry: Some(&self.graphs),
            work_registry: Some(&self.work),
            ..PassContext::default()
        }
    }

    /// Returns each published issue with its title and the names of its conditions.
    fn issues(&self, polling: DaemonPollingState) -> TestResult<Vec<(String, String, Vec<String>)>> {
        let issues = self.work.issues(polling).ok_or("nothing was published")?;
        let read = |issue: WorkIssue| {
            let names = issue.conditions.into_iter().map(|condition| condition.name).collect();
            (issue.id, issue.title.unwrap_or_default(), names)
        };
        Ok(issues.into_iter().map(read).collect())
    }

    fn ids(&self) -> TestResult<Vec<String>> {
        Ok(self.issues(DaemonPollingState::Polling)?.into_iter().map(|(id, ..)| id).collect())
    }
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
    let find = |id| published.work.find(id, DaemonPollingState::Polling).flatten().ok_or("not published");
    let (reviewed, implemented) = (find("acme/app#41")?, find("acme/app#42")?);
    assert_eq!(reviewed.issue.step, Step::PullRequest);
    assert_eq!(reviewed.issue.url.as_deref(), Some("https://tracker.example/acme/app/#41"));
    let page = "https://forge.example/acme/app/pull/7".to_owned();
    assert_eq!(reviewed.pull_request, Some(WorkPullRequest { number: 7, url: page }));
    assert_eq!(implemented.issue.step, Step::Implementation);
    assert_eq!(implemented.issue.priority.as_deref(), Some("p1"));
    let stages: Vec<_> = implemented.agents.iter().map(|agent| (agent.stage.as_deref(), &*agent.harness)).collect();
    assert_eq!(stages, [(Some("implement"), "claude")]);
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
        controller.observe_when_due();
        first = Some(published.issues(DaemonPollingState::Paused));
        factory.app.file(43, "Draw the graph");
        controller.observe_when_due();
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
    let issues = published.work.issues(DaemonPollingState::Polling).ok_or("nothing was published")?;
    let kept: Vec<_> = issues.iter().map(|issue| (issue.title.as_deref(), issue.url.as_deref())).collect();
    assert_eq!(kept, [(Some("Name the store"), Some("https://tracker.example/acme/app/#41"))]);
    Ok(())
}
