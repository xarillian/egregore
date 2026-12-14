//! Bare `egregore`: starts the demiurge, standby daemon (paused, no polling), and decision panes in Herdr.

use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::daemon::roles::Role;
use egregore_domain::daemon::world::PassOverlay;
use egregore_domain::demiurge::{DAEMON_TERMINAL_NAME, DEMIURGE_TERMINAL_NAME, is_demiurge_terminal};
use egregore_domain::environment::AgentEnvironment;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{DaemonPollingState, HarnessLauncher as _, LedgerStore as _, RepoId, TerminalInfo};
use egregore_engine::daemon::{DaemonDeps, ReadPolicy};
use egregore_engine::decision_panes::restore_decision_panes;
use egregore_engine::demiurge::{DemiurgeSite, ensure_demiurge_running};
use egregore_engine::time::regina_hour;
use egregore_runtime::daemon_log::DaemonLogWriter;
use egregore_runtime::herdr::{ChildSpec, HerdrAdapter, MOD_NAME, app_home, install_mods};
use egregore_runtime::strata::{StrataLauncher, StrataServer};
use egregore_runtime::worktree::LocalWorktreeManager;

use crate::credentials::{daemon_is_serving, daemon_warnings};
use crate::projects::{ProjectScope, chosen_projects};
use crate::wiring::{
    build_herdr_launcher, decision_model, load_daemon_config, load_runnable_projects, now_epoch_secs, open_ledger,
};

/// Starts the demiurge, a standby (paused) daemon beneath it, and the decision panes, then shows the demiurge.
///
/// Without `[demiurge]`, refuses to start and tells the maintainer how to configure it or run `egregore daemon run`.
pub(crate) fn handle_workspace(config_path: Option<&Path>, ledger_path: Option<&Path>) -> Result<ExitCode> {
    let daemon_cfg = load_daemon_config(config_path)?;
    if daemon_cfg.demiurge.is_none() {
        writeln!(
            io::stderr().lock(),
            "Error: no [demiurge] table is configured in ~/.config/egregore/config.toml.\n\
             Add [demiurge] (an empty table takes the defaults) to launch the Herdr workspace, or run \
             `egregore daemon run` to run the daemon directly."
        )?;
        return Ok(ExitCode::FAILURE);
    }

    let cwd = env::current_dir()?;
    // Check here, not only in the daemon's tab, so a refusal reaches the maintainer instead of a tab that closed.
    load_runnable_projects(&daemon_cfg, &ProjectScope::StartedIn(cwd.clone()))?;
    let launcher = build_herdr_launcher(&daemon_cfg, config_path)?;
    warn_on_failure("install the Egregore mods into Herdr", app_home().and_then(|home| install_mods(&home)))?;
    let demiurge_was_live = launcher.list_terminals()?.iter().any(is_demiurge_terminal);
    ensure_demiurge(&daemon_cfg, &launcher, &cwd, ledger_path)?;
    ensure_standby_daemon(&launcher, &cwd, config_path, ledger_path)?;
    if let Err(err) = wait_for_daemon(&launcher) {
        if !demiurge_was_live {
            launcher.kill_and_remove(DEMIURGE_TERMINAL_NAME)?;
        }
        return Err(err);
    }
    warn_on_failure("reopen the decision panes", restore_panes(&launcher, ledger_path))?;
    warn_on_failure("read the daemon's startup warnings", show_daemon_warnings())?;
    show_demiurge(&launcher)
}

/// Prints what the daemon could not set up, such as a notifier with no token, here rather than only in its tab.
fn show_daemon_warnings() -> Result<()> {
    let mut stderr = io::stderr().lock();
    for warning in daemon_warnings()? {
        writeln!(stderr, "warning: {warning}")?;
    }
    Ok(())
}

/// Reopens whichever of the decisions, approvals, and spec review panes is missing beside the demiurge, so running
/// `egregore` again on a running workspace brings back a pane the maintainer closed.
fn restore_panes(launcher: &HerdrAdapter, ledger_path: Option<&Path>) -> Result<()> {
    let terminals = launcher.list_terminals()?;
    let demiurge = terminals
        .iter()
        .find(|terminal| is_demiurge_terminal(terminal))
        .ok_or_else(|| Error::Config("no demiurge terminal is live".to_owned()))?;
    let ledger = open_ledger(ledger_path)?;
    let egregore = env::current_exe()?;
    let opened = restore_decision_panes(launcher, &ledger, MOD_NAME, &demiurge.address, &egregore, now_epoch_secs())?;
    if !opened.is_empty() {
        let titles: Vec<&str> = opened.iter().map(|view| view.title()).collect();
        writeln!(io::stdout().lock(), "Opened the {} pane(s) beside {DEMIURGE_TERMINAL_NAME}.", titles.join(", "))?;
    }
    Ok(())
}

/// Warns that `action` failed without stopping the workspace, as the panes only show what the ledger already holds.
fn warn_on_failure(action: &str, outcome: Result<()>) -> Result<()> {
    if let Err(err) = outcome {
        writeln!(io::stderr().lock(), "warning: could not {action}: {err}")?;
    }
    Ok(())
}

fn ensure_demiurge(
    daemon_cfg: &DaemonConfig,
    launcher: &HerdrAdapter,
    cwd: &Path,
    ledger_path: Option<&Path>,
) -> Result<()> {
    let worktrees = LocalWorktreeManager;
    let ledger = open_ledger(ledger_path)?;
    let log = DaemonLogWriter::console_only(io::stderr());
    let strata = StrataLauncher::new(launcher, daemon_cfg.strata.clone(), StrataServer::for_machine()?);
    let judge = decision_model(None, None);
    let deps =
        DaemonDeps { worktrees: &worktrees, launcher: &strata, ledger: &ledger, log: &log, decision_model: &judge };
    let terminals = launcher.list_terminals()?;
    let mut overlay = PassOverlay::default();
    let now = now_epoch_secs();
    let clock = (regina_hour(now), now);
    let environment = demiurge_environment(daemon_cfg, cwd)?;
    let cli_help = crate::render_cli_help();
    ensure_demiurge_running(
        daemon_cfg,
        &deps,
        &terminals,
        DemiurgeSite { cwd, environment: &environment, cli_help: &cli_help },
        clock,
        &mut overlay,
        ReadPolicy::Strict,
    )?;

    if launcher.list_terminals()?.iter().any(is_demiurge_terminal) {
        return Ok(());
    }
    Err(Error::Config("no demiurge could start; see the log lines above".to_owned()))
}

/// Returns what the demiurge receives: `[agents.demiurge]` of the machine config under that of the project holding
/// `cwd`, or the machine config's alone outside every project.
fn demiurge_environment(daemon_cfg: &DaemonConfig, cwd: &Path) -> Result<AgentEnvironment> {
    let cwd = fs::canonicalize(cwd)?;
    let holding = chosen_projects(daemon_cfg, &ProjectScope::StartedIn(cwd.clone()))?.into_iter().find_map(|entry| {
        let root = fs::canonicalize(&entry.path).ok().filter(|root| cwd.starts_with(root))?;
        Some((entry, root))
    });
    let Some((entry, root)) = holding else {
        return Ok(AgentEnvironment::demiurge_outside_projects(&daemon_cfg.agents));
    };
    let repo = RepoId::parse(&entry.repo)?;
    let agents = ProjectConfig::load_or_default(&root)?.agents;
    Ok(AgentEnvironment::for_project(Role::Demiurge, &repo, &root, &daemon_cfg.agents, &agents))
}

fn ensure_standby_daemon(
    launcher: &HerdrAdapter,
    cwd: &Path,
    config_path: Option<&Path>,
    ledger_path: Option<&Path>,
) -> Result<()> {
    if launcher.list_terminals()?.iter().any(is_daemon_terminal) {
        return Ok(());
    }
    let ledger = open_ledger(ledger_path)?;
    ledger.set_daemon_polling_state(DaemonPollingState::Paused, now_epoch_secs())?;
    let mut argv =
        vec![env::current_exe()?.display().to_string(), "daemon".to_owned(), "run".to_owned(), "--paused".to_owned()];
    if let Some(config) = config_path {
        argv.extend(["--config".to_owned(), config.display().to_string()]);
    }
    if let Some(ledger) = ledger_path {
        argv.extend(["--ledger".to_owned(), ledger.display().to_string()]);
    }
    launcher.start_child(&ChildSpec { name: DAEMON_TERMINAL_NAME, parent: DEMIURGE_TERMINAL_NAME, cwd, argv: &argv })
}

/// How long `egregore` waits for the daemon to be ready, which may include a person unlocking a password manager.
const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(300);
/// How long before `egregore` says what it is waiting for.
const DAEMON_READY_HINT_AFTER: Duration = Duration::from_secs(3);

/// Waits until the daemon serves credentials, which it does only once it holds every secret and has connected every
/// project, so a missing token stops `egregore` here instead of closing the daemon's tab.
fn wait_for_daemon(launcher: &HerdrAdapter) -> Result<()> {
    let started = Instant::now();
    let mut hinted = false;
    loop {
        if daemon_is_serving()? {
            return Ok(());
        }
        if !launcher.list_terminals()?.iter().any(is_daemon_terminal) {
            return Err(daemon_stopped(launcher));
        }
        if !hinted && started.elapsed() >= DAEMON_READY_HINT_AFTER {
            writeln!(
                io::stderr().lock(),
                "Waiting for {DAEMON_TERMINAL_NAME} to read its secrets. If a password manager asks, answer it in the \
                 {DAEMON_TERMINAL_NAME} tab."
            )?;
            hinted = true;
        }
        if started.elapsed() >= DAEMON_READY_TIMEOUT {
            return Err(Error::Config(format!(
                "{DAEMON_TERMINAL_NAME} was not ready after {} seconds; see its tab",
                DAEMON_READY_TIMEOUT.as_secs()
            )));
        }
        thread::sleep(Duration::from_millis(500));
    }
}

/// Returns the error a daemon that exited before it was ready printed, as its tab last showed it.
fn daemon_stopped(launcher: &HerdrAdapter) -> Error {
    let shown = launcher.last_screen(DAEMON_TERMINAL_NAME).unwrap_or_default();
    let last_error = shown.lines().rev().map(str::trim).find(|line| !line.is_empty()).unwrap_or("no output");
    Error::Config(format!("{DAEMON_TERMINAL_NAME} stopped before it was ready: {last_error}"))
}

fn is_daemon_terminal(terminal: &TerminalInfo) -> bool {
    terminal.name.as_deref() == Some(DAEMON_TERMINAL_NAME)
}

/// Attaches this terminal to the demiurge, unless it already runs inside a Herdr terminal that shows it as a tab.
fn show_demiurge(launcher: &HerdrAdapter) -> Result<ExitCode> {
    if env::var_os("HC_TERMINAL_ID").is_some_and(|id| !id.is_empty()) {
        writeln!(
            io::stdout().lock(),
            "Started {DEMIURGE_TERMINAL_NAME} with {DAEMON_TERMINAL_NAME} in standby (paused). Run `egregore daemon \
             run` to start polling."
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let status = launcher.attach(DEMIURGE_TERMINAL_NAME)?;
    Ok(if status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}
