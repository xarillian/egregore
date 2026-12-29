//! What `egregore status` shows of the issues past the queue.

use egregore_factory_rules::ports::{DaemonPollingState, LedgerStore as _};
use egregore_factory_workflows::status::collect_status;

use crate::world::{Factory, TestResult, red};

/// Returns the lines of the section that `heading` opens for `repo`.
fn section(lines: &[String], repo: &str, heading: &str) -> Vec<String> {
    let project = lines.iter().skip_while(|line| !line.starts_with(&format!("{repo} (")));
    let mut after = project.skip_while(|line| !line.starts_with(&format!("  {heading}")));
    let opening = after.next().filter(|line| line.ends_with(": none")).cloned();
    opening.into_iter().chain(after.take_while(|line| line.starts_with("    ")).cloned()).collect()
}

#[test]
fn status_shows_each_issue_past_the_queue_and_what_it_waits_for() -> TestResult {
    // Setup
    let factory = Factory::new("", "[pickup]\nlabels = [\"factory\"]\n")?;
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
    let pickup = "  Pickup for acme/app: 1 open issue passes the filter.".to_owned();
    assert!(lines.contains(&pickup), "{lines:?}");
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
