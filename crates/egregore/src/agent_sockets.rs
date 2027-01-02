//! The `divining` socket each servitor posts through. A socket is bound to one agent's attenuated capabilities: a
//! `BoardPoster` pinned to its name, a `ThreadSubscription`, the `UsageDesk` that takes the limits its harness shows,
//! the `SnagDesk` that records its snags, the `TranscriptDesk` that takes its sessions, and, for a servitor, the
//! `IssueDesk` that runs its issue commands. An archon gets the `WorktreeDesk` that makes its worktrees instead. The launcher
//! mints one before `hc run`, and the daemon retires it once the agent's terminal is gone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use egregore_contracts::xdg::{agent_socket_path, agent_swarm_socket_path};
use egregore_contracts::{AEON_TERMINAL_NAME, HARNESS_LABEL, TerminalInfo, is_aeon_name, is_aeon_terminal};
use egregore_divining_server::{AgentDesks, BoardIdentity, StoreHandle, VerdictPermission, spawn_agent_uds_server};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_ipc::rpc::UdsServerHandle;
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_daemon::grants_from_config;
use egregore_swarm_runtime::herdr::BoardSockets;
use egregore_swarm_runtime::sandbox::{ArchonFolder, SandboxHost};
use egregore_swarm_server::{AgentSwarmIdentity, SwarmHandle, spawn_agent_swarm_uds_server};
use tokio::sync::{mpsc as tokio_mpsc, oneshot};
use tokio::time::Instant;

use crate::board_follow::list_terminals;
use crate::issue_desk::IssueDesks;
use crate::live_machine::Live;
use crate::served_log::ServedLog;
use crate::snag_desk::SnagDesks;
use crate::transcript_desk::{SandboxHome, transcript_desk_client};
use crate::usage_desk::usage_desk_client;
use crate::worktree_desk::WorktreeDesks;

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

/// What agent sockets serve from.
pub(crate) struct AgentServices {
    pub(crate) store: StoreHandle,
    pub(crate) desks: Arc<IssueDesks>,
    pub(crate) worktrees: Arc<WorktreeDesks>,
    pub(crate) snags: Arc<SnagDesks>,
    pub(crate) config: Live<DaemonConfig>,
    /// Keeps the limits and the sessions that agents report.
    pub(crate) state: InMemorySwarmState,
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
    services: AgentServices,
    swarm: SwarmHandle,
    mut requests: tokio_mpsc::UnboundedReceiver<MintRequest>,
    mut stop: oneshot::Receiver<()>,
    log: Arc<ServedLog>,
) {
    let mut served: BTreeMap<String, Served> = BTreeMap::new();
    let mut served_swarm: BTreeMap<String, (egregore_swarm_core::SwarmGrants, UdsServerHandle)> = BTreeMap::new();
    let mut config_changes = services.config.changes();
    let mut tidy = tokio::time::interval(TIDY_EVERY);
    tidy.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let report = |call: &'static str, error: &Error| {
        // A log that cannot record has nowhere left to report to.
        drop(log.record(&DaemonEvent::CallFailed { repo: None, call, error }));
    };
    sync_persistent_sockets(
        &mut served,
        &mut served_swarm,
        &services,
        &swarm,
        &agent_socket_path,
        &agent_swarm_socket_path,
        &report,
    )
    .await;
    loop {
        tokio::select! {
            _ = &mut stop => break,
            request = requests.recv() => {
                let Some(MintRequest { agent_id, reply }) = request else { break };
                // A launcher that gave up waiting has nothing left to tell.
                drop(reply.send(mint_for_launch(&mut served, &services, &agent_id, &agent_socket_path)));
            }
            // An archon loses a grant when the config that withdraws it comes into force.
            Ok(()) = config_changes.changed() => tidy.reset_immediately(),
            _ = tidy.tick() => {
                sync_persistent_sockets(
                    &mut served,
                    &mut served_swarm,
                    &services,
                    &swarm,
                    &agent_socket_path,
                    &agent_swarm_socket_path,
                    &report,
                )
                .await;
                match list_terminals(&swarm.list_terminals).await {
                    Ok(terminals) => tidy_sockets(&mut served, &services, &terminals, &agent_socket_path, &report).await,
                    Err(err) => report("list terminals for agent sockets", &err),
                }
            }
        }
    }
    for (_, (_, socket)) in served_swarm {
        socket.shutdown().await;
    }
    for (_, socket) in served {
        socket.server.shutdown().await;
    }
}

/// Ensures every configured `[archons.<name>]` has its pinned board socket and its
/// attenuated `<name>/swarm.sock` (even with empty grants so `decline`/`abstain`/`answer` stay
/// reachable), retiring sockets for removed agents.
async fn sync_persistent_sockets(
    served_board: &mut BTreeMap<String, Served>,
    served_swarm: &mut BTreeMap<String, (egregore_swarm_core::SwarmGrants, UdsServerHandle)>,
    services: &AgentServices,
    swarm: &SwarmHandle,
    board_path: &SocketPath<'_>,
    swarm_path: &SocketPath<'_>,
    report: &dyn Fn(&'static str, &Error),
) {
    let cfg = services.config.current();
    let mut desired_swarm = BTreeMap::new();
    for agent in &cfg.archons {
        if let Err(err) = mint(served_board, services, &agent.name, board_path) {
            report("mint persistent agent board socket", &err);
        }
        let grants = grants_from_config(&agent.swarm_grants);
        desired_swarm.insert(agent.name.clone(), grants);
    }
    let stale_swarm: Vec<String> = served_swarm
        .iter()
        .filter(|(name, (grants, _))| desired_swarm.get(*name) != Some(grants))
        .map(|(name, _)| name.clone())
        .collect();
    for name in stale_swarm {
        if let Some((_, handle)) = served_swarm.remove(&name) {
            handle.shutdown().await;
        }
    }
    for (name, grants) in desired_swarm {
        if served_swarm.contains_key(&name) {
            continue;
        }
        match swarm_path(&name).and_then(|path| {
            let identity = AgentSwarmIdentity::archon(name.clone(), grants.clone());
            spawn_agent_swarm_uds_server(&path, swarm.clone(), identity)
        }) {
            Ok(handle) => {
                served_swarm.insert(name, (grants, handle));
            }
            Err(err) => report("mint persistent agent swarm socket", &err),
        }
    }
}

/// Mints the socket of an agent that is about to start, and restarts its [`START_GRACE`]. A relaunched agent can take
/// the name, and so the socket, of one that was just stopped, but not its sessions.
fn mint_for_launch(
    served: &mut BTreeMap<String, Served>,
    services: &AgentServices,
    agent_id: &str,
    socket_path: &SocketPath<'_>,
) -> Result<PathBuf> {
    let path = mint(served, services, agent_id, socket_path)?;
    services.state.forget_sessions(agent_id)?;
    if let Some(socket) = served.get_mut(agent_id) {
        socket.minted_at = Instant::now();
    }
    Ok(path)
}

/// Binds `agent_id`'s socket unless it is already served, and returns its path.
fn mint(
    served: &mut BTreeMap<String, Served>,
    services: &AgentServices,
    agent_id: &str,
    socket_path: &SocketPath<'_>,
) -> Result<PathBuf> {
    let path = socket_path(agent_id)?;
    if !served.contains_key(agent_id) {
        let cfg = services.config.current();
        let identity = board_identity(agent_id, &cfg);
        // The aeon and configured persistent agents were not launched for a single issue, so they get no `IssueDesk`.
        let issue = identity.is_servitor().then(|| services.desks.desk_for(agent_id));
        let is_archon = is_configured_persistent(agent_id, &cfg);
        let worktree = is_archon.then(|| services.worktrees.desk_for(agent_id));
        let home = is_archon.then(|| archon_home(agent_id)).transpose()?;
        let desks = AgentDesks {
            issue,
            worktree,
            usage: Some(usage_desk_client(services.state.clone(), agent_id)),
            snag: Some(services.snags.desk_for(identity.clone())),
            transcript: Some(transcript_desk_client(services.state.clone(), agent_id, home)),
        };
        let server = spawn_agent_uds_server(&path, services.store.clone(), identity, desks)?;
        served.insert(agent_id.to_owned(), Served { server, minted_at: Instant::now() });
    }
    Ok(path)
}

/// Retires the sockets of agents whose terminals are gone, and mints sockets for live agents without one, such as
/// agents that outlived a daemon restart.
async fn tidy_sockets(
    served: &mut BTreeMap<String, Served>,
    services: &AgentServices,
    terminals: &[TerminalInfo],
    socket_path: &SocketPath<'_>,
    report: &dyn Fn(&'static str, &Error),
) {
    let cfg = services.config.current();
    let mut live: BTreeSet<String> = live_agents(terminals).into_values().collect();
    for agent in &cfg.archons {
        live.insert(agent.name.clone());
    }
    let gone: Vec<String> = served
        .iter()
        .filter(|(agent_id, socket)| !live.contains(*agent_id) && socket.minted_at.elapsed() >= START_GRACE)
        .map(|(agent_id, _)| agent_id.clone())
        .collect();
    for agent_id in gone {
        if let Some(socket) = served.remove(&agent_id) {
            socket.server.shutdown().await;
        }
        if let Err(err) = services.state.forget_sessions(&agent_id) {
            report("forget the sessions of an agent", &err);
        }
    }
    for agent_id in &live {
        if let Err(err) = mint(served, services, agent_id, socket_path) {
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

/// Returns the home that archon `name` sees in place of the operator's.
fn archon_home(name: &str) -> Result<SandboxHome> {
    let host = SandboxHost::for_machine()?;
    Ok(SandboxHome { on_host: ArchonFolder::new(&host.state_dir, name).home(), inside: host.home })
}

/// Returns whether `name` is declared under `[archons.<name>]`.
fn is_configured_persistent(name: &str, config: &DaemonConfig) -> bool {
    config.archons.iter().any(|agent| agent.name == name)
}

/// Returns who the socket for terminal or persistent agent `name` speaks for.
fn board_identity(name: &str, config: &DaemonConfig) -> BoardIdentity {
    if is_aeon_name(name) {
        BoardIdentity::aeon(AEON_TERMINAL_NAME.to_owned())
    } else if is_configured_persistent(name, config) {
        BoardIdentity::archon(name.to_owned(), VerdictPermission::Denied)
    } else {
        BoardIdentity::servitor(name.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use egregore_contracts::usage::{AllowanceLimit, LimitWindow};
    use egregore_contracts::{HARNESS_LABEL, TerminalActivity, TerminalInfo};
    use egregore_divining_server::StoreHandle;
    use egregore_divining_store::DiviningStore;
    use egregore_factory_rules::error::{Error, Result};
    use tokio::task::LocalSet;
    use tokio::time::Instant;

    use egregore_contracts::divining_capnp as dc;
    use egregore_divining_server::BoardIdentity;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_harness_core::HarnessKind;
    use egregore_ipc::rpc::connect_uds;
    use egregore_swarm_core::{InMemorySwarmState, ReportedSession};
    use egregore_swarm_runtime::daemon_log::StructuredLogWriter;
    use egregore_test_support::temp_socket_dir;

    use super::{AgentServices, board_identity, live_agents, mint, mint_for_launch, tidy_sockets};
    use crate::issue_desk::IssueDesks;
    use crate::live_machine::Live;
    use crate::served_log::ServedLog;
    use crate::snag_desk::SnagDesks;
    use crate::transcript_desk::report_session;
    use crate::usage_desk::{StatusLineReport, report_status_line};
    use crate::worktree_desk::WorktreeDesks;
    use egregore_factory_ledger::SqliteLedger;
    use egregore_factory_rules::ports::{LedgerStore as _, StopRequest};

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

    /// Returns services over an empty board, whose desks find no terminal.
    fn services() -> AgentServices {
        services_on(PathBuf::from("egregore.db"))
    }

    /// Returns services as [`services`] does, whose desks read the database at `database`.
    fn services_on(database: PathBuf) -> AgentServices {
        services_under("", database)
    }

    /// Returns services as [`services_on`] does, under the machine config `config`.
    fn services_under(config: &str, database: PathBuf) -> AgentServices {
        let log = Arc::new(ServedLog::new(StructuredLogWriter::console_only(std::io::sink())));
        let machine = Live::new(DaemonConfig::parse(config).expect("machine config"));
        AgentServices {
            store: StoreHandle::spawn(DiviningStore::open_in_memory().expect("store")),
            worktrees: Arc::new(WorktreeDesks::for_machine(database.clone(), machine.clone()).expect("desks")),
            snags: Arc::new(SnagDesks::new(
                database.clone(),
                machine.clone(),
                Arc::new(|| Ok(Vec::new())),
                Arc::<ServedLog>::clone(&log),
            )),
            desks: Arc::new(IssueDesks::new(database, machine.clone(), Arc::new(|| Ok(Vec::new())), log)),
            config: machine,
            state: InMemorySwarmState::new(),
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
        let cfg = DaemonConfig::parse("[archons.herald]\n").expect("cfg");
        let live = live_agents(&terminals);
        let identities =
            [board_identity("egregore-aeon", &cfg), board_identity("ldthmrgp", &cfg), board_identity("herald", &cfg)];

        // Assert
        let by_board: Vec<(&str, &str)> =
            live.iter().map(|(board, terminal)| (board.as_str(), terminal.as_str())).collect();
        assert_eq!(by_board, [("aeon", "egregore-aeon"), ("ldthmrgp", "ldthmrgp")]);
        assert_eq!(
            identities,
            [
                BoardIdentity::aeon("aeon".to_owned()),
                BoardIdentity::servitor("ldthmrgp".to_owned()),
                BoardIdentity::archon("herald".to_owned(), super::VerdictPermission::Denied),
            ]
        );
    }

    #[tokio::test]
    async fn tidying_retires_a_departed_agent_and_mints_one_that_outlived_a_restart() {
        // Setup
        let dir = scratch_dir();
        let socket_path = |agent_id: &str| -> Result<PathBuf> { Ok(dir.join(format!("{agent_id}.sock"))) };
        let services = services();
        let local = LocalSet::new();

        // Execute
        let (departed_left, survivor_served, fresh_kept) = local
            .run_until(async {
                let mut served = BTreeMap::new();
                let departed = mint(&mut served, &services, "departed", &socket_path).expect("mint departed");
                let fresh = mint(&mut served, &services, "fresh", &socket_path).expect("mint fresh");
                let long_ago = Instant::now().checked_sub(Duration::from_secs(600)).expect("instant");
                served.get_mut("departed").expect("departed socket").minted_at = long_ago;
                let terminals = [agent_terminal("survivor")];
                tidy_sockets(&mut served, &services, &terminals, &socket_path, &no_failures).await;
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

    #[tokio::test]
    async fn a_relaunched_agent_keeps_the_socket_of_its_stopped_namesake_while_it_starts() {
        // Setup
        let dir = temp_socket_dir("relaunch");
        let socket_path = |agent_id: &str| -> Result<PathBuf> { Ok(dir.join(format!("{agent_id}.sock"))) };
        let services = services();

        // Execute
        let kept = LocalSet::new()
            .run_until(async {
                let mut served = BTreeMap::new();
                mint_for_launch(&mut served, &services, "ldthmrgp", &socket_path).expect("first launch");
                let long_ago = Instant::now().checked_sub(Duration::from_secs(600)).expect("instant");
                served.get_mut("ldthmrgp").expect("socket").minted_at = long_ago;
                let socket = mint_for_launch(&mut served, &services, "ldthmrgp", &socket_path).expect("relaunch");
                tidy_sockets(&mut served, &services, &[], &socket_path, &no_failures).await;
                let kept = socket.exists();
                for (_, socket) in served {
                    socket.server.shutdown().await;
                }
                kept
            })
            .await;

        // Assert
        assert!(kept, "the relaunched agent has no terminal yet, so its socket waits for one");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn only_a_servitors_socket_has_an_issue_desk_and_only_an_archons_has_a_worktree_desk() {
        // Setup
        let dir = temp_socket_dir("desks");
        let socket_path = |agent_id: &str| -> Result<PathBuf> { Ok(dir.join(format!("{agent_id}.sock"))) };
        let machine = DaemonConfig::parse("[archons.herald]\n").expect("machine config");
        let services = AgentServices { config: Live::new(machine), ..services() };

        // Execute
        let granted = LocalSet::new()
            .run_until(async {
                let mut served = BTreeMap::new();
                let mut granted = Vec::new();
                for agent in ["ldthmrgp", "aeon", "egregore-aeon", "herald"] {
                    let path = mint(&mut served, &services, agent, &socket_path).expect("mint");
                    let (service, task) = connect_uds::<dc::divining_service::Client>(&path).await.expect("connect");
                    let issue = service.issue_desk_request().send().promise.await.is_ok();
                    granted.push((issue, service.worktree_desk_request().send().promise.await.is_ok()));
                    task.abort();
                }
                for (_, socket) in served {
                    socket.server.shutdown().await;
                }
                granted
            })
            .await;

        // Assert
        assert_eq!(granted, [(true, false), (false, false), (false, false), (false, true)]);
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn every_agent_can_report_the_limits_of_claude_code() {
        // Setup
        let dir = temp_socket_dir("usage-desks");
        let socket_path = |agent_id: &str| -> Result<PathBuf> { Ok(dir.join(format!("{agent_id}.sock"))) };
        let machine = DaemonConfig::parse("[archons.herald]\n").expect("machine config");
        let services = AgentServices { config: Live::new(machine), ..services() };

        // Execute
        let kept = LocalSet::new()
            .run_until(async {
                let mut served = BTreeMap::new();
                let mut kept = Vec::new();
                for (agent, used_percent) in [("ldthmrgp", 10), ("aeon", 20), ("herald", 30)] {
                    let path = mint(&mut served, &services, agent, &socket_path).expect("mint");
                    let limit =
                        AllowanceLimit { window: LimitWindow::Week, group: None, used_percent, resets_at: None };
                    tokio::task::spawn_blocking(move || {
                        report_status_line(&path, &StatusLineReport { limits: vec![limit], cost_microusd: 0 })
                    })
                    .await
                    .expect("report thread")
                    .expect("report");
                    let limits = services.state.allowance("claude", 0).expect("allowance");
                    kept.extend(limits.iter().map(|limit| limit.used_percent));
                }
                for (_, socket) in served {
                    socket.server.shutdown().await;
                }
                kept
            })
            .await;

        // Assert
        assert_eq!(kept, [10, 20, 30]);
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn every_agent_reports_its_sessions_and_a_relaunched_or_departed_one_leaves_none() {
        // Setup
        let dir = temp_socket_dir("transcript-desks");
        let socket_path = |agent_id: &str| -> Result<PathBuf> { Ok(dir.join(format!("{agent_id}.sock"))) };
        let transcript = super::SandboxHost::for_machine().expect("host").home.join(".claude/s1.jsonl");
        let machine = DaemonConfig::parse("[archons.herald]\n").expect("machine config");
        let services = AgentServices { config: Live::new(machine), ..services() };
        let agents_with_sessions = || {
            let sessions = services.state.reported_sessions().expect("sessions");
            sessions.into_iter().map(|(agent, _)| agent).collect::<Vec<_>>()
        };

        // Execute
        let (reported, relaunched, tidied) = LocalSet::new()
            .run_until(async {
                let mut served = BTreeMap::new();
                for agent in ["aeon", "herald", "issue-21", "issue-42"] {
                    let path = mint_for_launch(&mut served, &services, agent, &socket_path).expect("mint");
                    let session = ReportedSession {
                        harness: HarnessKind::Claude,
                        session_id: "s1".to_owned(),
                        root_session_id: "s1".to_owned(),
                        transcript: transcript.clone(),
                    };
                    tokio::task::spawn_blocking(move || report_session(&path, &session))
                        .await
                        .expect("report thread")
                        .expect("report");
                }
                let reported = agents_with_sessions();
                mint_for_launch(&mut served, &services, "issue-21", &socket_path).expect("relaunch");
                let relaunched = agents_with_sessions();
                let long_ago = Instant::now().checked_sub(Duration::from_secs(600)).expect("instant");
                served.get_mut("issue-42").expect("socket").minted_at = long_ago;
                tidy_sockets(&mut served, &services, &[], &socket_path, &no_failures).await;
                for (_, socket) in served {
                    socket.server.shutdown().await;
                }
                (reported, relaunched, agents_with_sessions())
            })
            .await;

        // Assert
        assert_eq!(reported, ["aeon", "herald", "issue-21", "issue-42"]);
        assert_eq!(relaunched, ["aeon", "herald", "issue-42"]);
        assert_eq!(tidied, ["aeon", "herald"]);
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_desk_says_stop_was_asked_only_of_the_agent_its_socket_is_bound_to() {
        // Setup
        let dir = temp_socket_dir("stop-asked");
        let socket_path = |agent_id: &str| -> Result<PathBuf> { Ok(dir.join(format!("{agent_id}.sock"))) };
        let database = dir.join("egregore.db");
        let ledger = SqliteLedger::open(&database).expect("ledger");
        for (terminal, agent, resumed_at) in
            [("t1", "stopping", None), ("t2", "resumed", Some(120)), ("t3", "other", None)]
        {
            let (terminal, agent) = (terminal.to_owned(), agent.to_owned());
            let request = StopRequest { terminal, agent, asked_at: 100, resumed_at };
            ledger.record_stop_request(&request).expect("request");
        }
        let services = services_on(database);

        // Execute
        let answers = LocalSet::new()
            .run_until(async {
                let mut served = BTreeMap::new();
                let mut answers = Vec::new();
                for agent in ["stopping", "resumed", "unasked"] {
                    let path = mint(&mut served, &services, agent, &socket_path).expect("mint");
                    let (service, task) = connect_uds::<dc::divining_service::Client>(&path).await.expect("connect");
                    let issued = service.issue_desk_request().send().promise.await.expect("desk");
                    let desk = issued.get().expect("desk").get_desk().expect("desk");
                    let answered = desk.stop_asked_request().send().promise.await.expect("answer");
                    answers.push(answered.get().expect("answer").get_asked());
                    task.abort();
                }
                for (_, socket) in served {
                    socket.server.shutdown().await;
                }
                answers
            })
            .await;

        // Assert
        assert_eq!(answers, [true, false, false]);
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn sync_persistent_sockets_mints_board_and_attenuated_swarm_sockets_for_granted_agents() {
        // Setup
        let dir = temp_socket_dir("persistent-sync");
        let board_path = |id: &str| -> Result<PathBuf> { Ok(dir.join(format!("{id}.sock"))) };
        let swarm_path = |id: &str| -> Result<PathBuf> { Ok(dir.join(format!("{id}.swarm.sock"))) };
        let config = "[archons.herald]\nswarm_grants = [\"observe\"]\n[archons.silent]\n";
        let services = services_under(config, PathBuf::from("egregore.db"));
        let swarm = egregore_swarm_server::SwarmHandle::idle();

        // Execute
        let (herald_board, herald_swarm, silent_board, silent_swarm, unchanged_rebound, changed_rebound) =
            LocalSet::new()
                .run_until(async {
                    let mut board_map = BTreeMap::new();
                    let mut swarm_map = BTreeMap::new();
                    super::sync_persistent_sockets(
                        &mut board_map,
                        &mut swarm_map,
                        &services,
                        &swarm,
                        &board_path,
                        &swarm_path,
                        &no_failures,
                    )
                    .await;
                    let res_initial = (
                        dir.join("herald.sock").exists(),
                        dir.join("herald.swarm.sock").exists(),
                        dir.join("silent.sock").exists(),
                        dir.join("silent.swarm.sock").exists(),
                    );
                    let before_grants = swarm_map.get("herald").map(|(g, _)| g.clone());
                    let before_ino = fs::metadata(dir.join("herald.swarm.sock")).ok();

                    // Second sync with identical config must keep the existing socket without rebinding.
                    super::sync_persistent_sockets(
                        &mut board_map,
                        &mut swarm_map,
                        &services,
                        &swarm,
                        &board_path,
                        &swarm_path,
                        &no_failures,
                    )
                    .await;
                    let after_same_ino = fs::metadata(dir.join("herald.swarm.sock")).ok();
                    let unchanged_rebound = before_ino.as_ref().and_then(|m| m.modified().ok())
                        == after_same_ino.as_ref().and_then(|m| m.modified().ok())
                        && swarm_map.get("herald").map(|(g, _)| g.clone()) == before_grants;

                    // Updating grants in live config must rebind the socket with the new grant set.
                    let updated_cfg = DaemonConfig::parse(
                        "[archons.herald]\nswarm_grants = [\"observe\", \"logs\"]\n[archons.silent]\n",
                    )
                    .expect("updated cfg");
                    services.config.replace(updated_cfg);
                    super::sync_persistent_sockets(
                        &mut board_map,
                        &mut swarm_map,
                        &services,
                        &swarm,
                        &board_path,
                        &swarm_path,
                        &no_failures,
                    )
                    .await;
                    let changed_rebound = swarm_map
                        .get("herald")
                        .is_some_and(|(g, _)| g.allows(egregore_swarm_core::SwarmCapability::Logs));

                    for (_, (_, h)) in swarm_map {
                        h.shutdown().await;
                    }
                    for (_, s) in board_map {
                        s.server.shutdown().await;
                    }
                    (res_initial.0, res_initial.1, res_initial.2, res_initial.3, unchanged_rebound, changed_rebound)
                })
                .await;

        // Assert
        assert!(herald_board);
        assert!(herald_swarm);
        assert!(silent_board);
        assert!(silent_swarm, "every persistent agent gets an attenuated swarm socket even with empty grants");
        assert!(unchanged_rebound, "unchanged grants keep the existing swarm socket");
        assert!(changed_rebound, "updated grants rebind the swarm socket with the new capabilities");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn an_open_connection_of_an_archon_ends_when_its_grants_change() {
        // Setup
        let dir = temp_socket_dir("withdrawn-grant");
        let board_path = |id: &str| -> Result<PathBuf> { Ok(dir.join(format!("{id}.sock"))) };
        let swarm_path = |id: &str| -> Result<PathBuf> { Ok(dir.join(format!("{id}.swarm.sock"))) };
        let services = services_under("[archons.herald]\nswarm_grants = [\"observe\"]\n", PathBuf::from("egregore.db"));
        let swarm = egregore_swarm_server::SwarmHandle::idle();

        // Execute
        let [granted, held, reconnected] = LocalSet::new()
            .run_until(async {
                let (mut board, mut grants) = (BTreeMap::new(), BTreeMap::new());
                let mut sync = async || {
                    super::sync_persistent_sockets(
                        &mut board,
                        &mut grants,
                        &services,
                        &swarm,
                        &board_path,
                        &swarm_path,
                        &no_failures,
                    )
                    .await;
                };
                let connect = async || connect_uds(&dir.join("herald.swarm.sock")).await.expect("connect").0;
                sync().await;
                let open = connect().await;
                let granted = egregore_client::rpc_swarm_snapshot(&open).await.is_ok();

                services.config.replace(DaemonConfig::parse("[archons.herald]\n").expect("no grants"));
                sync().await;
                let held = egregore_client::rpc_swarm_snapshot(&open).await.is_ok();
                let reconnected = egregore_client::rpc_swarm_snapshot(&connect().await).await.is_ok();
                [granted, held, reconnected]
            })
            .await;

        // Assert
        assert_eq!([granted, held, reconnected], [true, false, false]);
        drop(fs::remove_dir_all(&dir));
    }
}
