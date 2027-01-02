//! What `egregore status` shows of the issues past the queue.

use egregore_factory_rules::ports::{DaemonPollingState, LedgerStore as _, Stage};
use egregore_factory_workflows::status::collect_status;

use crate::mentions::{reply_on_thread_about, resting_in_other};
use crate::world::{Factory, TestResult, project_lines, red};

/// Returns the lines of the section that `heading` opens for `repo`.
fn section(lines: &[String], repo: &str, heading: &str) -> Vec<String> {
    let mut after = project_lines(lines, repo).skip_while(|line| !line.starts_with(&format!("  {heading}")));
    let opening = after.next().filter(|line| line.ends_with(": none")).cloned();
    opening.into_iter().chain(after.take_while(|line| line.starts_with("    ")).cloned()).collect()
}

#[test]
fn status_shows_each_issue_past_the_queue_and_what_it_waits_for() -> TestResult {
    // Setup
    let factory = Factory::new("", "[queue]\nlabels = [\"factory\"]\n")?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no implementation agent")?;
    factory.herdr.turn(&agent, "idle");
    factory.app.open_pull_request(7, 42);
    factory.app.file(43, "Watch the manifest");

    // Execute
    let status = collect_status(&factory.config, &factory.projects(), &factory.deps(), 14, 1_060)?;
    let lines = status.lines();

    // Assert
    let in_progress = section(&lines, "acme/app", "In progress");
    assert_eq!(in_progress, ["    #42 Load the manifest: pull request; waits on egregore: CI"]);
    assert_eq!(section(&lines, "acme/other", "In progress"), ["  In progress: none"]);
    let agents = section(&lines, "acme/app", "Agents");
    let resting =
        |line: &String| line.starts_with("    #42 in ") && line.ends_with("; waits on egregore: CI; holds no slot");
    assert!(agents.len() == 1 && agents.iter().all(resting), "{agents:?}");
    let queue = "  Queue for acme/app: 1 open issue passes the filter.".to_owned();
    assert!(lines.contains(&queue), "{lines:?}");
    Ok(())
}

#[test]
fn status_calls_an_issue_stalled_only_when_egregore_started_an_agent_on_it_that_is_gone() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no implementation agent")?;
    factory.herdr.close(&agent);
    factory.app.file(43, "Watch the manifest");
    factory.app.tracker.change(43, |issue| issue.stage = Stage::InProgress);

    // Execute
    let status = collect_status(&factory.config, &factory.projects(), &factory.deps(), 14, 1_060)?;
    let lines = status.lines();

    // Assert
    let stalled = section(&lines, "acme/app", "Stalled");
    let [lost] = &stalled[..] else { return Err(format!("{stalled:?}").into()) };
    assert!(lost.starts_with("    #42 Load the manifest: egregore started it, but no agent runs it"), "{lost}");
    let not_in_progress = section(&lines, "acme/app", "Not in progress");
    assert_eq!(not_in_progress, ["    #43 Watch the manifest: no agent is working on it"]);
    Ok(())
}

#[test]
fn status_does_not_call_an_issue_waiting_on_spec_review_stalled_after_its_spec_agent_ends() -> TestResult {
    // Setup
    let (factory, agent) = crate::spec_stage::submitted_under("", "[spec]\nenabled = true\napproval = \"operator\"\n")?;
    factory.herdr.close(&agent);

    // Execute
    let status = collect_status(&factory.config, &factory.projects(), &factory.deps(), 14, 1_060)?;
    let lines = status.lines();

    // Assert
    assert_eq!(section(&lines, "acme/app", "Stalled"), ["  Stalled: none"]);
    assert_eq!(
        section(&lines, "acme/app", "In progress"),
        ["    #42 Load the manifest: spec review; waits on the operator: its spec waits for the operator's verdict"]
    );
    Ok(())
}

#[test]
fn status_says_that_a_due_issue_waits_for_the_operator_to_resume_a_paused_daemon() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.pass(1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no implementation agent")?;
    let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
    factory.herdr.turn(&agent, "idle");
    factory.app.open_pull_request(7, 42);
    factory.app.rewrite_all("egregore/issue-42", &fingerprint.marker());
    factory.app.forge.finish_ci(&red());
    factory.ledger.set_daemon_polling_state(DaemonPollingState::Paused, 2_000)?;
    let past_the_repair_delay = 3_000;

    // Execute
    let status = collect_status(&factory.config, &factory.projects(), &factory.deps(), 14, past_the_repair_delay)?;

    // Assert
    let in_progress = section(&status.lines(), "acme/app", "In progress");
    let waits = |line: &String| line.contains("waits on the operator: the daemon is not polling");
    assert!(in_progress.iter().any(waits), "{in_progress:?}");
    Ok(())
}

#[test]
fn status_looks_up_a_mention_that_a_paused_daemon_would_deliver_to_an_agent_in_another_project() -> TestResult {
    // Setup
    let (factory, _agent) = resting_in_other()?;
    reply_on_thread_about(&factory, Some("acme/app#3"), 1, &["issue-42"])?;
    factory.ledger.set_daemon_polling_state(DaemonPollingState::Paused, 1_030)?;

    // Execute
    let status = collect_status(&factory.config, &factory.projects(), &factory.deps(), 14, 1_060)?;

    // Assert
    let in_progress = section(&status.lines(), "acme/other", "In progress");
    let waits = |line: &String| line.contains("waits on the operator: the daemon is not polling");
    assert!(in_progress.iter().any(waits), "{in_progress:?}");
    Ok(())
}

#[test]
fn status_says_how_long_agents_are_at_their_memory_limit_only_while_they_are() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    let memory_lines = |since: Option<u64>| -> TestResult<Vec<String>> {
        factory.runtime.read_memory_limit([since]);
        let status = collect_status(&factory.config, &factory.projects(), &factory.deps(), 14, 1_180)?;
        Ok(status.lines().into_iter().filter(|line| line.starts_with("Agent memory")).collect())
    };

    // Execute
    let at_limit = memory_lines(Some(1_000))?;
    let below = memory_lines(None)?;

    // Assert
    assert_eq!(at_limit, ["Agent memory: at the shared limit for 3m, so no agent starts"]);
    assert_eq!(below, Vec::<String>::new());
    Ok(())
}
