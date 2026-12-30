//! Bare `egregore`: opens egregore's window, or runs the paused daemon's interface in this terminal. The interface
//! starts the aeon beside it.

use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::path::{self, Path};
use std::process::ExitCode;

use egregore_factory_rules::aeon::{DAEMON_TERMINAL_NAME, ShownPane, is_aeon_terminal, is_daemon_terminal};
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::roles::Role;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::environment::AgentEnvironment;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{HarnessLauncher as _, PaneManager as _, RepoId, StateStore, TerminalInfo};
use egregore_factory_workflows::aeon::factory_aeon_section;
use egregore_factory_workflows::daemon::DaemonDeps;
use egregore_factory_workflows::time::regina_hour;
use egregore_swarm_daemon::{AeonEvent, AeonLaunchPolicy, AeonServices, AeonSite, ensure_aeon_running};
use egregore_swarm_runtime::herdr::{ChildSpec, DaemonLabel, HerdrAdapter};
use egregore_swarm_store::SwarmStore;

use crate::commands::daemon::run_interface;
use crate::commands::update::{REPOSITORY, install_root};
use crate::projects::{ProjectScope, chosen_projects};
use crate::window::{Window, WindowLink, has_desktop};
use crate::wiring::{build_herdr_launcher, load_daemon_config, load_runnable_projects, now_epoch_secs};

/// Opens egregore's window, which runs the paused daemon behind its interface. Runs the interface in this terminal
/// instead when the terminal is in that window, when `egregore-ui` is not installed, or without a desktop. One of the
/// daemon's startup steps starts the aeon in a pane beside the interface, and the operator answers decisions,
/// approvals, and spec reviews in the interface.
///
/// Without `[aeon]`, refuses to start and tells the operator how to configure it or run `egregore daemon run`.
/// With a daemon already running in the window, raises the window on that daemon's interface. With one running
/// elsewhere, refuses. Without the window and outside Herdr, starts itself in a Herdr terminal and attaches this
/// terminal to it.
pub(crate) fn handle_workspace(config_path: Option<&Path>, ledger_path: Option<&Path>) -> Result<ExitCode> {
    let daemon_cfg = load_daemon_config(config_path)?;
    if daemon_cfg.aeon.is_none() {
        writeln!(
            io::stderr().lock(),
            "Error: no [aeon] table is configured in ~/.config/egregore/config.toml.\n\
             Add [aeon] (an empty table takes the defaults) to launch the Herdr workspace, or run \
             `egregore daemon run` to run the daemon directly."
        )?;
        return Ok(ExitCode::FAILURE);
    }
    // This launcher has no sandbox host, so the agents it starts have no limits.
    let launcher = build_herdr_launcher(&daemon_cfg, config_path, None)?;
    let scope = ProjectScope::StartedIn(env::current_dir()?);
    // Check before anything starts, so a refusal reaches the operator as plain text.
    load_runnable_projects(&daemon_cfg, &scope)?;
    let here = env::var("HC_TERMINAL_ID").ok().filter(|id| !id.is_empty());
    let terminals = launcher.list_terminals()?;
    let running =
        terminals.iter().find(|terminal| is_daemon_terminal(terminal) && Some(&terminal.address) != here.as_ref());
    let link = WindowLink::open()?;
    let opens_window = link.is_none() && has_desktop(|name| env::var(name).ok());
    let window = if opens_window { Window::installed() } else { None };
    if let Some(daemon) = running {
        return show_running(&launcher, window.as_ref(), &daemon.address);
    }
    if let Some(window) = window {
        let aeon = terminals.iter().find(|terminal| is_aeon_terminal(terminal)).map(|aeon| aeon.address.as_str());
        window.run_interface(&own_command(config_path, ledger_path)?, &env::current_dir()?, aeon)?;
        return Ok(ExitCode::SUCCESS);
    }
    if opens_window {
        suggest_window()?;
    }
    let Some(here) = here else {
        return start_in_herdr(&launcher, config_path, ledger_path);
    };
    launcher.label_daemon(&here, DaemonLabel::Set)?;
    let ran = run_interface(config_path, &scope, ledger_path, link);
    warn_on_failure("clear this terminal's daemon label", launcher.label_daemon(&here, DaemonLabel::Clear))?;
    ran
}

/// Takes the operator to the running daemon's interface in place of starting a second. Reports a failure when that
/// interface is not in egregore's window, because this command then showed nothing.
fn show_running(launcher: &HerdrAdapter, window: Option<&Window>, daemon: &str) -> Result<ExitCode> {
    let focused = launcher.focus_terminal(daemon);
    if let (Some(window), Ok(())) = (window, &focused) {
        window.raise()?.wait()?;
        return Ok(ExitCode::SUCCESS);
    }
    warn_on_failure("focus the running daemon's interface", focused)?;
    writeln!(
        io::stderr().lock(),
        "Error: egregore is already running. Its daemon's interface is terminal {daemon}. Stop it with q there first."
    )?;
    Ok(ExitCode::FAILURE)
}

/// Starts bare `egregore` again in a Herdr terminal, where it can place the aeon beside itself, and attaches this
/// terminal to it.
fn start_in_herdr(launcher: &HerdrAdapter, config_path: Option<&Path>, ledger_path: Option<&Path>) -> Result<ExitCode> {
    let argv = own_command(config_path, ledger_path)?;
    let cwd = env::current_dir()?;
    launcher.start_detached(&ChildSpec { name: DAEMON_TERMINAL_NAME, cwd: &cwd, argv: &argv })?;
    let status = launcher.attach(DAEMON_TERMINAL_NAME)?;
    Ok(if status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Returns the command that runs bare `egregore` again with the same arguments.
fn own_command(config_path: Option<&Path>, ledger_path: Option<&Path>) -> Result<Vec<String>> {
    let mut argv = vec![env::current_exe()?.display().to_string()];
    if let Some(config) = config_path {
        argv.extend(["--config".to_owned(), path::absolute(config)?.display().to_string()]);
    }
    if let Some(ledger) = ledger_path {
        argv.extend(["--ledger".to_owned(), path::absolute(ledger)?.display().to_string()]);
    }
    Ok(argv)
}

/// Says that this machine could show the window, and how to install it beside this `egregore`.
fn suggest_window() -> Result<()> {
    let own = env::current_exe()?;
    let root = match install_root(&own) {
        Ok(root) => format!(" --root {}", root.display()),
        Err(_not_installed) => String::new(),
    };
    writeln!(
        io::stderr().lock(),
        "egregore's window is not installed, so the interface runs in the terminal. To install the window, run \
         `cargo install --locked --git {REPOSITORY}{root} egregore-ui`."
    )?;
    Ok(())
}

/// Warns that `action` failed without stopping `egregore`.
fn warn_on_failure(action: &str, outcome: Result<()>) -> Result<()> {
    if let Err(err) = outcome {
        writeln!(io::stderr().lock(), "warning: could not {action}: {err}")?;
    }
    Ok(())
}

/// Starts the aeon unless one runs, which the launcher places beside the daemon's terminal.
///
/// # Errors
///
/// Returns launch errors, and a configuration error when no aeon could start.
pub(crate) fn summon_aeon(
    daemon_cfg: &DaemonConfig,
    deps: &DaemonDeps<'_>,
    swarm_store: &SwarmStore,
    herdr: &HerdrAdapter,
    cwd: &Path,
    cli_help: &str,
) -> Result<()> {
    let Some(aeon_cfg) = &daemon_cfg.aeon else {
        return Ok(());
    };
    let now = now_epoch_secs();
    let environment = aeon_environment(daemon_cfg, cwd)?;
    let sections = [factory_aeon_section(daemon_cfg, aeon_cfg)];
    let services = AeonServices { store: swarm_store, runtime_state: deps.runtime_state, launcher: deps.launcher };
    let mut record = |event: &AeonEvent<'_>| record_aeon_event(deps.ledger, deps.log, event, now);
    drop(ensure_aeon_running(
        daemon_cfg,
        &services,
        &herdr.list_terminals()?,
        AeonSite { cwd, environment: &environment, sections: &sections, cli_help },
        (regina_hour(now), now),
        AeonLaunchPolicy::Strict,
        &mut record,
    )?);
    if !herdr.list_terminals()?.iter().any(is_aeon_terminal) {
        return Err(Error::Config("no aeon could start. See the daemon log".to_owned()));
    }
    Ok(())
}

/// Translates swarm `aeon` lifecycle observations into daemon log records.
pub(crate) fn record_aeon_event(
    ledger: &dyn StateStore,
    log: &dyn DaemonLog,
    event: &AeonEvent<'_>,
    at: u64,
) -> Result<()> {
    match event {
        AeonEvent::RoleWithoutContext { repo, role } => {
            log.record(&DaemonEvent::RoleWithoutContext { repo: *repo, role })
        }
        AeonEvent::Launched { address, harness, model, effort } => {
            log.record(&DaemonEvent::AeonLaunched { address, harness, model, effort })
        }
        AeonEvent::TabNamingPending { reason } => log.record(&DaemonEvent::CallFailed {
            repo: None,
            call: "name aeon Herdr tab",
            error: &Error::Config((*reason).to_owned()),
        }),
        AeonEvent::ModelRateLimited { harness, model, cooldown_ends_at, reason } => {
            let cooldown_ends_at = *cooldown_ends_at;
            let limited = DaemonEvent::AeonModelRateLimited { harness, model, cooldown_ends_at, reason };
            // The log that records an aeon's events writes no ledger.
            limited.store_usage_limit(ledger, at)?;
            log.record(&limited)
        }
        AeonEvent::Unavailable { reason } => log.record(&DaemonEvent::AeonUnavailable { reason }),
        AeonEvent::LaunchFailed { error } => {
            log.record(&DaemonEvent::CallFailed { repo: None, call: "launch aeon", error })
        }
        AeonEvent::WatchPrompted { .. } => Ok(()),
        AeonEvent::WatchSendFailed { error } => {
            log.record(&DaemonEvent::CallFailed { repo: None, call: "send aeon watch prompt", error })
        }
    }
}

/// Focuses the daemon's interface or the aeon in their tab, whichever `[interface] show` names.
///
/// # Errors
///
/// Returns an error when Herdr cannot list or focus its terminals.
pub(crate) fn focus_shown_pane(daemon_cfg: &DaemonConfig, herdr: &HerdrAdapter) -> Result<()> {
    show_pane(herdr, &herdr.list_terminals()?, daemon_cfg.interface.show)
}

/// Focuses the daemon's interface or the aeon in their tab, whichever `shown` names.
fn show_pane(herdr: &HerdrAdapter, terminals: &[TerminalInfo], shown: ShownPane) -> Result<()> {
    let wanted = |terminal: &&TerminalInfo| match shown {
        ShownPane::Daemon => is_daemon_terminal(terminal),
        ShownPane::Aeon => is_aeon_terminal(terminal),
    };
    let terminal =
        terminals.iter().find(wanted).ok_or_else(|| Error::Config("the terminal to focus is gone".to_owned()))?;
    herdr.focus_in_tab(&terminal.address)
}

/// Returns what the aeon receives: `[agents.aeon]` of the machine config under that of the project holding
/// `cwd`, or the machine config's alone outside every project.
pub(crate) fn aeon_environment(daemon_cfg: &DaemonConfig, cwd: &Path) -> Result<AgentEnvironment> {
    let cwd = fs::canonicalize(cwd)?;
    let holding = chosen_projects(daemon_cfg, &ProjectScope::StartedIn(cwd.clone()))?.into_iter().find_map(|entry| {
        let root = fs::canonicalize(&entry.path).ok().filter(|root| cwd.starts_with(root))?;
        Some((entry, root))
    });
    let Some((entry, root)) = holding else {
        return Ok(AgentEnvironment::aeon_outside_projects(&daemon_cfg.agents));
    };
    let repo = RepoId::parse(&entry.repo)?;
    let agents = ProjectConfig::load_or_default(&root)?.agents;
    Ok(AgentEnvironment::for_project(Role::Aeon, &repo, &root, &daemon_cfg.agents, &agents))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use egregore_factory_ledger::{SqliteLedger, StateReader};
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
    use egregore_factory_rules::error::Result;
    use egregore_swarm_daemon::AeonEvent;
    use egregore_swarm_runtime::herdr::HerdrAdapter;
    use egregore_test_support::{TempDatabase, write_executable};

    use super::{focus_shown_pane, record_aeon_event};

    /// A log that prints nothing, since only the ledger is under test.
    struct NoLog;

    impl DaemonLog for NoLog {
        fn record(&self, _event: &DaemonEvent<'_>) -> Result<()> {
            Ok(())
        }

        fn local_time(&self, epoch_secs: u64) -> String {
            epoch_secs.to_string()
        }
    }

    #[test]
    fn the_shown_pane_gets_the_focus_of_its_tab_while_the_window_keeps_the_tab_it_shows() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-shown-pane-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("scratch directory");
        let (hc, window, calls) = (dir.join("hc"), dir.join("egregore-ui"), dir.join("calls"));
        let terminal = |address: &str, name: &str| {
            format!(r#"{{"address":"{address}","name":"{name}","cwd":"/tmp","state":"live","status":"working"}}"#)
        };
        let (daemon, aeon) = (terminal("t1", "egregore"), terminal("t2", "egregore-aeon"));
        let answers = format!(
            "#!/bin/sh\ncase \"$*\" in\n  get*t1) echo '{daemon}' ;;\n  get*t2) echo '{aeon}' ;;\n  \
             ls*) echo '{{\"terminals\":[{daemon},{aeon}]}}' ;;\nesac\n"
        );
        write_executable(&hc, &answers).expect("fake hc");
        write_executable(&window, &format!("#!/bin/sh\necho \"$@\" >> {}\n", calls.display())).expect("fake window");
        let herdr = HerdrAdapter::with_bin(hc.display().to_string(), Duration::from_secs(1), Duration::ZERO)
            .with_app_bin(&window);

        // Execute
        for shown in ["daemon", "aeon"] {
            let machine = dir.join("config.toml");
            fs::write(&machine, format!("[interface]\nshow = \"{shown}\"\n")).expect("machine config");
            let config = DaemonConfig::load(&machine).expect("machine config");
            focus_shown_pane(&config, &herdr).expect("focused");
        }

        // Assert
        let calls = fs::read_to_string(&calls).expect("calls");
        let focus = |address| format!(r#"do pane.focus {{"select":false,"terminal":"{address}"}}"#);
        assert_eq!(calls.lines().collect::<Vec<_>>(), [focus("t1"), focus("t2")]);
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn an_aeon_model_refused_at_its_usage_limit_stores_the_limit_without_a_reset_time() {
        // Setup
        let path = TempDatabase::new("aeon-limit").expect("database");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let refused = AeonEvent::ModelRateLimited {
            harness: "claude",
            model: "fable",
            cooldown_ends_at: 1_797_971_400,
            reason: "You've hit your limit",
        };

        // Execute
        record_aeon_event(&ledger, &NoLog, &refused, 1_797_969_600).expect("record");

        // Assert
        let limits = StateReader::open(&path)
            .and_then(|state| state.query("SELECT at, harness, resets_at FROM usage_limits"))
            .expect("usage limits");
        assert_eq!(limits.rows, [["2026-12-22T20:00:00Z", "claude", ""]]);
    }
}
