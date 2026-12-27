//! A servitor runs in bubblewrap with its guardrails read-only, in a terminal labelled with its worktree.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::support::TestResult;
use crate::support::{PlainBuilder, TempRepo, create_executable_script};
use egregore_factory_rules::environment::{AgentEnvironment, AgentsConfig};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{AgentLaunchSpec, AgentWork, HarnessLauncher, IssueId, RepoId};
use egregore_swarm_runtime::herdr::{BoardSockets, HerdrAdapter};
use egregore_swarm_runtime::sandbox::{Sandbox, SandboxHost};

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

    fn launcher(&self) -> HerdrAdapter {
        let home = self.dir.path.join("home");
        let host = SandboxHost {
            bwrap: Some(PathBuf::from("/usr/bin/bwrap")),
            systemd_run: None,
            runtime_dir: None,
            state_dir: home.join(".local/state/egregore"),
            memory_dir: home.join(".local/state/oneironautics"),
            broker_socket: home.join("broker/broker.sock"),
            read_only: Vec::new(),
            writable: Vec::new(),
            locked: Vec::new(),
            masked: Vec::new(),
            home,
        };
        let sandbox = Sandbox::new(host);
        HerdrAdapter::with_bin(
            self.dir.path.join("hc").display().to_string(),
            Duration::from_secs(5),
            Duration::from_millis(10),
        )
        .with_command_builder(Arc::new(PlainBuilder))
        .with_board_sockets(BoardSockets::new(|agent| {
            Ok(PathBuf::from(format!("/run/egregore/agents/{agent}/board.sock")))
        }))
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
    let launcher = lab.launcher();

    // Execute
    launcher.launch(&lab.agent()?)?;

    // Assert
    let calls = lab.calls()?;
    let run = calls.iter().find(|call| call.starts_with("run ")).ok_or("no hc run")?;
    assert!(run.contains(" -- /usr/bin/bwrap --die-with-parent "), "{run}");
    assert!(run.contains(&format!("--label egregore.worktree={} ", lab.dir.path.display())), "{run}");
    assert!(mounts(run, "--ro-bind", &lab.dir.path.join(".github/workflows")), "{run}");
    assert!(mounts(run, "--ro-bind-try", Path::new("/run/egregore/agents/ldthmrgp")), "{run}");
    assert!(
        run.ends_with(
            " -- env EGREGORE_BOARD_SOCKET=/run/egregore/agents/ldthmrgp/board.sock CARGO_INCREMENTAL=0 claude --task"
        ),
        "{run}"
    );
    Ok(())
}
