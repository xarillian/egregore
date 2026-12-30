//! `egregore daemon run`, `pause`, `stop`, `resume`, and `end-cooldown`: control and run the dispatch and cleanup
//! daemon.

mod live;

use std::env;
use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use clap::{Args, Subcommand};

use egregore_client::{rpc_polling_state, rpc_resume_agent, rpc_set_polling_state};
use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::xdg::{resolve_swarm_socket_path, runtime_socket_path};
use egregore_contracts::{Controller, LogRecord, LogTone, Rested, SleepInhibitor, Slept};
use egregore_factory_graph::GraphRegistry;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::aeon::{is_aeon_terminal, is_daemon_terminal};
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, StructuredDaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{DaemonPollingState, GitInspector, HarnessLauncher as _, LedgerStore as _, RepoId};
use egregore_factory_rules::templates::machine_templates_dir;
use egregore_factory_workflows::aeon::{factory_aeon_section, factory_aeon_watch_prompt};
use egregore_factory_workflows::cooldown::end_cooldown;
use egregore_factory_workflows::daemon::{
    ControllerOptions, DaemonDeps, FactoryController, InMemoryMirrorStore, MachineRoster, ManifestRoster, PassContext,
    PolledProject, ProjectRoster as _, ReviewTools, WaitingProject, WatchedKeys, launch_stop, run_once,
};
use egregore_factory_workflows::stop::{ask_agents_to_stop, resume_agent};
use egregore_factory_workflows::time::regina_hour;
use egregore_factory_workflows::work_registry::WorkRegistry;
use egregore_interface::{Interface, Update};
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_daemon::{
    AeonEvent, AeonLaunchPolicy, AeonServices, AeonSite, RouteOutcome, ensure_aeon_running, prompt_aeon_watch,
    run_supervision_loop,
};
use egregore_swarm_runtime::agent_slice::{AGENTS_SLICE, Shares, SliceScopes};
use egregore_swarm_runtime::agy_usage::agy_allowance;
use egregore_swarm_runtime::build_stamp::BuildStamp;
use egregore_swarm_runtime::daemon_log::LogHub;
use egregore_swarm_runtime::git::TimedRuleRunner;
use egregore_swarm_runtime::herdr::{AeonPlace, HerdrAdapter};
use egregore_swarm_runtime::sandbox::{SandboxHost, manifest_defaults_file};
use egregore_swarm_runtime::secrets::broker::Startup;
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_runtime::sleep::SystemSleepInhibitor;
use egregore_swarm_runtime::strata::{Occasion, StrataKeeper, StrataServer};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use egregore_swarm_runtime::{dependency_graph_dir, review_rules_dir};
use egregore_swarm_server::{SwarmHandle, SwarmStoreBackend};
use egregore_swarm_store::SwarmStore;
use oneironautics::log::default_db_path;

use crate::archon_mailbox::MachineArchons;
use crate::commands::workspace::{aeon_environment, focus_shown_pane, record_aeon_event, summon_aeon};
use crate::credentials::{LocalCredentials, hold_secrets, secret, serve_credentials};
use crate::divining_adapter::DiviningSpecStore;
use crate::github_token::{TokenSource, github_token_source};
use crate::interface::{
    CliOperator, DaemonRpcHost, Face, FaceLog, FactoryReadings, InterfaceErrors, LoopErrors, Paths, Steps, Unlocker,
    feed, subscribe_logs,
};
use crate::issue_command::command_log;
use crate::key_desk::{KeyDesk, KeyDeskHost};
use crate::live_machine::{Live, LiveLauncher, LiveMachine, LiveStrata, MachineBuilder, relimit_archons};
use crate::memory_limit::MemoryLimitWatcher;
use crate::memory_pressure::MemoryPressureWatcher;
use crate::memory_stops::MemoryStopWatcher;
use crate::needed_secrets::{needed_secrets, unset_optional_secrets};
use crate::operator_bridge::OperatorBridge;
use crate::persistent_runner::{ArchonServices, ManualWakeQueue, NextWakes, PersistentPoolHandle, PersistentRunner};
use crate::projects::{ProjectScope, ProjectScopeArgs};
use crate::rpc::call_if_live;
use crate::transcript_watcher::TranscriptWatcher;
use crate::usage_watcher::{UsageWatcher, logged_output};
use crate::window::WindowLink;
use crate::wiring::{
    build_local_git, connect_polled, daemon_config_path, load_daemon_config_with_projects, load_runnable_projects,
    now_epoch_secs, open_ledger, resolve_ledger_path,
};

/// How long a project's `review_rules_cmd` may hold up a pass.
const REVIEW_RULES_TIME_LIMIT: Duration = Duration::from_secs(600);

#[derive(Subcommand)]
pub(crate) enum DaemonAction {
    /// Start polling and dispatching work, or resume a standby daemon running in Herdr.
    Run(DaemonRunArgs),
    /// Pause the daemon: it starts no agent, merges nothing, and sends agents no message. Running agents finish.
    Pause(LedgerArgs),
    /// Stop the factory: pause the daemon and ask every working agent to finish its step and end its turn.
    Stop(LedgerArgs),
    /// Tell one agent that was asked to stop to continue.
    Resume(DaemonResumeArgs),
    /// End the cooldown of a harness and its models early, once its usage limit is gone.
    EndCooldown(live::EndCooldownArgs),
    /// End the daemon process, as `q` in its interface does.
    Quit,
    /// Print the running daemon's latest log records.
    Log(live::DaemonLogArgs),
}

#[derive(Args)]
struct PausedFlag {
    /// Start the foreground daemon loop in standby (paused) without polling until `egregore daemon run` is called.
    #[arg(long, conflicts_with = "once")]
    paused: bool,
}

#[derive(Args)]
struct ForegroundFlag {
    /// Run the polling loop in this terminal even if a daemon terminal is already live in Herdr.
    #[arg(long, conflicts_with_all = ["once", "paused"])]
    foreground: bool,
}

#[derive(Args)]
pub(crate) struct DaemonRunArgs {
    /// Path to the machine configuration TOML (`~/.config/egregore/config.toml`).
    #[arg(long)]
    config: Option<PathBuf>,
    #[command(flatten)]
    scope: ProjectScopeArgs,
    /// Execute a single scheduling pass in the foreground and exit.
    #[arg(long)]
    once: bool,
    #[command(flatten)]
    paused: PausedFlag,
    #[command(flatten)]
    foreground: ForegroundFlag,
    /// Polling interval in seconds when running continuously (defaults to `poll_interval_secs`, 300s).
    #[arg(long)]
    interval_secs: Option<u64>,
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct LedgerArgs {
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct DaemonResumeArgs {
    /// The agent's terminal address or name, as `egregore status` prints it.
    agent: String,
    #[command(flatten)]
    ledger: LedgerArgs,
}

pub(crate) fn handle_daemon(action: DaemonAction) -> Result<ExitCode> {
    match action {
        DaemonAction::Run(args) => handle_run(args),
        DaemonAction::Pause(args) => handle_pause(args.ledger.as_deref()),
        DaemonAction::Stop(args) => handle_stop(args.ledger.as_deref()),
        DaemonAction::Resume(args) => handle_resume(&args.agent, args.ledger.ledger.as_deref()),
        DaemonAction::EndCooldown(args) => live::handle_end_cooldown(&args),
        DaemonAction::Quit => live::handle_quit(),
        DaemonAction::Log(args) => live::handle_log(&args),
    }
}

/// A change of the polling state.
struct PollingChange {
    previous: DaemonPollingState,
    taken_by: TakenBy,
}

#[derive(PartialEq, Eq)]
enum TakenBy {
    Daemon,
    Ledger,
}

fn handle_pause(ledger_path: Option<&Path>) -> Result<ExitCode> {
    set_polling_state(DaemonPollingState::Paused, ledger_path)?;
    writeln!(io::stdout().lock(), "Daemon paused. Run `egregore daemon run` to resume polling.")?;
    Ok(ExitCode::SUCCESS)
}

fn handle_stop(ledger_path: Option<&Path>) -> Result<ExitCode> {
    let change = set_polling_state(DaemonPollingState::Stopped, ledger_path)?;
    // A running daemon asks the agents itself. Without one, ask them from here.
    if change.taken_by == TakenBy::Ledger {
        let ledger = open_ledger(ledger_path)?;
        let file = command_log()?;
        let lines = StructuredDaemonLog::new(&file);
        ask_agents_to_stop(&HerdrAdapter::default(), &ledger, &lines, now_epoch_secs())?;
    }
    let message = "egregore is stopped: it starts no work, and asks each working agent to end its turn. Run `egregore \
                   daemon run` to continue them, or `egregore daemon quit` to end the daemon process.";
    writeln!(io::stdout().lock(), "{message}")?;
    Ok(ExitCode::SUCCESS)
}

fn handle_resume(agent: &str, ledger_path: Option<&Path>) -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    let answered = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
        rpc_resume_agent(&service, agent).await
    })?;
    if answered.is_none() {
        let file = command_log()?;
        resume_in_terminal(ledger_path, &StructuredDaemonLog::new(&file), agent)?;
    }
    writeln!(io::stdout().lock(), "Told `{agent}` to continue.")?;
    Ok(ExitCode::SUCCESS)
}

/// Tells `agent` to continue through Herdr, with the ledger at `ledger_path`, logging to `log`.
fn resume_in_terminal(ledger_path: Option<&Path>, log: &dyn DaemonLog, agent: &str) -> Result<()> {
    let ledger = open_ledger(ledger_path)?;
    resume_agent(&HerdrAdapter::default(), &ledger, log, agent, now_epoch_secs())
}

/// Sets the ledger a daemon starts in standby from to Paused, unless it is Stopped, which outlasts a restart.
fn stand_by_from_start(ledger: &SqliteLedger) -> Result<()> {
    if ledger.daemon_polling_state()? != DaemonPollingState::Stopped {
        ledger.set_daemon_polling_state(DaemonPollingState::Paused, now_epoch_secs())?;
    }
    Ok(())
}

fn handle_run(args: DaemonRunArgs) -> Result<ExitCode> {
    let DaemonRunArgs { config, scope, once, paused, foreground, interval_secs, ledger: ledger_path } = args;
    let config_path = config.as_deref();

    if once {
        return run_foreground(
            config_path,
            &scope.scope()?,
            RunMode::Once,
            ledger_path.as_deref(),
            Face::Console,
            None,
        );
    }
    if !paused.paused && !foreground.foreground && live_daemon_terminal() {
        let change = set_polling_state(DaemonPollingState::Polling, ledger_path.as_deref())?;
        let msg = match change.previous {
            DaemonPollingState::Paused => "Daemon polling started.",
            DaemonPollingState::Stopped => "Daemon polling started, and the agents that were asked to stop continue.",
            DaemonPollingState::Polling => "Daemon is already polling, so it runs a pass now.",
        };
        writeln!(io::stdout().lock(), "{msg}")?;
        return Ok(ExitCode::SUCCESS);
    }

    let ledger = open_ledger(ledger_path.as_deref())?;
    if paused.paused {
        stand_by_from_start(&ledger)?;
    } else {
        ledger.set_daemon_polling_state(DaemonPollingState::Polling, now_epoch_secs())?;
    }
    run_foreground(
        config_path,
        &scope.scope()?,
        RunMode::Loop(interval_secs.map(Duration::from_secs)),
        ledger_path.as_deref(),
        Face::Console,
        WindowLink::open()?,
    )
}

/// Sets the polling state through the running daemon's `DaemonControl`, which also records it in the ledger, so the
/// daemon and the interface see the change at once. Without a daemon, it writes only the ledger, which the next daemon
/// starts from.
fn set_polling_state(state: DaemonPollingState, ledger_path: Option<&Path>) -> Result<PollingChange> {
    let swarm = resolve_swarm_socket_path()?;
    let answered = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
        let previous = rpc_polling_state(&service).await?;
        rpc_set_polling_state(&service, state, now_epoch_secs()).await?;
        Ok(previous)
    })?;
    if let Some(previous) = answered {
        return Ok(PollingChange { previous, taken_by: TakenBy::Daemon });
    }
    let ledger = open_ledger(ledger_path)?;
    let previous = ledger.daemon_polling_state()?;
    ledger.set_daemon_polling_state(state, now_epoch_secs())?;
    Ok(PollingChange { previous, taken_by: TakenBy::Ledger })
}

fn live_daemon_terminal() -> bool {
    HerdrAdapter::default().list_terminals().is_ok_and(|terminals| terminals.iter().any(is_daemon_terminal))
}

/// Runs the paused or stopped daemon in this terminal behind its interface, for bare `egregore`. The aeon starts as one
/// of its startup steps, in a pane beside this terminal. With a `link`, the daemon stops when that window closes.
///
/// # Errors
///
/// Returns configuration, ledger, and terminal errors from startup.
pub(crate) fn run_interface(
    config_path: Option<&Path>,
    scope: &ProjectScope,
    ledger_path: Option<&Path>,
    link: Option<WindowLink>,
) -> Result<ExitCode> {
    stand_by_from_start(&open_ledger(ledger_path)?)?;
    run_foreground(config_path, scope, RunMode::Loop(None), ledger_path, Face::Interface, link)
}

/// Finishes the aeon step with the aeon's terminal, or says that none runs.
fn name_aeon(startup: &mut Steps<'_>, herdr: &HerdrAdapter) -> Result<()> {
    match herdr.list_terminals() {
        Ok(terminals) => match terminals.iter().find(|terminal| is_aeon_terminal(terminal)) {
            Some(aeon) => {
                startup.name_aeon(&aeon.address);
                startup.finish("aeon", &format!("aeon summoned · {}", aeon.address))
            }
            None => startup.finish("aeon", "no aeon runs"),
        },
        Err(err) => startup.warn(&format!("Herdr did not list its terminals, so the aeon is unknown: {err}")),
    }
}

/// How often the running daemon looks for Strata servers that have gone unused.
const STRATA_TENDING_INTERVAL: Duration = Duration::from_secs(60);
/// How often a paused daemon checks whether polling has resumed, and whether an observation is due.
const STANDBY_STEP: Duration = Duration::from_secs(2);
/// How often a stopping daemon checks that the interface's terminal is still open.
const INTERFACE_CHECK: Duration = Duration::from_millis(200);

#[derive(Clone, Copy)]
enum RunMode {
    Once,
    Loop(Option<Duration>),
}

impl RunMode {
    /// Returns how the run tends Strata servers as it exits. A `--once` run may exit beside a looping daemon that
    /// holds a server, so only a looping daemon stops its servers at once.
    const fn exit_occasion(self) -> Occasion {
        match self {
            Self::Once => Occasion::OnceExit,
            Self::Loop(_) => Occasion::Shutdown,
        }
    }
}

/// Returns what the start says it connected.
fn polled_names(polled: &[PolledProject]) -> String {
    if polled.is_empty() {
        return "no projects to poll".to_owned();
    }
    let connected: Vec<String> =
        polled.iter().filter_map(PolledProject::connected).map(|project| project.repo.to_string()).collect();
    if connected.is_empty() { "every project waits for a key".to_owned() } else { connected.join(", ") }
}

fn run_foreground(
    config_path: Option<&Path>,
    scope: &ProjectScope,
    mode: RunMode,
    ledger_path: Option<&Path>,
    face: Face,
    link: Option<WindowLink>,
) -> Result<ExitCode> {
    let build = BuildStamp::current()?;
    let shutdown = ShutdownSignal::install()?;
    let asks_in_window = link.as_ref().is_some_and(WindowLink::can_unlock);
    if let Some(link) = link {
        link.stop_with_window(shutdown.clone())?;
    }
    let daemon_cfg = load_daemon_config_with_projects(config_path)?;
    let (sender, updates) = mpsc::channel();
    let log_hub = Arc::new(LogHub::default());
    let shared_log = Arc::new(FaceLog::open(face, Arc::clone(&log_hub))?);
    let log: &FaceLog = &shared_log;
    let mut startup = Steps::open(log, &daemon_cfg)?;
    startup.begin("config", "reading the config")?;
    startup.finish("config", &plural(daemon_cfg.projects.len(), "project configured", "projects configured"))?;
    let scope = scope.settled()?;
    let loaded = load_runnable_projects(&daemon_cfg, &scope)?;
    let needs = needed_secrets(&daemon_cfg, &loaded);
    startup.begin("secrets", "reading secrets")?;
    let secrets = hold_secrets()?;
    let issue_config = Live::new(daemon_cfg.clone());
    let live_needs = Live::new(needs.clone());
    let uses_gh_login = Box::new(|| matches!(github_token_source(), Ok(Some(TokenSource::GhLogin))));
    let key_desk =
        Arc::new(KeyDesk::new(Arc::clone(&secrets), issue_config.clone(), live_needs.clone(), uses_gh_login));
    let _key_desk_host = KeyDeskHost::start(Arc::clone(&key_desk), &runtime_socket_path("keys")?)?;
    let unlocker = if asks_in_window { Unlocker::Window(&key_desk) } else { Unlocker::Terminal };
    let mut warnings = startup.read_secrets(&secrets, &needs, &unlocker, &shutdown)?;
    // `shutdown` catches Ctrl-C, so the question about a password manager ends in a skip. End the start here.
    if shutdown.requested() {
        return Ok(ExitCode::SUCCESS);
    }
    let source = match secrets.file() {
        Some(_) => "read from secrets.env",
        None => "no secrets.env, so only the environment and keyring",
    };
    startup.finish("secrets", source)?;
    startup.begin("projects", "connecting projects")?;
    warnings.extend(unset_optional_secrets(&needs, secret));
    let connected_with = secrets.revision();
    let polled = connect_polled(loaded, &daemon_cfg, ledger_path)?;
    warnings.extend(polled.iter().filter_map(PolledProject::waiting).map(WaitingProject::warning));
    startup.finish("projects", &polled_names(&polled))?;
    for warning in &warnings {
        startup.warn(warning)?;
    }
    startup.begin("socket", "opening the credential socket")?;
    let credentials = Live::new(LocalCredentials::for_machine(Some(&daemon_cfg))?);
    // Serve only once every project has connected, so `egregore` reads a live socket as a daemon that is ready.
    let _serving = match serve_credentials(credentials.clone(), &Startup { warnings: &warnings, build: &build }) {
        Ok(serving) => {
            startup.finish("socket", "agents can ask for credentials")?;
            Some(serving)
        }
        Err(err) => {
            startup.warn(&format!("agents cannot ask this daemon for credentials: {err}"))?;
            None
        }
    };
    startup.begin("ledger", "opening egregore.db")?;
    let db_path = resolve_ledger_path(ledger_path)?;
    let ledger = open_ledger(Some(&db_path))?;
    let runtime_state = InMemorySwarmState::new();
    let initial_polling = ledger.daemon_polling_state()?;
    runtime_state.set_polling_state(initial_polling)?;
    let mirrors = InMemoryMirrorStore::new();
    let graph_registry = GraphRegistry::new();
    let work_registry = WorkRegistry::new();
    let recent_output = Live::new(Vec::new());
    let specs = DiviningSpecStore::open(&db_path)?;
    let bridge = Live::new(OperatorBridge::from_config(daemon_cfg.notify.as_ref()));
    let db_for_polling = db_path.clone();
    let resting = shutdown.clone();
    let slots = Live::new(daemon_cfg.clone());
    let (stop_slots, stop_state) = (slots.clone(), runtime_state.clone());
    let (manual_wakes, next_wakes) = (ManualWakeQueue::default(), NextWakes::default());
    let persistent_pool = PersistentPoolHandle::new()?;
    let (on_prepare_attach, on_complete_attach) = persistent_pool.attach_hooks();
    let persistent_backend = Arc::new(
        SwarmStoreBackend::new(SwarmStore::open(&db_path)?)
            .with_wake_hook(manual_wakes.hook(shutdown.clone()))
            .with_next_wake_hook(next_wakes.hook())
            .with_attach_hooks(on_prepare_attach, on_complete_attach),
    );
    let shown_requests = Mutex::new(open_ledger(Some(&db_path))?);
    let (db_for_resume, resume_log) = (db_path.clone(), Arc::clone(&shared_log));
    let (db_for_cooldowns, cooldown_log, cooling) = (db_path.clone(), Arc::clone(&shared_log), runtime_state.clone());
    let (undo_config, polling_log) = (issue_config.clone(), Arc::clone(&shared_log));
    let swarm_handle = SwarmHandle {
        state: runtime_state.clone(),
        log_hub: Arc::clone(&log_hub),
        shutdown: shutdown.clone(),
        list_terminals: Arc::new(|| HerdrAdapter::default().list_terminals()),
        on_polling_change: Some(Arc::new(move |state, updated_at| {
            open_ledger(Some(&db_for_polling))?.set_daemon_polling_state(state, updated_at)?;
            // End the rest between passes, so the loop reports the change now instead of at the next pass.
            resting.wake();
            Ok(())
        })),
        send_terminal: Some(Arc::new(|terminal, text| HerdrAdapter::default().send(terminal, text))),
        kill_terminal: Some(Arc::new(|terminal| HerdrAdapter::default().kill_and_remove(terminal))),
        launch_stop: Arc::new(move |now| launch_stop(&stop_slots.current(), &stop_state, now)),
        undo_time: Arc::new(move || undo_config.current().undo_secs.as_duration()),
        log_failure: Arc::new(move |call, error| {
            // A log that cannot record has nowhere left to report to.
            drop(polling_log.record(&DaemonEvent::CallFailed { repo: None, call, error }));
        }),
        now_epoch_secs: Arc::new(now_epoch_secs),
        persistent: Some(persistent_backend),
        stop_requests: Arc::new(move || {
            let ledger = shown_requests.lock().map_err(|err| Error::Ipc(format!("ledger lock poisoned: {err}")))?;
            ledger.stop_requests()
        }),
        resume_agent: Some(Arc::new(move |agent| resume_in_terminal(Some(&db_for_resume), &*resume_log, agent))),
        end_cooldown: Some(Arc::new(move |harness| {
            end_cooldown(&cooling, &open_ledger(Some(&db_for_cooldowns))?, &*cooldown_log, harness, now_epoch_secs())
        })),
    };
    let passes = swarm_handle.clone();
    let failures = Arc::clone(&shared_log);
    key_desk.set_request_pass(Box::new(move || {
        if let Err(error) = passes.request_pass() {
            // A log that cannot record has nowhere left to report to.
            drop(failures.record(&DaemonEvent::CallFailed { repo: None, call: "ask for a pass", error: &error }));
        }
    }))?;
    let rpc_host = DaemonRpcHost::start(
        &db_path,
        issue_config.clone(),
        bridge.clone(),
        swarm_handle,
        FactoryReadings { graphs: graph_registry.clone(), work: work_registry.clone(), output: recent_output.clone() },
        &shared_log,
    )?;
    startup.finish("ledger", &db_path.display().to_string())?;
    let worktrees = LocalWorktreeManager;
    let aeon_place = match face {
        Face::Interface => AeonPlace::BesideDaemon,
        Face::Console => AeonPlace::OwnTab,
    };
    let own_egregore = env::current_exe()?;
    let sandbox = sandbox_host(&mut startup, &own_egregore, &daemon_cfg)?;
    // Agents read the defaults from this file, since their sandbox hides the machine config.
    daemon_cfg.defaults.write(&manifest_defaults_file(&sandbox.state_dir))?;
    let builder = MachineBuilder {
        config_path: config_path.map(Path::to_path_buf),
        sandbox: sandbox.clone(),
        aeon_place,
        board_sockets: rpc_host.board_sockets(),
        own_egregore,
    };
    let machine = Live::new(builder.build(&daemon_cfg)?);
    let strata_server = StrataServer::for_machine()?;
    let limits_agents = sandbox.systemd_run.is_some();
    let mut persistent_runner = PersistentRunner::new(
        persistent_pool.clone(),
        config_path.map(Path::to_path_buf),
        sandbox,
        manual_wakes,
        strata_server.clone(),
        shutdown.clone(),
    )?
    .with_next_wakes(next_wakes);
    let strata = LiveStrata::new(machine.clone(), strata_server.clone());
    let launcher = LiveLauncher::new(strata.clone());
    let live = LiveMachine {
        builder,
        scope,
        ledger_path: ledger_path.map(Path::to_path_buf),
        credentials,
        secrets: Arc::clone(&secrets),
        needs: live_needs.clone(),
        issue_config,
        bridge,
        slots: slots.clone(),
        strata: strata.clone(),
        interface: (face == Face::Interface).then(|| sender.clone()),
    };
    let reconnect = |repo: &RepoId, path: &Path, config| {
        let (project, warnings) = live.reconnect(repo, path, config)?;
        for warning in &warnings {
            log.record(&DaemonEvent::ManifestWarning { repo, warning })?;
        }
        Ok(project)
    };
    let apply = |config: &DaemonConfig, polled: &[&PolledProject]| live.apply(config, polled);
    let reread_keys = || secrets.reread(&live_needs.current());
    let mut projects = MachineRoster::new(
        daemon_config_path(config_path)?,
        daemon_cfg.clone(),
        ManifestRoster::new(polled, &reconnect),
        WatchedKeys::new(&reread_keys, connected_with),
        &apply,
    );
    let start_dir = env::current_dir()?;
    let cli_help = crate::render_cli_help();
    let graph_dir = dependency_graph_dir()?;
    let context = PassContext {
        daemon_cwd: Some(&start_dir),
        cli_help: Some(&cli_help),
        graph_dir: Some(&graph_dir),
        graph_registry: Some(&graph_registry),
        work_registry: Some(&work_registry),
        ..PassContext::default()
    };

    let archons = MachineArchons::new(SwarmStore::open(&db_path)?, persistent_pool.clone());
    let keeper_launcher = StrataUserLauncher { inner: &launcher, persistent_pool };
    let keeper = StrataKeeper::new(&strata_server, &strata, &keeper_launcher, log);
    startup.begin("strata", "looking for idle Strata servers")?;
    keeper.tend(Occasion::Startup)?;
    startup.finish("strata", "checked for idle Strata servers")?;
    let judge = |project: &ProjectConfig| live.decision_model(project);
    let machine_templates = machine_templates_dir()?;
    let clones = review_rules_dir()?;
    let git = |forge| -> Box<dyn GitInspector> { Box::new(build_local_git(forge, config_path)) };
    let rules = TimedRuleRunner { time_limit: REVIEW_RULES_TIME_LIMIT, output_dir: clones.clone() };
    let deps = DaemonDeps {
        worktrees: &worktrees,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &runtime_state,
        mirrors: &mirrors,
        specs: &specs,
        board: &specs,
        log,
        decision_model: &judge,
        review: Some(ReviewTools { clones: &clones, git: &git, rules: &rules }),
        archons: Some(&archons),
        machine_templates: Some(&machine_templates),
    };
    let aeon_store = SwarmStore::open(&db_path)?;
    // Recover any turns interrupted by a previous daemon crash before evaluating persistent agents.
    let _recovered: usize = aeon_store.recover_interrupted_turns(now_epoch_secs())?;
    // Agents that an earlier daemon started can already fill the slice, and a `--once` run has no later round.
    let memory_limit = limits_agents.then(|| {
        let agents = SliceScopes::new(AGENTS_SLICE);
        let mut watcher = MemoryLimitWatcher::new(&runtime_state, log);
        watcher.round(agents.memory(), now_epoch_secs());
        (watcher, agents)
    });
    startup.begin("aeon", "summoning aeon")?;
    // Release this machine before the loop, which may replace it.
    {
        let current = machine.current();
        let herdr = &current.herdr;
        if face == Face::Interface {
            match summon_aeon(&daemon_cfg, &deps, &aeon_store, herdr, &start_dir, &cli_help) {
                Err(err) => startup.warn(&format!("the aeon did not start: {err}"))?,
                Ok(()) => {
                    if let Err(err) = focus_shown_pane(&daemon_cfg, herdr) {
                        startup.warn(&format!("the shown pane could not be focused: {err}"))?;
                    }
                }
            }
        }
        name_aeon(&mut startup, herdr)?;
    }
    let mut inhibitor = SystemSleepInhibitor::default();
    // A loop on standby logs its own line, so the step names only a polling start.
    let started = match ledger.daemon_polling_state()? {
        DaemonPollingState::Paused | DaemonPollingState::Stopped => "started",
        DaemonPollingState::Polling => "started, polling",
    };
    startup.begin("daemon", "starting the daemon")?;
    startup.finish("daemon", started)?;
    let paths = Paths { config: config_path.map(Path::to_path_buf), sockets: rpc_host.sockets().clone() };
    let started = log.local_time(now_epoch_secs());
    // The interface drew every startup record itself, so its log follows only what comes after them.
    let drawn = log_hub.last_seq();
    let ran = match mode {
        RunMode::Once => {
            let now = now_epoch_secs();
            supervise_aeon(&daemon_cfg, &aeon_store, &deps, &start_dir, &cli_help, now, AeonLaunchPolicy::Strict)?;
            let services = ArchonServices {
                config: &daemon_cfg,
                store: &aeon_store,
                divining: &specs,
                ledger: &ledger,
                runtime_state: &runtime_state,
                log: deps.log,
            };
            drop(persistent_runner.tick(services, now)?);
            let once_result =
                run_once(&daemon_cfg, &projects.handles(), &deps, &mut inhibitor, now_epoch_secs, &context).map(drop);
            let drained = persistent_runner.drain_in_flight(services, now_epoch_secs).map(drop);
            persistent_runner.shutdown();
            // A `--once` run has no loop to ask working agents to stop. Ask after the drain, since a Stop can arrive
            // during it, and even when the pass or the drain failed.
            let asked = ask_agents_to_stop(deps.launcher, deps.ledger, deps.log, now_epoch_secs());
            once_result.and(drained).and(asked)
        }
        RunMode::Loop(interval_override) => thread::scope(|scope| {
            let memory_stops =
                limits_agents.then(|| MemoryStopWatcher::open(&db_path, &launcher, &slots, log)).transpose()?;
            let kept = scope.spawn(|| {
                keeper.keep(STRATA_TENDING_INTERVAL, |duration| shutdown.sleep(duration), || !shutdown.requested());
            });
            let watched_stops = memory_stops.map(|watcher| {
                let shutdown = &shutdown;
                let agents = SliceScopes::new(AGENTS_SLICE);
                scope.spawn(move || {
                    watcher.watch(
                        || agents.stopped_processes(),
                        |duration| shutdown.sleep(duration),
                        || !shutdown.requested(),
                        now_epoch_secs,
                    );
                })
            });
            let watched_limit = memory_limit.map(|(watcher, agents)| {
                let shutdown = &shutdown;
                scope.spawn(move || {
                    watcher.watch(
                        || agents.memory(),
                        |duration| shutdown.sleep(duration),
                        || !shutdown.requested(),
                        now_epoch_secs,
                    );
                })
            });
            let watched_pressure = limits_agents.then(|| {
                let (shutdown, agents) = (&shutdown, SliceScopes::new(AGENTS_SLICE));
                let watcher = MemoryPressureWatcher::new(&launcher, &runtime_state, log);
                scope.spawn(move || {
                    watcher.watch(
                        || agents.memory_stalls(),
                        |duration| shutdown.sleep(duration),
                        || !shutdown.requested(),
                        now_epoch_secs,
                    );
                })
            });
            let watched_transcripts = scope.spawn(|| {
                TranscriptWatcher::new(&runtime_state, log)
                    .watch(|duration| shutdown.sleep(duration), || !shutdown.requested());
            });
            let watched_usage = scope.spawn(|| {
                let usage = UsageWatcher { config: &slots, state: &runtime_state, output: &recent_output, log };
                usage.watch(
                    |since| logged_output(&default_db_path().map_err(|err| Error::Config(err.to_string()))?, since),
                    || agy_allowance(|| !shutdown.requested()),
                    |duration| shutdown.sleep(duration),
                    || !shutdown.requested(),
                    now_epoch_secs,
                );
            });
            let watched = startup
                .into_interface()
                .map(|ui| {
                    let operator = CliOperator::new(paths.clone(), sender.clone());
                    spawn_interface(ui, started, updates, operator, shutdown.clone())
                })
                .transpose()?;
            let fed = watched.is_some().then(|| scope.spawn(|| feed(&paths, &sender, &shutdown)));
            let log_sub = watched
                .is_some()
                .then(|| scope.spawn(|| subscribe_logs(&paths.sockets.swarm, drawn, &sender, &shutdown)));
            let stderr = if watched.is_some() {
                LoopErrors::Interface(Box::new(InterfaceErrors::new(sender.clone())))
            } else {
                LoopErrors::Console(io::stderr())
            };
            let options =
                ControllerOptions { interval_override, poll_step: Duration::from_secs(30), now_epoch_secs, stderr };
            let factory = FactoryController::new(&mut projects, &deps, &context, options);
            let mut controller = SwarmAeonController {
                factory,
                config: slots.clone(),
                store: &aeon_store,
                specs: &specs,
                ledger: &ledger,
                runtime_state: &runtime_state,
                persistent_runner: &mut persistent_runner,
                structured_log: log,
                deps: &deps,
                cwd: &start_dir,
                cli_help: &cli_help,
            };
            let supervised = run_supervision_loop(
                &mut controller,
                &runtime_state,
                &mut inhibitor,
                STANDBY_STEP,
                |duration| shutdown.sleep(duration),
                || !shutdown.requested(),
            );
            controller.persistent_runner.shutdown();
            shutdown.request();
            let joined = |what: &str| Error::Config(format!("the thread that {what} panicked"));
            if let Some(log_sub) = log_sub {
                log_sub.join().map_err(|_panic| joined("streams logs to the interface"))?;
            }
            if let Some(fed) = fed {
                fed.join().map_err(|_panic| joined("feeds the interface"))?;
            }
            if let Some(watched) = watched {
                await_interface(&watched, || io::stdout().is_terminal())?;
            }
            kept.join().map_err(|_panic| joined("stops idle Strata servers"))?;
            if let Some(watched_stops) = watched_stops {
                watched_stops.join().map_err(|_panic| joined("tells agents about stopped processes"))?;
            }
            if let Some(watched_limit) = watched_limit {
                watched_limit.join().map_err(|_panic| joined("watches the agents' memory limit"))?;
            }
            if let Some(watched_pressure) = watched_pressure {
                watched_pressure.join().map_err(|_panic| joined("watches the memory pressure on agents"))?;
            }
            watched_transcripts.join().map_err(|_panic| joined("reads agent transcripts"))?;
            watched_usage.join().map_err(|_panic| joined("reads usage"))?;
            supervised
        }),
    };
    // Tend the servers even when the pass failed, then report the failure.
    let tended = keeper.tend(mode.exit_occasion());
    ran?;
    tended?;
    Ok(ExitCode::SUCCESS)
}

/// Wraps the host [`egregore_contracts::HarnessLauncher`] for [`StrataKeeper`] so warm and in-flight persistent
/// workers are counted as active users of their Strata models without altering factory slot counts.
struct StrataUserLauncher<'a, L> {
    inner: &'a L,
    persistent_pool: PersistentPoolHandle,
}

impl<L: egregore_contracts::HarnessLauncher> egregore_contracts::HarnessLauncher for StrataUserLauncher<'_, L> {
    fn list_terminals(&self) -> Result<Vec<egregore_contracts::TerminalInfo>> {
        let mut terminals = self.inner.list_terminals()?;
        terminals.extend(self.persistent_pool.active_worker_terminals());
        Ok(terminals)
    }

    fn launch(&self, spec: &egregore_contracts::AgentLaunchSpec) -> Result<egregore_contracts::LaunchOutcome> {
        self.inner.launch(spec)
    }

    fn launch_aeon(&self, spec: &egregore_contracts::AeonLaunchSpec) -> Result<egregore_contracts::LaunchOutcome> {
        self.inner.launch_aeon(spec)
    }

    fn send(&self, address: &str, text: &str) -> Result<()> {
        self.inner.send(address, text)
    }

    fn kill_and_remove(&self, address: &str) -> Result<()> {
        self.inner.kill_and_remove(address)
    }

    fn finished_at(&self, address: &str) -> Result<Option<u64>> {
        self.inner.finished_at(address)
    }

    fn last_message(&self, session: &egregore_contracts::AgentSession) -> Result<Option<String>> {
        self.inner.last_message(session)
    }

    fn name_pending_tabs(
        &self,
        terminals: &[egregore_contracts::TerminalInfo],
    ) -> Result<Vec<egregore_contracts::NamedTab>> {
        self.inner.name_pending_tabs(terminals)
    }
}

/// Composite controller that supervises `aeon` and configured persistent agents beside the factory pass loop.
struct SwarmAeonController<'a, C> {
    factory: C,
    config: Live<DaemonConfig>,
    store: &'a SwarmStore,
    specs: &'a DiviningSpecStore,
    ledger: &'a SqliteLedger,
    runtime_state: &'a InMemorySwarmState,
    persistent_runner: &'a mut PersistentRunner,
    structured_log: &'a FaceLog,
    deps: &'a DaemonDeps<'a>,
    cwd: &'a Path,
    cli_help: &'a str,
}

impl<'a, C> SwarmAeonController<'a, C> {
    fn archon_services<'s>(&self, config: &'s DaemonConfig) -> ArchonServices<'s>
    where
        'a: 's,
    {
        ArchonServices {
            config,
            store: self.store,
            divining: self.specs,
            ledger: self.ledger,
            runtime_state: self.runtime_state,
            log: self.deps.log,
        }
    }
}

impl<C: Controller> Controller for SwarmAeonController<'_, C> {
    fn tick(&mut self, inhibitor: &mut dyn SleepInhibitor) {
        let cfg = self.config.current();
        let now = now_epoch_secs();
        if let Err(err) =
            supervise_aeon(&cfg, self.store, self.deps, self.cwd, self.cli_help, now, AeonLaunchPolicy::BestEffort)
        {
            drop(self.deps.log.record(&DaemonEvent::CallFailed { repo: None, call: "supervise aeon", error: &err }));
        }
        let services = self.archon_services(&cfg);
        let routed = self.persistent_runner.tick(services, now);
        report_routed(self.structured_log, self.deps.log, routed, now);
        self.factory.tick(inhibitor);
    }

    fn rest(&mut self, inhibitor: &mut dyn SleepInhibitor, sleep: &mut dyn FnMut(Duration) -> Slept) -> Rested {
        self.factory.rest(inhibitor, sleep)
    }

    fn polling_changed(&mut self, state: DaemonPollingState, inhibitor: &mut dyn SleepInhibitor) {
        self.factory.polling_changed(state, inhibitor);
    }

    fn stand_by(&mut self) {
        // Leave `aeon` and waking persistent agents to `tick`, so a daemon on standby prompts and wakes none.
        let cfg = self.config.current();
        let now = now_epoch_secs();
        let services = self.archon_services(&cfg);
        let settled = self.persistent_runner.settle_turns(services, now);
        report_routed(self.structured_log, self.deps.log, settled, now);
        self.factory.stand_by();
    }
}

/// Publishes what the persistent agents did to the daemon log, or why they could not be supervised.
fn report_routed(structured_log: &FaceLog, log: &dyn DaemonLog, routed: Result<Vec<(String, RouteOutcome)>>, now: u64) {
    match routed {
        Ok(outcomes) => {
            for (agent_name, outcome) in outcomes {
                emit_persistent_outcome(structured_log, &agent_name, &outcome, now);
            }
        }
        Err(err) => {
            drop(log.record(&DaemonEvent::CallFailed { repo: None, call: "route persistent agents", error: &err }));
        }
    }
}

/// Publishes archon wake and hold events to the daemon log so `Panel::Log` and
/// `egregore archon tail` display them live.
fn emit_persistent_outcome(log: &FaceLog, agent_name: &str, outcome: &RouteOutcome, now: u64) {
    let (verb, tone, text) = match outcome {
        RouteOutcome::Slept { .. } => return,
        RouteOutcome::Held { reason, retry_at } if reason.is_refusal() => (
            "agent-held",
            LogTone::Warning,
            format!("archon `{agent_name}` wake held ({reason:?}, retry at {retry_at})"),
        ),
        RouteOutcome::Held { .. } => return,
        RouteOutcome::Dispatched { batch_id, trigger, outcome, error_text } => {
            let tone = match outcome {
                egregore_swarm_core::BatchOutcome::Failed | egregore_swarm_core::BatchOutcome::RateLimited => {
                    LogTone::Warning
                }
                egregore_swarm_core::BatchOutcome::Running
                | egregore_swarm_core::BatchOutcome::Completed
                | egregore_swarm_core::BatchOutcome::Silent => LogTone::Quiet,
            };
            let detail = match (outcome, error_text.as_deref().filter(|text| !text.trim().is_empty())) {
                (egregore_swarm_core::BatchOutcome::Failed, Some(err)) => format!(": {err}"),
                _ => String::new(),
            };
            (
                "agent-wake",
                tone,
                format!("archon `{agent_name}` {trigger} batch {batch_id} finished: {}{detail}", outcome.as_str()),
            )
        }
    };
    let timestamp = log.structured().local_time(now);
    drop(log.structured().emit(&LogRecord { timestamp, ..LogRecord::sentence(tone, verb, text) }));
}

/// Ensures the `aeon` terminal is running and delivers any due scheduled watch prompt via `swarm/daemon`. While
/// polling is paused or stopped, it does neither.
fn supervise_aeon(
    daemon_cfg: &DaemonConfig,
    store: &SwarmStore,
    deps: &DaemonDeps<'_>,
    cwd: &Path,
    cli_help: &str,
    now: u64,
    policy: AeonLaunchPolicy,
) -> Result<()> {
    let Some(aeon_cfg) = &daemon_cfg.aeon else {
        return Ok(());
    };
    if deps.ledger.daemon_polling_state()?.stands_by() {
        return Ok(());
    }
    let terminals = deps.launcher.list_terminals()?;
    let environment = aeon_environment(daemon_cfg, cwd)?;
    let sections = [factory_aeon_section(daemon_cfg, aeon_cfg)];
    let services = AeonServices { store, runtime_state: deps.runtime_state, launcher: deps.launcher };
    let mut record = |event: &AeonEvent<'_>| record_aeon_event(deps.ledger, deps.log, event, now);
    let launched = ensure_aeon_running(
        daemon_cfg,
        &services,
        &terminals,
        AeonSite { cwd, environment: &environment, sections: &sections, cli_help },
        (regina_hour(now), now),
        policy,
        &mut record,
    )?;
    if launched.is_none() {
        let aeon = terminals.iter().find(|terminal| is_aeon_terminal(terminal));
        let _sent = prompt_aeon_watch(daemon_cfg, &services, aeon, now, factory_aeon_watch_prompt(), &mut record)?;
    }
    Ok(())
}

/// Returns what this machine offers every agent, warning when bubblewrap is not installed or agents cannot be limited.
fn sandbox_host(startup: &mut Steps<'_>, own_egregore: &Path, daemon_cfg: &DaemonConfig) -> Result<SandboxHost> {
    let mut host = SandboxHost::for_machine()?;
    if host.bwrap.is_none() {
        startup.alarm(
            "sandbox",
            "no servitor will start, because servitors run only inside bubblewrap and `bwrap` is not on PATH. Install bubblewrap and restart the daemon.",
        )?;
    }
    limit_agents(startup, &mut host, daemon_cfg)?;
    // Agents find this build first on their PATH. A build outside the home directories the sandbox shows, such as one
    // under `target/`, has to be shown to servitors too.
    host.read_only.push(own_egregore.to_path_buf());
    // Servitors keep the same memory as the daemon and every other session.
    if let Some(memory_dir) = default_db_path().ok().as_deref().and_then(Path::parent) {
        host.writable.push(memory_dir.to_path_buf());
    }
    Ok(host)
}

/// Has `host` start agents in the limited slice, or warns why they run without limits. Archons that an earlier daemon
/// started get their limits too.
fn limit_agents(startup: &mut Steps<'_>, host: &mut SandboxHost, daemon_cfg: &DaemonConfig) -> Result<()> {
    let Some(reason) = host.limit_agents(Shares::of_machine(daemon_cfg)) else {
        if host.systemd_run.is_some() {
            for warning in relimit_archons(daemon_cfg) {
                startup.warn(&warning)?;
            }
        }
        return Ok(());
    };
    startup.alarm_on_record("limits", &format!("agents run without CPU and memory limits, because {reason}"))
}

/// Runs the interface on its own thread until the operator stops it, then asks the daemon to stop too. Returns the
/// channel that carries how the interface ended.
fn spawn_interface(
    mut ui: Box<Interface>,
    started: String,
    updates: Receiver<Update>,
    operator: CliOperator,
    shutdown: ShutdownSignal,
) -> Result<Receiver<Result<()>>> {
    let (ended, outcome) = mpsc::channel();
    thread::Builder::new().name("egregore-interface".to_owned()).spawn(move || {
        let ran = ui.run(&started, &updates, &operator, &|| !shutdown.requested()).map_err(Error::Io);
        // Hand the terminal back before the daemon can exit.
        drop(ui);
        shutdown.request();
        drop(ended.send(ran));
    })?;
    Ok(outcome)
}

/// Waits for the interface to end while its terminal is open. Crossterm reads a closed terminal in a loop that never
/// returns, so once the terminal is gone the daemon stops without the interface rather than wait on it forever.
fn await_interface(outcome: &Receiver<Result<()>>, terminal_open: impl Fn() -> bool) -> Result<()> {
    loop {
        match outcome.recv_timeout(INTERFACE_CHECK) {
            Ok(ran) => return ran,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(Error::Config("the thread that runs the interface panicked".to_owned()));
            }
            Err(RecvTimeoutError::Timeout) if !terminal_open() => return Ok(()),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Returns `count` with the noun that fits it, as `1 project` or `3 projects`.
fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use egregore_factory_ledger::SqliteLedger;
    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::error::{Error, Result};
    use egregore_factory_rules::ports::{DaemonPollingState, LedgerStore as _, RepoId};

    use super::{PolledProject, WaitingProject, await_interface, polled_names, stand_by_from_start};

    #[test]
    fn starting_in_standby_keeps_a_stopped_factory_stopped_and_pauses_any_other() {
        // Setup
        let ledger = SqliteLedger::open_in_memory().expect("ledger");
        let states = [DaemonPollingState::Stopped, DaemonPollingState::Paused, DaemonPollingState::Polling];

        // Execute
        let started = states.map(|state| {
            ledger.set_daemon_polling_state(state, 100).expect("state");
            stand_by_from_start(&ledger).expect("stand by");
            ledger.daemon_polling_state().expect("state")
        });

        // Assert
        let expected = [DaemonPollingState::Stopped, DaemonPollingState::Paused, DaemonPollingState::Paused];
        assert_eq!(started, expected);
    }

    #[test]
    fn a_stopping_daemon_waits_for_the_interface_while_its_terminal_is_open() {
        // Setup
        let (ended, outcome) = mpsc::channel();
        let interface = thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            drop(ended.send(Err(Error::Config("the terminal could not be drawn".to_owned()))));
        });

        // Execute
        let waited = await_interface(&outcome, || true);

        // Assert
        interface.join().expect("interface thread");
        assert_eq!(
            waited.map_err(|err| err.to_string()),
            Err("Configuration error: the terminal could not be drawn".to_owned())
        );
    }

    #[test]
    fn a_stopping_daemon_stops_waiting_for_an_interface_whose_terminal_closed() {
        // Setup
        let (_stuck, outcome) = mpsc::channel::<Result<()>>();

        // Execute
        let waited = await_interface(&outcome, || false);

        // Assert
        assert!(waited.is_ok());
    }

    #[test]
    fn an_interface_that_panicked_is_an_error() {
        // Setup
        let (ended, outcome) = mpsc::channel::<Result<()>>();
        drop(ended);

        // Execute
        let waited = await_interface(&outcome, || true);

        // Assert
        assert!(waited.is_err());
    }

    #[test]
    fn what_persistent_agents_did_and_why_they_could_not_be_supervised_both_reach_the_log() {
        // Setup
        use crate::interface::FaceLog;
        use egregore_factory_rules::daemon_log::StructuredDaemonLog;
        use egregore_swarm_daemon::RouteOutcome;
        use egregore_swarm_runtime::daemon_log::{LogHub, StructuredLogWriter};
        use std::io;
        use std::sync::Arc;

        let hub = Arc::new(LogHub::new(16));
        let log = FaceLog::Interface(StructuredLogWriter::console_only(io::sink()).with_hub(Arc::clone(&hub)));
        let lines = StructuredDaemonLog::new(&log);
        let held = RouteOutcome::Held { reason: egregore_swarm_core::HoldReason::HarnessCooling, retry_at: 300 };

        // Execute
        super::report_routed(&log, &lines, Ok(vec![("herald".to_owned(), held)]), 100);
        super::report_routed(&log, &lines, Err(Error::Config("the mailbox is gone".to_owned())), 101);

        // Assert
        let [outcome, failure] = hub.recent_after(0, 10).try_into().expect("two records");
        assert_eq!(outcome.verb, "agent-held");
        assert!(format!("{failure:?}").contains("the mailbox is gone"), "{failure:?}");
    }

    #[test]
    fn emit_persistent_outcome_publishes_refusals_and_dispatches_but_skips_settling_holds() {
        // Setup
        use crate::interface::FaceLog;
        use egregore_contracts::LogTone;
        use egregore_swarm_daemon::RouteOutcome;
        use egregore_swarm_runtime::daemon_log::LogHub;
        use std::io;
        use std::sync::Arc;

        let hub = Arc::new(LogHub::new(16));
        let log = FaceLog::Interface(
            egregore_swarm_runtime::daemon_log::StructuredLogWriter::console_only(io::sink())
                .with_hub(Arc::clone(&hub)),
        );

        // Execute
        super::emit_persistent_outcome(
            &log,
            "herald",
            &RouteOutcome::Held { reason: egregore_swarm_core::HoldReason::Settling, retry_at: 200 },
            100,
        );
        super::emit_persistent_outcome(
            &log,
            "herald",
            &RouteOutcome::Held { reason: egregore_swarm_core::HoldReason::HarnessCooling, retry_at: 300 },
            101,
        );
        super::emit_persistent_outcome(
            &log,
            "herald",
            &RouteOutcome::Dispatched {
                batch_id: "batch-1".to_owned(),
                trigger: egregore_swarm_core::TriggerKind::Mailbox,
                outcome: egregore_swarm_core::BatchOutcome::Completed,
                error_text: None,
            },
            102,
        );
        super::emit_persistent_outcome(
            &log,
            "herald",
            &RouteOutcome::Dispatched {
                batch_id: "batch-2".to_owned(),
                trigger: egregore_swarm_core::TriggerKind::Mailbox,
                outcome: egregore_swarm_core::BatchOutcome::Failed,
                error_text: Some("turn stalled: claude reported no events for 3600s".to_owned()),
            },
            103,
        );
        let records = hub.recent_after(0, 10);

        // Assert
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].verb, "agent-held");
        assert_eq!(records[0].tone, LogTone::Warning);
        assert_eq!(records[1].verb, "agent-wake");
        assert_eq!(records[1].tone, LogTone::Quiet);
        assert_eq!(records[2].verb, "agent-wake");
        assert_eq!(records[2].tone, LogTone::Warning);
        assert!(records[2].text.contains("turn stalled: claude reported no events for 3600s"), "{}", records[2].text);
    }

    #[test]
    fn strata_user_launcher_forwards_terminal_calls_to_inner_launcher() {
        // Setup
        use egregore_contracts::{
            AeonLaunchSpec, AgentLaunchSpec, HarnessLauncher, LaunchOutcome, NamedTab, TerminalInfo,
        };
        use std::sync::Mutex;

        struct StubLauncher {
            killed: Mutex<Vec<String>>,
        }
        impl HarnessLauncher for StubLauncher {
            fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
                Ok(vec![TerminalInfo {
                    address: "t-inner".to_owned(),
                    name: Some("spec-1".to_owned()),
                    cwd: std::path::PathBuf::from("/tmp"),
                    status_state: "idle".to_owned(),
                    labels: std::collections::BTreeMap::new(),
                    activity: egregore_contracts::TerminalActivity::default(),
                }])
            }
            fn launch(&self, _spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
                Ok(LaunchOutcome::Launched {
                    terminal_address: "t-1".to_owned(),
                    tab: egregore_contracts::TabNaming::Named,
                })
            }
            fn launch_aeon(&self, _spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
                Ok(LaunchOutcome::Launched {
                    terminal_address: "t-aeon".to_owned(),
                    tab: egregore_contracts::TabNaming::Named,
                })
            }
            fn send(&self, _address: &str, _text: &str) -> Result<()> {
                Ok(())
            }
            fn kill_and_remove(&self, address: &str) -> Result<()> {
                self.killed
                    .lock()
                    .map_err(|err| egregore_contracts::Error::Config(err.to_string()))?
                    .push(address.to_owned());
                Ok(())
            }
            fn finished_at(&self, _: &str) -> Result<Option<u64>> {
                Ok(Some(7))
            }
            fn last_message(&self, session: &egregore_contracts::AgentSession) -> Result<Option<String>> {
                Ok(Some(format!("on it in {}", session.session_id)))
            }

            fn name_pending_tabs(&self, _terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
                Ok(vec![NamedTab { address: "t-inner".to_owned(), name: "tab-1".to_owned() }])
            }
        }

        let inner = StubLauncher { killed: Mutex::new(Vec::new()) };
        let pool = crate::persistent_runner::PersistentPoolHandle::new().expect("pool");
        let wrapper = super::StrataUserLauncher { inner: &inner, persistent_pool: pool.clone() };

        // Execute
        let terminals = wrapper.list_terminals().expect("list_terminals");
        let tabs = wrapper.name_pending_tabs(&terminals).expect("name_pending_tabs");
        wrapper.kill_and_remove("t-42").expect("kill_and_remove");
        let finished_at = wrapper.finished_at("t-42").expect("finished_at");
        let session = egregore_contracts::AgentSession {
            harness: "claude".to_owned(),
            session_id: "s1".to_owned(),
            transcript: std::path::PathBuf::from("/s1.jsonl"),
        };
        let last_message = wrapper.last_message(&session).expect("last_message");
        let killed = inner.killed.lock().expect("lock").clone();
        pool.shutdown();

        // Assert
        assert_eq!(terminals.len(), 1);
        assert_eq!(terminals[0].address, "t-inner");
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].name, "tab-1");
        assert_eq!(killed, vec!["t-42".to_owned()]);
        assert_eq!(finished_at, Some(7));
        assert_eq!(last_message.as_deref(), Some("on it in s1"));
    }

    #[test]
    fn the_start_says_when_it_polls_nothing_and_when_every_project_waits() {
        // Setup
        let waiting = PolledProject::Waiting(WaitingProject {
            repo: RepoId::parse("acme/billing").expect("repo"),
            path: PathBuf::from("/src/billing"),
            config: ProjectConfig::parse("default_branch = \"main\"\n").expect("manifest"),
            reason: "FORGEJO_TOKEN is not set".to_owned(),
        });

        // Execute
        let said = [polled_names(&[]), polled_names(&[waiting])];

        // Assert
        assert_eq!(said, ["no projects to poll", "every project waits for a key"]);
    }
}
