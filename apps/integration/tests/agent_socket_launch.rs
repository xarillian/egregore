//! A launched agent receives its own `divining` socket through `EGREGORE_BOARD_SOCKET`, and the daemon's own
//! `egregore` first on its `PATH`.

mod support;

use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use egregore_factory_rules::environment::{AgentEnvironment, AgentsConfig};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AeonLaunchSpec, AgentLaunchSpec, AgentWork, HarnessCommandBuilder, HarnessLauncher, IssueId, RepoId, UsageLimit,
};
use egregore_swarm_runtime::herdr::{BoardSockets, HerdrAdapter};
use support::{TempRepo, create_executable_script};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Builds `claude --task` for every agent.
#[derive(Debug)]
struct PlainBuilder;

impl HarnessCommandBuilder for PlainBuilder {
    fn preflight(&self) -> Result<()> {
        Ok(())
    }

    fn build_agent_command(&self, _spec: &AgentLaunchSpec) -> Result<Vec<String>> {
        Ok(vec!["claude".to_owned(), "--task".to_owned()])
    }

    fn build_aeon_command(&self, _spec: &AeonLaunchSpec) -> Result<Vec<String>> {
        Ok(vec!["claude".to_owned()])
    }

    fn looks_rate_limited(&self, _text: &str) -> bool {
        false
    }

    fn usage_limit_on_screen(&self, _screen: &str, _rested_at: u64) -> Option<UsageLimit> {
        None
    }
}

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

/// A fake `hc` that appends each `hc run` command line to `runs`, reports a working terminal, and lists none.
fn fake_hc(dir: &TempRepo, runs: &std::path::Path) -> TestResult {
    create_executable_script(
        &dir.path,
        "hc",
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n  run) echo \"$@\" >> '{}' ;;\n  get) echo '{{\"address\":\"t9\",\"status\":{{\"state\":\"working\"}}}}' ;;\n  *) echo '{{\"terminals\":[]}}' ;;\nesac\n",
            runs.display()
        ),
    )?;
    Ok(())
}

fn launcher(dir: &TempRepo) -> HerdrAdapter {
    HerdrAdapter::with_bin(dir.path.join("hc").display().to_string(), Duration::from_secs(5), Duration::from_millis(10))
        .with_command_builder(Arc::new(PlainBuilder))
        .with_board_sockets(BoardSockets::new(|agent_id| {
            Ok(PathBuf::from(format!("/run/egregore/agents/{agent_id}.sock")))
        }))
}

#[test]
fn the_aeon_starts_with_its_own_socket_too() -> TestResult {
    // Setup
    let dir = TempRepo::new("aeon-socket-launch")?;
    let runs = dir.path.join("runs.log");
    fake_hc(&dir, &runs)?;
    let aeon = AeonLaunchSpec {
        name: "aeon".to_owned(),
        heading: "Aeon".to_owned(),
        harness: "claude".to_owned(),
        model: String::new(),
        mode: None,
        effort: String::new(),
        cwd: dir.path.clone(),
        prompt: "Watch".to_owned(),
        environment: AgentEnvironment::aeon_outside_projects(&AgentsConfig::new()).to_environment_bundle(),
    };

    // Execute
    launcher(&dir).launch_aeon(&aeon)?;

    // Assert
    let run = fs::read_to_string(&runs)?;
    assert!(run.trim_end().ends_with("-- env EGREGORE_BOARD_SOCKET=/run/egregore/agents/aeon.sock claude"), "{run}");
    Ok(())
}

#[test]
fn an_agent_starts_with_the_socket_minted_for_its_name() -> TestResult {
    // Setup
    let dir = TempRepo::new("agent-socket-launch")?;
    let runs = dir.path.join("runs.log");
    create_executable_script(
        &dir.path,
        "hc",
        &format!(
            "#!/bin/sh
case \"$1\" in
  run) echo \"$@\" >> '{}' ;;
  get) echo '{{\"address\":\"t9\",\"status\":{{\"state\":\"working\"}}}}' ;;
  *) echo '{{\"terminals\":[]}}' ;;
esac
",
            runs.display()
        ),
    )?;
    let minted = Arc::new(std::sync::Mutex::new(Vec::new()));
    let minted_by = Arc::clone(&minted);
    let launcher = HerdrAdapter::with_bin(
        dir.path.join("hc").display().to_string(),
        Duration::from_secs(5),
        Duration::from_millis(10),
    )
    .with_command_builder(Arc::new(PlainBuilder))
    .with_board_sockets(BoardSockets::new(move |agent_id| {
        minted_by
            .lock()
            .map_err(|err| egregore_factory_rules::error::Error::Config(err.to_string()))?
            .push(agent_id.to_owned());
        Ok(PathBuf::from(format!("/run/egregore/agents/{agent_id}.sock")))
    }));

    // Execute
    launcher.launch(&agent()?)?;

    // Assert
    assert_eq!(*minted.lock().map_err(|err| err.to_string())?, ["ldthmrgp"]);
    let run = fs::read_to_string(&runs)?;
    assert!(
        run.trim_end().ends_with("-- env EGREGORE_BOARD_SOCKET=/run/egregore/agents/ldthmrgp.sock claude --task"),
        "{run}"
    );
    Ok(())
}

#[test]
fn an_agent_finds_the_daemons_own_egregore_first_on_its_path() -> TestResult {
    // Setup
    let dir = TempRepo::new("own-egregore-launch")?;
    let runs = dir.path.join("runs.log");
    fake_hc(&dir, &runs)?;
    let launcher = launcher(&dir).with_egregore(&dir.path.join("build").join("egregore"))?;

    // Execute
    launcher.launch(&agent()?)?;

    // Assert
    let run = fs::read_to_string(&runs)?;
    assert!(run.contains("-- env EGREGORE_BOARD_SOCKET=/run/egregore/agents/ldthmrgp.sock PATH="), "{run}");
    let path = run.split_whitespace().find_map(|word| word.strip_prefix("PATH=")).ok_or("no PATH")?;
    assert_eq!(env::split_paths(path).next(), Some(dir.path.join("build")));
    Ok(())
}
