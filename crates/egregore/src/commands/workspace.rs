//! Opens egregore's window and starts the daemon behind it, for bare `egregore` and `egregore daemon run`.

use std::env;
use std::fs;
use std::path::{self, Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use egregore_factory_rules::aeon::{is_aeon_terminal, is_daemon_terminal};
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::roles::Role;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::environment::AgentEnvironment;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{DaemonPollingState, HarnessLauncher as _, LedgerStore as _, RepoId, StateStore};
use egregore_factory_workflows::aeon::factory_aeon_section;
use egregore_factory_workflows::daemon::DaemonDeps;
use egregore_factory_workflows::time::regina_hour;
use egregore_swarm_daemon::{AeonEvent, AeonLaunchPolicy, AeonServices, AeonSite, ensure_aeon_running};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_store::SwarmStore;

use crate::commands::update::{REPOSITORY, install_root};
use crate::credentials::daemon_is_serving;
use crate::projects::{ProjectScope, ProjectScopeArgs, chosen_projects};
use crate::window::{Window, has_desktop};
use crate::wiring::{load_daemon_config, load_runnable_projects, now_epoch_secs, open_ledger};

/// How long to watch a daemon that starts. One that waits for the operator to unlock a password manager takes longer,
/// and goes on starting after that.
const STARTING: Duration = Duration::from_secs(60);
const STARTING_STEP: Duration = Duration::from_millis(200);

/// The daemon that the window starts: what it reads, and the state it starts in.
pub(crate) struct WindowDaemon {
    pub(crate) config: Option<PathBuf>,
    pub(crate) ledger: Option<PathBuf>,
    pub(crate) scope: ProjectScopeArgs,
    pub(crate) interval_secs: Option<u64>,
    pub(crate) starts: StartsAs,
}

/// The state that a daemon starts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartsAs {
    Polling,
    /// Paused, or still stopped after a Stop, which outlasts a restart.
    Standby,
}

impl StartsAs {
    /// Returns the state of a daemon that starts after one that was in `last`.
    const fn after(self, last: DaemonPollingState) -> DaemonPollingState {
        match (self, last) {
            (Self::Polling, _) => DaemonPollingState::Polling,
            (Self::Standby, DaemonPollingState::Stopped) => DaemonPollingState::Stopped,
            (Self::Standby, _) => DaemonPollingState::Paused,
        }
    }
}

impl WindowDaemon {
    /// Opens egregore's window, or raises the open one, and starts this daemon behind it unless one runs. The window
    /// opens on its Home page, which shows the aeon that the daemon starts.
    ///
    /// Starts neither the window nor the daemon when `[aeon]` is not configured, a project cannot load, or this machine
    /// cannot open the window.
    ///
    /// # Errors
    ///
    /// Returns why the window did not open, or why the daemon ended while it started.
    pub(crate) fn start(&self) -> Result<ExitCode> {
        let daemon_cfg = load_daemon_config(self.config.as_deref())?;
        if daemon_cfg.aeon.is_none() {
            return Err(Error::Config(
                "no [aeon] table is configured in ~/.config/egregore/config.toml. Add [aeon]. An empty table takes the \
                 defaults"
                    .to_owned(),
            ));
        }
        load_runnable_projects(&daemon_cfg, &self.scope.scope()?)?;
        let window = openable_window()?;
        let herdr = HerdrAdapter::default();
        let runs = herdr.list_terminals()?.iter().any(is_daemon_terminal);
        window.open()?;
        if !runs {
            self.set_first_state()?;
            let terminal = window.start_daemon(&self.command()?, &env::current_dir()?)?;
            watch_start(&herdr, &terminal)?;
        }
        Ok(ExitCode::SUCCESS)
    }

    /// Records the state that the daemon reads from the ledger when it starts.
    fn set_first_state(&self) -> Result<()> {
        let ledger = open_ledger(self.ledger.as_deref())?;
        let state = self.starts.after(ledger.daemon_polling_state()?);
        ledger.set_daemon_polling_state(state, now_epoch_secs())
    }

    /// Returns the command that runs this daemon.
    fn command(&self) -> Result<Vec<String>> {
        let mut argv = vec![env::current_exe()?.display().to_string(), "daemon".to_owned(), "serve".to_owned()];
        for (flag, path) in [("--config", &self.config), ("--ledger", &self.ledger)] {
            if let Some(path) = path {
                argv.extend([flag.to_owned(), path::absolute(path)?.display().to_string()]);
            }
        }
        if let ProjectScope::All = self.scope.scope()? {
            argv.push("--all".to_owned());
        }
        if let Some(secs) = self.interval_secs {
            argv.extend(["--interval-secs".to_owned(), secs.to_string()]);
        }
        Ok(argv)
    }
}

/// Returns the window that this process can open.
fn openable_window() -> Result<Window> {
    if !has_desktop(|name| env::var(name).ok()) {
        return Err(Error::Config(
            "egregore's window needs a desktop, and this terminal has none. egregore does not run without its window"
                .to_owned(),
        ));
    }
    if let Some(window) = Window::installed() {
        return Ok(window);
    }
    let own = env::current_exe()?;
    let root = match install_root(&own) {
        Ok(root) => format!(" --root {}", root.display()),
        Err(_not_installed) => String::new(),
    };
    Err(Error::Config(format!(
        "egregore's window is not installed, and egregore does not run without it. Run `egregore update`, or `cargo \
         install --locked --git {REPOSITORY}{root} egregore-ui`"
    )))
}

/// Waits until the daemon in `terminal` serves, for at most [`STARTING`].
///
/// # Errors
///
/// Returns [`Error::Config`] with what the daemon printed last when it ends first.
fn watch_start(herdr: &HerdrAdapter, terminal: &str) -> Result<()> {
    let deadline = Instant::now() + STARTING;
    while !daemon_is_serving()? && Instant::now() < deadline {
        if herdr.has_ended(terminal)? {
            let said = herdr.last_line(terminal).unwrap_or_else(|| "it printed nothing".to_owned());
            return Err(Error::Config(format!("the daemon ended while it started: {said}")));
        }
        thread::sleep(STARTING_STEP);
    }
    Ok(())
}

/// Opens egregore's window on Home and starts the paused daemon behind it.
///
/// # Errors
///
/// Returns the errors of [`WindowDaemon::start`].
pub(crate) fn handle_workspace(config: Option<PathBuf>, ledger: Option<PathBuf>) -> Result<ExitCode> {
    let scope = ProjectScopeArgs::default();
    WindowDaemon { config, ledger, scope, interval_secs: None, starts: StartsAs::Standby }.start()
}

/// Starts the aeon unless one runs. The window's Home page shows its session.
///
/// # Errors
///
/// Returns launch errors, and a configuration error when no aeon could start.
pub(crate) fn start_aeon(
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
    Ok(AgentEnvironment::for_project(Role::Aeon, &repo, &root, &daemon_cfg.agents_in(&repo), &agents))
}

#[cfg(test)]
mod tests {
    use egregore_factory_ledger::{SqliteLedger, StateReader};
    use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
    use egregore_factory_rules::error::Result;
    use egregore_swarm_daemon::AeonEvent;
    use egregore_test_support::TempDatabase;

    use egregore_factory_rules::ports::DaemonPollingState::{Paused, Polling, Stopped};

    use super::{StartsAs, record_aeon_event};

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
    fn a_daemon_that_starts_in_standby_stays_stopped_after_a_stop_and_is_paused_after_anything_else() {
        // Execute
        let standby = [Stopped, Paused, Polling].map(|last| StartsAs::Standby.after(last));
        let polling = [Stopped, Paused, Polling].map(|last| StartsAs::Polling.after(last));

        // Assert
        assert_eq!(standby, [Stopped, Paused, Paused]);
        assert_eq!(polling, [Polling; 3]);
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
