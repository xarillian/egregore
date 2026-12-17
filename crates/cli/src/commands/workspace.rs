//! Bare `egregore`: runs the paused daemon's interface in this terminal, which starts the demiurge beside it.

use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::ExitCode;

use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::daemon::roles::Role;
use egregore_domain::daemon::world::PassOverlay;
use egregore_domain::demiurge::{DAEMON_TERMINAL_NAME, ShownPane, is_daemon_terminal, is_demiurge_terminal};
use egregore_domain::environment::AgentEnvironment;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{HarnessLauncher as _, PaneManager as _, RepoId, TerminalInfo};
use egregore_engine::daemon::{DaemonDeps, ReadPolicy};
use egregore_engine::demiurge::{DemiurgeSite, ensure_demiurge_running};
use egregore_engine::time::regina_hour;
use egregore_runtime::herdr::{ChildSpec, DaemonLabel, HerdrAdapter, app_home, install_mods};

use crate::commands::daemon::run_interface;
use crate::projects::{ProjectScope, chosen_projects};
use crate::wiring::{build_herdr_launcher, load_daemon_config, load_runnable_projects, now_epoch_secs};

/// Runs the paused daemon behind its interface in this terminal. One of its startup steps starts the demiurge in a
/// pane beside this one, and the maintainer answers decisions, approvals, and spec reviews in the interface.
///
/// Without `[demiurge]`, refuses to start and tells the maintainer how to configure it or run `egregore daemon run`.
/// With a daemon already running, refuses too, and focuses that daemon's interface. Outside Herdr, starts itself in a
/// Herdr terminal and attaches this terminal to it.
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
    let launcher = build_herdr_launcher(&daemon_cfg, config_path)?;
    warn_on_failure("install the Egregore mods into Herdr", app_home().and_then(|home| install_mods(&home)))?;
    let scope = ProjectScope::StartedIn(env::current_dir()?);
    // Check before anything starts, so a refusal reaches the maintainer as plain text.
    load_runnable_projects(&daemon_cfg, &scope)?;
    let here = env::var("HC_TERMINAL_ID").ok().filter(|id| !id.is_empty());
    let terminals = launcher.list_terminals()?;
    let running =
        terminals.iter().find(|terminal| is_daemon_terminal(terminal) && Some(&terminal.address) != here.as_ref());
    if let Some(daemon) = running {
        return refuse_second(&launcher, &daemon.address);
    }
    let Some(here) = here else {
        return start_in_herdr(&launcher, config_path, ledger_path);
    };
    launcher.label_daemon(&here, DaemonLabel::Set)?;
    let ran = run_interface(config_path, &scope, ledger_path);
    warn_on_failure("clear this terminal's daemon label", launcher.label_daemon(&here, DaemonLabel::Clear))?;
    ran
}

/// Refuses a second `egregore` while a daemon runs, and takes the maintainer to that daemon's interface instead.
fn refuse_second(launcher: &HerdrAdapter, daemon: &str) -> Result<ExitCode> {
    warn_on_failure("focus the running daemon's interface", launcher.focus_terminal(daemon))?;
    writeln!(
        io::stderr().lock(),
        "Error: egregore is already running. Its daemon's interface is terminal {daemon}. Stop it with q there first."
    )?;
    Ok(ExitCode::FAILURE)
}

/// Starts bare `egregore` again in a Herdr terminal, where it can place the demiurge beside itself, and attaches this
/// terminal to it.
fn start_in_herdr(launcher: &HerdrAdapter, config_path: Option<&Path>, ledger_path: Option<&Path>) -> Result<ExitCode> {
    let mut argv = vec![env::current_exe()?.display().to_string()];
    if let Some(config) = config_path {
        argv.extend(["--config".to_owned(), config.display().to_string()]);
    }
    if let Some(ledger) = ledger_path {
        argv.extend(["--ledger".to_owned(), ledger.display().to_string()]);
    }
    let cwd = env::current_dir()?;
    launcher.start_detached(&ChildSpec { name: DAEMON_TERMINAL_NAME, cwd: &cwd, argv: &argv })?;
    let status = launcher.attach(DAEMON_TERMINAL_NAME)?;
    Ok(if status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Warns that `action` failed without stopping `egregore`.
fn warn_on_failure(action: &str, outcome: Result<()>) -> Result<()> {
    if let Err(err) = outcome {
        writeln!(io::stderr().lock(), "warning: could not {action}: {err}")?;
    }
    Ok(())
}

/// Starts the demiurge unless one runs, which the launcher places beside the daemon's terminal, then focuses the pane
/// `[demiurge] show` names.
///
/// # Errors
///
/// Returns launch errors, and a configuration error when no demiurge could start.
pub(crate) fn summon_demiurge(
    daemon_cfg: &DaemonConfig,
    deps: &DaemonDeps<'_>,
    herdr: &HerdrAdapter,
    cwd: &Path,
    cli_help: &str,
) -> Result<()> {
    let now = now_epoch_secs();
    let environment = demiurge_environment(daemon_cfg, cwd)?;
    ensure_demiurge_running(
        daemon_cfg,
        deps,
        &herdr.list_terminals()?,
        DemiurgeSite { cwd, environment: &environment, cli_help },
        (regina_hour(now), now),
        &mut PassOverlay::default(),
        ReadPolicy::Strict,
    )?;
    let terminals = herdr.list_terminals()?;
    if !terminals.iter().any(is_demiurge_terminal) {
        return Err(Error::Config("no demiurge could start; see the log".to_owned()));
    }
    let shown = daemon_cfg.demiurge.as_ref().map(|demiurge| demiurge.show).unwrap_or_default();
    show_pane(herdr, &terminals, shown)
}

/// Focuses the daemon's interface or the demiurge, whichever `shown` names.
fn show_pane(herdr: &HerdrAdapter, terminals: &[TerminalInfo], shown: ShownPane) -> Result<()> {
    let wanted = |terminal: &&TerminalInfo| match shown {
        ShownPane::Daemon => is_daemon_terminal(terminal),
        ShownPane::Demiurge => is_demiurge_terminal(terminal),
    };
    let terminal =
        terminals.iter().find(wanted).ok_or_else(|| Error::Config("the terminal to focus is gone".to_owned()))?;
    herdr.focus_terminal(&terminal.address)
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
