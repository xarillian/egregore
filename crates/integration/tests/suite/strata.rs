//! A pi launch on a `[strata."<model>"]` model waits for its Strata server: egregore starts the server when nothing listens
//! and the host has RAM to spare, reuses one that serves the model, refreshes pi's catalog once, and refuses the launch
//! otherwise without cooling pi down.

use crate::support;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::support::TestDaemonLog as DaemonLogWriter;
use crate::support::TestResult;
use crate::support::{MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages};
use egregore_contracts::ContextLimit;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::world::MODEL_LABEL;
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::daemon_log::DaemonLog;
use egregore_factory_rules::environment::AgentEnvironment;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AeonLaunchSpec, AgentLaunchSpec, AgentWork, HarnessLauncher, IssueId, LaunchOutcome, LaunchRoom, NamedTab, RepoId,
    TabNaming, TerminalActivity, TerminalInfo,
};
use egregore_factory_rules::strata::StrataModel;
use egregore_swarm_runtime::strata::{Occasion, StrataKeeper, StrataLauncher, StrataServer, Tended, Tending};

const MODEL: &str = "llama.cpp/qwen4-35b-a3b-gsq-rco-iq3_xxs";
const SERVED_ID: &str = "qwen4-35b-a3b-gsq-rco-iq3_xxs";

/// A scratch directory with a fake `serve` that counts its runs, a fake `pi` that lists a catalog file plus what its
/// agent directory's `models.json` names, and a blind `pi` that lists only the catalog file.
struct Machine {
    dir: TempRepo,
}

impl Machine {
    fn new(prefix: &str) -> TestResult<Self> {
        let dir = TempRepo::new(prefix)?;
        let root = dir.path.display();
        create_executable_script(
            &dir.path,
            "serve.sh",
            &format!("#!/bin/sh\nsleep 0.2\necho run >> '{root}/serve.calls'\ntouch '{root}/serve.done'\n"),
        )?;
        create_executable_script(
            &dir.path,
            "pi.sh",
            &format!(
                "#!/bin/sh\ncat '{root}/catalog' 2>/dev/null\n\
                 if grep -q '\"{SERVED_ID}\"' \"$PI_CODING_AGENT_DIR/models.json\" 2>/dev/null; then \
                 echo 'llama.cpp  {SERVED_ID}  262.1K'; fi\nexit 0\n"
            ),
        )?;
        create_executable_script(&dir.path, "stop.sh", &format!("#!/bin/sh\necho run >> '{root}/stop.calls'\n"))?;
        create_executable_script(
            &dir.path,
            "pi-blind.sh",
            &format!("#!/bin/sh\ncat '{root}/catalog' 2>/dev/null\nexit 0\n"),
        )?;
        Ok(Self { dir })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path.join(name)
    }

    fn list_in_catalog(&self, file: &str) -> TestResult {
        fs::write(self.path(file), format!("provider   model  context\nllama.cpp  {SERVED_ID}  262.1K\n"))?;
        Ok(())
    }

    fn calls(&self, name: &str) -> usize {
        fs::read_to_string(self.path(name)).map_or(0, |text| text.lines().count())
    }

    fn entry(&self, base_url: &str, ready_timeout_secs: u64) -> StrataModel {
        StrataModel {
            model: MODEL.to_owned(),
            serve: vec![self.path("serve.sh").display().to_string()],
            base_url: base_url.to_owned(),
            ready_timeout_secs,
            min_free_ram_gib: 12,
            stop: Some(vec![self.path("stop.sh").display().to_string()]),
            idle_stop_minutes: 30,
        }
    }

    fn server(&self, mem_available_gib: fn() -> Result<u64>) -> StrataServer {
        self.server_with_pi("pi.sh", mem_available_gib)
    }

    fn server_with_pi(&self, pi: &str, mem_available_gib: fn() -> Result<u64>) -> StrataServer {
        StrataServer::new(
            self.path("state/strata"),
            self.path(pi).display().to_string(),
            self.path("pi-agent"),
            Duration::from_millis(20),
            mem_available_gib,
        )
    }

    fn registered_models(&self) -> TestResult<serde_json::Value> {
        Ok(serde_json::from_str(&fs::read_to_string(self.path("pi-agent/models.json"))?)?)
    }
}

fn plenty_of_ram() -> Result<u64> {
    Ok(20)
}

fn little_ram() -> Result<u64> {
    Ok(4)
}

/// A port below the range the kernel hands out, so only a test that names it listens there.
const STRATA_PORT: u16 = 29_437;

static NEXT_CLOSED: AtomicU8 = AtomicU8::new(2);

/// Returns the URL and address of a port nothing listens on, on a loopback address that no other test uses.
///
/// Binding a listener to find a free port would not leave it closed: a process that another test forks holds a copy of
/// the listener until it execs, and a probe in that moment finds a server. The call's number and the process ID make
/// the address, so tests in one process and test processes side by side stay apart.
fn closed_port() -> (String, String) {
    let [_, _, high, low] = std::process::id().to_be_bytes();
    let address = Ipv4Addr::new(127, NEXT_CLOSED.fetch_add(1, Ordering::Relaxed), high, low);
    let addr = SocketAddr::from((address, STRATA_PORT)).to_string();
    (format!("http://{addr}"), addr)
}

/// Stops `strata` and waits until its port refuses connections, which a process forked by another test can delay.
fn stop_listening(strata: MockServer) -> TestResult {
    let addr = strata.base_url.trim_start_matches("http://").to_owned();
    drop(strata);
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect(&addr).is_ok() {
        if Instant::now() > deadline {
            return Err(format!("{addr} still accepts connections").into());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// Answers like Strata: `/props` with a thinking chat template, anything else with `ids` at a 256k context.
fn serving(ids: &'static [&'static str]) -> impl Fn(&support::RecordedRequest) -> (u16, String) + Send + Sync {
    move |req| {
        if req.path.starts_with("/props") {
            return (
                200,
                serde_json::json!({ "chat_template": "{% if enable_thinking %}<think>{% endif %}" }).to_string(),
            );
        }
        let data: Vec<_> = ids.iter().map(|id| serde_json::json!({ "id": id, "max_model_len": 262_144 })).collect();
        (200, serde_json::json!({ "data": data }).to_string())
    }
}

/// Answers every request the way Strata does while it loads its model.
fn loading(_req: &support::RecordedRequest) -> (u16, String) {
    (503, "Loading model".to_owned())
}

/// Starts a Strata stand-in on `addr` once the fake `serve` has run, as a real launch leaves its engine listening.
fn listen_after_serve(machine: &Machine, addr: String) -> thread::JoinHandle<Option<MockServer>> {
    let done = machine.path("serve.done");
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        MockServer::start_on(&addr, serving(&[SERVED_ID])).ok()
    })
}

/// What `hc ls` answers a [`RecordingLauncher`].
#[derive(Default)]
enum Listing {
    #[default]
    NoTerminals,
    Fails,
}

/// Launcher that records each launch it is handed.
#[derive(Default)]
struct RecordingLauncher {
    launched: Mutex<Vec<String>>,
    listing: Listing,
}

impl RecordingLauncher {
    fn launches(&self) -> usize {
        self.launched.lock().map_or(0, |launched| launched.len())
    }

    fn record(&self, name: &str) -> Result<LaunchOutcome> {
        if let Ok(mut launched) = self.launched.lock() {
            launched.push(name.to_owned());
        }
        Ok(LaunchOutcome::Launched { terminal_address: "t1".to_owned(), tab: TabNaming::Named })
    }
}

impl HarnessLauncher for RecordingLauncher {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        match self.listing {
            Listing::NoTerminals => Ok(Vec::new()),
            Listing::Fails => Err(Error::Config("hc ls: herdr is not running".to_owned())),
        }
    }

    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        self.record(&spec.name)
    }

    fn launch_aeon(&self, spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        self.record(&spec.name)
    }

    fn send(&self, _address: &str, _text: &str) -> Result<()> {
        Ok(())
    }

    fn kill_and_remove(&self, _address: &str) -> Result<()> {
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

fn pi_agent(model: &str) -> TestResult<AgentLaunchSpec> {
    Ok(AgentLaunchSpec {
        name: "servitor".to_owned(),
        title: "#200: Strata".to_owned(),
        heading: "(#200) Strata".to_owned(),
        repo: RepoId::parse("acme/app")?,
        harness: "pi".to_owned(),
        model: model.to_owned(),
        effort: String::new(),
        context_limit: ContextLimit::Default,
        work: AgentWork::Implement(IssueId::GitHub(200)).to_work_ref(),
        worktree: PathBuf::from("/wt/issue-200"),
        branch: "egregore/issue-200".to_owned(),
        prompt: "Implement #200".to_owned(),
        shared_target_dir: None,
        environment: AgentEnvironment::aeon_outside_projects(&egregore_factory_rules::environment::AgentsConfig::new())
            .to_environment_bundle(),
        fingerprint: Some(Fingerprint::parse("servitor-abc123").ok_or("fingerprint")?),
        issue: None,
        resume: None,
        room: LaunchRoom::Servitor,
    })
}

#[test]
fn a_pi_launch_starts_the_server_when_nothing_listens() -> TestResult {
    let machine = Machine::new("strata-start")?;
    machine.list_in_catalog("catalog")?;
    let (base_url, addr) = closed_port();
    let _server = listen_after_serve(&machine, addr);
    let inner = RecordingLauncher::default();
    let launcher = StrataLauncher::new(&inner, vec![machine.entry(&base_url, 10)], machine.server(plenty_of_ram));

    launcher.launch(&pi_agent(MODEL)?)?;

    assert_eq!(machine.calls("serve.calls"), 1);
    assert_eq!(inner.launches(), 1);
    Ok(())
}

#[test]
fn a_running_server_on_the_model_is_reused() -> TestResult {
    let machine = Machine::new("strata-reuse")?;
    machine.list_in_catalog("catalog")?;
    let strata = MockServer::start(serving(&["other", SERVED_ID]))?;
    let inner = RecordingLauncher::default();
    let launcher =
        StrataLauncher::new(&inner, vec![machine.entry(&strata.base_url, 10)], machine.server(plenty_of_ram));

    launcher.launch(&pi_agent(MODEL)?)?;

    assert_eq!(machine.calls("serve.calls"), 0);
    assert_eq!(inner.launches(), 1);
    assert_eq!(strata.requests()[0].path, "/v1/models");
    Ok(())
}

#[test]
fn too_little_ram_refuses_the_launch_without_running_serve() -> TestResult {
    let machine = Machine::new("strata-low-ram")?;
    let (base_url, _addr) = closed_port();
    let inner = RecordingLauncher::default();
    let launcher = StrataLauncher::new(&inner, vec![machine.entry(&base_url, 10)], machine.server(little_ram));

    let refusal = launcher.launch(&pi_agent(MODEL)?).expect_err("refused").to_string();

    assert!(refusal.contains("4 GiB") && refusal.contains("12 GiB") && refusal.contains(MODEL), "{refusal}");
    assert_eq!(machine.calls("serve.calls"), 0);
    assert_eq!(inner.launches(), 0);
    Ok(())
}

#[test]
fn a_server_on_another_model_refuses_the_launch_and_is_left_alone() -> TestResult {
    let machine = Machine::new("strata-mismatch")?;
    let strata = MockServer::start(serving(&["other-model"]))?;
    let inner = RecordingLauncher::default();
    let launcher =
        StrataLauncher::new(&inner, vec![machine.entry(&strata.base_url, 10)], machine.server(plenty_of_ram));

    let refusal = launcher.launch(&pi_agent(MODEL)?).expect_err("refused").to_string();

    assert!(refusal.contains("other-model") && refusal.contains(SERVED_ID), "{refusal}");
    assert_eq!(machine.calls("serve.calls"), 0);
    assert_eq!(inner.launches(), 0);
    assert!(strata.requests().iter().all(|req| req.method == "GET"), "egregore only reads the other server");
    Ok(())
}

#[test]
fn launches_on_other_models_and_harnesses_skip_the_check() -> TestResult {
    let machine = Machine::new("strata-skip")?;
    let (base_url, _addr) = closed_port();
    let inner = RecordingLauncher::default();
    let launcher = StrataLauncher::new(&inner, vec![machine.entry(&base_url, 10)], machine.server(little_ram));

    launcher.launch(&pi_agent("openrouter/deepseek")?)?;
    launcher.launch(&AgentLaunchSpec { harness: "claude".to_owned(), ..pi_agent(MODEL)? })?;

    assert_eq!(inner.launches(), 2);
    assert_eq!(machine.calls("serve.calls"), 0);
    Ok(())
}

#[test]
fn a_model_missing_from_the_catalog_is_registered_in_pi_models_json() -> TestResult {
    let machine = Machine::new("strata-catalog")?;
    let strata = MockServer::start(serving(&[SERVED_ID]))?;
    let inner = RecordingLauncher::default();
    let launcher =
        StrataLauncher::new(&inner, vec![machine.entry(&strata.base_url, 10)], machine.server(plenty_of_ram));

    launcher.launch(&pi_agent(MODEL)?)?;

    let model = &machine.registered_models()?["providers"]["llama.cpp"]["models"][0];
    assert_eq!(model["id"], SERVED_ID);
    assert_eq!(model["contextWindow"], 262_144);
    assert_eq!(model["reasoning"], true);
    assert_eq!(inner.launches(), 1);
    Ok(())
}

#[test]
fn a_model_already_in_the_catalog_leaves_pi_models_json_alone() -> TestResult {
    let machine = Machine::new("strata-catalog-listed")?;
    machine.list_in_catalog("catalog")?;
    let strata = MockServer::start(serving(&[SERVED_ID]))?;
    let inner = RecordingLauncher::default();
    let launcher =
        StrataLauncher::new(&inner, vec![machine.entry(&strata.base_url, 10)], machine.server(plenty_of_ram));

    launcher.launch(&pi_agent(MODEL)?)?;

    assert!(!machine.path("pi-agent/models.json").exists());
    Ok(())
}

#[test]
fn a_model_pi_still_does_not_list_after_registering_refuses_the_launch() -> TestResult {
    let machine = Machine::new("strata-catalog-missing")?;
    let strata = MockServer::start(serving(&[SERVED_ID]))?;
    let inner = RecordingLauncher::default();
    let launcher = StrataLauncher::new(
        &inner,
        vec![machine.entry(&strata.base_url, 10)],
        machine.server_with_pi("pi-blind.sh", plenty_of_ram),
    );

    let refusal = launcher.launch(&pi_agent(MODEL)?).expect_err("refused").to_string();

    assert!(refusal.contains("pi does not list the model") && refusal.contains("models.json"), "{refusal}");
    assert_eq!(inner.launches(), 0);
    Ok(())
}

#[test]
fn concurrent_launches_run_serve_once() -> TestResult {
    let machine = Machine::new("strata-concurrent")?;
    machine.list_in_catalog("catalog")?;
    let (base_url, addr) = closed_port();
    let _server = listen_after_serve(&machine, addr);
    let entry = machine.entry(&base_url, 10);

    let outcomes: Vec<std::result::Result<(), String>> = thread::scope(|scope| {
        let launches: Vec<_> = (0..2)
            .map(|_| {
                let server = machine.server(plenty_of_ram);
                let entry = &entry;
                scope.spawn(move || server.ensure_ready(entry).map_err(|err| err.to_string()))
            })
            .collect();
        launches.into_iter().map(|launch| launch.join().unwrap_or_else(|_| Err("panicked".to_owned()))).collect()
    });

    assert_eq!(outcomes, [Ok(()), Ok(())]);
    assert_eq!(machine.calls("serve.calls"), 1);
    Ok(())
}

#[test]
fn a_server_that_never_serves_refuses_the_aeon_without_a_cooldown() -> TestResult {
    let machine = Machine::new("strata-timeout")?;
    let strata = MockServer::start(loading)?;
    write_fake_hc(&machine.dir.path)?;
    let config = DaemonConfig::parse(&format!(
        "[aeon]\n\n[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\n\n\
         [[role_slots]]\nrole = \"aeon\"\nharness = \"pi\"\nmodel = \"{MODEL}\"\ndaytime_slots = 1\nnighttime_slots = 1\n\n\
         [strata.\"{MODEL}\"]\nserve = [\"{serve}\"]\nbase_url = \"{base_url}\"\nready_timeout_secs = 1\n",
        serve = machine.path("serve.sh").display(),
        base_url = strata.base_url
    ))?;
    let herdr = support::fake_hc_launcher(&machine.path("fake_hc.sh"));
    let launcher = StrataLauncher::new(&herdr, config.strata.clone(), machine.server(plenty_of_ram));
    let log = daemon_log_in(&machine.dir.path)?;
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let swarm_store = egregore_swarm_store::SwarmStore::open_in_memory()?;
    let env = egregore_factory_rules::environment::AgentEnvironment::aeon_outside_projects(&config.agents);
    let services =
        egregore_swarm_daemon::AeonServices { store: &swarm_store, runtime_state: &test_swarm, launcher: &launcher };
    let mut record = |event: &egregore_swarm_daemon::AeonEvent<'_>| match event {
        egregore_swarm_daemon::AeonEvent::LaunchFailed { error } => {
            use egregore_factory_rules::daemon_log::DaemonLog as _;
            log.record(&egregore_factory_rules::daemon_log::DaemonEvent::CallFailed {
                repo: None,
                call: "launch aeon",
                error,
            })
        }
        egregore_swarm_daemon::AeonEvent::RoleWithoutContext { .. }
        | egregore_swarm_daemon::AeonEvent::Launched { .. }
        | egregore_swarm_daemon::AeonEvent::TabNamingPending { .. }
        | egregore_swarm_daemon::AeonEvent::ModelRateLimited { .. }
        | egregore_swarm_daemon::AeonEvent::Unavailable { .. }
        | egregore_swarm_daemon::AeonEvent::WatchPrompted { .. }
        | egregore_swarm_daemon::AeonEvent::WatchSendFailed { .. } => Ok(()),
    };
    let refusal = egregore_swarm_daemon::ensure_aeon_running(
        &config,
        &services,
        &[],
        egregore_swarm_daemon::AeonSite { cwd: &machine.dir.path, environment: &env, sections: &[], cli_help: "" },
        (14, 10_000),
        egregore_swarm_daemon::AeonLaunchPolicy::Strict,
        &mut record,
    )
    .expect_err("refused")
    .to_string();

    assert!(refusal.contains("did not serve"), "{refusal}");
    let messages = logged_messages(&machine.dir.path)?;
    assert!(messages.iter().any(|m| m.contains("did not serve") && m.contains(MODEL)), "{messages:?}");
    assert_eq!(machine.calls("serve.calls"), 0, "egregore leaves a loading server to finish loading");
    let probes = strata.requests();
    assert!(!probes.is_empty() && probes.iter().all(|req| req.method == "GET"), "egregore only probes the server");
    assert!(!machine.path("runs.log").exists(), "pi never launched");
    use egregore_contracts::SwarmRuntimeState;
    assert!(!test_swarm.is_harness_in_cooldown("pi", 10_050)?);
    assert!(!test_swarm.is_model_in_cooldown("pi", MODEL, 10_050)?);
    Ok(())
}

fn write_fake_hc(dir: &Path) -> std::io::Result<()> {
    let root = dir.display();
    create_executable_script(
        dir,
        "fake_hc.sh",
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n  ls) echo '{{\"terminals\":[]}}' ;;\n  \
             run) echo run >> '{root}/runs.log' ;;\nesac\n"
        ),
    )
}

/// Starts `entry`'s server through egregore, as a pi launch does, and returns the stand-in that now listens.
fn start_through_egregore(machine: &Machine, server: &StrataServer) -> TestResult<(StrataModel, MockServer)> {
    machine.list_in_catalog("catalog")?;
    let (base_url, addr) = closed_port();
    let listening = listen_after_serve(machine, addr);
    let entry = machine.entry(&base_url, 10);
    server.ensure_ready(&entry)?;
    let strata = listening.join().map_err(|_panic| "listener panicked")?.ok_or("listener did not start")?;
    Ok((entry, strata))
}

fn pi_terminal(address: &str) -> TerminalInfo {
    TerminalInfo {
        address: address.to_owned(),
        name: None,
        cwd: PathBuf::from("/wt/issue-200"),
        status_state: "working".to_owned(),
        labels: BTreeMap::from([(MODEL_LABEL.to_owned(), MODEL.to_owned())]),
        activity: TerminalActivity::default(),
    }
}

/// Returns the marker file that records that egregore started the server for `MODEL`.
fn marker(machine: &Machine) -> PathBuf {
    machine.path("state/strata/llama.cpp%2Fqwen4-35b-a3b-gsq-rco-iq3_xxs.started")
}

/// Moves the time an agent last used the server egregore started back by `minutes`.
fn last_used_minutes_ago(machine: &Machine, minutes: u64) -> TestResult {
    let earlier = SystemTime::now() - Duration::from_secs(minutes * 60);
    fs::File::options().write(true).open(marker(machine))?.set_modified(earlier)?;
    Ok(())
}

fn last_used(machine: &Machine) -> TestResult<SystemTime> {
    Ok(fs::metadata(marker(machine))?.modified()?)
}

/// Writes a `stop` script named `name` that records each run in `$calls`, the file `stop.calls`, and then runs
/// `then`.
fn stop_script(machine: &Machine, name: &str, then: &str) -> TestResult<Vec<String>> {
    let calls = machine.path("stop.calls").display().to_string();
    create_executable_script(
        &machine.dir.path,
        name,
        &format!("#!/bin/sh\ncalls='{calls}'\necho run >> \"$calls\"\n{then}\n"),
    )?;
    Ok(vec![machine.path(name).display().to_string()])
}

/// A daemon log whose first `failures` lines fail, as a log whose console has closed does.
struct FlakyLog {
    log: DaemonLogWriter<fs::File>,
    failures: Mutex<usize>,
}

impl FlakyLog {
    fn new(dir: &Path, failures: usize) -> TestResult<Self> {
        Ok(Self { log: daemon_log_in(dir)?, failures: Mutex::new(failures) })
    }
}

impl egregore_contracts::StructuredLog for FlakyLog {
    fn emit(&self, record: &egregore_contracts::LogRecord) -> Result<()> {
        let mut failures = self.failures.lock().map_err(|_poisoned| io::Error::other("poisoned"))?;
        if *failures > 0 {
            *failures -= 1;
            return Err(io::Error::other("the console is closed").into());
        }
        egregore_contracts::StructuredLog::emit(&self.log, record)
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        egregore_contracts::StructuredLog::local_time(&self.log, epoch_secs)
    }

    fn path(&self) -> Option<&Path> {
        egregore_contracts::StructuredLog::path(&self.log)
    }
}

impl DaemonLog for FlakyLog {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        let mut failures = self.failures.lock().map_err(|_poisoned| io::Error::other("poisoned"))?;
        if *failures > 0 {
            *failures -= 1;
            return Err(io::Error::other("the console is closed").into());
        }
        self.log.record(event)
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.log.local_time(epoch_secs)
    }
}

#[test]
fn a_server_egregore_started_stops_when_the_daemon_stops_and_no_agent_runs_on_it() -> TestResult {
    // Setup
    let machine = Machine::new("strata-stop")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;

    // Execute
    let tended = server.tend(&entry, &[], Tending::Now)?;

    // Assert
    assert_eq!(tended, Tended::Stopped);
    assert_eq!(machine.calls("stop.calls"), 1);
    assert!(!server.started_by_egregore(&entry)?, "a stopped server is no longer egregore's to stop");
    Ok(())
}

#[test]
fn a_server_running_before_egregore_keeps_running_when_the_daemon_stops() -> TestResult {
    // Setup
    let machine = Machine::new("strata-theirs")?;
    machine.list_in_catalog("catalog")?;
    let strata = MockServer::start(serving(&[SERVED_ID]))?;
    let server = machine.server(plenty_of_ram);
    let entry = machine.entry(&strata.base_url, 10);
    server.ensure_ready(&entry)?;

    // Execute
    let tended = server.tend(&entry, &[], Tending::Now)?;

    // Assert
    assert_eq!(tended, Tended::LeftAlone);
    assert_eq!(machine.calls("stop.calls"), 0);
    Ok(())
}

#[test]
fn a_server_a_live_agent_runs_on_keeps_running_and_names_the_agent() -> TestResult {
    // Setup
    let machine = Machine::new("strata-in-use")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    last_used_minutes_ago(&machine, 60)?;
    let before = last_used(&machine)?;

    // Execute
    let tended = server.tend(&entry, &[pi_terminal("t-pi")], Tending::Now)?;

    // Assert
    assert_eq!(tended, Tended::InUse(vec!["t-pi".to_owned()]));
    assert_eq!(machine.calls("stop.calls"), 0);
    assert!(last_used(&machine)? > before, "a server in use counts as used now");
    Ok(())
}

#[test]
fn a_running_daemon_stops_a_server_only_once_it_has_gone_unused_for_its_idle_minutes() -> TestResult {
    // Setup
    let machine = Machine::new("strata-idle")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;

    // Execute
    last_used_minutes_ago(&machine, 29)?;
    let early = server.tend(&entry, &[], Tending::WhenIdle)?;
    last_used_minutes_ago(&machine, 31)?;
    let due = server.tend(&entry, &[], Tending::WhenIdle)?;

    // Assert
    assert_eq!(early, Tended::LeftAlone);
    assert_eq!(due, Tended::Stopped);
    assert_eq!(machine.calls("stop.calls"), 1);
    Ok(())
}

#[test]
fn the_keeper_logs_the_server_it_stops_as_the_daemon_stops() -> TestResult {
    // Setup
    let machine = Machine::new("strata-keeper")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    let entries = [entry];
    let log = daemon_log_in(&machine.dir.path)?;
    let launcher = RecordingLauncher::default();

    // Execute
    StrataKeeper::new(&server, &entries, &launcher, &log).tend(Occasion::Shutdown)?;

    // Assert
    let messages = logged_messages(&machine.dir.path)?;
    assert!(
        messages.iter().any(|message| message
            == &format!(
                "Stopped the Strata server for {MODEL}, which egregore started, because the daemon is stopping."
            )),
        "{messages:?}"
    );
    Ok(())
}

#[test]
fn the_keeper_logs_a_server_it_cannot_stop_without_a_stop_command() -> TestResult {
    // Setup
    let machine = Machine::new("strata-no-stop")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    let entries = [StrataModel { stop: None, ..entry }];
    let log = daemon_log_in(&machine.dir.path)?;
    let launcher = RecordingLauncher::default();

    // Execute
    StrataKeeper::new(&server, &entries, &launcher, &log).tend(Occasion::Shutdown)?;

    // Assert
    let messages = logged_messages(&machine.dir.path)?;
    assert!(messages.iter().any(|message| message.contains("sets no stop command")), "{messages:?}");
    assert_eq!(machine.calls("stop.calls"), 0);
    Ok(())
}

#[test]
fn a_launch_on_a_server_egregore_started_counts_as_a_use() -> TestResult {
    // Setup
    let machine = Machine::new("strata-launch-use")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    last_used_minutes_ago(&machine, 60)?;
    let before = last_used(&machine)?;

    // Execute
    server.ensure_ready(&entry)?;
    let tended = server.tend(&entry, &[], Tending::WhenIdle)?;

    // Assert
    assert!(last_used(&machine)? > before);
    assert_eq!(tended, Tended::LeftAlone, "the launch restarted the idle minutes");
    assert_eq!(machine.calls("stop.calls"), 0);
    Ok(())
}

#[test]
fn a_marked_server_that_stopped_answering_loses_its_marker_without_a_stop() -> TestResult {
    // Setup
    let machine = Machine::new("strata-gone")?;
    let server = machine.server(plenty_of_ram);
    let (entry, strata) = start_through_egregore(&machine, &server)?;
    stop_listening(strata)?;

    // Execute
    let tended = server.tend(&entry, &[], Tending::Now)?;

    // Assert
    assert_eq!(tended, Tended::LeftAlone);
    assert!(!marker(&machine).exists());
    assert_eq!(machine.calls("stop.calls"), 0);
    Ok(())
}

#[test]
fn a_marked_server_that_now_serves_another_model_loses_its_marker_without_a_stop() -> TestResult {
    // Setup
    let machine = Machine::new("strata-replaced")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    let other = MockServer::start(serving(&["other-model"]))?;
    let replaced = StrataModel { base_url: other.base_url.clone(), ..entry };

    // Execute
    let tended = server.tend(&replaced, &[], Tending::Now)?;

    // Assert
    assert_eq!(tended, Tended::LeftAlone);
    assert!(!marker(&machine).exists());
    assert_eq!(machine.calls("stop.calls"), 0);
    Ok(())
}

#[test]
fn startup_and_a_once_exit_leave_a_server_used_within_its_idle_minutes() -> TestResult {
    // Setup
    let machine = Machine::new("strata-startup-recent")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    let entries = [entry];
    last_used_minutes_ago(&machine, 29)?;
    let log = daemon_log_in(&machine.dir.path)?;
    let launcher = RecordingLauncher::default();
    let keeper = StrataKeeper::new(&server, &entries, &launcher, &log);

    // Execute
    keeper.tend(Occasion::Startup)?;
    keeper.tend(Occasion::OnceExit)?;

    // Assert
    assert_eq!(machine.calls("stop.calls"), 0);
    assert!(server.started_by_egregore(&entries[0])?);
    Ok(())
}

#[test]
fn startup_stops_a_server_unused_for_its_idle_minutes_and_says_so() -> TestResult {
    // Setup
    let machine = Machine::new("strata-startup-idle")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    let entries = [entry];
    last_used_minutes_ago(&machine, 31)?;
    let log = daemon_log_in(&machine.dir.path)?;
    let launcher = RecordingLauncher::default();

    // Execute
    StrataKeeper::new(&server, &entries, &launcher, &log).tend(Occasion::Startup)?;

    // Assert
    assert_eq!(machine.calls("stop.calls"), 1);
    let messages = logged_messages(&machine.dir.path)?;
    let stopped = format!(
        "Stopped the Strata server for {MODEL}, which egregore started, because no agent used it for 30 minutes."
    );
    assert!(messages.contains(&stopped), "{messages:?}");
    Ok(())
}

#[test]
fn a_once_exit_stops_a_server_unused_for_its_idle_minutes() -> TestResult {
    // Setup
    let machine = Machine::new("strata-once-idle")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    let entries = [entry];
    last_used_minutes_ago(&machine, 31)?;
    let log = daemon_log_in(&machine.dir.path)?;
    let launcher = RecordingLauncher::default();

    // Execute
    StrataKeeper::new(&server, &entries, &launcher, &log).tend(Occasion::OnceExit)?;

    // Assert
    assert_eq!(machine.calls("stop.calls"), 1);
    assert!(!server.started_by_egregore(&entries[0])?);
    Ok(())
}

#[test]
fn a_stop_command_that_fails_is_logged_and_the_server_stays_marked() -> TestResult {
    // Setup
    let machine = Machine::new("strata-stop-fails")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    let entries = [StrataModel { stop: Some(stop_script(&machine, "stop-fails.sh", "exit 3")?), ..entry }];
    let log = daemon_log_in(&machine.dir.path)?;
    let launcher = RecordingLauncher::default();

    // Execute
    StrataKeeper::new(&server, &entries, &launcher, &log).tend(Occasion::Shutdown)?;

    // Assert
    assert_eq!(machine.calls("stop.calls"), 1);
    let messages = logged_messages(&machine.dir.path)?;
    let failed = format!("Could not stop the Strata server for {MODEL}:");
    assert!(messages.iter().any(|message| message.starts_with(&failed)), "{messages:?}");
    assert!(server.started_by_egregore(&entries[0])?, "a later round can try again");
    Ok(())
}

#[test]
fn a_keeper_that_cannot_list_agent_terminals_leaves_the_server_running() -> TestResult {
    // Setup
    let machine = Machine::new("strata-no-hc")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    let entries = [entry];
    let log = daemon_log_in(&machine.dir.path)?;
    let launcher = RecordingLauncher { listing: Listing::Fails, ..RecordingLauncher::default() };

    // Execute
    StrataKeeper::new(&server, &entries, &launcher, &log).tend(Occasion::Shutdown)?;

    // Assert
    assert_eq!(machine.calls("stop.calls"), 0);
    let messages = logged_messages(&machine.dir.path)?;
    let left = format!("Left the Strata server for {MODEL} running, because listing agent terminals failed:");
    assert!(messages.iter().any(|message| message.starts_with(&left)), "{messages:?}");
    Ok(())
}

#[test]
fn a_failed_log_line_does_not_keep_the_keeper_from_stopping_the_next_server() -> TestResult {
    // Setup
    let machine = Machine::new("strata-log-fails")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    let second_strata = MockServer::start(serving(&["second"]))?;
    let second =
        StrataModel { model: "llama.cpp/second".to_owned(), base_url: second_strata.base_url.clone(), ..entry.clone() };
    fs::write(machine.path("state/strata/llama.cpp%2Fsecond.started"), "")?;
    let entries = [entry, second];
    let log = FlakyLog::new(&machine.dir.path, usize::MAX)?;
    let launcher = RecordingLauncher::default();

    // Execute
    let tended = StrataKeeper::new(&server, &entries, &launcher, &log).tend(Occasion::Shutdown);

    // Assert
    assert!(tended.is_err(), "the keeper reports the log line it could not write");
    assert_eq!(machine.calls("stop.calls"), 2);
    assert!(!server.started_by_egregore(&entries[0])?);
    assert!(!server.started_by_egregore(&entries[1])?);
    Ok(())
}

#[test]
fn the_keeper_keeps_tending_after_a_failed_round() -> TestResult {
    // Setup
    let machine = Machine::new("strata-keep")?;
    let server = machine.server(plenty_of_ram);
    let (entry, _strata) = start_through_egregore(&machine, &server)?;
    let fails_once = stop_script(&machine, "stop-fails-once.sh", "[ \"$(wc -l < \"$calls\")\" -gt 1 ]")?;
    let entries = [StrataModel { stop: Some(fails_once), ..entry }];
    last_used_minutes_ago(&machine, 31)?;
    let log = FlakyLog::new(&machine.dir.path, 1)?;
    let launcher = RecordingLauncher::default();
    let rounds = Cell::new(0);

    // Execute
    StrataKeeper::new(&server, &entries, &launcher, &log).keep(
        Duration::ZERO,
        |_every| {},
        || {
            rounds.set(rounds.get() + 1);
            rounds.get() <= 2
        },
    );

    // Assert
    assert_eq!(machine.calls("stop.calls"), 2, "the second round ran stop again");
    assert!(!server.started_by_egregore(&entries[0])?);
    let messages = logged_messages(&machine.dir.path)?;
    assert!(messages.iter().any(|message| message.starts_with("tend Strata servers failed:")), "{messages:?}");
    Ok(())
}
