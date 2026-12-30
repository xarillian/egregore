//! A looping daemon re-reads the machine config before each pass (#500): an edit applies to the next pass without a
//! restart, a broken file leaves the last valid config running, and running agents are left alone.

use crate::support;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::support::pickup_fakes::{self, FakeIssue};
use crate::support::{
    ClassifierSet, MockServer, TempRepo, TestResult, daemon_log_in, logged_messages, write_standard_classifiers,
};
use egregore_factory_graph::GraphRegistry;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::world::{HARNESS_LABEL, REPO_LABEL};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    AeonLaunchSpec, AgentLaunchSpec, DaemonPollingState, HarnessLauncher, KeepAwake, LaunchOutcome, NamedTab, RepoId,
    SleepInhibitor, TabNaming, TerminalActivity, TerminalInfo,
};
use egregore_factory_workflows::daemon::{
    Applied, ControllerOptions, DaemonDeps, FactoryController, InMemoryMirrorStore, MachineRoster, ManifestRoster,
    PassContext, PolledProject, WatchedKeys,
};
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_daemon::run_supervision_loop;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

/// 2026-12-07T18:00:00Z, which is 12:00 in America/Regina.
const NOON: u64 = 1_796_666_400;

/// Records each launch and each terminal the daemon stops, listing the terminals a test sets.
#[derive(Default)]
struct FakeHerdr {
    terminals: Vec<TerminalInfo>,
    launches: Mutex<Vec<AgentLaunchSpec>>,
    kills: Mutex<Vec<String>>,
}

/// The pass boundaries a daemon records, which `daemon.log` leaves out.
#[derive(Default)]
struct Passes {
    /// The projects each pass polled.
    polled: Vec<Vec<String>>,
    /// When each pass said the next one starts.
    next_at: Vec<Option<u64>>,
}

/// Hands each event to `daemon.log` and keeps the pass boundaries.
struct PassRecorder<'a> {
    log: &'a dyn DaemonLog,
    passes: &'a Mutex<Passes>,
}

impl DaemonLog for PassRecorder<'_> {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        if let DaemonEvent::PassStarted { projects } = event {
            locked(self.passes)?.polled.push(projects.iter().map(ToString::to_string).collect());
        } else if let DaemonEvent::PassFinished { next_pass_at, .. } = event {
            locked(self.passes)?.next_at.push(*next_pass_at);
        }
        self.log.record(event)
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.log.local_time(epoch_secs)
    }
}

fn locked<T>(mutex: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>> {
    mutex.lock().map_err(|err| Error::Config(err.to_string()))
}

impl HarnessLauncher for FakeHerdr {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        Ok(self.terminals.clone())
    }

    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        locked(&self.launches)?.push(spec.clone());
        Ok(LaunchOutcome::Launched { terminal_address: "t10".to_owned(), tab: TabNaming::Named })
    }

    fn launch_aeon(&self, _spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        Err(Error::Config("no aeon is configured".to_owned()))
    }

    fn send(&self, _address: &str, _text: &str) -> Result<()> {
        Ok(())
    }

    fn kill_and_remove(&self, address: &str) -> Result<()> {
        locked(&self.kills)?.push(address.to_owned());
        Ok(())
    }

    fn finished_at(&self, _: &str) -> Result<Option<u64>> {
        Ok(None)
    }

    fn last_message(&self, _: &egregore_contracts::AgentSession) -> Result<Option<String>> {
        Ok(None)
    }

    fn name_pending_tabs(&self, _terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        Ok(Vec::new())
    }
}

/// A daemon over acme/app, whose tracker holds one ready issue that stays ready however often it is claimed.
struct Daemon {
    work: TempRepo,
    _origin: TempRepo,
    server: MockServer,
    herdr: FakeHerdr,
    state: InMemorySwarmState,
    graphs: GraphRegistry,
    passes: Mutex<Passes>,
}

impl Daemon {
    fn new(config: &str) -> TestResult<Self> {
        let server = pickup_fakes::github_serving(vec![FakeIssue::passing(54)], pickup_fakes::rest_of_github)?;
        let origin = TempRepo::new("machine-config-origin")?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let work = TempRepo::new("machine-config")?;
        write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
        work.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[pickup]\nunfiltered = true\n")?;
        work.init_git_with_base("main")?;
        work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        work.git(&["push", "--quiet", "-u", "origin", "main"])?;
        let daemon = Self {
            work,
            _origin: origin,
            server,
            herdr: FakeHerdr::default(),
            state: InMemorySwarmState::new(),
            graphs: GraphRegistry::new(),
            passes: Mutex::default(),
        };
        daemon.write(config)?;
        Ok(daemon)
    }

    fn config_path(&self) -> PathBuf {
        self.work.path.join("machine.toml")
    }

    /// Writes a machine config that polls acme/app and holds `rest`.
    fn write(&self, rest: &str) -> std::io::Result<()> {
        self.write_raw(&format!("{rest}\n[projects.\"acme/app\"]\npath = \"{}\"\n", self.work.path.display()))
    }

    fn write_raw(&self, text: &str) -> std::io::Result<()> {
        fs::write(self.config_path(), text)
    }

    fn projects(&self, config: &DaemonConfig) -> Result<Vec<PolledProject>> {
        let connect = |entry: &egregore_factory_rules::daemon::ProjectEntry| {
            pickup_fakes::connect(
                &self.server,
                &RepoId::parse(&entry.repo)?,
                &entry.path,
                ProjectConfig::load_from_repo(&entry.path)?,
            )
            .map(PolledProject::from)
        };
        config.projects.iter().map(connect).collect()
    }

    /// Runs the loop for `edits.len()` passes over the config on disk, making one edit during each sleep but the last.
    /// A paused daemon sleeps once before its first pass.
    fn run(&self, edits: &[&dyn Fn()]) -> TestResult {
        self.run_holding(&mut pickup_fakes::NoInhibitor, edits)
    }

    /// Runs the loop as [`Self::run`] does, holding `inhibitor` while agents work.
    fn run_holding(&self, inhibitor: &mut dyn SleepInhibitor, edits: &[&dyn Fn()]) -> TestResult {
        let config = DaemonConfig::load(&self.config_path())?;
        let started = self.projects(&config)?;
        let connect = |repo: &RepoId, path: &Path, manifest| {
            pickup_fakes::connect(&self.server, repo, path, manifest).map(PolledProject::from)
        };
        let apply = |changed: &DaemonConfig, _: &[&PolledProject]| {
            Ok(Applied { projects: self.projects(changed)?, warnings: Vec::new() })
        };
        let keys = WatchedKeys::new(&|| Ok(0), 0);
        let projects = ManifestRoster::new(started, &connect);
        let mut roster = MachineRoster::new(self.config_path(), config, projects, keys, &apply);
        let ledger = SqliteLedger::open_in_memory()?;
        let written = daemon_log_in(&self.work.path)?;
        let log = PassRecorder { log: &written, passes: &self.passes };
        let mirrors = InMemoryMirrorStore::new();
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &self.herdr,
            ledger: &ledger,
            runtime_state: &self.state,
            mirrors: &mirrors,
            specs: support::spec_store::empty_specs(),
            board: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        let graph_dir = self.work.path.join("graphs");
        let context =
            PassContext { graph_dir: Some(&graph_dir), graph_registry: Some(&self.graphs), ..PassContext::default() };
        let mut stderr = Vec::new();
        let options = ControllerOptions {
            interval_override: None,
            poll_step: Duration::ZERO,
            now_epoch_secs: || NOON,
            stderr: &mut stderr,
        };
        let mut factory = FactoryController::new(&mut roster, &deps, &context, options);
        let remaining = RefCell::new(edits.iter());
        // Each edit happens in a sleep, and the loop ends at the first sleep with no edit left to make.
        let ended = RefCell::new(false);
        run_supervision_loop(
            &mut factory,
            &self.state,
            inhibitor,
            Duration::ZERO,
            |_| match remaining.borrow_mut().next() {
                Some(edit) => edit(),
                None => *ended.borrow_mut() = true,
            },
            || !*ended.borrow(),
        )?;
        assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
        Ok(())
    }

    /// Returns what `read` finds in each launch, in order.
    fn launched<T>(&self, read: impl Fn(&AgentLaunchSpec) -> T) -> TestResult<Vec<T>> {
        Ok(locked(&self.herdr.launches)?.iter().map(read).collect())
    }

    fn logged(&self, prefix: &str) -> TestResult<Vec<String>> {
        Ok(logged_messages(&self.work.path)?.into_iter().filter(|line| line.starts_with(prefix)).collect())
    }
}

/// Records what each update of the inhibitor left held, leaving out an update that changed nothing.
#[derive(Default)]
struct Holds(Vec<Option<KeepAwake>>);

impl Holds {
    fn record(&mut self, held: Option<KeepAwake>) {
        if self.0.last() != Some(&held) {
            self.0.push(held);
        }
    }
}

impl SleepInhibitor for Holds {
    fn acquire(&mut self, keep_awake: KeepAwake, _: &str) -> Result<()> {
        self.record(Some(keep_awake));
        Ok(())
    }

    fn release(&mut self) -> Result<()> {
        self.record(None);
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.0.last().is_some_and(Option::is_some)
    }
}

fn harness(name: &str, daytime_slots: usize, nighttime_slots: usize, model: &str) -> String {
    format!(
        "[harnesses.{name}]\ndaytime_slots = {daytime_slots}\nnighttime_slots = {nighttime_slots}\n\
         default_model = \"{model}\"\ndefault_effort = \"high\"\n"
    )
}

fn working_agent(address: &str) -> TerminalInfo {
    TerminalInfo {
        address: address.to_owned(),
        name: Some(address.to_owned()),
        cwd: PathBuf::from("/tmp/elsewhere"),
        status_state: "working".to_owned(),
        labels: BTreeMap::from([
            (HARNESS_LABEL.to_owned(), "claude".to_owned()),
            (REPO_LABEL.to_owned(), "acme/app".to_owned()),
        ]),
        activity: TerminalActivity::default(),
    }
}

#[test]
fn the_next_launch_runs_on_the_model_and_harness_an_edited_config_names() -> TestResult {
    // Setup
    let daemon = Daemon::new(&harness("claude", 1, 1, "sonnet"))?;
    let pooled = format!(
        "{}{}[[role_slots]]\nrole = \"implementation\"\nharness = \"pi\"\nmodel = \"local/qwen\"\n\
         daytime_slots = 1\nnighttime_slots = 1\n",
        harness("claude", 1, 1, "opus"),
        harness("pi", 1, 1, "")
    );

    // Execute
    daemon.run(&[&|| daemon.write(&harness("claude", 1, 1, "opus")).expect("edit config"), &|| {
        daemon.write(&pooled).expect("edit config")
    }])?;

    // Assert
    let ran = daemon.launched(|spec| format!("{} {}", spec.harness, spec.model))?;
    assert_eq!(ran, ["claude sonnet", "claude opus", "pi local/qwen"]);
    assert_eq!(daemon.logged("Reloaded the machine config from ")?.len(), 2);
    Ok(())
}

#[test]
fn an_edited_schedule_opens_the_slots_of_the_current_hour() -> TestResult {
    // Setup
    let day_off = harness("claude", 0, 1, "sonnet");
    let daemon = Daemon::new(&day_off)?;
    let night_at_noon = format!("{day_off}[schedule]\ndaytime_start_hour = 1\ndaytime_end_hour = 2\n");

    // Execute
    daemon.run(&[&|| daemon.write(&night_at_noon).expect("edit config")])?;

    // Assert
    assert_eq!(daemon.launched(|spec| spec.harness.clone())?, ["claude"]);
    assert_eq!(daemon.logged("#54 wait: ")?.len(), 1, "only the first pass had no slot");
    Ok(())
}

#[test]
fn the_next_launch_carries_an_edited_role_environment() -> TestResult {
    // Setup
    let claude = harness("claude", 1, 1, "sonnet");
    let daemon = Daemon::new(&claude)?;
    let notes = daemon.work.path.join("notes.md");
    fs::write(&notes, "Notes.\n")?;
    let with_notes = format!("{claude}[agents.implementation]\ncontext_files = [\"{}\"]\n", notes.display());

    // Execute
    daemon.run(&[&|| daemon.write(&with_notes).expect("edit config")])?;

    // Assert
    let carries = daemon.launched(|spec| format!("{:?}", spec.environment).contains("notes.md"))?;
    assert_eq!(carries, [false, true]);
    Ok(())
}

#[test]
fn an_added_project_is_polled_until_it_leaves_the_config() -> TestResult {
    // Setup
    let claude = harness("claude", 0, 0, "sonnet");
    let daemon = Daemon::new(&claude)?;
    let both = format!("{claude}[projects.\"acme/web\"]\npath = \"{}\"\n", daemon.work.path.display());
    let graphed = RefCell::new(Vec::new());
    let edit = |config: &str| {
        graphed.borrow_mut().push(daemon.graphs.projects());
        daemon.write(config).expect("edit config");
    };

    // Execute
    daemon.run(&[&|| edit(&both), &|| {
        daemon.graphs.update(egregore_contracts::graph::GraphSnapshot {
            project: "acme/web".to_owned(),
            nodes: Vec::new(),
            edges: Vec::new(),
            finished_note: String::new(),
        });
        edit(&claude);
    }])?;

    // Assert
    let web: Vec<bool> =
        locked(&daemon.passes)?.polled.iter().map(|repos| repos.contains(&"acme/web".to_owned())).collect();
    assert_eq!(web, [false, true, false]);
    assert!(graphed.borrow()[1].contains(&"acme/web".to_owned()));
    assert!(!daemon.graphs.projects().contains(&"acme/web".to_owned()), "the removed project's graph is gone");
    Ok(())
}

#[test]
fn a_broken_config_keeps_the_last_valid_one_running_and_is_reported_once() -> TestResult {
    // Setup
    let daemon = Daemon::new(&harness("claude", 1, 1, "sonnet"))?;

    // Execute
    daemon.run(&[&|| daemon.write_raw("[harnesses\n").expect("edit config"), &|| {}, &|| {
        daemon.write(&harness("claude", 1, 1, "opus")).expect("edit config");
    }])?;

    // Assert
    assert_eq!(daemon.launched(|spec| spec.model.clone())?, ["sonnet", "sonnet", "sonnet", "opus"]);
    let refusals = daemon.logged("Kept the last valid machine config, because ")?;
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert!(refusals[0].contains(&daemon.config_path().display().to_string()), "{refusals:?}");
    assert_eq!(daemon.logged("Reloaded the machine config from ")?.len(), 1);
    Ok(())
}

#[test]
fn a_change_made_while_the_daemon_is_paused_applies_to_the_first_pass_after_it_resumes() -> TestResult {
    // Setup
    let daemon = Daemon::new(&harness("claude", 1, 1, "sonnet"))?;
    daemon.state.set_polling_state(DaemonPollingState::Paused)?;

    // Execute
    daemon.run(&[&|| daemon.write(&harness("claude", 1, 1, "opus")).expect("edit config"), &|| {
        daemon.state.set_polling_state(DaemonPollingState::Polling).expect("resume");
    }])?;

    // Assert
    assert_eq!(daemon.launched(|spec| spec.model.clone())?, ["opus"]);
    Ok(())
}

#[test]
fn a_harness_cut_below_its_running_agents_launches_nothing_and_stops_none_of_them() -> TestResult {
    // Setup
    let mut daemon = Daemon::new(&harness("claude", 3, 3, "sonnet"))?;
    daemon.herdr.terminals = vec![working_agent("t1"), working_agent("t2")];

    // Execute
    daemon.run(&[&|| daemon.write(&harness("claude", 1, 1, "sonnet")).expect("edit config"), &|| {
        daemon.write(&harness("claude", 0, 0, "sonnet")).expect("edit config");
    }])?;

    // Assert
    assert_eq!(daemon.launched(|spec| spec.model.clone())?, ["sonnet"], "only the pass with a free slot launched");
    assert_eq!(*locked(&daemon.herdr.kills)?, Vec::<String>::new());
    let waits = daemon.logged("#54 wait")?;
    assert_eq!(waits.len(), 2, "{waits:?}");
    assert!(waits[0].contains("2 of 1 held") && waits[1].contains("2 of 0 held"), "{waits:?}");
    Ok(())
}

#[test]
fn the_next_pass_time_follows_an_edited_poll_interval() -> TestResult {
    // Setup
    let daemon = Daemon::new("poll_interval_secs = 60\n")?;

    // Execute
    daemon.run(&[&|| daemon.write("poll_interval_secs = 660\n").expect("edit config")])?;

    // Assert
    assert_eq!(locked(&daemon.passes)?.next_at, [Some(NOON + 60), Some(NOON + 660)]);
    Ok(())
}

#[test]
fn an_edited_default_reaches_a_running_project_and_a_refused_one_keeps_the_last() -> TestResult {
    // Setup
    let claude = harness("claude", 1, 1, "sonnet");
    let daemon = Daemon::new(&claude)?;
    let own_targets = format!("{claude}[defaults.worktree]\nshared_target_dir = false\n");
    let refused = format!("{claude}[defaults.review]\nthresholds = []\n");

    // Execute
    daemon.run(&[
        &|| daemon.write(&own_targets).expect("edit config"),
        &|| daemon.write(&refused).expect("edit config"),
        &|| daemon.write(&own_targets).expect("edit config"),
    ])?;

    // Assert
    let shared = daemon.launched(|spec| spec.shared_target_dir.is_some())?;
    assert_eq!(shared, [true, false, false, false]);
    assert_eq!(daemon.logged("Reloaded the manifest of acme/app from ")?.len(), 1);
    assert_eq!(daemon.logged("Kept the last valid machine config, because ")?.len(), 1);
    Ok(())
}

#[test]
fn an_edited_keep_awake_replaces_or_releases_what_is_held_while_an_agent_works() -> TestResult {
    for (edited, expected) in [("screen", Some(KeepAwake::Screen)), ("off", None)] {
        // Setup
        let config = |keep_awake: &str| format!("keep_awake = \"{keep_awake}\"\n{}", harness("claude", 1, 1, "sonnet"));
        let mut daemon = Daemon::new(&config("computer"))?;
        daemon.herdr.terminals = vec![working_agent("t1")];
        let mut holds = Holds::default();

        // Execute
        daemon.run_holding(&mut holds, &[&|| daemon.write(&config(edited)).expect("edit config"), &|| {}])?;

        // Assert
        assert_eq!(holds.0, [Some(KeepAwake::Computer), expected], "{edited}");
    }
    Ok(())
}
