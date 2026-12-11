//! `egregore` with no subcommand: the demiurge in Herdr, and the daemon in a terminal under it.

use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::ExitCode;

use egregore_adapters::daemon_log::DaemonLogWriter;
use egregore_adapters::herdr::{ChildSpec, HerdrAdapter, app_home, install_mod};
use egregore_adapters::strata::{StrataLauncher, StrataServer};
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::daemon::roles::Role;
use egregore_domain::daemon::world::PassOverlay;
use egregore_domain::demiurge::{DAEMON_TERMINAL_NAME, DEMIURGE_TERMINAL_NAME, is_demiurge_terminal};
use egregore_domain::environment::AgentEnvironment;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{HarnessLauncher as _, RepoId, TerminalInfo};
use egregore_engine::daemon::{DaemonDeps, ReadPolicy, regina_hour};
use egregore_engine::demiurge::{DemiurgeSite, ensure_demiurge_running};

use crate::projects::{ProjectScope, chosen_projects};
use crate::{
    RunMode, build_herdr_launcher, decision_model, handle_run, load_daemon_config, load_runnable_projects,
    now_epoch_secs, open_ledger,
};

/// Starts the demiurge and the daemon beneath it, then shows the maintainer the demiurge.
///
/// Without a `[demiurge]` table there is nothing to put the daemon under, so it runs in this terminal instead.
pub(crate) fn handle_start(config_path: Option<&Path>) -> Result<ExitCode> {
    let daemon_cfg = load_daemon_config(config_path)?;
    let cwd = env::current_dir()?;
    if daemon_cfg.demiurge.is_none() {
        warn_without_orchestrator()?;
        return handle_run(config_path, &ProjectScope::StartedIn(cwd), RunMode::Loop(None), None);
    }

    // Check here, not only in the daemon's tab, so a refusal reaches the maintainer instead of a tab that closed.
    load_runnable_projects(&daemon_cfg, &ProjectScope::StartedIn(cwd.clone()))?;
    let launcher = build_herdr_launcher(&daemon_cfg, config_path)?;
    warn_on_failure("install the Egregore mod into Herdr", app_home().and_then(|home| install_mod(&home)))?;
    ensure_demiurge(&daemon_cfg, &launcher, &cwd)?;
    ensure_daemon_under_demiurge(&launcher, &cwd, config_path)?;
    warn_on_failure("reopen the decision panes", restore_panes(&launcher))?;
    show_demiurge(&launcher)
}

/// Reopens whichever of the decisions, approvals, and spec review panes is missing beside the demiurge, so running
/// `egregore` again on a running factory brings back a pane the maintainer closed.
fn restore_panes(launcher: &HerdrAdapter) -> Result<()> {
    let terminals = launcher.list_terminals()?;
    let demiurge = terminals
        .iter()
        .find(|terminal| is_demiurge_terminal(terminal))
        .ok_or_else(|| Error::Config("no demiurge terminal is live".to_owned()))?;
    let ledger = open_ledger(None)?;
    let egregore = env::current_exe()?;
    let opened = launcher.restore_decision_panes(&ledger, &demiurge.address, &egregore, now_epoch_secs())?;
    if !opened.is_empty() {
        let titles: Vec<&str> = opened.iter().map(|view| view.title()).collect();
        writeln!(io::stdout().lock(), "Opened the {} pane(s) beside {DEMIURGE_TERMINAL_NAME}.", titles.join(", "))?;
    }
    Ok(())
}

/// Warns that `action` failed without stopping the factory, as the panes only show what the ledger already holds.
fn warn_on_failure(action: &str, outcome: Result<()>) -> Result<()> {
    if let Err(err) = outcome {
        writeln!(io::stderr().lock(), "warning: could not {action}: {err}")?;
    }
    Ok(())
}

fn ensure_demiurge(
    daemon_cfg: &egregore_domain::daemon::DaemonConfig,
    launcher: &HerdrAdapter,
    cwd: &Path,
) -> Result<()> {
    let worktrees = LocalWorktreeManager;
    let ledger = open_ledger(None)?;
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

/// Returns what the demiurge receives: `[agents.demiurge]` of the project holding `cwd`, or the baseline alone.
fn demiurge_environment(daemon_cfg: &DaemonConfig, cwd: &Path) -> Result<AgentEnvironment> {
    let cwd = fs::canonicalize(cwd)?;
    let holding = chosen_projects(daemon_cfg, &ProjectScope::StartedIn(cwd.clone()))?.into_iter().find_map(|entry| {
        let root = fs::canonicalize(&entry.path).ok().filter(|root| cwd.starts_with(root))?;
        Some((entry, root))
    });
    let Some((entry, root)) = holding else {
        return Ok(AgentEnvironment::demiurge_outside_projects());
    };
    let repo = RepoId::parse(&entry.repo)?;
    let agents = ProjectConfig::load_or_default(&root)?.agents;
    Ok(AgentEnvironment::for_project(Role::Demiurge, &repo, &root, &agents))
}

fn ensure_daemon_under_demiurge(launcher: &HerdrAdapter, cwd: &Path, config_path: Option<&Path>) -> Result<()> {
    if launcher.list_terminals()?.iter().any(is_daemon_terminal) {
        return Ok(());
    }
    let mut argv = vec![env::current_exe()?.display().to_string(), "run".to_owned()];
    if let Some(config) = config_path {
        argv.extend(["--config".to_owned(), config.display().to_string()]);
    }
    launcher.start_child(&ChildSpec { name: DAEMON_TERMINAL_NAME, parent: DEMIURGE_TERMINAL_NAME, cwd, argv: &argv })
}

fn is_daemon_terminal(terminal: &TerminalInfo) -> bool {
    terminal.name.as_deref() == Some(DAEMON_TERMINAL_NAME)
}

/// Attaches this terminal to the demiurge, unless it already runs inside a Herdr terminal that shows it as a tab.
fn show_demiurge(launcher: &HerdrAdapter) -> Result<ExitCode> {
    if env::var_os("HC_TERMINAL_ID").is_some_and(|id| !id.is_empty()) {
        writeln!(
            io::stdout().lock(),
            "Started {DEMIURGE_TERMINAL_NAME} with the daemon ({DAEMON_TERMINAL_NAME}) running under it."
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let status = launcher.attach(DEMIURGE_TERMINAL_NAME)?;
    Ok(if status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Tells the maintainer that no demiurge will start, since watching it is the point of running the daemon.
fn warn_without_orchestrator() -> Result<()> {
    writeln!(
        io::stderr().lock(),
        "warning: no orchestrator is configured, so no egregore-demiurge will start.\n\
         Add a [demiurge] table to ~/.config/egregore/config.toml (an empty table takes the defaults; see docs/egregore-spec/Demiurge/Demiurge.md)."
    )?;
    Ok(())
}
