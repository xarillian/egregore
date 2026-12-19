//! The `divining` socket each servitor posts through. A socket is bound to one agent's attenuated capabilities: a
//! `BoardPoster` pinned to its name and a `ThreadSubscription` on the threads it started. The launcher mints one
//! before `hc run`, and the daemon retires it once the agent's terminal is gone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use egregore_contracts::xdg::agent_socket_path;
use egregore_contracts::{
    AEON_TERMINAL_NAME, HARNESS_LABEL, LEGACY_AEON_TERMINAL_NAME, LEGACY_DEMIURGE_TERMINAL_NAME, TerminalInfo,
    is_aeon_terminal,
};
use egregore_divining_server::{BoardIdentity, StoreHandle, spawn_agent_uds_server};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_ipc::rpc::UdsServerHandle;
use egregore_swarm_runtime::herdr::BoardSockets;
use egregore_swarm_server::TerminalLister;
use tokio::sync::{mpsc as tokio_mpsc, oneshot};
use tokio::time::Instant;

use crate::interface::FaceLog;

/// How often the daemon matches agent sockets to live agent terminals.
const TIDY_EVERY: Duration = Duration::from_secs(30);
/// How long a fresh socket waits for its agent's terminal before it can be retired. It covers `hc run` starting
/// the terminal, which can take up to two minutes.
const START_GRACE: Duration = Duration::from_secs(180);
/// How long a launch waits for the RPC thread to bind a socket.
const MINT_TIMEOUT: Duration = Duration::from_secs(10);

/// A launcher's request for an agent's socket.
pub(crate) struct MintRequest {
    agent_id: String,
    reply: mpsc::Sender<Result<PathBuf>>,
}

/// Returns the launcher's side, which blocks until the RPC thread has bound the socket, and the RPC thread's side.
pub(crate) fn channel() -> (BoardSockets, tokio_mpsc::UnboundedReceiver<MintRequest>) {
    let (requests, received) = tokio_mpsc::unbounded_channel();
    let sockets = BoardSockets::new(move |agent_id| {
        let (reply, answer) = mpsc::channel();
        requests
            .send(MintRequest { agent_id: agent_id.to_owned(), reply })
            .map_err(|_closed| Error::Config("the RPC thread no longer serves agent sockets".to_owned()))?;
        answer
            .recv_timeout(MINT_TIMEOUT)
            .map_err(|err| Error::Config(format!("no agent socket for {agent_id}: {err}")))?
    });
    (sockets, received)
}

/// One bound agent socket.
struct Served {
    server: UdsServerHandle,
    minted_at: Instant,
}

/// Resolves where an agent's socket lives.
type SocketPath<'a> = dyn Fn(&str) -> Result<PathBuf> + 'a;

/// Serves agent sockets on the RPC `LocalSet` until `stop` fires, then unlinks every one.
pub(crate) async fn serve_agent_sockets(
    store: StoreHandle,
    list_terminals: TerminalLister,
    mut requests: tokio_mpsc::UnboundedReceiver<MintRequest>,
    mut stop: oneshot::Receiver<()>,
    log: Arc<FaceLog>,
) {
    let mut served: BTreeMap<String, Served> = BTreeMap::new();
    let mut tidy = tokio::time::interval(TIDY_EVERY);
    tidy.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let report = |call: &'static str, error: &Error| {
        // A log that cannot record has nowhere left to report to.
        drop(log.record(&DaemonEvent::CallFailed { repo: None, call, error }));
    };
    loop {
        tokio::select! {
            _ = &mut stop => break,
            request = requests.recv() => {
                let Some(MintRequest { agent_id, reply }) = request else { break };
                // A launcher that gave up waiting has nothing left to tell.
                drop(reply.send(mint(&mut served, &store, &agent_id, &agent_socket_path)));
            }
            _ = tidy.tick() => {
                let lister = Arc::clone(&list_terminals);
                match tokio::task::spawn_blocking(move || lister()).await {
                    Ok(Ok(terminals)) => {
                        tidy_sockets(&mut served, &store, &terminals, &agent_socket_path, &report).await;
                    }
                    Ok(Err(err)) => report("list terminals for agent sockets", &err),
                    Err(err) => report("list terminals for agent sockets", &Error::Config(err.to_string())),
                }
            }
        }
    }
    for (_, socket) in served {
        socket.server.shutdown().await;
    }
}

/// Binds `agent_id`'s socket unless it is already served, and returns its path.
fn mint(
    served: &mut BTreeMap<String, Served>,
    store: &StoreHandle,
    agent_id: &str,
    socket_path: &SocketPath<'_>,
) -> Result<PathBuf> {
    let path = socket_path(agent_id)?;
    if !served.contains_key(agent_id) {
        let server = spawn_agent_uds_server(&path, store.clone(), board_identity(agent_id))?;
        served.insert(agent_id.to_owned(), Served { server, minted_at: Instant::now() });
    }
    Ok(path)
}

/// Retires the sockets of agents whose terminals are gone, and mints sockets for live agents without one, such as
/// agents that outlived a daemon restart.
async fn tidy_sockets(
    served: &mut BTreeMap<String, Served>,
    store: &StoreHandle,
    terminals: &[TerminalInfo],
    socket_path: &SocketPath<'_>,
    report: &dyn Fn(&'static str, &Error),
) {
    let live: BTreeSet<String> = live_agents(terminals).into_values().collect();
    let gone: Vec<String> = served
        .iter()
        .filter(|(agent_id, socket)| !live.contains(*agent_id) && socket.minted_at.elapsed() >= START_GRACE)
        .map(|(agent_id, _)| agent_id.clone())
        .collect();
    for agent_id in gone {
        if let Some(socket) = served.remove(&agent_id) {
            socket.server.shutdown().await;
        }
    }
    for agent_id in &live {
        if let Err(err) = mint(served, store, agent_id, socket_path) {
            report("mint an agent socket", &err);
        }
    }
}

/// Returns the live agents by board name, each with the terminal name `hc send` addresses. A servitor's board name is
/// its terminal name, and the aeon goes by `aeon` whatever its terminal is called.
pub(crate) fn live_agents(terminals: &[TerminalInfo]) -> BTreeMap<String, String> {
    terminals
        .iter()
        .filter_map(|terminal| {
            let name = terminal.name.clone()?;
            if is_aeon_terminal(terminal) {
                Some((AEON_TERMINAL_NAME.to_owned(), name))
            } else {
                terminal.labels.contains_key(HARNESS_LABEL).then(|| (name.clone(), name))
            }
        })
        .collect()
}

/// Returns who the socket for terminal `name` speaks for.
fn board_identity(name: &str) -> BoardIdentity {
    if [AEON_TERMINAL_NAME, LEGACY_AEON_TERMINAL_NAME, LEGACY_DEMIURGE_TERMINAL_NAME].contains(&name) {
        BoardIdentity::aeon(AEON_TERMINAL_NAME.to_owned())
    } else {
        BoardIdentity::servitor(name.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::time::Duration;

    use egregore_contracts::{HARNESS_LABEL, TerminalActivity, TerminalInfo};
    use egregore_divining_server::StoreHandle;
    use egregore_divining_store::DiviningStore;
    use egregore_factory_rules::error::{Error, Result};
    use tokio::task::LocalSet;
    use tokio::time::Instant;

    use egregore_divining_server::BoardIdentity;

    use super::{board_identity, live_agents, mint, tidy_sockets};

    fn agent_terminal(name: &str) -> TerminalInfo {
        TerminalInfo {
            address: format!("t-{name}"),
            name: Some(name.to_owned()),
            cwd: PathBuf::from("/wt"),
            status_state: "working".to_owned(),
            labels: BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]),
            activity: TerminalActivity::default(),
        }
    }

    fn scratch_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-agent-sockets-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        dir
    }

    fn no_failures(call: &'static str, error: &Error) {
        panic!("{call} failed: {error}");
    }

    #[test]
    fn agents_go_by_their_terminal_name_and_the_aeon_by_aeon() {
        // Setup
        let mut legacy_aeon = agent_terminal("egregore-aeon");
        legacy_aeon.labels = BTreeMap::new();
        let mut shell = agent_terminal("scratch");
        shell.labels = BTreeMap::new();
        let terminals = [agent_terminal("ldthmrgp"), legacy_aeon, shell];

        // Execute
        let live = live_agents(&terminals);
        let identities = [board_identity("egregore-aeon"), board_identity("ldthmrgp")];

        // Assert
        let by_board: Vec<(&str, &str)> =
            live.iter().map(|(board, terminal)| (board.as_str(), terminal.as_str())).collect();
        assert_eq!(by_board, [("aeon", "egregore-aeon"), ("ldthmrgp", "ldthmrgp")]);
        assert_eq!(
            identities,
            [BoardIdentity::aeon("aeon".to_owned()), BoardIdentity::servitor("ldthmrgp".to_owned())]
        );
    }

    #[tokio::test]
    async fn tidying_retires_a_departed_agent_and_mints_one_that_outlived_a_restart() {
        // Setup
        let dir = scratch_dir();
        let socket_path = |agent_id: &str| -> Result<PathBuf> { Ok(dir.join(format!("{agent_id}.sock"))) };
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let local = LocalSet::new();

        // Execute
        let (departed_left, survivor_served, fresh_kept) = local
            .run_until(async {
                let mut served = BTreeMap::new();
                let departed = mint(&mut served, &store, "departed", &socket_path).expect("mint departed");
                let fresh = mint(&mut served, &store, "fresh", &socket_path).expect("mint fresh");
                let long_ago = Instant::now().checked_sub(Duration::from_secs(600)).expect("instant");
                served.get_mut("departed").expect("departed socket").minted_at = long_ago;
                let terminals = [agent_terminal("survivor")];
                tidy_sockets(&mut served, &store, &terminals, &socket_path, &no_failures).await;
                let outcome = (departed.exists(), dir.join("survivor.sock").exists(), fresh.exists());
                for (_, socket) in served {
                    socket.server.shutdown().await;
                }
                outcome
            })
            .await;

        // Assert
        assert!(!departed_left, "a departed agent's socket is unlinked");
        assert!(survivor_served, "a live agent without a socket gets one");
        assert!(fresh_kept, "a socket minted moments ago waits for its terminal to start");
        drop(fs::remove_dir_all(&dir));
    }
}
