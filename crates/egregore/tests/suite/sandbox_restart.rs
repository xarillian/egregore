//! A sandboxed agent keeps its board and its credentials when the daemon restarts and binds its sockets again.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use egregore_factory_rules::secrets::Credential;
use egregore_swarm_runtime::build_stamp::BuildStamp;
use egregore_swarm_runtime::sandbox::{AgentRoom, Sandbox, SandboxHost};
use egregore_swarm_runtime::secrets::broker::{self, Serving, Startup};
use egregore_test_support::temp_socket_dir;

use crate::board_agent_socket::{issue_checkout, serve_agent};
use crate::isolated;

/// Asks for a credential and reads the board into the file `$1`, then says so by creating `$1.done`.
const ASK: &str = r#"
ask() { { egregore token linear; egregore divine list; } > "$1" 2>&1; touch "$1.done"; }
until_exists() { until [ -e "$1" ]; do sleep 0.02; done; }
ask before
until_exists stopped; ask down
until_exists restarted; ask after
ls -R "$XDG_RUNTIME_DIR" > visible
"#;

fn on_path(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(program)).find(|path| path.is_file())
}

/// Serves `key` as the Linear credential at `socket`.
fn serve_credential(socket: &Path, key: &'static str) -> io::Result<Serving> {
    let build = BuildStamp::current().map_err(io::Error::other)?;
    let issue = Box::new(move |_: Credential| Ok(key.to_owned()));
    broker::serve(socket, issue, &Startup { warnings: &[], build: &build }).map_err(io::Error::other)
}

fn wait_for(path: &Path) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !path.exists() {
        if Instant::now() > deadline {
            return Err(io::Error::other(format!("{} never appeared", path.display())));
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[test]
fn a_sandboxed_agent_reaches_the_sockets_a_restarted_daemon_binds() -> io::Result<()> {
    // Setup
    let Some(bwrap) = on_path("bwrap") else {
        return Ok(());
    };
    let home = temp_socket_dir("restart");
    let checkout = issue_checkout(&home)?;
    let sockets = home.join(".run/egregore");
    let (board, credentials) = (sockets.join("agents/ldthmrgp/board.sock"), sockets.join("broker/broker.sock"));
    let db = home.join("board/egregore.db");
    fs::create_dir_all(home.join("board"))?;
    fs::create_dir_all(sockets.join("agents/other"))?;
    for operator_socket in ["divining.sock", "factory.sock"] {
        fs::write(sockets.join(operator_socket), "")?;
    }
    let binary_dir = Path::new(env!("CARGO_BIN_EXE_egregore")).parent().ok_or_else(|| io::Error::other("no dir"))?;
    let sandbox = Sandbox::new(SandboxHost {
        bwrap: Some(bwrap),
        systemd_run: None,
        slice_shares: egregore_swarm_runtime::agent_slice::Shares::default(),
        runtime_dir: Some(home.join(".run")),
        state_dir: home.join(".local/state/egregore"),
        memory_dir: home.join(".local/state/oneironautics"),
        broker_socket: credentials.clone(),
        read_only: vec![binary_dir.to_path_buf()],
        writable: Vec::new(),
        locked: Vec::new(),
        masked: Vec::new(),
        home: home.clone(),
    });
    let room = AgentRoom { worktree: &checkout, checkout: &checkout, shared_target: None, board_socket: Some(&board) };
    let argv = sandbox.wrap(&room).map_err(io::Error::other)?;

    // Execute
    let first_key = serve_credential(&credentials, "lin_first")?;
    let (stop, first_board) = serve_agent(&db, &board, "ldthmrgp")?;
    let path =
        std::env::join_paths([binary_dir, Path::new("/usr/bin"), Path::new("/bin")]).map_err(io::Error::other)?;
    let mut agent: Command = isolated::binary("timeout", &home);
    agent.arg("60").args(argv).args(["sh", "-c", ASK]).env("EGREGORE_BOARD_SOCKET", &board);
    let mut agent = agent.env("PATH", path).env_remove("LINEAR_API_KEY").spawn()?;
    wait_for(&checkout.join("before.done"))?;
    drop(first_key);
    stop.send(()).map_err(|()| io::Error::other("the board stopped early"))?;
    first_board.join().map_err(|_panic| io::Error::other("the board panicked"))?;
    fs::write(checkout.join("stopped"), "")?;
    wait_for(&checkout.join("down.done"))?;
    let second_key = serve_credential(&credentials, "lin_second")?;
    let (stop, second_board) = serve_agent(&db, &board, "ldthmrgp")?;
    fs::write(checkout.join("restarted"), "")?;
    let ended = agent.wait()?;
    stop.send(()).map_err(|()| io::Error::other("the board stopped early"))?;
    second_board.join().map_err(|_panic| io::Error::other("the board panicked"))?;
    drop(second_key);

    // Assert
    let read = |name: &str| fs::read_to_string(checkout.join(name));
    let (before, down, after, visible) = (read("before")?, read("down")?, read("after")?, read("visible")?);
    assert!(ended.success(), "{ended}");
    assert!(before.contains("lin_first") && !before.contains("no daemon answers"), "{before}");
    assert_eq!(down.matches("no daemon answers").count(), 2, "{down}");
    assert!(after.contains("lin_second") && !after.contains("no daemon answers"), "{after}");
    assert!(visible.contains("board.sock") && visible.contains("broker.sock"), "{visible}");
    for hidden in ["other", "divining.sock", "factory.sock"] {
        assert!(!visible.contains(hidden), "{hidden}: {visible}");
    }
    drop(fs::remove_dir_all(&home));
    Ok(())
}
