//! `egregore daemon pause`, `stop`, `resume`, `end-cooldown`, `quit`, and `log`, with and without a daemon that serves `swarm.sock`,
//! and `egregore status` against one.

use crate::isolated;
use crate::support::write_stand_in;
use std::fs;
use std::io::{self, BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use egregore_contracts::xdg::SWARM_SOCKET_ENV;
use egregore_contracts::{DaemonPollingState, LogBlock, LogRecord, LogTone, SwarmRuntimeState as _};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::ports::LedgerStore as _;
use egregore_swarm_core::{InMemorySwarmState, SwarmCapability, SwarmGrants};
use egregore_swarm_runtime::daemon_log::LogHub;
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_server::{AgentSwarmIdentity, SwarmHandle, spawn_agent_swarm_uds_server, spawn_swarm_uds_server};
use egregore_test_support::write_executable;
use tokio::sync::oneshot;
use tokio::task::LocalSet;

fn scratch_home(label: &str) -> io::Result<PathBuf> {
    let home = std::env::temp_dir().join(format!("egregore-daemon-control-{label}-{}", std::process::id()));
    drop(fs::remove_dir_all(&home));
    fs::create_dir_all(home.join(".run/egregore"))?;
    Ok(home)
}

/// One working implementation agent in `t3`. Each message sent to it lands in `bin/sent`.
const FAKE_HC: &str = r#"dir=$(dirname "$0")
case "$1" in
  ls) echo '{"terminals":[{"address":"t3","cwd":"/tmp","status":"working","labels":{"egregore.stage":"implement","egregore.issue":"7","egregore.repo":"acme/widgets","egregore.harness":"claude"}}]}' ;;
  send) echo "$2 $3" >> "$dir/sent" ;;
esac
"#;

/// Returns `egregore` run under `home` with a fake `hc` on its `PATH`, so it never reaches the machine's agents.
fn egregore_with_fake_hc(home: &Path) -> io::Result<Command> {
    write_stand_in(&home.join("bin/hc"), FAKE_HC)?;
    let mut command = isolated::egregore(home);
    command.env("PATH", format!("{}:/usr/bin:/bin", home.join("bin").display()));
    Ok(command)
}

/// What the served daemon holds: its polling state, its log, its shutdown signal, and the agents it was asked to
/// resume.
#[derive(Clone)]
struct Daemon {
    state: InMemorySwarmState,
    log_hub: Arc<LogHub>,
    shutdown: ShutdownSignal,
    resumed: Arc<Mutex<Vec<String>>>,
}

impl Daemon {
    fn new() -> Self {
        Self {
            state: InMemorySwarmState::new(),
            log_hub: Arc::new(LogHub::default()),
            shutdown: ShutdownSignal::detached(),
            resumed: Arc::default(),
        }
    }

    fn swarm_handle(self) -> SwarmHandle {
        SwarmHandle { state: self.state, log_hub: self.log_hub, shutdown: self.shutdown, ..SwarmHandle::idle() }
    }
}

/// Serves `swarm.sock` under `home` for `daemon` until the returned sender is dropped or fired.
fn serve_swarm(home: &Path, daemon: Daemon) -> io::Result<(oneshot::Sender<()>, thread::JoinHandle<()>)> {
    let socket = home.join(".run/egregore/swarm.sock");
    let (stop, stopped) = oneshot::channel::<()>();
    let (ready, is_ready) = mpsc::channel();
    let join = thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(err) => return drop(ready.send(Err(err.to_string()))),
        };
        LocalSet::new().block_on(&runtime, async move {
            let resumed = Arc::clone(&daemon.resumed);
            let cooling = daemon.state.clone();
            let handle = SwarmHandle {
                end_cooldown: Some(Arc::new(move |harness| Ok(!cooling.end_cooldowns(harness, 100)?.is_empty()))),
                resume_agent: Some(Arc::new(move |agent| {
                    let mut resumed =
                        resumed.lock().map_err(|err| egregore_contracts::Error::Ipc(format!("poisoned: {err}")))?;
                    resumed.push(agent.to_owned());
                    Ok(())
                })),
                ..daemon.swarm_handle()
            };
            let server = match spawn_swarm_uds_server(&socket, handle) {
                Ok(server) => server,
                Err(err) => return drop(ready.send(Err(err.to_string()))),
            };
            drop(ready.send(Ok(())));
            drop(stopped.await);
            server.shutdown().await;
        });
    });
    is_ready.recv_timeout(Duration::from_secs(10)).map_err(io::Error::other)?.map_err(io::Error::other)?;
    Ok((stop, join))
}

fn wait_for(state: &InMemorySwarmState, wanted: DaemonPollingState) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if state.polling_state().is_ok_and(|now| now == wanted) {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn daemon_pause_reaches_the_live_daemon_at_once() -> io::Result<()> {
    // Setup
    let home = scratch_home("live")?;
    let daemon = Daemon::new();
    let state = daemon.state.clone();
    state.set_polling_state(DaemonPollingState::Polling).map_err(io::Error::other)?;
    let (stop, join) = serve_swarm(&home, daemon)?;
    let ledger = home.join("egregore.db").display().to_string();

    // Execute
    let paused = isolated::egregore(&home).args(["daemon", "pause", "--ledger", &ledger]).output()?;
    let daemon_paused = wait_for(&state, DaemonPollingState::Paused);

    // Assert
    assert!(paused.status.success(), "{}", String::from_utf8_lossy(&paused.stderr));
    assert!(daemon_paused, "the daemon's own state is paused");
    stop.send(()).map_err(|()| io::Error::other("the swarm server stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the swarm server panicked"))?;
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn status_shows_a_cooldown_only_the_running_daemon_holds() -> io::Result<()> {
    // Setup
    let home = scratch_home("cooldown")?;
    let daemon = Daemon::new();
    daemon.state.set_harness_cooldown("claude", 200).map_err(io::Error::other)?;
    let (stop, join) = serve_swarm(&home, daemon)?;
    let config = home.join("config.toml");
    fs::write(&config, "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n")?;
    let bin = home.join("bin");
    fs::create_dir_all(&bin)?;
    write_executable(&bin.join("hc"), "#!/bin/sh\necho '{\"terminals\":[]}'\n")?;

    // Execute
    let status = isolated::egregore(&home)
        .args(["status".as_ref(), "--config".as_ref(), config.as_path()])
        .current_dir(&home)
        .args(["--ledger".as_ref(), home.join("egregore.db").as_path()])
        .env("GH_TOKEN", "token")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output()?;

    // Assert
    let stdout = String::from_utf8_lossy(&status.stdout);
    assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stderr));
    assert!(stdout.contains("claude: 0 of 1 held, cooling down"), "{stdout}");
    stop.send(()).map_err(|()| io::Error::other("the swarm server stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the swarm server panicked"))?;
    drop(fs::remove_dir_all(&home));
    Ok(())
}

fn record(text: &str) -> LogRecord {
    LogRecord {
        seq: 0,
        timestamp: "2026-12-19T13:16:00-06:00".to_owned(),
        verb: "pass".to_owned(),
        text: text.to_owned(),
        sentences: vec![text.to_owned()],
        tone: LogTone::Quiet,
        block: LogBlock::None,
        next_pass: None,
    }
}

#[test]
fn daemon_stop_sets_the_live_daemon_to_stopped_and_leaves_it_running() -> io::Result<()> {
    // Setup
    let home = scratch_home("stop")?;
    let daemon = Daemon::new();
    let (state, shutdown) = (daemon.state.clone(), daemon.shutdown.clone());
    let (stop, join) = serve_swarm(&home, daemon)?;
    let ledger = home.join("egregore.db").display().to_string();

    // Execute
    let stopped = egregore_with_fake_hc(&home)?.args(["daemon", "stop", "--ledger", &ledger]).output()?;
    let daemon_stopped = wait_for(&state, DaemonPollingState::Stopped);

    // Assert
    assert!(stopped.status.success(), "{}", String::from_utf8_lossy(&stopped.stderr));
    assert!(daemon_stopped, "the daemon's own state is stopped");
    assert!(!shutdown.requested(), "the daemon process stays up");
    assert!(!home.join("bin/sent").exists(), "the daemon asks the agents, not the command");
    stop.send(()).map_err(|()| io::Error::other("the swarm server stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the swarm server panicked"))?;
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn daemon_quit_asks_the_live_daemon_to_shut_down() -> io::Result<()> {
    // Setup
    let home = scratch_home("quit")?;
    let daemon = Daemon::new();
    let shutdown = daemon.shutdown.clone();
    let (stop, join) = serve_swarm(&home, daemon)?;

    // Execute
    let quit = isolated::egregore(&home).args(["daemon", "quit"]).output()?;

    // Assert
    assert!(quit.status.success(), "{}", String::from_utf8_lossy(&quit.stderr));
    assert!(shutdown.requested(), "the daemon was asked to quit");
    stop.send(()).map_err(|()| io::Error::other("the swarm server stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the swarm server panicked"))?;
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn daemon_resume_asks_the_live_daemon_to_continue_the_named_agent() -> io::Result<()> {
    // Setup
    let home = scratch_home("resume")?;
    let daemon = Daemon::new();
    let resumed = Arc::clone(&daemon.resumed);
    let (stop, join) = serve_swarm(&home, daemon)?;

    // Execute
    let resume = isolated::egregore(&home).args(["daemon", "resume", "t3"]).output()?;

    // Assert
    assert!(resume.status.success(), "{}", String::from_utf8_lossy(&resume.stderr));
    assert_eq!(*resumed.lock().map_err(|err| io::Error::other(err.to_string()))?, ["t3"]);
    stop.send(()).map_err(|()| io::Error::other("the swarm server stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the swarm server panicked"))?;
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn daemon_end_cooldown_ends_the_named_harnesss_cooldown_and_says_when_there_is_none() -> io::Result<()> {
    // Setup
    let home = scratch_home("end-cooldown")?;
    let daemon = Daemon::new();
    let state = daemon.state.clone();
    state.set_harness_cooldown("claude", 200).map_err(io::Error::other)?;
    state.set_harness_cooldown("pi", 300).map_err(io::Error::other)?;
    let (stop, join) = serve_swarm(&home, daemon)?;
    let end = || isolated::egregore(&home).args(["daemon", "end-cooldown", "claude"]).output();

    // Execute
    let (ended, again) = (end()?, end()?);

    // Assert
    assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    assert_eq!(
        String::from_utf8_lossy(&ended.stdout),
        "Ended the cooldown of `claude`. The daemon's next pass can start agents on it.\n"
    );
    assert!(again.status.success(), "{}", String::from_utf8_lossy(&again.stderr));
    assert_eq!(String::from_utf8_lossy(&again.stdout), "`claude` is not cooling down, so nothing changed.\n");
    let left = state.cooldowns(100).map_err(io::Error::other)?;
    assert_eq!(left.iter().map(|cooldown| cooldown.harness.as_str()).collect::<Vec<_>>(), ["pi"]);
    stop.send(()).map_err(|()| io::Error::other("the swarm server stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the swarm server panicked"))?;
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn daemon_log_prints_the_latest_records_the_daemon_holds() -> io::Result<()> {
    // Setup
    let home = scratch_home("log")?;
    let daemon = Daemon::new();
    for text in ["Pass one.", "Pass two.", "Pass three."] {
        daemon.log_hub.publish(record(text));
    }
    let (stop, join) = serve_swarm(&home, daemon)?;

    // Execute
    let logged = isolated::egregore(&home).args(["daemon", "log", "--limit", "2"]).output()?;

    // Assert
    assert!(logged.status.success(), "{}", String::from_utf8_lossy(&logged.stderr));
    assert_eq!(
        String::from_utf8_lossy(&logged.stdout),
        "2026-12-19T13:16:00-06:00 pass Pass two.\n2026-12-19T13:16:00-06:00 pass Pass three.\n"
    );
    stop.send(()).map_err(|()| io::Error::other("the swarm server stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the swarm server panicked"))?;
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn without_a_daemon_quit_and_end_cooldown_succeed_and_log_fails() -> io::Result<()> {
    // Setup
    let home = scratch_home("none")?;

    // Execute
    let quit = isolated::egregore(&home).args(["daemon", "quit"]).output()?;
    let ended = isolated::egregore(&home).args(["daemon", "end-cooldown", "claude"]).output()?;
    let logged = isolated::egregore(&home).args(["daemon", "log"]).output()?;

    // Assert
    assert!(ended.status.success());
    assert_eq!(String::from_utf8_lossy(&ended.stdout), "No daemon is running, so no harness is cooling down.\n");
    assert!(quit.status.success());
    assert_eq!(String::from_utf8_lossy(&quit.stdout), "No daemon is running.\n");
    assert!(!logged.status.success());
    assert_eq!(String::from_utf8_lossy(&logged.stderr), "No daemon is running.\n");
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn without_a_daemon_stop_asks_the_agents_and_resume_continues_one() -> io::Result<()> {
    // Setup
    let home = scratch_home("alone")?;
    let ledger = home.join("egregore.db");
    let database = ledger.display().to_string();

    // Execute
    let stopped = egregore_with_fake_hc(&home)?.args(["daemon", "stop", "--ledger", &database]).output()?;
    let resumed = egregore_with_fake_hc(&home)?.args(["daemon", "resume", "t3", "--ledger", &database]).output()?;
    let unknown = egregore_with_fake_hc(&home)?.args(["daemon", "resume", "t9", "--ledger", &database]).output()?;

    // Assert
    assert!(stopped.status.success(), "{}", String::from_utf8_lossy(&stopped.stderr));
    assert!(resumed.status.success(), "{}", String::from_utf8_lossy(&resumed.stderr));
    let sent = fs::read_to_string(home.join("bin/sent"))?;
    let [asked, told] = sent.lines().collect::<Vec<_>>()[..] else {
        return Err(io::Error::other(format!("expected a stop and a continue message, got {sent}")));
    };
    assert!(asked.starts_with("t3 The operator pressed Stop."), "{asked}");
    assert!(told.starts_with("t3 The operator wants you to continue."), "{told}");
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("`t9`"));
    let state = SqliteLedger::open(&ledger).map_err(io::Error::other)?.daemon_polling_state();
    assert_eq!(state.map_err(io::Error::other)?, DaemonPollingState::Stopped);
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn a_once_run_of_a_stopped_factory_asks_the_working_agent() -> io::Result<()> {
    // Setup
    let home = scratch_home("once")?;
    let ledger = home.join("egregore.db");
    let database = ledger.display().to_string();
    let config = home.join("config.toml");
    fs::write(&config, "")?;
    let opened = SqliteLedger::open(&ledger).map_err(io::Error::other)?;
    opened.set_daemon_polling_state(DaemonPollingState::Stopped, 100).map_err(io::Error::other)?;

    // Execute
    let ran = egregore_with_fake_hc(&home)?
        .args(["daemon", "run", "--once", "--ledger", &database, "--config"])
        .arg(&config)
        .current_dir(&home)
        .output()?;

    // Assert
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    let sent = fs::read_to_string(home.join("bin/sent"))?;
    assert!(sent.starts_with("t3 The operator pressed Stop."), "{sent}");
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn following_the_log_prints_new_lines_without_pass_boundaries_until_the_daemon_stops() -> io::Result<()> {
    // Setup
    let home = scratch_home("follow")?;
    let daemon = Daemon::new();
    let hub = Arc::clone(&daemon.log_hub);
    hub.publish(LogRecord { block: LogBlock::PassEnd, ..record("Pass complete.") });
    hub.publish(record("PR 7 opened."));
    let (stop, join) = serve_swarm(&home, daemon)?;
    let mut following =
        isolated::egregore(&home).args(["daemon", "log", "--follow"]).stdout(std::process::Stdio::piped()).spawn()?;
    let mut lines = BufReader::new(following.stdout.take().ok_or_else(|| io::Error::other("no stdout"))?).lines();
    let held = lines.next().transpose()?;

    // Execute
    hub.publish(LogRecord { block: LogBlock::PassStart, ..record("Pass started.") });
    hub.publish(record("PR 7 merged."));
    let published = lines.next().transpose()?;
    stop.send(()).map_err(|()| io::Error::other("the swarm server stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the swarm server panicked"))?;
    let last = lines.next().transpose()?;

    // Assert
    assert!(held.is_some_and(|line| line.ends_with("PR 7 opened.")));
    assert!(published.is_some_and(|line| line.ends_with("PR 7 merged.")));
    assert_eq!(last.as_deref(), Some("The daemon stopped."));
    assert!(following.wait()?.success());
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn daemon_cli_uses_agent_swarm_socket_env_and_respects_grants() -> io::Result<()> {
    // Setup
    let home = scratch_home("agent-grants")?;
    let daemon = Daemon::new();
    daemon.log_hub.publish(record("Agent-visible log."));
    let agent_socket = home.join(".run/egregore/agents/watcher/swarm.sock");
    let socket_for_thread = agent_socket.clone();
    let (stop, stopped) = oneshot::channel::<()>();
    let (ready, is_ready) = mpsc::channel();
    let shutdown = daemon.shutdown.clone();
    let join = thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(err) => return drop(ready.send(Err(err.to_string()))),
        };
        LocalSet::new().block_on(&runtime, async move {
            let handle = daemon.swarm_handle();
            let identity = AgentSwarmIdentity::archon(
                "watcher".to_owned(),
                SwarmGrants::from_capabilities([SwarmCapability::Logs]),
            );
            let server = match spawn_agent_swarm_uds_server(&socket_for_thread, handle, identity) {
                Ok(server) => server,
                Err(err) => return drop(ready.send(Err(err.to_string()))),
            };
            drop(ready.send(Ok(())));
            drop(stopped.await);
            server.shutdown().await;
        });
    });
    is_ready.recv_timeout(Duration::from_secs(10)).map_err(io::Error::other)?.map_err(io::Error::other)?;

    // Execute
    let logged = isolated::egregore(&home)
        .env(SWARM_SOCKET_ENV, &agent_socket)
        .args(["daemon", "log", "--limit", "1"])
        .output()?;
    let mut refused = Vec::new();
    for command in [&["daemon", "stop"][..], &["daemon", "quit"], &["daemon", "resume", "t3"]] {
        let output = egregore_with_fake_hc(&home)?.env(SWARM_SOCKET_ENV, &agent_socket).args(command).output()?;
        refused.push((command, output.status.success()));
    }

    // Assert
    assert!(logged.status.success(), "{}", String::from_utf8_lossy(&logged.stderr));
    assert!(String::from_utf8_lossy(&logged.stdout).contains("Agent-visible log."));
    assert!(refused.iter().all(|(_, succeeded)| !succeeded), "no daemon_control grant, yet accepted: {refused:?}");
    assert!(!shutdown.requested());
    stop.send(()).map_err(|()| io::Error::other("the swarm server stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the swarm server panicked"))?;
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn archon_cli_manages_muted_peers_briefings_and_mailbox_enqueue_over_swarm_socket() -> io::Result<()> {
    // Setup
    let home = scratch_home("agent-cli")?;
    let db_path = home.join("egregore.db");
    let store = egregore_swarm_store::SwarmStore::open(&db_path).map_err(io::Error::other)?;
    drop(store.ensure_agent("herald", egregore_swarm_core::AgentLifecycle::OnDemand, 100).map_err(io::Error::other)?);
    let backend = Arc::new(egregore_swarm_server::SwarmStoreBackend::new(store));
    let daemon = Daemon::new();
    daemon.log_hub.publish(record("herald completed a turn."));
    let swarm_socket = home.join(".run/egregore/swarm.sock");
    let socket_for_thread = swarm_socket.clone();
    let (stop, stopped) = oneshot::channel::<()>();
    let (ready, is_ready) = mpsc::channel();
    let join = thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(err) => return drop(ready.send(Err(err.to_string()))),
        };
        LocalSet::new().block_on(&runtime, async move {
            let handle =
                SwarmHandle { now_epoch_secs: Arc::new(|| 500), persistent: Some(backend), ..daemon.swarm_handle() };
            let server = match spawn_swarm_uds_server(&socket_for_thread, handle) {
                Ok(server) => server,
                Err(err) => return drop(ready.send(Err(err.to_string()))),
            };
            drop(ready.send(Ok(())));
            drop(stopped.await);
            server.shutdown().await;
        });
    });
    is_ready.recv_timeout(Duration::from_secs(10)).map_err(io::Error::other)?.map_err(io::Error::other)?;

    // Execute
    let enq = isolated::egregore(&home)
        .args([
            "archon",
            "enqueue",
            "herald",
            "--source",
            "sensor",
            "--dedupe-key",
            "k1",
            "--priority",
            "waking",
            "literal body",
        ])
        .output()?;
    let mut enq_stdin_child = isolated::egregore(&home)
        .args(["archon", "enqueue", "herald", "--source", "sensor", "--dedupe-key", "k2", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    {
        use std::io::Write as _;
        let mut stdin = enq_stdin_child.stdin.take().ok_or_else(|| io::Error::other("no stdin"))?;
        stdin.write_all(b"stdin body")?;
    }
    let enq_stdin = enq_stdin_child.wait_with_output()?;
    let mute_add = isolated::egregore(&home).args(["archon", "mute", "herald", "add", "bot-1", "noisy"]).output()?;
    let list = isolated::egregore(&home).args(["archon", "list"]).output()?;
    let status = isolated::egregore(&home)
        .args(["archon", "status", "herald", "--ledger", &db_path.display().to_string()])
        .output()?;
    let verify_store = egregore_swarm_store::SwarmStore::open(&db_path).map_err(io::Error::other)?;
    let queued = verify_store.list_pending_items("herald").map_err(io::Error::other)?;
    let first_id = queued[0].id.clone();
    let second_id = queued[1].id.clone();
    let answered =
        isolated::egregore(&home).args(["archon", "answer", "--agent", "herald", &first_id, "handled"]).output()?;
    let dismissed =
        isolated::egregore(&home).args(["archon", "dismiss", "--agent", "herald", &second_id, "skip"]).output()?;
    let woke = isolated::egregore(&home).args(["archon", "wake", "herald", "manual check"]).output()?;
    let brief_set =
        isolated::egregore(&home).args(["archon", "brief", "herald", "set", "focus", "ship it"]).output()?;
    let brief_list = isolated::egregore(&home)
        .args(["archon", "brief", "--ledger", &db_path.display().to_string(), "herald", "list"])
        .output()?;
    let alarm_set = isolated::egregore(&home)
        .args(["archon", "alarm", "--agent", "herald", "set", "--in", "60s", "check deploy"])
        .output()?;
    let alarm_list = isolated::egregore(&home).args(["archon", "alarm", "--agent", "herald", "list"]).output()?;
    let tailed = isolated::egregore(&home).args(["archon", "tail", "herald", "--limit", "5"]).output()?;
    let briefed = isolated::egregore(&home).args(["brief", "--ledger", &db_path.display().to_string()]).output()?;

    // Assert
    assert!(enq.status.success(), "{}", String::from_utf8_lossy(&enq.stderr));
    assert!(String::from_utf8_lossy(&enq.stdout).contains("Queued mbx-"));
    assert!(enq_stdin.status.success(), "{}", String::from_utf8_lossy(&enq_stdin.stderr));
    let bodies: Vec<&str> = queued.iter().map(|item| item.body.as_str()).collect();
    assert_eq!(bodies, vec!["literal body", "stdin body"]);
    assert!(mute_add.status.success(), "{}", String::from_utf8_lossy(&mute_add.stderr));
    assert!(list.status.success(), "{}", String::from_utf8_lossy(&list.stderr));
    assert!(String::from_utf8_lossy(&list.stdout).contains("herald"));
    assert!(String::from_utf8_lossy(&list.stdout).contains("queue=2/0"));
    assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stderr));
    let status_out = String::from_utf8_lossy(&status.stdout);
    assert!(status_out.contains("bot-1 (noisy)"), "{status_out}");
    assert!(answered.status.success(), "{}", String::from_utf8_lossy(&answered.stderr));
    assert!(String::from_utf8_lossy(&answered.stdout).contains("Marked item as answered."));
    assert!(dismissed.status.success(), "{}", String::from_utf8_lossy(&dismissed.stderr));
    assert!(String::from_utf8_lossy(&dismissed.stdout).contains("Marked item as dismissed."));
    assert!(verify_store.list_pending_items("herald").map_err(io::Error::other)?.is_empty());
    assert!(woke.status.success(), "{}", String::from_utf8_lossy(&woke.stderr));
    assert!(String::from_utf8_lossy(&woke.stdout).contains("Triggered wake for `herald`."));
    assert!(brief_set.status.success(), "{}", String::from_utf8_lossy(&brief_set.stderr));
    assert!(brief_list.status.success(), "{}", String::from_utf8_lossy(&brief_list.stderr));
    assert!(String::from_utf8_lossy(&brief_list.stdout).contains("focus: ship it"));
    assert!(alarm_set.status.success(), "{}", String::from_utf8_lossy(&alarm_set.stderr));
    assert!(alarm_list.status.success(), "{}", String::from_utf8_lossy(&alarm_list.stderr));
    assert!(String::from_utf8_lossy(&alarm_list.stdout).contains("check deploy"));
    assert!(tailed.status.success(), "{}", String::from_utf8_lossy(&tailed.stderr));
    assert!(String::from_utf8_lossy(&tailed.stdout).contains("herald completed a turn."));
    assert!(briefed.status.success(), "{}", String::from_utf8_lossy(&briefed.stderr));
    let brief_out = String::from_utf8_lossy(&briefed.stdout);
    assert!(brief_out.contains("Subject: Egregore Digest"), "{brief_out}");
    assert!(brief_out.contains("herald"), "{brief_out}");

    stop.send(()).map_err(|()| io::Error::other("the swarm server stopped early"))?;
    join.join().map_err(|_panic| io::Error::other("the swarm server panicked"))?;
    let attach_offline = isolated::egregore(&home).args(["archon", "attach", "herald"]).output()?;
    assert!(!attach_offline.status.success());
    assert!(String::from_utf8_lossy(&attach_offline.stderr).contains("No daemon is running."));
    drop(fs::remove_dir_all(&home));
    Ok(())
}

#[test]
fn a_daemon_started_in_standby_asks_the_working_agent_of_a_stopped_factory() -> io::Result<()> {
    // Setup
    let home = scratch_home("standby")?;
    let ledger = home.join("egregore.db");
    let database = ledger.display().to_string();
    let config = home.join("config.toml");
    fs::write(&config, "")?;
    let opened = SqliteLedger::open(&ledger).map_err(io::Error::other)?;
    opened.set_daemon_polling_state(DaemonPollingState::Stopped, 100).map_err(io::Error::other)?;
    let mut run = egregore_with_fake_hc(&home)?;
    run.args(["daemon", "run", "--paused", "--ledger", &database, "--config"]).arg(&config).current_dir(&home);

    // Execute
    let mut daemon = run.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let sent = (0..300).find_map(|_| {
        thread::sleep(Duration::from_millis(100));
        fs::read_to_string(home.join("bin/sent")).ok().filter(|sent| sent.contains('\n'))
    });
    daemon.kill()?;
    daemon.wait()?;

    // Assert
    assert!(sent.as_deref().is_some_and(|sent| sent.starts_with("t3 The operator pressed Stop.")), "{sent:?}");
    drop(fs::remove_dir_all(&home));
    Ok(())
}
