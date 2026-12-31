//! The launcher that integration tests share never reaches the real machine's egregore directories.

use crate::support;
use crate::support::{TempRepo, TestResult, create_executable_script};
use egregore_contracts::ContextLimit;
use egregore_factory_rules::environment::{AgentEnvironment, AgentsConfig};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{AgentLaunchSpec, AgentWork, HarnessLauncher, IssueId, LaunchRoom, RepoId};

#[test]
fn a_launcher_given_no_machine_writes_the_environment_beside_its_fake_hc() -> TestResult {
    // Setup
    let temp = TempRepo::new("test-machine")?;
    create_executable_script(
        &temp.path,
        "fake_hc.sh",
        "#!/bin/sh\ncase \"$1\" in\n  get) echo '{\"address\":\"t1\",\"status\":{\"state\":\"working\"}}' ;;\n  run|kill|rm) ;;\n  *) echo '{\"terminals\":[]}' ;;\nesac\n",
    )?;
    let launcher = support::fake_hc_launcher(&temp.path.join("fake_hc.sh"));
    let spec = AgentLaunchSpec {
        name: "ldthmrgp".to_owned(),
        title: "#522: Tests".to_owned(),
        heading: "(#522) Tests".to_owned(),
        repo: RepoId::parse("acme/app")?,
        harness: "claude".to_owned(),
        model: String::new(),
        effort: String::new(),
        context_limit: ContextLimit::Default,
        work: AgentWork::Implement(IssueId::GitHub(522)).to_work_ref(),
        worktree: temp.path.clone(),
        branch: "main".to_owned(),
        prompt: "Implement #522".to_owned(),
        shared_target_dir: None,
        environment: AgentEnvironment::aeon_outside_projects(&AgentsConfig::new()).to_environment_bundle(),
        fingerprint: Some(Fingerprint::parse("servitor-abc123").ok_or("fingerprint")?),
        issue: None,
        resume: None,
        room: LaunchRoom::Servitor,
    };

    // Execute
    launcher.launch(&spec)?;

    // Assert
    assert!(temp.path.join("xdg-state/egregore/environments").is_dir());
    Ok(())
}
