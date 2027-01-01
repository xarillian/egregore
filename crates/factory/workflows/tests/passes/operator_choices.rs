//! What the operator chose about single issues, through whole passes.

use egregore_contracts::DaemonPollingState;
use egregore_contracts::work::Step;
use egregore_factory_rules::adversarial_review::ReviewCase;
use egregore_factory_rules::daemon::effect::{CONTINUE_MESSAGE, STOP_REQUEST_MESSAGE};
use egregore_factory_rules::daemon::world::{ISSUE_LABEL, is_busy_status};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::ports::{
    HarnessLauncher as _, IssueAction, IssueChange, IssueChoiceStore as _, IssueId, IssueState, IssueTriageGate,
    LedgerStore as _, ReviewAnswer, SlotGate, Stage, StartChoice, StopRequest, TerminalInfo, UndoTime,
};
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, run_pass};
use egregore_factory_workflows::stop::{
    IssueAgents, ask_agents_of_paused_issues, pause_issue, resume_agent, resume_issue,
};
use egregore_factory_workflows::work_registry::{Reading, WorkRegistry};

use crate::adversarial_review::{MINUTE, Reviewing};
use crate::daemon_loop::driven_with;
use crate::published::Published;
use crate::world::{ActsOnceDue, Factory, Inhibitor, TestResult};

const MERGES: &str = "[review]\nauto_merge = \"squash\"\n";
const START: IssueAction = start(IssueTriageGate::Respected, SlotGate::Respected);

const fn start(triage: IssueTriageGate, slots: SlotGate) -> IssueAction {
    IssueAction::Start(StartChoice { triage, slots, at: 900 })
}

/// Returns a factory whose only harness runs two agents at once.
fn with_two_slots_and_two_ready_issues() -> TestResult<Factory> {
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.app.file(43, "Draw the graph");
    Ok(factory)
}

/// Records `action` on issue `number` at second 900, with an undo time that ends at second `until`, and applies a start or
/// a resume as the end of that time does.
fn choose(factory: &Factory, number: u64, action: IssueAction, until: u64) -> TestResult<IssueChange> {
    let undo = UndoTime { from_ms: 900_000, length_ms: (until - 900) * 1_000 };
    let change = factory.ledger.change_issue(&factory.app.repo, &IssueId::GitLab(number), action, undo)?;
    factory.ledger.settle_issue_change(change.id)?;
    Ok(change)
}

fn launched(factory: &Factory) -> Vec<String> {
    factory.herdr.launched_issues().into_iter().flatten().collect()
}

fn merges(factory: &Factory) -> usize {
    factory.writes().iter().filter(|call| *call == "merge_pull_request").count()
}

#[test]
fn a_started_issue_goes_before_an_older_one_and_starts_only_once() -> TestResult {
    // Setup
    let factory = with_two_slots_and_two_ready_issues()?;
    factory.app.file(44, "Store the tags");
    choose(&factory, 44, START, 900)?;

    // Execute
    factory.pass(1_000)?;

    // Assert
    assert_eq!(launched(&factory), ["#44", "#42"]);
    let chosen = factory.ledger.chosen_issues()?;
    let chosen = &chosen[&(factory.app.repo.clone(), IssueId::GitLab(44))];
    assert!(!chosen.has_start() && chosen.is_in_queue(), "{chosen:?}");
    Ok(())
}

#[test]
fn a_start_that_skips_slots_launches_beside_a_full_pool_and_a_plain_one_waits() -> TestResult {
    for (action, expected) in
        [(START, vec!["#42", "#43"]), (start(IssueTriageGate::Respected, SlotGate::Skipped), vec!["#42", "#43", "#44"])]
    {
        // Setup
        let factory = with_two_slots_and_two_ready_issues()?;
        factory.pass(1_000)?;
        factory.app.file(44, "Store the tags");
        choose(&factory, 44, action, 900)?;

        // Execute
        factory.pass(1_100)?;

        // Assert
        assert_eq!(launched(&factory), expected);
    }
    Ok(())
}

#[test]
fn a_start_that_skips_triage_launches_an_issue_at_any_stage_and_a_plain_one_waits_for_the_ready_stage() -> TestResult {
    for (triage, expected) in [(IssueTriageGate::Respected, vec![]), (IssueTriageGate::Skipped, vec!["#42"])] {
        // Setup
        let factory = Factory::new("", "")?;
        factory.app.file(42, "Load the manifest");
        factory.app.tracker.change(42, |issue| issue.stage = Stage::UnderSpecified);
        choose(&factory, 42, start(triage, SlotGate::Respected), 900)?;

        // Execute
        factory.pass(1_000)?;

        // Assert
        assert_eq!(launched(&factory), expected, "{triage:?}");
    }
    Ok(())
}

#[test]
fn an_added_issue_goes_to_triage_once_and_only_after_its_undo_time() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.offer(42, "Load the manifest");
    factory.app.tracker.unstage(42);
    choose(&factory, 42, IssueAction::AddToQueue, 1_050)?;
    let moves = |factory: &Factory| factory.writes().iter().filter(|call| *call == "set_stage").count();

    // Execute
    factory.pass(1_000)?;
    let while_undoable = moves(&factory);
    factory.pass(1_100)?;
    let after = moves(&factory);
    factory.pass(1_200)?;

    // Assert
    assert_eq!((while_undoable, after, moves(&factory)), (0, 1, 1));
    assert_eq!(launched(&factory), Vec::<String>::new(), "issue triage has not passed it");
    Ok(())
}

#[test]
fn an_added_issue_stays_in_the_queue_after_a_restart_and_a_removed_one_stays_out_until_it_is_brought_back() -> TestResult
{
    // Setup
    let mut factory = Factory::new("", "")?;
    factory.app.offer(42, "Load the manifest");
    factory.app.tracker.unstage(42);
    factory.app.file(43, "Draw the graph");
    choose(&factory, 42, IssueAction::AddToQueue, 900)?;
    choose(&factory, 43, IssueAction::RemoveFromQueue, 900)?;
    factory.app.tracker.refuse_moves(Some("the tracker is down"));
    let published = Published::new("choices");
    let listed = |factory: &Factory| -> TestResult<Vec<String>> {
        let chosen = factory.ledger.chosen_issues()?;
        let reading =
            Reading { chosen: &chosen, now_epoch_secs: 1_200, ..Published::reading(DaemonPollingState::Polling) };
        let issues = published.work.issues(&reading).ok_or("nothing was published")?;
        Ok(issues.into_iter().map(|issue| issue.issue).collect())
    };

    // Execute
    factory.restart();
    factory.pass_with(1_000, &published.context())?;
    let after_restart = (listed(&factory)?, launched(&factory));
    let undo = UndoTime { from_ms: 900_000, length_ms: 0 };
    factory.ledger.bring_back_removed(&factory.app.repo, undo)?;
    factory.pass(1_100)?;

    // Assert
    assert_eq!(after_restart, (vec!["#42".to_owned()], Vec::new()));
    assert_eq!(launched(&factory), ["#43"]);
    Ok(())
}

#[test]
fn a_choice_about_an_issue_of_the_tracker_that_a_project_had_before_holds_up_no_other_issue() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    let undo = UndoTime { from_ms: 900_000, length_ms: 0 };
    let earlier = IssueId::Linear("OPS-7".to_owned());
    factory.ledger.change_issue(&factory.app.repo, &earlier, IssueAction::AddToQueue, undo)?;

    // Execute
    factory.pass(1_000)?;

    // Assert
    assert_eq!(launched(&factory), ["#42"]);
    Ok(())
}

#[test]
fn an_agent_that_missed_the_message_of_a_pause_gets_it_once_on_the_next_pass_or_step() -> TestResult {
    for polling in [DaemonPollingState::Polling, DaemonPollingState::Paused, DaemonPollingState::Stopped] {
        // Setup
        let factory = Factory::new("", "")?;
        factory.app.file(42, "Load the manifest");
        factory.pass(1_000)?;
        let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
        factory.herdr.take_sent(&agent);
        choose(&factory, 42, IssueAction::Pause, 900)?;
        factory.ledger.set_daemon_polling_state(polling, 1_000)?;

        // Execute
        driven_with(&factory, &PassContext::default(), |controller| {
            for _ in 0..2 {
                if polling == DaemonPollingState::Polling {
                    controller.tick(&mut Inhibitor::default());
                } else {
                    controller.stand_by();
                }
            }
        })?;

        // Assert
        assert_eq!(factory.herdr.take_sent(&agent), [STOP_REQUEST_MESSAGE], "{polling:?}");
    }
    Ok(())
}

#[test]
fn a_paused_issue_gets_no_message_and_no_agent_until_a_resume() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    factory.herdr.turn(&agent, "done");
    let terminals = factory.herdr.list_terminals()?;
    let stopped = terminals.iter().find(|terminal| !is_busy_status(&terminal.status_state)).ok_or("no agent rests")?;
    factory.ledger.record_stop_request(&StopRequest::of(stopped, 950))?;
    choose(&factory, 42, IssueAction::Pause, 900)?;

    // Execute
    factory.pass(1_100)?;
    let while_paused = factory.herdr.take_sent(&agent).len();
    choose(&factory, 42, IssueAction::Resume, 900)?;
    factory.pass(1_200)?;

    // Assert
    assert_eq!((while_paused, factory.herdr.take_sent(&agent).len()), (0, 1));
    assert_eq!(launched(&factory), ["#42"]);
    Ok(())
}

#[test]
fn a_held_pull_request_merges_only_after_the_undo_time_of_its_release() -> TestResult {
    // Setup
    let factory = Factory::new("", MERGES)?;
    factory.app.open_pull_request(8, 40);
    factory.app.forge.approve(8);
    choose(&factory, 40, IssueAction::Hold, 900)?;

    // Execute
    factory.pass(1_000)?;
    let while_held = merges(&factory);
    choose(&factory, 40, IssueAction::Release, 1_150)?;
    factory.pass(1_100)?;
    let while_undoable = merges(&factory);
    factory.pass(1_200)?;

    // Assert
    assert_eq!((while_held, while_undoable, merges(&factory)), (0, 0, 1));
    Ok(())
}

#[test]
fn a_held_pull_request_does_not_merge_after_its_issue_closes() -> TestResult {
    // Setup
    let factory = Factory::new("", MERGES)?;
    factory.app.open_pull_request(8, 40);
    factory.app.forge.approve(8);
    choose(&factory, 40, IssueAction::Hold, 900)?;
    factory.app.tracker.update(40, IssueState::Closed, 950);

    // Execute
    factory.pass(1_000)?;
    factory.pass(1_100)?;

    // Assert
    assert_eq!(merges(&factory), 0);
    Ok(())
}

#[test]
fn a_start_waits_while_the_daemon_is_paused_and_says_so_until_play() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.ledger.set_daemon_polling_state(DaemonPollingState::Paused, 900)?;
    choose(&factory, 42, START, 900)?;
    let published = Published::new("paused-start");
    let mut on_standby = None;
    let mut failed = None;

    // Execute
    driven_with(&factory, &published.context(), |controller| {
        controller.polling_changed(DaemonPollingState::Paused, &mut Inhibitor::default());
        controller.stand_by();
        on_standby = Some((factory.writes(), launched(&factory)));
        failed = factory.ledger.set_daemon_polling_state(DaemonPollingState::Polling, 1_100).err();
        controller.polling_changed(DaemonPollingState::Polling, &mut Inhibitor::default());
        let chosen = factory.ledger.chosen_issues().expect("choices");
        let paused =
            Reading { chosen: &chosen, now_epoch_secs: 1_100, ..Published::reading(DaemonPollingState::Paused) };
        let issues = published.work.issues(&paused).expect("an observation publishes");
        let names: Vec<_> = issues.iter().flat_map(|issue| &issue.conditions).map(|held| held.name.clone()).collect();
        assert_eq!(names, ["starts_on_play"]);
        controller.tick(&mut Inhibitor::default());
    })?;

    // Assert
    assert!(failed.is_none(), "{failed:?}");
    assert_eq!(on_standby, Some((Vec::new(), Vec::new())));
    assert_eq!(launched(&factory), ["#42"]);
    Ok(())
}

#[test]
fn a_choice_made_during_a_pass_stops_the_launch_that_the_pass_planned_before_it() -> TestResult {
    for action in [IssueAction::RemoveFromQueue, IssueAction::Pause] {
        // Setup
        let factory = Factory::new("", "")?;
        factory.app.file(42, "Load the manifest");
        factory.app.file(43, "Draw the graph");
        let act = || drop(choose(&factory, 43, action, 900).expect("choose"));
        let log = ActsOnceDue { is_due: &|_| !launched(&factory).is_empty(), act: &act };
        let deps = DaemonDeps { log: &log, ..factory.deps() };

        // Execute
        run_pass(&factory.config, &factory.projects(), &deps, 14, 1_000, &PassContext::default())?;

        // Assert
        assert_eq!(launched(&factory), ["#42"], "{action:?}");
    }
    Ok(())
}

#[test]
fn a_choice_made_while_the_daemon_prepares_a_launch_keeps_the_agent_from_starting() -> TestResult {
    for action in [IssueAction::RemoveFromQueue, IssueAction::Pause] {
        // Setup
        let factory = Factory::new("", "")?;
        factory.app.file(42, "Load the manifest");
        let is_ready = |event: &DaemonEvent<'_>| matches!(event, DaemonEvent::RoleWithoutContext { .. });
        let act = || drop(choose(&factory, 42, action, 900).expect("choose"));
        let log = ActsOnceDue { is_due: &is_ready, act: &act };
        let deps = DaemonDeps { log: &log, ..factory.deps() };

        // Execute
        run_pass(&factory.config, &factory.projects(), &deps, 14, 1_000, &PassContext::default())?;

        // Assert
        assert_eq!(factory.ledger.chosen_issues()?.len(), 1, "the operator chose during the pass");
        assert_eq!(launched(&factory), Vec::<String>::new(), "{action:?}");
    }
    Ok(())
}

#[test]
fn a_hold_made_during_a_pass_stops_the_merge_that_the_pass_planned_before_it() -> TestResult {
    // Setup
    let factory = Factory::new("", MERGES)?;
    factory.app.open_pull_request(8, 40);
    factory.app.forge.approve(8);
    factory.app.file(42, "Load the manifest");
    let act = || drop(choose(&factory, 40, IssueAction::Hold, 900).expect("hold"));
    let log = ActsOnceDue { is_due: &|_| true, act: &act };
    let deps = DaemonDeps { log: &log, ..factory.deps() };

    // Execute
    run_pass(&factory.config, &factory.projects(), &deps, 14, 1_000, &PassContext::default())?;

    // Assert
    assert_eq!(factory.ledger.chosen_issues()?.len(), 1, "the operator held it");
    assert_eq!(merges(&factory), 0);
    Ok(())
}

#[test]
fn an_issue_that_its_agent_sent_back_after_a_start_does_not_start_again() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    choose(&factory, 42, start(IssueTriageGate::Skipped, SlotGate::Respected), 900)?;
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;

    // Execute
    factory.app.tracker.change(42, |issue| issue.stage = Stage::UnderSpecified);
    factory.herdr.close(&agent);
    factory.pass(1_100)?;

    // Assert
    assert_eq!(launched(&factory), ["#42"]);
    Ok(())
}

/// Returns a factory with a working agent on issues 42 and 43, and what a pass published of them.
fn with_an_agent_on_each_of_two_issues() -> TestResult<(Factory, Published)> {
    let factory = with_two_slots_and_two_ready_issues()?;
    let published = Published::new("issue-agents");
    run_pass(&factory.config, &factory.projects(), &factory.deps(), 14, 1_000, &PassContext::default())?;
    run_pass(&factory.config, &factory.projects(), &factory.deps(), 14, 1_100, &published.context())?;
    sent_to_agents(&factory)?;
    Ok((factory, published))
}

fn agents_on(factory: &Factory, number: u64, registry: Option<&WorkRegistry>) -> IssueAgents {
    IssueAgents::on(factory.app.repo.clone(), IssueId::GitLab(number), registry)
}

/// Returns the terminals of the agents, in the order of their issues.
fn by_issue(factory: &Factory) -> TestResult<Vec<TerminalInfo>> {
    let mut terminals = factory.herdr.list_terminals()?;
    terminals.sort_by_key(|terminal| terminal.labels.get(ISSUE_LABEL).cloned());
    Ok(terminals)
}

/// Returns and forgets what each agent was sent, in the order of their issues.
fn sent_to_agents(factory: &Factory) -> TestResult<Vec<Vec<String>>> {
    let names = by_issue(factory)?.into_iter().filter_map(|terminal| terminal.name);
    Ok(names.map(|name| factory.herdr.take_sent(&name)).collect())
}

#[test]
fn a_pause_and_a_resume_reach_only_the_agents_of_their_own_issue_and_each_of_them_once() -> TestResult {
    // Setup
    let (factory, _published) = with_an_agent_on_each_of_two_issues()?;
    let deps = factory.deps();
    let [first, second] = [42, 43].map(|number| agents_on(&factory, number, None));
    let pause = |agents, at| pause_issue(deps.launcher, deps.ledger, deps.log, agents, at);
    let resume = |agents, since| resume_issue(deps.launcher, deps.ledger, deps.log, agents, since, 1_400);

    // Execute
    pause(&first, 1_200)?;
    pause(&first, 1_210)?;
    let first_paused = sent_to_agents(&factory)?;
    pause(&second, 1_220)?;
    let second_paused = sent_to_agents(&factory)?;
    resume(&first, 1_201)?;
    let resumed_too_late = sent_to_agents(&factory)?;
    resume(&first, 1_200)?;
    let first_resumed = sent_to_agents(&factory)?;

    // Assert
    let [stop, go_on] = [STOP_REQUEST_MESSAGE, CONTINUE_MESSAGE].map(|message| vec![message.to_owned()]);
    assert_eq!(first_paused, [stop.clone(), Vec::new()]);
    assert_eq!(second_paused, [Vec::new(), stop]);
    assert_eq!(resumed_too_late, [Vec::<String>::new(), Vec::new()]);
    assert_eq!(first_resumed, [go_on, Vec::new()]);
    Ok(())
}

#[test]
fn an_agent_whose_label_names_other_work_counts_for_the_issue_that_the_daemon_saw_it_on() -> TestResult {
    // Setup
    let (factory, published) = with_an_agent_on_each_of_two_issues()?;
    let mut terminals = by_issue(&factory)?;
    for terminal in &mut terminals {
        terminal.labels.insert(ISSUE_LABEL.to_owned(), "99".to_owned());
    }

    // Execute
    let [seen, unseen] = [Some(&published.work), None].map(|registry| {
        let agents = agents_on(&factory, 42, registry);
        terminals.iter().map(|terminal| agents.work_in(terminal)).collect::<Vec<_>>()
    });

    // Assert
    assert_eq!((seen, unseen), (vec![true, false], vec![false, false]));
    Ok(())
}

#[test]
fn the_registry_locates_an_issue_only_in_a_published_project() -> TestResult {
    // Setup
    let (factory, published) = with_an_agent_on_each_of_two_issues()?;
    let repo = &factory.app.repo;

    // Execute
    let located = ["#42", "#99"].map(|issue| published.work.locate(&format!("{repo}{issue}")).flatten());
    let elsewhere = published.work.locate("elsewhere/app#42");
    let trackers = published.work.trackers().ok_or("nothing was published")?;

    // Assert
    let [working, unread] = located.map(|issue| issue.map(|issue| (issue.repo, issue.issue_id, issue.step)));
    assert_eq!(working, Some((repo.clone(), IssueId::GitLab(42), Some(Step::Implementation))));
    assert_eq!(unread, Some((repo.clone(), IssueId::GitLab(99), None)));
    assert_eq!(elsewhere, Some(None));
    assert!(trackers.contains_key(repo), "{trackers:?}");
    assert!(WorkRegistry::new().locate("elsewhere/app#42").is_none());
    Ok(())
}

/// Pauses issue 42 and its agents, as the operator does.
fn pause(reviewing: &Reviewing) -> TestResult {
    let Reviewing { factory, now, .. } = reviewing;
    let deps = factory.deps();
    choose(factory, 42, IssueAction::Pause, 900)?;
    Ok(pause_issue(deps.launcher, deps.ledger, deps.log, &agents_on(factory, 42, None), *now)?)
}

/// Resumes issue 42 and its agents, as the operator does.
fn resume(reviewing: &Reviewing) -> TestResult {
    let Reviewing { factory, now, .. } = reviewing;
    let deps = factory.deps();
    choose(factory, 42, IssueAction::Resume, 900)?;
    Ok(resume_issue(deps.launcher, deps.ledger, deps.log, &agents_on(factory, 42, None), *now, *now)?)
}

#[test]
fn a_pause_on_the_issue_asks_its_reviewer_to_stop_and_holds_the_report_until_a_resume() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::started()?;
    let reviewer = reviewing.reviewer()?;

    // Execute
    pause(&reviewing)?;
    let asked = reviewing.factory.herdr.take_sent(&reviewer);
    for _ in 0..3 {
        reviewing.pass_after(40 * MINUTE)?;
    }
    let is_kept = reviewing.reviewer()? == reviewer;
    reviewing.report(1, &["The empty manifest panics"])?;
    reviewing.pass()?;
    reviewing.pass()?;
    let while_paused = (reviewing.questions()?, reviewing.told_author());
    resume(&reviewing)?;
    reviewing.pass()?;
    reviewing.pass()?;

    // Assert
    assert_eq!(asked, [STOP_REQUEST_MESSAGE]);
    assert!(is_kept, "the stall watch leaves a paused reviewer alone");
    assert_eq!(while_paused, (Vec::new(), Vec::new()));
    assert!(reviewing.told_author().iter().any(|message| message.contains("The empty manifest panics")));
    Ok(())
}

#[test]
fn an_answer_about_a_review_of_a_paused_issue_takes_effect_after_the_resume() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::started()?;
    reviewing.factory.herdr.close(&reviewing.reviewer()?);
    reviewing.pass()?;
    pause(&reviewing)?;
    reviewing.factory.specs.answer_review_questions(ReviewAnswer::GoOn)?;

    // Execute
    reviewing.pass()?;
    reviewing.pass()?;
    let while_paused = reviewing.launched_reviewers().len();
    resume(&reviewing)?;
    for _ in 0..3 {
        reviewing.pass()?;
    }

    // Assert
    assert_eq!((while_paused, reviewing.launched_reviewers().len()), (1, 2));
    assert_eq!(reviewing.questions()?, [(ReviewCase::ClosedWithoutReport, ReviewAnswer::GoOn)]);
    Ok(())
}

#[test]
fn a_resume_continues_the_reviewer_or_starts_another_for_the_same_commit_when_it_is_gone() -> TestResult {
    for is_gone in [false, true] {
        // Setup
        let mut reviewing = Reviewing::started()?;
        let reviewer = reviewing.reviewer()?;
        pause(&reviewing)?;
        reviewing.factory.herdr.take_sent(&reviewer);
        if is_gone {
            reviewing.factory.herdr.close(&reviewer);
        } else {
            reviewing.factory.herdr.turn(&reviewer, "done");
        }
        reviewing.pass()?;

        // Execute
        resume(&reviewing)?;
        for _ in 0..3 {
            reviewing.pass()?;
        }

        // Assert
        let continued: &[&str] = if is_gone { &[] } else { &[CONTINUE_MESSAGE] };
        assert_eq!(reviewing.factory.herdr.take_sent(&reviewer), continued);
        let prompts = reviewing.launched_reviewers().into_iter().map(|launch| launch.prompt);
        let of_commit = prompts.filter(|prompt| prompt.contains("base-on-main c1")).count();
        assert_eq!(of_commit, if is_gone { 2 } else { 1 });
        assert_eq!(reviewing.questions()?, [], "neither a pause nor a closed terminal asks anything");
    }
    Ok(())
}

#[test]
fn a_pause_or_a_stop_of_the_daemon_sends_no_report_until_play_and_only_a_stop_reaches_the_reviewer() -> TestResult {
    for (standby, expected) in [
        (DaemonPollingState::Paused, Vec::new()),
        (DaemonPollingState::Stopped, vec![STOP_REQUEST_MESSAGE.to_owned(), CONTINUE_MESSAGE.to_owned()]),
    ] {
        // Setup
        let reviewing = Reviewing::started()?;
        let reviewer = reviewing.reviewer()?;
        let ledger = &reviewing.factory.ledger;
        let mut told_on_standby = Vec::new();

        // Execute
        let mut outcome = Ok(());
        driven_with(&reviewing.factory, &PassContext::default(), |controller| {
            outcome = (|| -> TestResult {
                ledger.set_daemon_polling_state(standby, reviewing.now)?;
                controller.polling_changed(standby, &mut Inhibitor::default());
                controller.stand_by();
                controller.stand_by();
                if standby == DaemonPollingState::Paused {
                    reviewing.report(1, &[])?;
                }
                reviewing.factory.herdr.turn(&reviewer, "done");
                ledger.set_daemon_polling_state(DaemonPollingState::Polling, reviewing.now)?;
                controller.polling_changed(DaemonPollingState::Polling, &mut Inhibitor::default());
                told_on_standby = reviewing.told_author();
                controller.tick(&mut Inhibitor::default());
                Ok(())
            })();
        })?;
        outcome?;
        let sent_to_reviewer = reviewing.factory.herdr.take_sent(&reviewer);
        let reports = reviewing.told_author().len();

        // Assert
        assert_eq!(told_on_standby, Vec::<String>::new(), "{standby:?}");
        assert_eq!(sent_to_reviewer, expected, "{standby:?}");
        assert_eq!(reports, usize::from(standby == DaemonPollingState::Paused), "{standby:?}");
        assert_eq!((reviewing.launched_reviewers().len(), reviewing.questions()?), (1, Vec::new()), "{standby:?}");
    }
    Ok(())
}

#[test]
fn resuming_one_agent_on_a_paused_issue_keeps_the_sweep_from_stopping_it_again() -> TestResult {
    // Setup
    let (factory, published) = with_an_agent_on_each_of_two_issues()?;
    let deps = factory.deps();
    let agents = agents_on(&factory, 42, Some(&published.work));
    let agent = by_issue(&factory)?[0].name.clone().ok_or("named agent")?;
    choose(&factory, 42, IssueAction::Pause, 950)?;
    pause_issue(deps.launcher, deps.ledger, deps.log, &agents, 1_200)?;
    drop(factory.herdr.take_sent(&agent));

    // Execute
    resume_agent(deps.launcher, deps.ledger, deps.log, &agent, 1_210)?;
    ask_agents_of_paused_issues(deps.launcher, deps.ledger, deps.log, Some(&published.work), 1_220)?;
    let after_resume = factory.herdr.take_sent(&agent);
    pause_issue(deps.launcher, deps.ledger, deps.log, &agents, 1_230)?;
    let after_second_pause = factory.herdr.take_sent(&agent);

    // Assert
    assert_eq!(after_resume, [CONTINUE_MESSAGE]);
    assert_eq!(after_second_pause, [STOP_REQUEST_MESSAGE]);
    Ok(())
}
