//! `egregore daemon run` and `egregore daemon pause`: control and run the dispatch and cleanup daemon.

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use clap::{Args, Subcommand};

use egregore_domain::config::ClassifierBackendKind;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::decision::{DecisionChoice, choose_decision_model};
use egregore_domain::demiurge::DAEMON_TERMINAL_NAME;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{DaemonPollingState, DecisionReplyReader, HarnessLauncher as _, LedgerStore as _, RepoId};
use egregore_domain::secrets::Secret;
use egregore_engine::daemon::{
    DaemonDeps, LoopOptions, ManifestRoster, PassContext, ProjectRoster as _, run_loop_with_context,
    run_once_with_context,
};
use egregore_runtime::build_stamp::BuildStamp;
use egregore_runtime::daemon_log::{self, DaemonLogWriter};
use egregore_runtime::dependency_graph_dir;
use egregore_runtime::herdr::HerdrAdapter;
use egregore_runtime::notify::discord::DiscordNotifier;
use egregore_runtime::secrets::broker::Startup;
use egregore_runtime::shutdown::ShutdownSignal;
use egregore_runtime::sleep::SystemSleepInhibitor;
use egregore_runtime::strata::{Occasion, StrataKeeper, StrataLauncher, StrataServer};
use egregore_runtime::worktree::LocalWorktreeManager;

use crate::credentials::{hold_secrets, missing_secret, secret, serve_credentials};
use crate::projects::{ProjectScope, ProjectScopeArgs};
use crate::wiring::{
    LoadedProject, build_herdr_launcher, connect_projects, decision_model, digest_addresses, digest_delivery,
    load_daemon_config, load_runnable_projects, now_epoch_secs, open_ledger, reconnect_project,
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

/// How often the running daemon looks for Strata servers that have gone unused.
const STRATA_TENDING_INTERVAL: Duration = Duration::from_secs(60);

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

fn run_foreground(
    config_path: Option<&Path>,
    scope: &ProjectScope,
    mode: RunMode,
    ledger_path: Option<&Path>,
) -> Result<ExitCode> {
    let build = BuildStamp::current()?;
    let shutdown = ShutdownSignal::install()?;
    let daemon_cfg = load_daemon_config(config_path)?;
    let mut warnings = hold_secrets()?;
    let loaded = load_runnable_projects(&daemon_cfg, scope)?;
    warnings.extend(unset_optional_secrets(&daemon_cfg, &loaded, secret));
    let owned = connect_projects(loaded, &daemon_cfg, ledger_path)?;
    for warning in &warnings {
        writeln!(io::stderr().lock(), "warning: {warning}")?;
    }
    // Serve only once every project has connected, so `egregore` reads a live socket as a daemon that is ready.
    let _serving = match serve_credentials(Some(&daemon_cfg), &Startup { warnings: &warnings, build: &build }) {
        Ok(serving) => Some(serving),
        Err(err) => {
            writeln!(io::stderr().lock(), "warning: agents cannot ask this daemon for credentials: {err}")?;
            None
        }
    };
    let ledger = open_ledger(ledger_path)?;
    let worktrees = LocalWorktreeManager;
    let herdr = build_herdr_launcher(&daemon_cfg, config_path)?;
    let strata = StrataServer::for_machine()?;
    let launcher = StrataLauncher::new(&herdr, daemon_cfg.strata.clone(), strata.clone());
    let reconnect =
        |repo: &RepoId, path: &Path, config| reconnect_project(&daemon_cfg, repo, path, config, ledger_path);
    let mut projects = ManifestRoster::new(owned, &reconnect);
    let start_dir = env::current_dir()?;
    let cli_help = crate::render_cli_help();
    let discord_reader = match daemon_cfg.notify.as_ref().and_then(|n| n.discord.as_ref()) {
        // A failed lookup is already among the startup warnings.
        Some(discord) => {
            secret(Secret::DiscordBotToken).ok().flatten().map(|tok| DiscordNotifier::new(tok, discord.user_id.clone()))
        }
        None => None,
    };
    let reply_reader: Option<&dyn DecisionReplyReader> = match &discord_reader {
        Some(d) => Some(d),
        None => None,
    };
    let graph_dir = dependency_graph_dir()?;
    let context = PassContext {
        daemon_cwd: Some(&start_dir),
        reply_reader,
        cli_help: Some(&cli_help),
        graph_dir: Some(&graph_dir),
        ..PassContext::default()
    };

    let log = DaemonLogWriter::stdout(daemon_log::default_path()?)?;
    let keeper = StrataKeeper::new(&strata, &daemon_cfg.strata, &herdr, &log);
    keeper.tend(Occasion::Startup)?;
    let judge = decision_model(None, config_path);
    let deps =
        DaemonDeps { worktrees: &worktrees, launcher: &launcher, ledger: &ledger, log: &log, decision_model: &judge };
    let mut inhibitor = SystemSleepInhibitor::default();
    let ran = match mode {
        RunMode::Once => run_once_with_context(
            &daemon_cfg,
            &projects.handles(),
            &deps,
            &mut inhibitor,
            now_epoch_secs,
            || digest_delivery(&daemon_cfg),
            &context,
        )
        .map(drop),
        RunMode::Loop(interval_override) => thread::scope(|scope| {
            let kept = scope.spawn(|| {
                keeper.keep(STRATA_TENDING_INTERVAL, |duration| shutdown.sleep(duration), || !shutdown.requested());
            });
            let interval = interval_override.unwrap_or_else(|| Duration::from_secs(daemon_cfg.poll_interval_secs));
            run_loop_with_context(
                &daemon_cfg,
                &mut projects,
                &deps,
                &mut inhibitor,
                LoopOptions {
                    interval,
                    poll_step: Duration::from_secs(30),
                    standby_step: Duration::from_secs(2),
                    now_epoch_secs,
                    sleep_fn: |duration| shutdown.sleep(duration),
                    connect_digest: || digest_delivery(&daemon_cfg),
                    keep_running: || !shutdown.requested(),
                    stderr: io::stderr(),
                },
                &context,
            );
            kept.join().map_err(|_panic| Error::Config("the thread that stops idle Strata servers panicked".to_owned()))
        }),
    };
    // Tend the servers even when the pass failed, then report the failure.
    let tended = keeper.tend(mode.exit_occasion());
    ran?;
    tended?;
    Ok(ExitCode::SUCCESS)
}

/// Returns a warning for each secret a configured feature needs but cannot get, naming what goes without it. These
/// secrets are optional. The daemon runs without them, so the operator sets only the ones their machine uses.
fn unset_optional_secrets(
    daemon_cfg: &DaemonConfig,
    projects: &[LoadedProject],
    look_up: impl Fn(Secret) -> Result<Option<String>>,
) -> Vec<String> {
    let mut wanted: Vec<(Secret, String)> = Vec::new();
    if daemon_cfg.notify.as_ref().is_some_and(|notify| notify.discord.is_some()) {
        wanted.push((Secret::DiscordBotToken, "[notify.discord] is set, but no decision reaches Discord".to_owned()));
    }
    if daemon_cfg.digest.enabled && digest_addresses(Some(daemon_cfg), None, None).0.is_some() {
        wanted.push((Secret::ResendApiKey, "[digest] has a recipient, but no digest is emailed".to_owned()));
    }
    for project in projects.iter().filter(|project| triages_with_jev(daemon_cfg, project)) {
        wanted.push((Secret::TypesafeApiKey, format!("{} triages with Jev, which will fail", project.repo)));
    }
    wanted
        .into_iter()
        .filter_map(|(wanted, without)| match look_up(wanted) {
            Ok(Some(_)) => None,
            Ok(None) => Some(format!("{without}: {}", missing_secret(wanted))),
            Err(err) => Some(format!("{without}: {err}")),
        })
        .collect()
}

fn triages_with_jev(daemon_cfg: &DaemonConfig, project: &LoadedProject) -> bool {
    let choice = choose_decision_model(None, &project.config.classifier, daemon_cfg.decision.as_ref());
    matches!(choice, Ok(DecisionChoice::Classifier(classifier)) if classifier.backend == ClassifierBackendKind::Jev)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egregore_domain::config::ProjectConfig;
    use egregore_domain::daemon::DaemonConfig;
    use egregore_domain::error::{Error, Result};
    use egregore_domain::ports::RepoId;
    use egregore_domain::secrets::Secret;

    use super::unset_optional_secrets;
    use crate::wiring::LoadedProject;

    fn machine(toml: &str) -> DaemonConfig {
        DaemonConfig::parse(toml).expect("machine config parses")
    }

    fn project(manifest: &str) -> LoadedProject {
        LoadedProject {
            repo: RepoId::parse("acme/widgets").expect("repo"),
            path: PathBuf::from("/tmp/widgets"),
            config: ProjectConfig::parse(&format!("default_branch = \"main\"\n{manifest}")).expect("manifest parses"),
        }
    }

    fn only(held: &'static [Secret]) -> impl Fn(Secret) -> Result<Option<String>> {
        move |secret| Ok(held.contains(&secret).then(|| "value".to_owned()))
    }

    #[test]
    fn a_feature_the_machine_does_not_use_needs_no_secret() {
        // Setup
        let cfg = machine("");
        let projects = [project("\n[classifier]\nbackend = \"harness\"\n")];

        // Execute
        let warnings = unset_optional_secrets(&cfg, &projects, only(&[]));

        // Assert
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn each_configured_feature_without_its_secret_is_named_in_one_warning() {
        // Setup
        let cfg = machine("[notify.discord]\nuser_id = \"1\"\n\n[digest]\nto = \"me@example.com\"\n");
        let projects = [project("")];

        // Execute
        let warnings = unset_optional_secrets(&cfg, &projects, only(&[Secret::ResendApiKey]));

        // Assert
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings[0]
                .starts_with("[notify.discord] is set, but no decision reaches Discord: DISCORD_BOT_TOKEN is not set"),
            "{warnings:?}"
        );
        assert!(
            warnings[1].starts_with("acme/widgets triages with Jev, which will fail: TYPESAFE_API_KEY is not set"),
            "{warnings:?}"
        );
    }

    #[test]
    fn a_digest_that_is_turned_off_needs_no_resend_key() {
        // Setup
        let cfg = machine("[digest]\nenabled = false\nto = \"me@example.com\"\n");

        // Execute
        let warnings = unset_optional_secrets(&cfg, &[], only(&[]));

        // Assert
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn a_secret_that_cannot_be_read_is_a_warning_too() {
        // Setup
        let cfg = machine("[notify.discord]\nuser_id = \"1\"\n");

        // Execute
        let warnings = unset_optional_secrets(&cfg, &[], |_| Err(Error::Config("the keyring is locked".to_owned())));

        // Assert
        assert_eq!(
            warnings,
            ["[notify.discord] is set, but no decision reaches Discord: Configuration error: the keyring is locked"]
        );
    }
}
