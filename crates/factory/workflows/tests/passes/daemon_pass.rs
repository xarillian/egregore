//! What one pass launches, records, and tells the agents.

use egregore_factory_rules::ports::{
    AnswerFrom, AskedQuestion, CiFailure, DaemonPollingState, HeadCi, IssueId, LedgerStore as _, Letter, OpenRequest,
    RequestKind, Stage,
};
use egregore_factory_workflows::daemon::{PassContext, ReadPolicy};
use egregore_factory_workflows::dependency_graph::drawing_path;

use crate::world::{Factory, TestResult};

const MANIFEST: &str = "";

fn red() -> HeadCi {
    HeadCi::Failed(CiFailure {
        workflow_name: "CI".to_owned(),
        run_url: "https://ci.example/runs/7".to_owned(),
        run_id: Some(7),
        failed_at_epoch_secs: 900,
        has_newer_run: false,
    })
}

fn question(agent: &str, asked_at: u64) -> OpenRequest {
    OpenRequest {
        id: "q-1".to_owned(),
        agent: agent.to_owned(),
        asked_at,
        kind: RequestKind::Question(AskedQuestion {
            repo: "acme/app".to_owned(),
            issue: "#42".to_owned(),
            question: "Which store holds it?".to_owned(),
            why: "Both fit.".to_owned(),
            with: AnswerFrom::Aeon,
        }),
    }
}

/// Opens a factory where an agent implements #42 since a pass at 1000, and returns the agent's name.
fn implementing(machine: &str) -> TestResult<(Factory, String)> {
    let factory = Factory::new(machine, MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    Ok((factory, agent))
}

#[test]
fn a_ready_issue_gets_one_agent_whose_run_the_ledger_follows_to_its_end() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");

    // Execute
    let first = factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    let second = factory.pass(1_060)?;
    factory.herdr.close(&agent);
    factory.pass(1_120)?;

    // Assert
    assert_eq!((first.launched.len(), second.launched.len()), (1, 0));
    let changes = factory.changes()?;
    assert_eq!(
        changes.iter().filter(|change| **change == format!("#42/{agent} implement working")).count(),
        1,
        "{changes:?}"
    );
    assert!(changes.contains(&format!("#42/{agent} outcome gone")), "{changes:?}");
    assert!(!factory.log.with(&format!("#42/{agent}")).is_empty(), "the log prints each change");
    assert_eq!(factory.herdr.namings(), 3, "each pass names the tabs earlier ones left unnamed");
    Ok(())
}

#[test]
fn a_claim_that_failed_after_its_launch_is_retried_without_another_launch() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.refuse_claims(Some("HTTP 502"));

    // Execute
    let first = factory.pass(1_000)?;
    let after_refusal = factory.app.tracker.stage(42);
    factory.app.tracker.refuse_claims(None);
    let second = factory.pass(1_060)?;

    // Assert
    assert_eq!((first.launched.len(), second.launched.len()), (1, 0));
    assert_eq!(after_refusal, Some(Stage::Ready));
    assert_eq!(factory.app.tracker.stage(42), Some(Stage::InProgress));
    Ok(())
}

#[test]
fn a_restarted_daemon_records_once_the_merge_of_a_pull_request_it_left_open() -> TestResult {
    // Setup
    let mut factory = Factory::new("", MANIFEST)?;
    factory.app.open_pull_request(7, 42);
    factory.pass(1_797_969_600)?;
    factory.app.open_pull_request(8, 43);
    factory.app.merge_all(1_797_970_000);
    factory.restart();

    // Execute
    factory.pass(1_797_973_200)?;
    factory.pass(1_797_973_260)?;

    // Assert
    let changes = factory.changes()?;
    assert_eq!(changes.iter().filter(|change| change.ends_with("state merged")).count(), 1, "{changes:?}");
    assert!(!changes.iter().any(|change| change.contains("PR 8")), "{changes:?}");
    Ok(())
}

#[test]
fn a_pull_request_is_followed_from_its_failed_ci_to_its_merge() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.open_pull_request(7, 42);
    factory.pass(1_000)?;

    // Execute
    factory.app.forge.finish_ci(&red());
    factory.pass(1_060)?;
    let open = factory.changes()?;
    factory.app.merge_all(1_100);
    factory.pass(1_120)?;

    // Assert
    assert!(open.iter().any(|change| change.starts_with("PR 7 CI") && change.contains("failed")), "{open:?}");
    let changes = factory.changes()?;
    assert!(changes.contains(&"PR 7 state merged".to_owned()), "{changes:?}");
    Ok(())
}

#[test]
fn work_that_waits_is_kept_under_its_own_project_until_it_starts() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.open_blockers = vec!["#41".to_owned()]);

    // Execute
    factory.pass(1_000)?;
    let blocked = (factory.waits(&factory.app)?, factory.waits(factory.other())?);
    factory.app.tracker.change(42, |issue| issue.open_blockers.clear());
    factory.pass(1_060)?;

    // Assert
    assert_eq!(blocked, (vec!["#42".to_owned()], Vec::new()));
    assert!(factory.waits(&factory.app)?.is_empty());
    Ok(())
}

#[test]
fn an_issue_waiting_behind_two_launches_gets_one_line_while_both_agents_work() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    for number in [42, 43, 44] {
        factory.app.file(number, "Load the manifest");
    }

    // Execute
    factory.pass(1_000)?;
    factory.pass(1_060)?;

    // Assert
    let lines = factory.log.with("slot");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("2 of 2 held"), "{lines:?}");
    Ok(())
}

#[test]
fn a_label_change_and_an_issue_that_leaves_the_queue_are_logged() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.open_blockers = vec!["#41".to_owned()]);
    factory.pass(1_000)?;

    // Execute
    factory.app.tracker.change(42, |issue| issue.labels.push("needs-design".to_owned()));
    factory.pass(1_060)?;
    factory.app.tracker.remove(42);
    let before = factory.log.with("#42").len();
    factory.pass(1_120)?;

    // Assert
    assert_eq!(factory.log.with("needs-design").len(), 1);
    assert!(factory.log.with("#42").len() > before);
    Ok(())
}

#[test]
fn an_agent_hears_each_letter_once() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    factory.herdr.turn(&agent, "idle");
    let letter = |id: &str, text: &str| Letter {
        id: id.to_owned(),
        subject: "q-1".to_owned(),
        about: "the answer from aeon".to_owned(),
        text: text.to_owned(),
    };

    // Execute
    factory.specs.send_letter(&agent, letter("q-1 answer", "The ledger."))?;
    factory.pass(1_060)?;
    let first = factory.herdr.take_sent(&agent);
    factory.specs.send_letter(&agent, letter("event 9", "Go ahead."))?;
    factory.pass(1_120)?;
    let second = factory.herdr.take_sent(&agent);

    // Assert
    assert_eq!(first, ["The ledger."]);
    assert_eq!(second, ["Go ahead."]);
    Ok(())
}

#[test]
fn an_agent_at_rest_on_its_question_is_blocked_and_never_counts_as_stalled() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    factory.specs.set_open_requests(vec![question(&agent, 1_010)])?;

    // Execute
    factory.pass(1_060)?;
    let while_working = factory.changes()?;
    factory.herdr.turn(&agent, "idle");
    factory.pass(1_120)?;
    factory.pass(9_000)?;

    // Assert
    let blocked = format!("#42/{agent} state blocked");
    assert!(!while_working.contains(&blocked), "{while_working:?}");
    let changes = factory.changes()?;
    assert!(changes.contains(&blocked), "{changes:?}");
    assert_eq!(factory.runtime.unchanged_since(&agent), Some(9_000));
    assert!(factory.herdr.take_sent(&agent).is_empty(), "no nudge");
    Ok(())
}

#[test]
fn an_agent_at_rest_on_nothing_keeps_the_time_its_rest_began() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    factory.herdr.turn(&agent, "idle");

    // Execute
    factory.pass(1_060)?;
    factory.pass(1_120)?;

    // Assert
    assert_eq!(factory.runtime.unchanged_since(&agent), Some(1_060));
    Ok(())
}

#[test]
fn a_limit_shown_without_its_time_after_the_recorded_reset_cools_nothing_down_until_the_agent_worked() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;

    // Execute
    factory.herdr.rest_at_limit(&agent, 1_050, Some(1_100));
    factory.pass(1_060)?;
    let paused = factory.runtime.cooldowns();
    factory.herdr.rest_at_limit(&agent, 1_050, None);
    factory.pass(1_120)?;
    let after_reset = factory.runtime.cooldowns();
    factory.herdr.rest_at_limit(&agent, 1_170, None);
    factory.pass(1_180)?;
    let after_work = factory.runtime.cooldowns();

    // Assert
    assert_eq!(paused, [1_100]);
    assert_eq!(after_reset, paused);
    assert_eq!(after_work.len(), 2, "{after_work:?}");
    Ok(())
}

#[test]
fn an_agent_stuck_on_one_status_is_nudged_once_and_stopped_a_window_later() -> TestResult {
    // Setup
    let (factory, agent) = implementing("")?;
    factory.pass(1_060)?;

    // Execute
    factory.pass(1_060 + 31 * 60)?;
    let nudged = factory.herdr.take_sent(&agent);
    factory.pass(1_060 + 32 * 60)?;
    let repeated = factory.herdr.take_sent(&agent);
    let still_open = factory.herdr.agent("implement");
    factory.pass(1_060 + 62 * 60)?;
    let stopped = factory.changes()?;

    // Assert
    assert!(nudged.len() == 1 && nudged[0].contains("stall watch"), "{nudged:?}");
    assert!(repeated.is_empty(), "{repeated:?}");
    assert_eq!(still_open, Some(agent.clone()));
    assert!(stopped.iter().any(|change| change.starts_with(&format!("#42/{agent} outcome"))), "{stopped:?}");
    Ok(())
}

#[test]
fn an_issue_the_tracker_kept_claimed_when_its_agent_was_stopped_is_released_on_a_later_pass() -> TestResult {
    // Setup
    let (factory, _) = implementing("")?;
    factory.pass(1_060)?;
    factory.pass(1_060 + 31 * 60)?;
    factory.app.tracker.refuse_claims(Some("HTTP 502"));

    // Execute
    let stopped = factory.pass(1_060 + 62 * 60)?;
    let after_refusal = factory.app.tracker.stage(42);
    factory.app.tracker.refuse_claims(None);
    factory.pass(1_060 + 63 * 60)?;
    let released = factory.app.tracker.stage(42);
    factory.app.tracker.change(42, |issue| issue.stage = Stage::InProgress);
    factory.pass(1_060 + 64 * 60)?;

    // Assert
    assert_eq!(stopped.stopped.len(), 1);
    assert_eq!(after_refusal, Some(Stage::InProgress));
    assert_eq!(released, Some(Stage::Triage));
    assert_eq!(factory.app.tracker.stage(42), Some(Stage::InProgress), "an issue claimed by hand stays claimed");
    Ok(())
}

#[test]
fn a_pull_request_closed_while_the_issues_could_not_be_listed_returns_its_issue_later() -> TestResult {
    // Setup
    let (factory, _) = implementing("")?;
    factory.app.open_pull_request(7, 42);
    factory.pass(1_060)?;
    factory.app.close_all(1_100);
    factory.app.tracker.refuse_listings(Some("HTTP 502"));
    let best_effort = PassContext { policy: ReadPolicy::BestEffort, ..PassContext::default() };

    // Execute
    factory.pass_with(1_120, &best_effort)?;
    factory.app.tracker.refuse_listings(None);
    let listed = factory.pass(1_180)?;

    // Assert
    assert_eq!(listed.moved_issues, [(factory.app.repo.clone(), IssueId::GitLab(42))]);
    Ok(())
}

#[test]
fn a_pull_request_closed_before_a_paused_pass_returns_its_issue_once_the_daemon_resumes() -> TestResult {
    // Setup
    let (factory, _) = implementing("")?;
    factory.app.open_pull_request(7, 42);
    factory.pass(1_060)?;
    factory.app.close_all(1_100);
    factory.ledger.set_daemon_polling_state(DaemonPollingState::Paused, 1_110)?;

    // Execute
    let paused = factory.pass(1_120)?;
    factory.ledger.set_daemon_polling_state(DaemonPollingState::Polling, 1_130)?;
    let resumed = factory.pass(1_180)?;

    // Assert
    assert_eq!(paused.moved_issues, []);
    assert_eq!(resumed.moved_issues, [(factory.app.repo.clone(), IssueId::GitLab(42))]);
    Ok(())
}

#[test]
fn the_aeon_hears_a_question_once_and_again_only_while_its_agent_still_waits() -> TestResult {
    // Setup
    let (factory, agent) = implementing("[aeon]\nwatch_minutes = 600\n")?;
    factory.herdr.turn(&agent, "idle");
    factory.specs.set_open_requests(vec![question(&agent, 1_000)])?;

    // Execute
    factory.pass(1_060)?;
    let asked = factory.herdr.take_sent("aeon");
    factory.pass(1_120)?;
    let repeated = factory.herdr.take_sent("aeon");
    factory.pass(1_000 + 31 * 60)?;
    let reminded = factory.herdr.take_sent("aeon");
    factory.herdr.close(&agent);
    factory.pass(1_000 + 61 * 60)?;
    let after_it_left = factory.herdr.take_sent("aeon");

    // Assert
    assert!(asked.len() == 1 && asked[0].contains("Which store holds it?"), "{asked:?}");
    assert!(repeated.is_empty(), "{repeated:?}");
    assert!(reminded.len() == 1 && reminded[0].starts_with("Unanswered for 31 minutes."), "{reminded:?}");
    assert!(after_it_left.is_empty(), "{after_it_left:?}");
    Ok(())
}

#[test]
fn a_pass_draws_the_dependency_graph() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    let dir = std::env::temp_dir().join(format!("egregore-pass-graph-{}", std::process::id()));

    // Execute
    factory.pass_with(1_000, &PassContext { graph_dir: Some(&dir), ..PassContext::default() })?;
    let drawing = std::fs::read_to_string(drawing_path(&dir, &factory.app.repo));
    std::fs::remove_dir_all(&dir)?;

    // Assert
    assert!(drawing?.contains("Load the manifest"));
    Ok(())
}
