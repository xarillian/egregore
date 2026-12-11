//! `egregore daemon run` and `egregore daemon pause`: control and run the dispatch and cleanup daemon.

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use clap::{Args, Subcommand};

use egregore_domain::demiurge::DAEMON_TERMINAL_NAME;
use egregore_domain::error::Result;
use egregore_domain::ports::{DaemonPollingState, DecisionReplyReader, HarnessLauncher as _, LedgerStore as _};
use egregore_engine::daemon::{
    DaemonDeps, LoopOptions, PassContext, ProjectHandle, run_loop_with_context, run_once_with_context,
};
use egregore_runtime::daemon_log::{self, DaemonLogWriter};
use egregore_runtime::herdr::HerdrAdapter;
use egregore_runtime::notify::discord::DiscordNotifier;
use egregore_runtime::sleep::SystemSleepInhibitor;
use egregore_runtime::strata::{StrataLauncher, StrataServer};
use egregore_runtime::worktree::LocalWorktreeManager;

use crate::projects::{ProjectScope, ProjectScopeArgs};
use crate::wiring::{
    OwnedProject, build_herdr_launcher, connect_projects, decision_model, digest_delivery, load_daemon_config,
    load_runnable_projects, now_epoch_secs, open_ledger, resolve_secret,
};

#[derive(Subcommand)]
pub(crate) enum DaemonAction {
    /// Start polling and dispatching work, or resume a standby daemon running in Herdr.
    Run(DaemonRunArgs),
    /// Pause a running daemon so it stops polling after any in-flight pass.
    Pause(DaemonPauseArgs),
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
pub(crate) struct DaemonPauseArgs {
    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,
}

pub(crate) fn handle_daemon(action: DaemonAction) -> Result<ExitCode> {
    match action {
        DaemonAction::Run(args) => handle_run(args),
        DaemonAction::Pause(args) => handle_pause(args.ledger.as_deref()),
    }
}

fn handle_pause(ledger_path: Option<&Path>) -> Result<ExitCode> {
    let ledger = open_ledger(ledger_path)?;
    ledger.set_daemon_polling_state(DaemonPollingState::Paused, now_epoch_secs())?;
    writeln!(io::stdout().lock(), "Daemon paused. Run `egregore daemon run` to resume polling.")?;
    Ok(ExitCode::SUCCESS)
}

fn handle_run(args: DaemonRunArgs) -> Result<ExitCode> {
    let DaemonRunArgs { config, scope, once, paused, foreground, interval_secs, ledger: ledger_path } = args;
    let config_path = config.as_deref();

    if once {
        return run_foreground(config_path, &scope.scope()?, RunMode::Once, ledger_path.as_deref());
    }
    if paused.paused {
        let ledger = open_ledger(ledger_path.as_deref())?;
        ledger.set_daemon_polling_state(DaemonPollingState::Paused, now_epoch_secs())?;
        return run_foreground(
            config_path,
            &scope.scope()?,
            RunMode::Loop(interval_secs.map(Duration::from_secs)),
            ledger_path.as_deref(),
        );
    }

    if !foreground.foreground && live_daemon_terminal() {
        let ledger = open_ledger(ledger_path.as_deref())?;
        let previous = ledger.daemon_polling_state()?;
        ledger.set_daemon_polling_state(DaemonPollingState::Polling, now_epoch_secs())?;
        let msg = match previous {
            DaemonPollingState::Paused => "Daemon polling started.",
            DaemonPollingState::Polling => "Daemon is already polling.",
        };
        writeln!(io::stdout().lock(), "{msg}")?;
        return Ok(ExitCode::SUCCESS);
    }

    let ledger = open_ledger(ledger_path.as_deref())?;
    ledger.set_daemon_polling_state(DaemonPollingState::Polling, now_epoch_secs())?;
    run_foreground(
        config_path,
        &scope.scope()?,
        RunMode::Loop(interval_secs.map(Duration::from_secs)),
        ledger_path.as_deref(),
    )
}

fn live_daemon_terminal() -> bool {
    HerdrAdapter::default()
        .list_terminals()
        .is_ok_and(|terminals| terminals.iter().any(|t| t.name.as_deref() == Some(DAEMON_TERMINAL_NAME)))
}

#[derive(Clone, Copy)]
enum RunMode {
    Once,
    Loop(Option<Duration>),
}

fn run_foreground(
    config_path: Option<&Path>,
    scope: &ProjectScope,
    mode: RunMode,
    ledger_path: Option<&Path>,
) -> Result<ExitCode> {
    let daemon_cfg = load_daemon_config(config_path)?;
    let owned = connect_projects(load_runnable_projects(&daemon_cfg, scope)?, &daemon_cfg)?;
    let ledger = open_ledger(ledger_path)?;
    let worktrees = LocalWorktreeManager;
    let herdr = build_herdr_launcher(&daemon_cfg, config_path)?;
    let launcher = StrataLauncher::new(&herdr, daemon_cfg.strata.clone(), StrataServer::for_machine()?);
    let handles: Vec<ProjectHandle<'_>> = owned.iter().map(OwnedProject::handle).collect();
    let start_dir = env::current_dir()?;
    let cli_help = crate::render_cli_help();
    let discord_reader = daemon_cfg
        .notify
        .as_ref()
        .and_then(|n| n.discord.as_ref())
        .and_then(|d| resolve_secret("DISCORD_BOT_TOKEN").map(|tok| DiscordNotifier::new(tok, d.user_id.clone())));
    let reply_reader: Option<&dyn DecisionReplyReader> = match &discord_reader {
        Some(d) => Some(d),
        None => None,
    };
    let context =
        PassContext { daemon_cwd: Some(&start_dir), reply_reader, cli_help: Some(&cli_help), ..PassContext::default() };

    let log = DaemonLogWriter::stdout(daemon_log::default_path()?)?;
    let judge = decision_model(None, config_path);
    let deps =
        DaemonDeps { worktrees: &worktrees, launcher: &launcher, ledger: &ledger, log: &log, decision_model: &judge };
    let mut inhibitor = SystemSleepInhibitor::default();
    match mode {
        RunMode::Once => {
            let _summary = run_once_with_context(
                &daemon_cfg,
                &handles,
                &deps,
                &mut inhibitor,
                now_epoch_secs,
                || digest_delivery(&daemon_cfg),
                &context,
            )?;
        }
        RunMode::Loop(interval_override) => {
            let interval = interval_override.unwrap_or_else(|| Duration::from_secs(daemon_cfg.poll_interval_secs));
            run_loop_with_context(
                &daemon_cfg,
                &handles,
                &deps,
                &mut inhibitor,
                LoopOptions {
                    interval,
                    poll_step: Duration::from_secs(30),
                    standby_step: Duration::from_secs(2),
                    now_epoch_secs,
                    sleep_fn: thread::sleep,
                    connect_digest: || digest_delivery(&daemon_cfg),
                    keep_running: || true,
                    stderr: io::stderr(),
                },
                &context,
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}
