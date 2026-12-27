//! What the daemon learns from Herdr when an agent does not start, or when `hc` cannot describe a terminal it lists.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use egregore_factory_rules::environment::{AgentEnvironment, AgentsConfig};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{AgentLaunchSpec, AgentWork, HarnessLauncher, IssueId, RepoId};
use egregore_swarm_runtime::herdr::HerdrAdapter;

use crate::support::{PlainBuilder, TempRepo, TestResult, create_executable_script};

fn agent() -> TestResult<AgentLaunchSpec> {
    Ok(AgentLaunchSpec {
        name: "ldthmrgp".to_owned(),
        title: "#421: Board".to_owned(),
        heading: "(#421) Board".to_owned(),
        repo: RepoId::parse("acme/app")?,
        harness: "claude".to_owned(),
        model: String::new(),
        effort: String::new(),
        work: AgentWork::Implement(IssueId::GitHub(421)).to_work_ref(),
        worktree: PathBuf::from("/wt/issue-421"),
        branch: "egregore/issue-421".to_owned(),
        prompt: "Implement #421".to_owned(),
        cargo_target_dir: None,
        environment: AgentEnvironment::aeon_outside_projects(&AgentsConfig::new()).to_environment_bundle(),
        fingerprint: Fingerprint::parse("servitor-abc123").ok_or("fingerprint")?,
    })
}

/// Returns a launcher over a fake `hc` that lists terminal `t9`, runs `get` when asked for its details, and logs
/// each terminal it removes to `removed`.
fn launcher(dir: &TempRepo, get: &str) -> TestResult<HerdrAdapter> {
    let script = format!(
        r#"#!/bin/sh
case "$1" in
  ls) echo '{{"terminals":[{{"address":"t9","name":"ldthmrgp","cwd":"/wt","state":"live","status":"working"}}]}}' ;;
  get) {get} ;;
  rm) echo "$2" >> '{}/removed' ;;
  *) ;;
esac
"#,
        dir.path.display()
    );
    create_executable_script(&dir.path, "hc", &script)?;
    let hc = dir.path.join("hc").display().to_string();
    Ok(HerdrAdapter::with_bin(hc, Duration::from_millis(200), Duration::from_millis(10))
        .with_command_builder(Arc::new(PlainBuilder)))
}

#[test]
fn an_agent_that_does_not_start_is_an_error_with_its_last_state_and_leaves_no_terminal() -> TestResult {
    // Setup
    let states = [
        ("error", "bad flag", "terminal ldthmrgp failed to start: bad flag"),
        ("blocked", "Sign in to continue", "was last `blocked Sign in to continue`"),
    ];

    for (state, message, expected) in states {
        let dir = TempRepo::new("agent-not-started")?;
        let get = format!(r#"echo '{{"address":"t9","status":{{"state":"{state}","msg":"{message}"}}}}'"#);

        // Execute
        let launched = launcher(&dir, &get)?.launch(&agent()?);

        // Assert
        let refusal = launched.err().ok_or(state)?.to_string();
        assert!(refusal.contains(expected), "{refusal}");
        assert_eq!(fs::read_to_string(dir.path.join("removed"))?.lines().count(), 1, "{state}");
    }
    Ok(())
}

#[test]
fn a_listing_fails_when_a_terminal_cannot_be_read_and_leaves_out_one_that_closed() -> TestResult {
    // Setup
    let dir = TempRepo::new("unreadable-terminal")?;
    let closed = r#"echo '{"error":{"kind":"not_found","message":"no terminal"}}'; exit 3"#;

    // Execute
    let unreadable = launcher(&dir, "echo 'herdr is restarting' >&2; exit 1")?.list_terminals();
    let after_closing = launcher(&dir, closed)?.list_terminals()?;

    // Assert
    assert!(unreadable.is_err_and(|err| err.to_string().contains("herdr is restarting")));
    assert_eq!(after_closing, []);
    Ok(())
}
