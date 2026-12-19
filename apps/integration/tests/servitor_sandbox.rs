//! A servitor runs in bubblewrap with the files approved for it writable, and an approval restarts it so a new grant
//! takes effect in the same session.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egregore_factory_rules::environment::{AgentEnvironment, AgentsConfig};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AeonLaunchSpec, AgentLaunchSpec, AgentWork, HarnessCommandBuilder, HarnessLauncher, IssueId, RepoId, UsageLimit,
};
use egregore_swarm_runtime::herdr::{BoardSockets, HerdrAdapter};
use egregore_swarm_runtime::sandbox::{Sandbox, SandboxHost};
use support::{TempRepo, create_executable_script};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
type Grants = Arc<Mutex<Vec<String>>>;

/// Builds `claude --task`, and `claude --continue <message>` for a restart.
#[derive(Debug)]
struct PlainBuilder;

impl HarnessCommandBuilder for PlainBuilder {
    fn preflight(&self) -> Result<()> {
        Ok(())
    }

    fn build_agent_command(&self, _spec: &AgentLaunchSpec) -> Result<Vec<String>> {
        Ok(vec!["claude".to_owned(), "--task".to_owned()])
    }

    fn build_resumed_agent_command(&self, _spec: &AgentLaunchSpec, message: &str) -> Result<Vec<String>> {
        Ok(vec!["claude".to_owned(), "--continue".to_owned(), message.to_owned()])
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

/// A checkout whose `.agents/guardrails` guards `.github/workflows/`, with a fake `hc` that logs every call.
struct Lab {
    dir: TempRepo,
    calls: PathBuf,
}

impl Lab {
    fn new(prefix: &str) -> TestResult<Self> {
        let dir = TempRepo::new(prefix)?;
        dir.write(".agents/guardrails", ".github/workflows/\n")?;
        dir.write(".github/workflows/ci.yml", "on: push\n")?;
        dir.init_git_with_base("main")?;
        let calls = dir.path.join("hc-calls.log");
        create_executable_script(
            &dir.path,
            "hc",
            &format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$1\" in\n  get) echo '{{\"address\":\"t9\",\"status\":{{\"state\":\"working\"}}}}' ;;\n  run|kill|rm) ;;\n  *) echo '{{\"terminals\":[]}}' ;;\nesac\n",
                calls.display()
            ),
        )?;
        Ok(Self { dir, calls })
    }

    fn launcher(&self, grants: &Grants) -> HerdrAdapter {
        let home = self.dir.path.join("home");
        let host = SandboxHost {
            bwrap: Some(PathBuf::from("/usr/bin/bwrap")),
            runtime_dir: None,
            state_dir: home.join(".local/state/egregore"),
            broker_socket: home.join("broker.sock"),
            read_only: Vec::new(),
            writable: Vec::new(),
            locked: Vec::new(),
            masked: Vec::new(),
            home,
        };
        let grants = Arc::clone(grants);
        let sandbox =
            Sandbox::new(host, move |_agent| Ok(grants.lock().map_err(|err| Error::Config(err.to_string()))?.clone()));
        HerdrAdapter::with_bin(
            self.dir.path.join("hc").display().to_string(),
            Duration::from_secs(5),
            Duration::from_millis(10),
        )
        .with_command_builder(Arc::new(PlainBuilder))
        .with_board_sockets(BoardSockets::new(|agent| Ok(PathBuf::from(format!("/run/egregore/agents/{agent}.sock")))))
        .with_sandbox(sandbox)
    }

    fn agent(&self) -> TestResult<AgentLaunchSpec> {
        Ok(AgentLaunchSpec {
            name: "ldthmrgp".to_owned(),
            title: "#421: Board".to_owned(),
            heading: "(#421) Board".to_owned(),
            repo: RepoId::parse("acme/app")?,
            harness: "claude".to_owned(),
            model: String::new(),
            effort: String::new(),
            work: AgentWork::Implement(IssueId::GitHub(421)).to_work_ref(),
            worktree: self.dir.path.clone(),
            branch: "main".to_owned(),
            prompt: "Implement #421".to_owned(),
            cargo_target_dir: None,
            environment: AgentEnvironment::aeon_outside_projects(&AgentsConfig::new()).to_environment_bundle(),
            fingerprint: Fingerprint::parse("servitor-abc123").ok_or("fingerprint")?,
        })
    }

    fn calls(&self) -> TestResult<Vec<String>> {
        Ok(fs::read_to_string(&self.calls)?.lines().map(str::to_owned).collect())
    }
}

/// Returns whether `call` mounts `path` with `flag`, from the host path onto the same place.
fn mounts(call: &str, flag: &str, path: &Path) -> bool {
    let path = path.display();
    call.contains(&format!("{flag} {path} {path} "))
}

#[test]
fn a_servitor_runs_in_bubblewrap_with_its_guardrails_read_only() -> TestResult {
    // Setup
    let lab = Lab::new("sandboxed-launch")?;
    let launcher = lab.launcher(&Grants::default());

    // Execute
    launcher.launch(&lab.agent()?)?;

    // Assert
    let calls = lab.calls()?;
    let run = calls.iter().find(|call| call.starts_with("run ")).ok_or("no hc run")?;
    assert!(run.contains(" -- /usr/bin/bwrap --die-with-parent "), "{run}");
    assert!(mounts(run, "--ro-bind", &lab.dir.path.join(".github/workflows")), "{run}");
    assert!(mounts(run, "--ro-bind-try", Path::new("/run/egregore/agents/ldthmrgp.sock")), "{run}");
    assert!(run.ends_with(" -- env EGREGORE_BOARD_SOCKET=/run/egregore/agents/ldthmrgp.sock claude --task"), "{run}");
    Ok(())
}

#[test]
fn an_approval_restarts_the_servitor_in_its_session_with_the_file_writable() -> TestResult {
    // Setup
    let lab = Lab::new("sandboxed-restart")?;
    let grants = Grants::default();
    let launcher = lab.launcher(&grants);
    launcher.launch(&lab.agent()?)?;
    grants.lock().map_err(|err| err.to_string())?.push(".github/workflows/ci.yml".to_owned());

    // Execute
    launcher.restart("ldthmrgp", "xarillian approved your files")?;

    // Assert
    let calls = lab.calls()?;
    let verbs: Vec<&str> =
        calls.iter().filter_map(|call| call.split(' ').next()).filter(|verb| *verb != "get").collect();
    assert_eq!(verbs, ["run", "kill", "rm", "run"]);
    let restarted = calls.iter().rfind(|call| call.starts_with("run ")).ok_or("no restart")?;
    assert!(mounts(restarted, "--bind", &lab.dir.path.join(".github/workflows/ci.yml")), "{restarted}");
    assert!(restarted.ends_with(" claude --continue xarillian approved your files"), "{restarted}");
    Ok(())
}

#[test]
fn a_servitor_this_daemon_did_not_launch_cannot_restart() -> TestResult {
    // Setup
    let lab = Lab::new("sandboxed-unknown")?;
    let launcher = lab.launcher(&Grants::default());

    // Execute
    let restarted = launcher.restart("ldthmrgp", "approved");

    // Assert
    assert!(restarted.is_err_and(|err| err.to_string().contains("ldthmrgp was not launched by this daemon")));
    assert!(!lab.calls.exists(), "nothing was killed or started");
    Ok(())
}
