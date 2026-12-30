//! Copies compiled dependencies between worktrees through the `start` and `stop` hooks, as each harness runs them.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use egregore_contracts::{SHARED_TARGET_ENV, WorktreeManager as _};
use egregore_swarm_runtime::agent_slice::Shares;
use egregore_swarm_runtime::sandbox::{AgentRoom, Sandbox, SandboxHost};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use egregore_test_support::git::TempRepo;

use crate::isolated;
use crate::sandbox_restart::on_path;

const UNIT: &str = "serde-0123456789abcdef";
const LOCKFILE: &str = "[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry\"\n";

/// Makes a project at `app` whose worktree `one` has compiled [`UNIT`], and whose worktree `two` has compiled nothing.
fn project(prefix: &str) -> io::Result<(TempRepo, [PathBuf; 2])> {
    let home = TempRepo::new(prefix)?;
    home.write("app/.agents/egregore.toml", "default_branch = \"main\"\n")?;
    home.write("app/Cargo.lock", LOCKFILE)?;
    let git = |args: &[&str]| home.git(&[&["-C", "app"], args].concat());
    git(&["init", "--quiet", "--initial-branch=main"])?;
    git(&["add", "--all"])?;
    git(&["commit", "--quiet", "-m", "base"])?;
    for worktree in ["one", "two"] {
        git(&["worktree", "add", "--quiet", &format!(".agents/worktrees/{worktree}")])?;
    }
    let profile = "app/.agents/worktrees/one/target/debug";
    home.write(&format!("{profile}/.fingerprint/{UNIT}/lib-serde"), "0123456789abcdef")?;
    home.write(&format!("{profile}/.fingerprint/{UNIT}/lib-serde.json"), "{}")?;
    home.write(&format!("{profile}/deps/libserde-0123456789abcdef.rlib"), "compiled")?;
    let worktrees = ["one", "two"].map(|name| home.path.join("app/.agents/worktrees").join(name));
    Ok((home, worktrees))
}

fn has_unit(worktree: &Path) -> bool {
    worktree.join("target/debug/.fingerprint").join(UNIT).join("lib-serde").is_file()
        && worktree.join("target/debug/deps/libserde-0123456789abcdef.rlib").is_file()
}

/// Runs `command` with the payload that a harness sends for a session in `worktree`.
fn answer(command: &mut Command, worktree: &Path) -> io::Result<Output> {
    let mut hook = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    if let Some(mut stdin) = hook.stdin.take() {
        stdin.write_all(serde_json::json!({ "cwd": worktree }).to_string().as_bytes())?;
    }
    hook.wait_with_output()
}

#[test]
fn an_agent_on_any_harness_starts_with_the_dependencies_that_another_compiled_by_its_stop() -> io::Result<()> {
    for harness in ["claude", "antigravity", "pi"] {
        // Setup
        let (home, [one, two]) = project(&format!("units-{harness}"))?;
        let shared = LocalWorktreeManager.shared_target_dir(&one).map_err(io::Error::other)?;
        let hook = |event: &str, worktree: &Path| {
            let mut command = isolated::egregore(&home.path);
            answer(command.args(["hook", harness, event]).env(SHARED_TARGET_ENV, &shared), worktree)
        };

        // Execute
        let stop = hook("stop", &one)?;
        let start = hook("start", &two)?;

        // Assert
        assert!(stop.status.success() && stop.stderr.is_empty(), "{harness}: {stop:?}");
        assert!(start.status.success() && start.stderr.is_empty(), "{harness}: {start:?}");
        assert!(has_unit(&two), "{harness}");
    }
    Ok(())
}

#[test]
fn an_agent_without_a_shared_directory_starts_with_nothing_compiled() -> io::Result<()> {
    // Setup
    let (home, [one, two]) = project("units-off")?;

    // Execute
    for (event, worktree) in [("stop", &one), ("start", &two)] {
        answer(isolated::egregore(&home.path).args(["hook", "claude", event]), worktree)?;
    }

    // Assert
    assert!(!two.join("target").exists());
    assert!(!home.path.join("app/.agents/target").exists());
    Ok(())
}

#[test]
fn an_agent_starts_and_stops_when_its_dependencies_cannot_be_shared() -> io::Result<()> {
    // Setup
    let (home, [one, _]) = project("units-broken")?;
    let shared = home.path.join("a-file");
    fs::write(&shared, "")?;

    // Execute
    let [start, stop] = ["start", "stop"].map(|event| {
        let mut command = isolated::egregore(&home.path);
        answer(command.args(["hook", "claude", event]).env(SHARED_TARGET_ENV, &shared), &one)
    });
    let (start, stop) = (start?, stop?);

    // Assert
    assert!(start.status.success() && stop.status.success(), "{start:?} {stop:?}");
    let said = String::from_utf8_lossy(&stop.stderr);
    assert!(said.contains("not every compiled dependency was shared"), "{said}");
    Ok(())
}

#[test]
fn a_sandboxed_agent_writes_to_the_shared_directory() -> io::Result<()> {
    // Setup
    let Some(bwrap) = on_path("bwrap") else {
        return Ok(());
    };
    let (home, [one, two]) = project("units-sandbox")?;
    let shared = LocalWorktreeManager.shared_target_dir(&one).map_err(io::Error::other)?;
    let binary = Path::new(env!("CARGO_BIN_EXE_egregore"));
    let sandbox = Sandbox::new(SandboxHost {
        bwrap: Some(bwrap),
        systemd_run: None,
        slice_shares: Shares::default(),
        runtime_dir: None,
        state_dir: home.path.join(".local/state/egregore"),
        memory_dir: home.path.join(".local/state/oneironautics"),
        broker_socket: home.path.join("broker/broker.sock"),
        read_only: vec![binary.to_path_buf()],
        writable: Vec::new(),
        locked: Vec::new(),
        masked: Vec::new(),
        home: home.path.clone(),
    });
    let hook = |event: &str, worktree: &Path| {
        let room =
            AgentRoom { worktree, checkout: &home.path.join("app"), shared_target: Some(&shared), board_socket: None };
        let argv = sandbox.wrap(&room).map_err(io::Error::other)?;
        let mut command = isolated::binary("timeout", &home.path);
        command.arg("60").args(argv).arg(binary).args(["hook", "claude", event]);
        answer(command.env(SHARED_TARGET_ENV, &shared), worktree)
    };

    // Execute
    let stop = hook("stop", &one)?;
    let start = hook("start", &two)?;

    // Assert
    assert!(stop.status.success() && stop.stderr.is_empty(), "{stop:?}");
    assert!(start.status.success() && start.stderr.is_empty(), "{start:?}");
    assert!(has_unit(&two));
    Ok(())
}
