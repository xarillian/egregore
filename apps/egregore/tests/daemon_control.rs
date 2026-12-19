//! `egregore daemon pause` against a daemon that serves `swarm.sock`.

mod isolated;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use egregore_contracts::DaemonPollingState;
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_runtime::daemon_log::LogHub;
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_server::{SwarmHandle, spawn_swarm_uds_server};
use tokio::sync::oneshot;
use tokio::task::LocalSet;

fn scratch_home(label: &str) -> io::Result<PathBuf> {
    let home = std::env::temp_dir().join(format!("egregore-daemon-control-{label}-{}", std::process::id()));
    drop(fs::remove_dir_all(&home));
    fs::create_dir_all(home.join(".run/egregore"))?;
    Ok(home)
}

/// Serves `swarm.sock` under `home` for `state` until the returned sender is dropped or fired.
fn serve_swarm(home: &Path, state: InMemorySwarmState) -> io::Result<(oneshot::Sender<()>, thread::JoinHandle<()>)> {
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
                state,
                log_hub: Arc::new(LogHub::default()),
                shutdown: ShutdownSignal::detached(),
                list_terminals: Arc::new(|| Ok(Vec::new())),
                on_polling_change: None,
                send_terminal: None,
                kill_terminal: None,
                restart_agent: None,
                now_epoch_secs: Arc::new(|| 100),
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
    let state = InMemorySwarmState::new();
    state.set_polling_state(DaemonPollingState::Polling).map_err(io::Error::other)?;
    let (stop, join) = serve_swarm(&home, state.clone())?;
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
