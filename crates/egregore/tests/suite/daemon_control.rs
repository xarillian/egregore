//! `egregore daemon pause`, `stop`, and `log`, and `egregore status`, against a daemon that serves `swarm.sock`.

use crate::isolated;
use std::fs;
use std::io::{self, BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use egregore_contracts::xdg::SWARM_SOCKET_ENV;
use egregore_contracts::{DaemonPollingState, LogBlock, LogRecord, LogTone, SwarmRuntimeState as _};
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

/// What the served daemon holds: its polling state, its log, and its shutdown signal.
#[derive(Clone)]
struct Daemon {
    state: InMemorySwarmState,
    log_hub: Arc<LogHub>,
    shutdown: ShutdownSignal,
}

impl Daemon {
    fn new() -> Self {
        Self {
            state: InMemorySwarmState::new(),
            log_hub: Arc::new(LogHub::default()),
            shutdown: ShutdownSignal::detached(),
        }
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
            let handle = SwarmHandle {
                state: daemon.state,
                log_hub: daemon.log_hub,
                shutdown: daemon.shutdown,
                list_terminals: Arc::new(|| Ok(Vec::new())),
                on_polling_change: None,
                send_terminal: None,
                kill_terminal: None,
                launch_stop: Arc::new(|_| Ok(None)),
                now_epoch_secs: Arc::new(|| 100),
                persistent: None,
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
fn daemon_stop_asks_the_live_daemon_to_shut_down() -> io::Result<()> {
    // Setup
    let home = scratch_home("stop")?;
    let daemon = Daemon::new();
    let shutdown = daemon.shutdown.clone();
    let (stop, join) = serve_swarm(&home, daemon)?;

    // Execute
    let stopped = isolated::egregore(&home).args(["daemon", "stop"]).output()?;

    // Assert
    assert!(stopped.status.success(), "{}", String::from_utf8_lossy(&stopped.stderr));
    assert!(shutdown.requested(), "the daemon was asked to stop");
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
fn without_a_daemon_stop_succeeds_and_log_fails() -> io::Result<()> {
    // Setup
    let home = scratch_home("none")?;

    // Execute
    let stopped = isolated::egregore(&home).args(["daemon", "stop"]).output()?;
    let logged = isolated::egregore(&home).args(["daemon", "log"]).output()?;

    // Assert
    assert!(stopped.status.success());
    assert_eq!(String::from_utf8_lossy(&stopped.stdout), "No daemon is running.\n");
    assert!(!logged.status.success());
    assert_eq!(String::from_utf8_lossy(&logged.stderr), "No daemon is running.\n");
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
            let handle = SwarmHandle {
                state: daemon.state,
                log_hub: daemon.log_hub,
                shutdown: daemon.shutdown,
                list_terminals: Arc::new(|| Ok(Vec::new())),
                on_polling_change: None,
                send_terminal: None,
                kill_terminal: None,
                launch_stop: Arc::new(|_| Ok(None)),
                now_epoch_secs: Arc::new(|| 100),
                persistent: None,
            };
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
    let refused_stop =
        isolated::egregore(&home).env(SWARM_SOCKET_ENV, &agent_socket).args(["daemon", "stop"]).output()?;

    // Assert
    assert!(logged.status.success(), "{}", String::from_utf8_lossy(&logged.stderr));
    assert!(String::from_utf8_lossy(&logged.stdout).contains("Agent-visible log."));
    assert!(!refused_stop.status.success(), "missing daemon_control grant must refuse daemon stop");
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
            let handle = SwarmHandle {
                state: daemon.state,
                log_hub: daemon.log_hub,
                shutdown: daemon.shutdown,
                list_terminals: Arc::new(|| Ok(Vec::new())),
                on_polling_change: None,
                send_terminal: None,
                kill_terminal: None,
                launch_stop: Arc::new(|_| Ok(None)),
                now_epoch_secs: Arc::new(|| 500),
                persistent: Some(backend),
            };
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
