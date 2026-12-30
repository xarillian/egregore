use crate::support;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages,
    write_standard_classifiers,
};
use egregore_contracts::{Cooldown, Slept, SwarmRuntimeState};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::world::{FINGERPRINT_LABEL, HARNESS_LABEL, ISSUE_LABEL, REPO_LABEL, STAGE_LABEL};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::daemon_log::DaemonLog;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AeonLaunchSpec, AgentLaunchSpec, DaemonPollingState, DigestEmail, EmailSender, HarnessLauncher, IssueId, KeepAwake,
    LaunchOutcome, LedgerStore, MirrorStore, NamedTab, RepoId, SleepInhibitor, TabNaming, TerminalActivity,
    TerminalInfo, WorktreeManager,
};
use egregore_factory_workflows::cooldown::end_cooldown;
use egregore_factory_workflows::daemon::{
    ControllerOptions, DaemonDeps, FactoryController, FixedRoster, PassContext, ProjectHandle, WaitOptions, WakeReason,
    regina_hour, run_once, wait_for_next_pass,
};
use egregore_factory_workflows::digest::{DigestDelivery, send_due_digest};
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_daemon::run_supervision_loop;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

/// Answers the issue reads of issue triage and of a launch's kickoff prompt.
fn issue_read_response() -> String {
    serde_json::json!({ "data": { "repository": { "issue": {
        "number": 5,
        "title": "Work",
        "body": "Do the work.",
        "status": { "name": "Todo" },
        "labels": { "nodes": [] },
        "blockedBy": { "nodes": [] },
        "comments": { "nodes": [] }
    } } } })
    .to_string()
}

fn setup_repo(prefix: &str) -> Result<(TempRepo, TempRepo)> {
    let bare = TempRepo::new(&format!("{prefix}-origin"))?;
    bare.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new(prefix)?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.write("README.md", "ok\n")?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &bare.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    Ok((bare, work))
}

fn green_ci() -> (u16, String) {
    (
        200,
        serde_json::json!({
            "workflow_runs": [{
                "name": "CI",
                "html_url": "https://github.example/runs/1",
                "conclusion": "success",
                "created_at": "2026-12-04T00:00:00Z"
            }]
        })
        .to_string(),
    )
}

fn active_terminal() -> TerminalInfo {
    TerminalInfo {
        address: "t-active".to_owned(),
        name: Some("worker".to_owned()),
        cwd: PathBuf::from("/tmp/wt"),
        status_state: "working".to_owned(),
        labels: BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]),
        activity: TerminalActivity::default(),
    }
}

/// 08:00 on 2026-12-07 in America/Regina, when the default daytime window opens.
const EIGHT: u64 = 1_796_652_000;

/// Returns the options of a loop that waits five minutes between passes and checks every 30 seconds.
fn loop_options<N, D, W>(now_epoch_secs: N, connect_digest: D, stderr: W) -> ControllerOptions<N, D, W> {
    ControllerOptions {
        interval_override: Some(Duration::from_secs(300)),
        poll_step: Duration::from_secs(30),
        now_epoch_secs,
        connect_digest,
        stderr,
    }
}

fn run_passes(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    inhibitor: &mut dyn SleepInhibitor,
    passes: usize,
    mut sleep_fn: impl FnMut(Duration),
    connect_digest: impl FnMut() -> Option<DigestDelivery>,
) -> Vec<u8> {
    let slept = Cell::new(0);
    let mut stderr = Vec::new();
    let mut roster = FixedRoster { config, projects };
    let context = PassContext::default();
    let options = loop_options(|| EIGHT + slept.get(), connect_digest, &mut stderr);
    // The loop asks before each pass and after it, so the last pass is the one whose second answer is no.
    let mut asked = 0;
    let supervised = {
        let mut factory = FactoryController::new(&mut roster, deps, &context, options);
        run_supervision_loop(
            &mut factory,
            &InMemorySwarmState::new(),
            inhibitor,
            Duration::from_millis(50),
            |wait| {
                slept.set(slept.get() + wait.as_secs());
                sleep_fn(wait);
            },
            || {
                asked += 1;
                asked < 2 * passes
            },
        )
    };
    if let Err(err) = supervised {
        stderr.extend(format!("supervision loop failed: {err}\n").into_bytes());
    }
    stderr
}

enum InhibitorMode {
    Healthy,
    Failing,
}

struct FakeInhibitor {
    held: Option<KeepAwake>,
    mode: InhibitorMode,
}

impl FakeInhibitor {
    fn idle() -> Self {
        Self { held: None, mode: InhibitorMode::Healthy }
    }

    fn held() -> Self {
        Self { held: Some(KeepAwake::Computer), mode: InhibitorMode::Healthy }
    }

    fn failing() -> Self {
        Self { held: None, mode: InhibitorMode::Failing }
    }
}

impl SleepInhibitor for FakeInhibitor {
    fn acquire(&mut self, keep_awake: KeepAwake, _reason: &str) -> Result<()> {
        if matches!(self.mode, InhibitorMode::Failing) {
            return Err(Error::Io(std::io::Error::other("systemd-inhibit failed")));
        }
        self.held = Some(keep_awake);
        Ok(())
    }

    fn release(&mut self) -> Result<()> {
        if matches!(self.mode, InhibitorMode::Failing) {
            return Err(Error::Io(std::io::Error::other("systemd-inhibit release failed")));
        }
        self.held = None;
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.held.is_some()
    }
}

struct RecordingLog {
    lines: Mutex<Vec<String>>,
    /// When each finished pass said the next one starts, in order.
    next_passes: Mutex<Vec<Option<u64>>>,
    fail_remaining: AtomicUsize,
}

impl RecordingLog {
    fn new() -> Self {
        Self::failing_first_pass(0)
    }

    fn failing_first_pass(fail_count: usize) -> Self {
        Self {
            lines: Mutex::new(Vec::new()),
            next_passes: Mutex::new(Vec::new()),
            fail_remaining: AtomicUsize::new(fail_count),
        }
    }

    fn messages(&self) -> Vec<String> {
        self.lines.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

impl DaemonLog for RecordingLog {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        if self.fail_remaining.load(Ordering::Relaxed) > 0 {
            self.fail_remaining.fetch_sub(1, Ordering::Relaxed);
            return Err(Error::Io(std::io::Error::other("disk full")));
        }
        if let DaemonEvent::PassFinished { next_pass_at, .. } = event {
            self.next_passes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(*next_pass_at);
        }
        self.lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(event.notice(&|secs| format!("<{secs}>")).line);
        Ok(())
    }
    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }
}

struct FaultyLauncher {
    terminals_sequence: Vec<Result<Vec<TerminalInfo>>>,
    list_calls: AtomicUsize,
    fail_tab_naming: bool,
}

impl FaultyLauncher {
    fn new(terminals_sequence: Vec<Result<Vec<TerminalInfo>>>) -> Self {
        Self { terminals_sequence, list_calls: AtomicUsize::new(0), fail_tab_naming: false }
    }

    fn failing_tab_naming(self) -> Self {
        Self { fail_tab_naming: true, ..self }
    }
}

impl HarnessLauncher for FaultyLauncher {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        let idx = self.list_calls.fetch_add(1, Ordering::Relaxed);
        match self.terminals_sequence.get(idx).or_else(|| self.terminals_sequence.last()) {
            Some(Ok(terminals)) => Ok(terminals.clone()),
            Some(Err(err)) => Err(Error::Io(std::io::Error::other(err.to_string()))),
            None => Ok(Vec::new()),
        }
    }

    fn launch(&self, _spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        Ok(LaunchOutcome::Launched { terminal_address: "t1".to_owned(), tab: TabNaming::Named })
    }

    fn launch_aeon(&self, _spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        Ok(LaunchOutcome::Launched { terminal_address: "t-aeon".to_owned(), tab: TabNaming::Named })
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

    fn name_pending_tabs(&self, _terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        if self.fail_tab_naming {
            return Err(Error::Config("invalid `egregore-ui ls` output".to_owned()));
        }
        Ok(Vec::new())
    }
}

struct FaultySwarmState {
    inner: egregore_swarm_core::InMemorySwarmState,
    cooldown_calls: AtomicUsize,
    fail_cooldown_on_call: Option<usize>,
}

impl FaultySwarmState {
    fn new(fail_cooldown_on_call: Option<usize>) -> Self {
        Self {
            inner: egregore_swarm_core::InMemorySwarmState::new(),
            cooldown_calls: AtomicUsize::new(0),
            fail_cooldown_on_call,
        }
    }
}

impl SwarmRuntimeState for FaultySwarmState {
    fn load_agent_activity(&self) -> Result<Vec<egregore_contracts::ActivityMark>> {
        self.inner.load_agent_activity()
    }
    fn save_agent_activity(&self, marks: &[egregore_contracts::ActivityMark]) -> Result<()> {
        self.inner.save_agent_activity(marks)
    }
    fn replace_held_messages(
        &self,
        repo: &RepoId,
        held: &[egregore_contracts::HeldMessage],
        at_epoch_secs: u64,
    ) -> Result<()> {
        self.inner.replace_held_messages(repo, held, at_epoch_secs)
    }
    fn held_messages(&self, repo: &RepoId) -> Result<Vec<(egregore_contracts::HeldMessage, u64)>> {
        self.inner.held_messages(repo)
    }
    fn is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool> {
        let call = self.cooldown_calls.fetch_add(1, Ordering::Relaxed) + 1;
        if self.fail_cooldown_on_call == Some(call) {
            return Err(Error::Database("cooldown table locked".to_owned()));
        }
        self.inner.is_harness_in_cooldown(harness, now_epoch_secs)
    }
    fn set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64) -> Result<()> {
        self.inner.set_harness_cooldown(harness, until_epoch_secs)
    }
    fn is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool> {
        self.inner.is_model_in_cooldown(harness, model, now_epoch_secs)
    }
    fn set_model_cooldown(&self, harness: &str, model: &str, until_epoch_secs: u64) -> Result<()> {
        self.inner.set_model_cooldown(harness, model, until_epoch_secs)
    }
    fn cooldowns(&self, now_epoch_secs: u64) -> Result<Vec<Cooldown>> {
        self.inner.cooldowns(now_epoch_secs)
    }

    fn end_cooldowns(&self, harness: &str, ended_at_epoch_secs: u64) -> Result<Vec<Cooldown>> {
        self.inner.end_cooldowns(harness, ended_at_epoch_secs)
    }

    fn set_cooldown_unless_ended(&self, cooldown: &Cooldown, limited_at_epoch_secs: u64) -> Result<bool> {
        self.inner.set_cooldown_unless_ended(cooldown, limited_at_epoch_secs)
    }

    fn set_aeon_limit(&self, terminal: &str, harness: Option<&str>, until_epoch_secs: u64) -> Result<()> {
        self.inner.set_aeon_limit(terminal, harness, until_epoch_secs)
    }
    fn launch_stop(&self, now_epoch_secs: u64) -> Result<Option<u64>> {
        self.inner.launch_stop(now_epoch_secs)
    }
    fn set_launch_stop(&self, until_epoch_secs: Option<u64>) -> Result<()> {
        self.inner.set_launch_stop(until_epoch_secs)
    }
    fn memory_limit_since(&self) -> Result<Option<u64>> {
        self.inner.memory_limit_since()
    }
}

struct FaultyMirrorStore {
    inner: egregore_factory_workflows::daemon::InMemoryMirrorStore,
    fail_mirror_loads: AtomicUsize,
}

impl FaultyMirrorStore {
    fn new(fail_mirror_loads: usize) -> Self {
        Self {
            inner: egregore_factory_workflows::daemon::InMemoryMirrorStore::new(),
            fail_mirror_loads: AtomicUsize::new(fail_mirror_loads),
        }
    }
}

impl egregore_factory_rules::ports::MirrorStore for FaultyMirrorStore {
    fn load_project_mirror(&self, repo: &RepoId) -> Result<egregore_factory_rules::ports::ProjectMirrorState> {
        if self.fail_mirror_loads.load(Ordering::Relaxed) > 0 {
            self.fail_mirror_loads.fetch_sub(1, Ordering::Relaxed);
            return Err(Error::Database("mirror db busy".to_owned()));
        }
        self.inner.load_project_mirror(repo)
    }
    fn save_project_mirror(
        &self,
        repo: &RepoId,
        state: &egregore_factory_rules::ports::ProjectMirrorState,
    ) -> Result<()> {
        self.inner.save_project_mirror(repo, state)
    }
    fn open_pull_request_on_branch(&self, repo: &RepoId, branch: &str) -> Result<Option<u64>> {
        self.inner.open_pull_request_on_branch(repo, branch)
    }
}

struct ToggleEmailSender {
    fail: Arc<AtomicBool>,
    sent: Arc<Mutex<Vec<DigestEmail>>>,
}

impl EmailSender for ToggleEmailSender {
    fn send(&self, email: &DigestEmail) -> Result<()> {
        if self.fail.load(Ordering::Relaxed) {
            return Err(Error::Http("resend 503".to_owned()));
        }
        self.sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(email.clone());
        Ok(())
    }
}

/// Records the fingerprint egregore minted for issue `number` of `repo` and marks `worktree` with it, as egregore
/// leaves the work it claimed.
fn fingerprint_work(ledger: &SqliteLedger, repo: &str, number: u64, worktree: &std::path::Path) -> Result<Fingerprint> {
    let (repo, issue) = (RepoId::parse(repo)?, IssueId::GitHub(number));
    let fingerprint = Fingerprint::mint(&repo, &issue, &format!("Issue #{number}"));
    ledger.record_fingerprint(&repo, &issue, &fingerprint)?;
    LocalWorktreeManager.write_fingerprint(worktree, &fingerprint)?;
    Ok(fingerprint)
}

/// Labels of an agent terminal the daemon launched on `claude` for the work carrying `fingerprint`.
fn agent_labels(fingerprint: &Fingerprint) -> serde_json::Value {
    serde_json::json!({ (HARNESS_LABEL): "claude", (FINGERPRINT_LABEL): fingerprint.as_str() })
}

#[test]
fn loop_mode_isolates_mirror_and_triage_status_read_failures_per_project() {
    let (_bare_bad, work_bad) = setup_repo("resilience-bad").expect("bad repo");
    let (_bare_good, work_good) = setup_repo("resilience-good").expect("good repo");
    let wt_bad = std::fs::canonicalize(&work_bad.path).expect("canon").join(".agents/worktrees/pr-106");
    work_bad.git(&["worktree", "add", "--quiet", "-b", "egregore/106", &wt_bad.display().to_string()]).expect("wt bad");
    let wt_good = std::fs::canonicalize(&work_good.path).expect("canon").join(".agents/worktrees/pr-200");
    work_good
        .git(&["worktree", "add", "--quiet", "-b", "egregore/200", &wt_good.display().to_string()])
        .expect("wt good");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let bad_fingerprint = fingerprint_work(&ledger, "acme/bad", 106, &wt_bad).expect("bad fingerprint");
    let good_fingerprint = fingerprint_work(&ledger, "acme/good", 200, &wt_good).expect("good fingerprint");
    let (bad_body, good_body) = (bad_fingerprint.marker(), good_fingerprint.marker());

    let terminals_json = serde_json::json!({
        "terminals": [
            { "address": "t-bad", "cwd": wt_bad, "status": "done", "labels": agent_labels(&bad_fingerprint) },
            { "address": "t-good", "cwd": wt_good, "status": "done", "labels": agent_labels(&good_fingerprint) }
        ]
    })
    .to_string();
    std::fs::write(work_good.path.join("terminals.json"), terminals_json).expect("terminals");
    let dir = work_good.path.display();
    create_executable_script(
        &work_good.path,
        "fake_hc.sh",
        &format!(
            "#!/usr/bin/env sh\nset -eu\ncmd=$1\nshift\ncase \"$cmd\" in\n  ls) cat '{dir}/terminals.json' ;;\n  get) \
             echo '{{\"address\":\"t-new\",\"parent\":null,\"status\":{{\"state\":\"working\",\"msg\":\"go\"}},\"labels\":{{}}}}' ;;\n  \
             send) printf '%s\\n' \"$*\" >> '{dir}/sends.log' ;;\n  run) printf '%s\\n' \"$*\" >> '{dir}/runs.log' ;;\n  \
             kill|rm) exit 0 ;;\nesac\n"
        ),
    )
    .expect("fake hc");

    let server = MockServer::github(move |req| {
        if let Some(reply) = support::github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/bad/actions/runs?branch=main&per_page=100") => (500, "{}".to_owned()),
            ("GET", "/repos/acme/good/actions/runs?branch=main&per_page=100") => green_ci(),
            ("POST", "/graphql") if req.body.contains("issue(number:") => (200, issue_read_response()),
            ("POST", "/graphql") if req.body.contains("pullRequests(") && req.body.contains("\"bad\"") => (
                200,
                serde_json::json!({
                    "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [{
                        "number": 106, "title": "Bad PR", "body": bad_body, "headRefOid": "sha-bad", "isCrossRepository": false,
                        "headRefName": "egregore/106",
                        "baseRefName": "main", "labels": { "nodes": [] }, "commits": { "nodes": [] }
                    }] } } }
                })
                .to_string(),
            ),
            ("POST", "/graphql") if req.body.contains("pullRequests(") && req.body.contains("\"good\"") => (
                200,
                serde_json::json!({
                    "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [{
                        "number": 200, "title": "Good PR", "body": good_body, "headRefOid": "sha-good", "isCrossRepository": false,
                        "headRefName": "egregore/200",
                        "baseRefName": "main", "labels": { "nodes": [] }, "commits": { "nodes": [] }
                    }] } } }
                })
                .to_string(),
            ),
            ("GET", "/repos/acme/bad/commits/sha-bad/statuses?per_page=100") => (500, "{}".to_owned()),
            ("GET", "/repos/acme/good/commits/sha-good/statuses?per_page=100") => (
                200,
                serde_json::json!([{
                    "context": "Review triage",
                    "state": "success",
                    "description": "Passed",
                    "target_url": "",
                    "creator": { "login": "github-actions[bot]" },
                    "created_at": "2026-12-04T00:00:00Z"
                }])
                .to_string(),
            ),
            ("POST", "/graphql") if req.body.contains("repo:acme/good ") => (
                200,
                serde_json::json!({
                    "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": [{
                        "number": 5, "title": "Ready good", "createdAt": "2026-12-02T00:00:00Z",
                        "issueType": { "name": "Feature" },
                        "status": { "name": "Todo" },
                        "labels": { "nodes": [{ "name": "p1" }] },
                        "blockedBy": { "nodes": [] }
                    }] } }
                })
                .to_string(),
            ),
            ("POST", "/graphql") => (200, r#"{"data":{"search":{"pageInfo":{"hasNextPage":false},"nodes":[]}}}"#.to_owned()),
            ("GET", p)
                if p.contains("/pulls?state=closed")
                    || p.contains("/issues?state=closed")
                    || p.contains("/issues/comments") =>
            {
                (200, "[]".to_owned())
            }
            _ => (404, "{}".to_owned()),
        }
    })
    .expect("mock");

    let cfg = DaemonConfig::parse(&format!(
        "[harnesses.claude]\ndaytime_slots = 4\nnighttime_slots = 4\n\n\
         [projects.\"acme/bad\"]\npath = \"{}\"\n\n\
         [projects.\"acme/good\"]\npath = \"{}\"\n",
        work_bad.path.display(),
        work_good.path.display()
    ))
    .expect("cfg");
    let bad_repo = RepoId::parse("acme/bad").expect("repo");
    let good_repo = RepoId::parse("acme/good").expect("repo");
    let bad_adapter =
        GitHubAdapter::with_urls(bad_repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let good_adapter =
        GitHubAdapter::with_urls(good_repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let projects = [
        ProjectHandle {
            repo: bad_repo.clone(),
            path: work_bad.path.clone(),
            config: ProjectConfig::load_from_repo(&work_bad.path).expect("cfg"),
            tracker: &bad_adapter,
            forge: &bad_adapter,
        },
        ProjectHandle {
            repo: good_repo.clone(),
            path: work_good.path.clone(),
            config: ProjectConfig::load_from_repo(&work_good.path).expect("cfg"),
            tracker: &good_adapter,
            forge: &good_adapter,
        },
    ];

    let wt_mgr = LocalWorktreeManager;
    let launcher = support::fake_hc_launcher(&work_good.path.join("fake_hc.sh"));
    let log = daemon_log_in(&work_good.path).expect("log");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let mut inhibitor = FakeInhibitor::idle();

    let stderr = run_passes(&cfg, &projects, &deps, &mut inhibitor, 1, |_| {}, || None);

    assert!(stderr.is_empty());
    let messages = logged_messages(&work_good.path).expect("daemon log");
    let sends = std::fs::read_to_string(work_good.path.join("sends.log")).expect("sends log");
    assert!(sends.contains("t-good Review triage on acme/good pull request #200"), "{sends}");
    assert!(!sends.contains("t-bad"), "{sends}");
    let runs = std::fs::read_to_string(work_good.path.join("runs.log")).expect("runs log");
    assert!(runs.contains("egregore.issue=#5"), "{runs}");
    assert!(test_mirrors.load_project_mirror(&good_repo).expect("good mirror").comments_cursor.is_some());

    assert!(
        messages.iter().any(|m| m.starts_with("read default branch CI fault:") && m.ends_with("[bad]")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.starts_with("read review triage status fault:") && m.ends_with("[bad]")),
        "{messages:?}"
    );
}

#[test]
fn loop_survives_global_pass_failure_reconciles_sleep_inhibitor_and_runs_next_pass() {
    let (_bare, work) = setup_repo("global-failure").expect("repo");
    let server = MockServer::github(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => green_ci(),
        ("POST", "/graphql") if req.body.contains("issue(number:") => (200, issue_read_response()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            r#"{"data":{"repository":{"pullRequests":{"pageInfo":{"hasNextPage":false},"nodes":[]}}}}"#.to_owned(),
        ),
        ("POST", "/graphql") => {
            (200, r#"{"data":{"search":{"pageInfo":{"hasNextPage":false},"nodes":[]}}}"#.to_owned())
        }
        ("GET", p)
            if p.contains("/pulls?state=closed")
                || p.contains("/issues?state=closed")
                || p.contains("/issues/comments") =>
        {
            (200, "[]".to_owned())
        }
        _ => (404, "{}".to_owned()),
    })
    .expect("mock");
    let cfg = DaemonConfig::parse(&format!(
        "keep_awake = \"screen\"\n[projects.\"acme/app\"]\npath = \"{}\"\n",
        work.path.display()
    ))
    .expect("cfg");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let projects = [ProjectHandle {
        repo,
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("cfg"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let wt_mgr = LocalWorktreeManager;

    let ledger_release = SqliteLedger::open_in_memory().expect("ledger");
    let launcher_idle = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let log_release = RecordingLog::new();
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = FaultyMirrorStore::new(1);
    let deps_release = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_idle,
        ledger: &ledger_release,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log_release,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let mut inhibitor_release = FakeInhibitor::held();
    let mut sleeps = Vec::new();
    run_passes(&cfg, &projects, &deps_release, &mut inhibitor_release, 2, |d| sleeps.push(d), || None);
    assert!(!inhibitor_release.is_active(), "released on 0 active terminals after pass 1 failure");
    assert_eq!(sleeps, vec![Duration::from_secs(300)]);
    let msgs = log_release.messages();
    assert!(msgs.iter().any(|m| m.starts_with("load mirror state") && m.contains(" fault: ")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m == "Pass failed in 0s."), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("Pass complete in ")), "{msgs:?}");

    let ledger_hold = SqliteLedger::open_in_memory().expect("ledger");
    let launcher_busy = FaultyLauncher::new(vec![Ok(vec![active_terminal()])]);
    let log_hold = RecordingLog::new();
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = FaultyMirrorStore::new(1);
    let deps_hold = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_busy,
        ledger: &ledger_hold,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log_hold,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let mut inhibitor_hold = FakeInhibitor::idle();
    run_passes(&cfg, &projects, &deps_hold, &mut inhibitor_hold, 1, |_| {}, || None);
    assert_eq!(inhibitor_hold.held, Some(KeepAwake::Screen), "a failed pass holds what keep_awake names");

    let ledger_ok = SqliteLedger::open_in_memory().expect("ledger");
    let launcher_flaky = FaultyLauncher::new(vec![Err(Error::Io(std::io::Error::other("hc down"))), Ok(Vec::new())]);
    let log_flaky = RecordingLog::new();
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps_flaky = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_flaky,
        ledger: &ledger_ok,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log_flaky,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let mut inhibitor_unchanged = FakeInhibitor::held();
    run_passes(&cfg, &[], &deps_flaky, &mut inhibitor_unchanged, 2, |_| {}, || None);
    assert!(!inhibitor_unchanged.is_active(), "pass 2 released inhibitor once hc recovered");
    // Pass 1 fails list_terminals once and skips recovery re-query; pass 2 calls it once and recovers.
    assert_eq!(launcher_flaky.list_calls.load(Ordering::Relaxed), 2);
    let flaky_msgs = log_flaky.messages();
    assert_eq!(
        flaky_msgs.iter().filter(|m| m.starts_with("list terminals") && m.contains(" fault: ")).count(),
        1,
        "{flaky_msgs:?}"
    );
    assert!(flaky_msgs.iter().any(|m| m.starts_with("Pass failed in ")), "{flaky_msgs:?}");
    assert!(flaky_msgs.iter().any(|m| m.starts_with("Pass complete in ")), "{flaky_msgs:?}");
}

#[test]
fn an_unknown_herdr_state_is_warned_once_per_terminal_and_counts_as_not_busy() {
    let cfg = DaemonConfig::parse("").expect("cfg");
    let in_state = |address: &str, state: &str| TerminalInfo {
        address: address.to_owned(),
        status_state: state.to_owned(),
        ..active_terminal()
    };
    let wt_mgr = LocalWorktreeManager;
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let launcher = FaultyLauncher::new(vec![Ok(vec![in_state("t-odd", "thinking"), in_state("t-new", "pondering")])]);
    let log = RecordingLog::new();
    let swarm = egregore_swarm_core::InMemorySwarmState::new();
    let mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &swarm,
        mirrors: &mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let mut inhibitor = FakeInhibitor::held();

    run_passes(&cfg, &[], &deps, &mut inhibitor, 3, |_| {}, || None);

    let messages = log.messages();
    let warnings: Vec<&String> = messages.iter().filter(|m| m.contains("which egregore does not know")).collect();
    assert_eq!(
        warnings,
        [
            "Herdr reports terminal t-odd in state `thinking`, which egregore does not know, so it counts the terminal \
             as not busy.",
            "Herdr reports terminal t-new in state `pondering`, which egregore does not know, so it counts the terminal \
             as not busy.",
        ],
        "{messages:?}"
    );
    assert_eq!(messages.iter().filter(|m| m.starts_with("Pass complete in ")).count(), 3, "{messages:?}");
    assert!(!inhibitor.is_active(), "agents in unknown states keep no machine awake");
}

#[test]
fn loop_survives_digest_and_inhibitor_failures_and_retries_digest_next_pass() {
    let cfg = DaemonConfig::parse("[digest]\nenabled = true\nhour = 8\nto = \"dev@example.com\"\n").expect("cfg");
    let wt_mgr = LocalWorktreeManager;
    let launcher = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = RecordingLog::new();
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };

    let mut inhibitor = FakeInhibitor::failing();
    let fail_send = Arc::new(AtomicBool::new(true));
    let sent = Arc::new(Mutex::new(Vec::new()));
    assert_eq!(regina_hour(EIGHT), 8);

    let stderr = run_passes(
        &cfg,
        &[],
        &deps,
        &mut inhibitor,
        2,
        |_| fail_send.store(false, Ordering::Relaxed),
        || {
            Some(DigestDelivery {
                sender: Box::new(ToggleEmailSender { fail: Arc::clone(&fail_send), sent: Arc::clone(&sent) }),
                to: "dev@example.com".to_owned(),
                from: "egregore@resend.dev".to_owned(),
                extra_sections: Vec::new(),
            })
        },
    );

    assert!(stderr.is_empty());
    let msgs = log.messages();
    assert!(msgs.iter().any(|m| m.starts_with("hold sleep inhibitor") && m.contains(" fault: ")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("send digest") && m.contains(" fault: ")), "{msgs:?}");
    assert_eq!(msgs.iter().filter(|m| m.starts_with("Pass complete in ")).count(), 2, "{msgs:?}");
    assert_eq!(sent.lock().expect("lock").len(), 1);
    assert_eq!(ledger.last_digest_cursor().expect("cursor").as_deref(), Some("2026-12-07T14:05:00Z"));
}

#[test]
fn send_due_digest_skips_connect_when_not_due_and_retries_after_send_failure() {
    let disabled = DaemonConfig::parse("[digest]\nenabled = false\nhour = 8\n").expect("cfg");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let connect_called = Cell::new(false);
    let res = send_due_digest(&disabled, &ledger, 8, 1_796_601_600, || {
        connect_called.set(true);
        None
    })
    .expect("disabled");
    assert!(res.is_none());
    assert!(!connect_called.get());

    let enabled = DaemonConfig::parse("[digest]\nenabled = true\nhour = 8\n").expect("cfg");
    assert!(
        send_due_digest(&enabled, &ledger, 9, 1_796_601_600, || {
            connect_called.set(true);
            None
        })
        .expect("wrong hour")
        .is_none()
    );
    assert!(!connect_called.get());

    assert!(
        send_due_digest(&enabled, &ledger, 8, 1_796_601_600, || {
            connect_called.set(true);
            None
        })
        .expect("no creds")
        .is_none()
    );
    assert!(connect_called.get());

    let fail = Arc::new(AtomicBool::new(true));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let make_delivery = || {
        Some(DigestDelivery {
            sender: Box::new(ToggleEmailSender { fail: Arc::clone(&fail), sent: Arc::clone(&sent) }),
            to: "dev@example.com".to_owned(),
            from: "egregore@resend.dev".to_owned(),
            extra_sections: Vec::new(),
        })
    };

    let err = send_due_digest(&enabled, &ledger, 8, 1_796_601_600, make_delivery).expect_err("send fails");
    assert!(err.to_string().contains("resend 503"), "{err}");
    assert_eq!(ledger.last_digest_cursor().expect("cursor"), None);

    fail.store(false, Ordering::Relaxed);
    let delivered =
        send_due_digest(&enabled, &ledger, 8, 1_796_601_660, make_delivery).expect("retry succeeds").expect("email");
    assert_eq!(delivered.to, "dev@example.com");
    assert_eq!(ledger.last_digest_cursor().expect("cursor").as_deref(), Some("2026-12-07T00:01:00Z"));

    let reconnect = Cell::new(false);
    assert!(
        send_due_digest(&enabled, &ledger, 8, 1_796_601_720, || {
            reconnect.set(true);
            None
        })
        .expect("already sent today")
        .is_none()
    );
    assert!(!reconnect.get());
}

#[test]
fn loop_logs_failed_wait_step_and_keeps_waiting() {
    // Setup
    let wt_mgr = LocalWorktreeManager;
    let cfg_harness = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n").expect("cfg");
    // The first harness cooldown read is in wait_for_next_pass, and fails before any sleep.
    let ledger_bad_wait = SqliteLedger::open_in_memory().expect("ledger");
    let launcher_idle = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let log_1 = RecordingLog::new();
    let test_swarm = FaultySwarmState::new(Some(1));
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps_1 = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_idle,
        ledger: &ledger_bad_wait,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log_1,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let mut inhibitor_1 = FakeInhibitor::idle();
    let mut sleeps_1 = Vec::new();
    let cfg_plain = DaemonConfig::parse("").expect("cfg");
    let ledger_ok = SqliteLedger::open_in_memory().expect("ledger");
    let launcher_wait_fail = FaultyLauncher::new(vec![
        Ok(vec![active_terminal()]),
        Err(Error::Io(std::io::Error::other("hc vanished during wait"))),
        Ok(Vec::new()),
    ]);
    let log_2 = RecordingLog::new();
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps_2 = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_wait_fail,
        ledger: &ledger_ok,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log_2,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let mut inhibitor_2 = FakeInhibitor::idle();
    let mut sleeps_2 = Vec::new();

    // Execute
    run_passes(&cfg_harness, &[], &deps_1, &mut inhibitor_1, 2, |d| sleeps_1.push(d), || None);
    run_passes(&cfg_plain, &[], &deps_2, &mut inhibitor_2, 2, |d| sleeps_2.push(d), || None);

    // Assert
    let msgs_1 = log_1.messages();
    let msgs_2 = log_2.messages();
    assert_eq!(sleeps_1, vec![Duration::from_secs(300)]);
    assert!(
        msgs_1.iter().any(|m| m.starts_with("wait for next pass: read harness cooldown") && m.contains(" fault: ")),
        "{msgs_1:?}"
    );
    assert_eq!(sleeps_2, vec![Duration::from_secs(30), Duration::from_secs(30)]);
    assert!(
        msgs_2.iter().any(|m| m.starts_with("wait for next pass: list terminals")
            && m.contains(" fault: ")
            && m.contains("hc vanished")),
        "{msgs_2:?}"
    );
    assert!(!msgs_1.iter().chain(&msgs_2).any(|m| m.starts_with("wait for next pass failed:")));
}

#[test]
fn wait_for_next_pass_reports_failed_inhibitor_and_still_wakes_on_slot_freed() {
    // Setup
    let cfg = DaemonConfig::parse("").expect("cfg");
    let swarm = egregore_swarm_core::InMemorySwarmState::new();
    let launcher = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let mut inhibitor = FakeInhibitor::failing();
    let mut sleeps = Vec::new();
    let mut failures = Vec::new();

    // Execute
    let wake = wait_for_next_pass(
        &cfg,
        &launcher,
        &swarm,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 1,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || 1_000,
            sleep_fn: |d| {
                sleeps.push(d);
                Slept::Through
            },
            on_step_failure: |call, _err: &Error| failures.push(call),
        },
    );

    // Assert
    assert_eq!(wake, WakeReason::SlotFreed);
    assert_eq!(sleeps, vec![Duration::from_secs(30)]);
    assert_eq!(failures, vec!["wait for next pass: hold sleep inhibitor"]);
}

#[test]
fn wait_for_next_pass_counts_unreadable_cooldown_as_cooling_and_wakes_when_it_ends() {
    // Setup
    let cfg = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n").expect("cfg");
    // Call 1 is the read before the wait; call 2, on the first poll, fails.
    let swarm = FaultySwarmState::new(Some(2));
    swarm.set_harness_cooldown("claude", 1_045).expect("set cooldown");
    let launcher = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let mut inhibitor = FakeInhibitor::idle();
    let now_secs = AtomicU64::new(1_000);
    let mut sleeps = Vec::new();
    let mut failures = Vec::new();

    // Execute
    let wake = wait_for_next_pass(
        &cfg,
        &launcher,
        &swarm,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 0,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || now_secs.load(Ordering::Relaxed),
            sleep_fn: |d: Duration| {
                sleeps.push(d);
                now_secs.fetch_add(d.as_secs(), Ordering::Relaxed);
                Slept::Through
            },
            on_step_failure: |call, _err: &Error| failures.push(call),
        },
    );

    // Assert
    assert_eq!(wake, WakeReason::CooldownExpired);
    assert_eq!(sleeps, vec![Duration::from_secs(30), Duration::from_secs(30)]);
    assert_eq!(failures, vec!["wait for next pass: read harness cooldown"]);
}

#[test]
fn loop_reports_daemon_log_failure_to_stderr_and_keeps_running() {
    let cfg = DaemonConfig::parse("").expect("cfg");
    let wt_mgr = LocalWorktreeManager;
    let launcher = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = RecordingLog::failing_first_pass(2);
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let mut inhibitor = FakeInhibitor::idle();

    let stderr = run_passes(&cfg, &[], &deps, &mut inhibitor, 2, |_| {}, || None);

    let stderr_text = String::from_utf8_lossy(&stderr);
    assert!(stderr_text.contains("Daemon log write failed:"), "{stderr_text}");
    let msgs = log.messages();
    assert!(msgs.iter().any(|m| m.starts_with("Pass started")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.starts_with("Pass complete in ")), "{msgs:?}");
}

#[test]
fn a_failed_tab_naming_is_logged_without_failing_the_pass_or_skipping_the_digest() {
    let cfg = DaemonConfig::parse("[digest]\nenabled = true\nhour = 8\nto = \"dev@example.com\"\n").expect("cfg");
    let wt_mgr = LocalWorktreeManager;
    let launcher = FaultyLauncher::new(vec![Ok(Vec::new())]).failing_tab_naming();
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let mut inhibitor = FakeInhibitor::idle();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let digest = || {
        Some(DigestDelivery {
            sender: Box::new(ToggleEmailSender { fail: Arc::new(AtomicBool::new(false)), sent: Arc::clone(&sent) }),
            to: "dev@example.com".to_owned(),
            from: "egregore@resend.dev".to_owned(),
            extra_sections: Vec::new(),
        })
    };
    let once_log = RecordingLog::new();
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let once_deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &once_log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };

    run_once(&cfg, &[], &once_deps, &mut inhibitor, || EIGHT, digest, &PassContext::default())
        .expect("once pass succeeds");

    let once_msgs = once_log.messages();
    assert!(
        once_msgs.contains(&"name Herdr tabs  fault: Configuration error: invalid `egregore-ui ls` output".to_owned()),
        "{once_msgs:?}"
    );
    assert!(once_msgs.iter().any(|m| m.starts_with("Pass complete in ")), "{once_msgs:?}");
    assert_eq!(sent.lock().expect("lock").len(), 1, "the digest still goes out");

    let loop_log = RecordingLog::new();
    let loop_ledger = SqliteLedger::open_in_memory().expect("ledger");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let loop_deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &loop_ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &loop_log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };

    let stderr = run_passes(&cfg, &[], &loop_deps, &mut inhibitor, 1, |_| {}, || None);

    assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
    let loop_msgs = loop_log.messages();
    assert!(loop_msgs.iter().any(|m| m.starts_with("name Herdr tabs  fault: ")), "{loop_msgs:?}");
    assert!(loop_msgs.iter().any(|m| m.starts_with("Pass complete in ")), "{loop_msgs:?}");
}

#[test]
fn once_mode_exits_non_zero_on_pass_or_digest_failure() {
    let cfg = DaemonConfig::parse("[digest]\nenabled = true\nhour = 8\nto = \"dev@example.com\"\n").expect("cfg");
    let wt_mgr = LocalWorktreeManager;
    let launcher = FaultyLauncher::new(vec![Err(Error::Io(std::io::Error::other("hc missing")))]);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = RecordingLog::new();
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let mut inhibitor = FakeInhibitor::idle();

    let err = run_once(&cfg, &[], &deps, &mut inhibitor, || EIGHT, || None, &PassContext::default())
        .expect_err("once fails on pass");
    assert!(err.to_string().contains("hc missing"), "{err}");
    let msgs = log.messages();
    assert!(msgs.iter().any(|m| m == "Pass failed in 0s."), "{msgs:?}");

    let launcher_ok = FaultyLauncher::new(vec![Ok(Vec::new())]);
    let log_digest = RecordingLog::new();
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps_digest = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher_ok,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log_digest,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let fail_send = Arc::new(AtomicBool::new(true));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let err_digest = run_once(
        &cfg,
        &[],
        &deps_digest,
        &mut inhibitor,
        || EIGHT,
        || {
            Some(DigestDelivery {
                sender: Box::new(ToggleEmailSender { fail: Arc::clone(&fail_send), sent: Arc::clone(&sent) }),
                to: "dev@example.com".to_owned(),
                from: "egregore@resend.dev".to_owned(),
                extra_sections: Vec::new(),
            })
        },
        &PassContext::default(),
    )
    .expect_err("once fails on digest");
    assert!(err_digest.to_string().contains("resend 503"), "{err_digest}");
    let digest_msgs = log_digest.messages();
    assert!(digest_msgs.iter().any(|m| m.starts_with("send digest") && m.contains(" fault: ")), "{digest_msgs:?}");
    assert!(digest_msgs.iter().any(|m| m == "Pass failed in 0s."), "{digest_msgs:?}");
}

/// Runs `passes` passes of a daemon with no projects whose launcher lists `terminals` in turn, and returns the lines
/// it logged besides the pass boundaries.
fn lines_logged_over(passes: usize, terminals: Vec<Result<Vec<TerminalInfo>>>) -> Result<Vec<String>> {
    let config = DaemonConfig::parse("")?;
    let launcher = FaultyLauncher::new(terminals);
    let ledger = SqliteLedger::open_in_memory()?;
    let log = RecordingLog::new();
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &egregore_swarm_core::InMemorySwarmState::new(),
        mirrors: &egregore_factory_workflows::daemon::InMemoryMirrorStore::new(),
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let stderr = run_passes(&config, &[], &deps, &mut FakeInhibitor::idle(), passes, |_| {}, || None);
    assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
    Ok(log.messages().into_iter().filter(|line| !line.starts_with("Pass ")).collect())
}

#[test]
fn a_call_that_fails_on_95_passes_logs_one_line_and_another_when_it_works_again() {
    // Setup
    let failed = || Err(Error::Io(std::io::Error::other("hc missing")));
    let mut terminals: Vec<Result<Vec<TerminalInfo>>> = std::iter::repeat_with(failed).take(95).collect();
    terminals.push(Ok(Vec::new()));

    // Execute
    let lines = lines_logged_over(100, terminals).expect("passes run");

    // Assert
    assert_eq!(
        lines,
        [
            "list terminals   fault: I/O error: I/O error: hc missing",
            "list terminals   fault ended: failed in 95 passes",
        ]
    );
}

#[test]
fn passes_that_find_nothing_new_log_nothing() {
    // Setup
    let mut agent = active_terminal();
    agent.labels.insert(REPO_LABEL.to_owned(), "acme/app".to_owned());
    agent.labels.insert(STAGE_LABEL.to_owned(), "implement".to_owned());
    agent.labels.insert(ISSUE_LABEL.to_owned(), "#42".to_owned());

    // Execute
    let lines = lines_logged_over(5, vec![Ok(vec![agent])]).expect("passes run");

    // Assert
    assert_eq!(lines, ["#42/worker       implement: working [app]"]);
}

/// When the default daytime window closes.
const TWENTY_TWO: u64 = EIGHT + 14 * 3_600;

const CLAUDE_ALWAYS: &str = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";

/// A looping daemon over no projects, on a clock that only its sleeps advance.
struct ClockedLoop {
    config: DaemonConfig,
    launcher: FaultyLauncher,
    ledger: SqliteLedger,
    log: RecordingLog,
    swarm: InMemorySwarmState,
    inhibitor: FakeInhibitor,
    sleeps: Vec<u64>,
}

impl ClockedLoop {
    /// Builds a loop on `config` whose `claude` harness cools down until `claude_until`.
    fn new(config: &str, claude_until: u64) -> Result<Self> {
        let swarm = InMemorySwarmState::new();
        swarm.set_harness_cooldown("claude", claude_until)?;
        Ok(Self {
            config: DaemonConfig::parse(config)?,
            launcher: FaultyLauncher::new(vec![Ok(Vec::new())]),
            ledger: SqliteLedger::open_in_memory()?,
            log: RecordingLog::new(),
            swarm,
            inhibitor: FakeInhibitor::idle(),
            sleeps: Vec::new(),
        })
    }

    /// Runs the loop from `start` until the clock reaches `end`, calling `on_sleep` with the number of each sleep.
    fn run(
        &mut self,
        start: u64,
        end: u64,
        mut on_sleep: impl FnMut(&InMemorySwarmState, &SqliteLedger, usize),
    ) -> Result<()> {
        let Self { config, launcher, ledger, log, swarm, inhibitor, sleeps } = self;
        let mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &*launcher,
            ledger: &*ledger,
            runtime_state: &*swarm,
            mirrors: &mirrors,
            specs: support::spec_store::empty_specs(),
            board: support::spec_store::empty_specs(),
            log: &*log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        let clock = Cell::new(start);
        let mut roster = FixedRoster { config, projects: &[] };
        let context = PassContext::default();
        let options = loop_options(|| clock.get(), || None, std::io::sink());
        let mut factory = FactoryController::new(&mut roster, &deps, &context, options);
        run_supervision_loop(
            &mut factory,
            swarm,
            inhibitor,
            Duration::from_secs(2),
            |nap| {
                clock.set(clock.get() + nap.as_secs());
                sleeps.push(nap.as_secs());
                on_sleep(swarm, ledger, sleeps.len());
            },
            || clock.get() < end,
        )
    }

    /// Returns the log's lines on passes, polling stops, and the operator's pause, with each pass end replaced by when
    /// it said the next pass starts.
    fn polling_lines(&self) -> Vec<String> {
        let next_passes = self.log.next_passes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let mut next_passes = next_passes.into_iter().flatten();
        let lines = self.log.messages().into_iter();
        lines
            .filter_map(|line| {
                if line.starts_with("Pass started") {
                    return Some("Pass started".to_owned());
                }
                if line.starts_with("Pass complete") {
                    return next_passes.next().map(|at| format!("Next pass by <{at}>."));
                }
                (line.starts_with("Polling ") || line.starts_with("Daemon p")).then_some(line)
            })
            .collect()
    }
}

fn stopped_until(until: u64) -> String {
    format!(
        "Polling stopped, because every harness with slots is at its usage limit. No agents can start until <{until}>."
    )
}

const RESTARTED: &str = "Polling started again after a usage limit.";
const PAUSED: &str = "Daemon paused (not polling). Run `egregore daemon run` to start polling.";

#[test]
fn polling_stops_while_every_harness_cools_down_and_starts_again_by_itself() {
    // Setup
    let until = EIGHT + 1_000;
    let mut daemon = ClockedLoop::new(CLAUDE_ALWAYS, until).expect("loop");
    let mut recorded = Vec::new();

    // Execute
    daemon
        .run(EIGHT, until + 1, |swarm, ledger, _| {
            recorded.push((swarm.launch_stop(EIGHT).expect("stop"), ledger.daemon_polling_state().expect("polling")));
        })
        .expect("run");

    // Assert
    let after = format!("Next pass by <{}>.", until + 300);
    let before = format!("Next pass by <{until}>.");
    let stopped = stopped_until(until);
    assert_eq!(daemon.polling_lines(), ["Pass started", &before, &stopped, RESTARTED, "Pass started", &after]);
    let (last, stop) = daemon.sleeps.split_last().expect("sleeps");
    assert_eq!((stop.len(), stop.iter().sum::<u64>(), *last), (34, 1_000, 300));
    let (last, stop) = recorded.split_last().expect("records");
    assert!(stop.iter().all(|seen| *seen == (Some(until), DaemonPollingState::Polling)), "{stop:?}");
    assert_eq!(*last, (None, DaemonPollingState::Polling));
}

#[test]
fn a_window_that_closes_during_an_ordinary_wait_starts_a_stop() {
    // Setup
    let config = format!("{CLAUDE_ALWAYS}[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 0\n");
    let (start, until) = (TWENTY_TWO - 120, TWENTY_TWO + 3_600);
    let mut daemon = ClockedLoop::new(&config, until).expect("loop");

    // Execute
    daemon.run(start, until, |_, _, _| {}).expect("run");

    // Assert
    let ordinary = format!("Next pass by <{}>.", start + 300);
    assert_eq!(daemon.polling_lines(), ["Pass started", &ordinary, &stopped_until(until)]);
}

#[test]
fn a_slot_that_frees_during_a_stop_releases_the_inhibitor_without_a_pass() {
    // Setup
    let until = EIGHT + 1_000;
    let mut daemon = ClockedLoop::new(CLAUDE_ALWAYS, until).expect("loop");
    let working = || Ok(vec![active_terminal()]);
    daemon.launcher = FaultyLauncher::new(vec![working(), working(), Ok(Vec::new())]);

    // Execute
    daemon.run(EIGHT, until, |_, _, _| {}).expect("run");

    // Assert
    assert_eq!(daemon.polling_lines().iter().filter(|line| *line == "Pass started").count(), 1);
    assert!(!daemon.inhibitor.is_active());
}

#[test]
fn an_agent_that_resumes_during_a_stop_holds_the_inhibitor_again() {
    // Setup
    let until = EIGHT + 1_000;
    let config = format!("keep_awake = \"screen\"\n{CLAUDE_ALWAYS}");
    let mut daemon = ClockedLoop::new(&config, until).expect("loop");
    daemon.launcher = FaultyLauncher::new(vec![Ok(Vec::new()), Ok(Vec::new()), Ok(vec![active_terminal()])]);

    // Execute
    daemon.run(EIGHT, EIGHT + 60, |_, _, _| {}).expect("run");

    // Assert
    assert_eq!(daemon.inhibitor.held, Some(KeepAwake::Screen));
    assert_eq!(daemon.polling_lines().iter().filter(|line| *line == "Pass started").count(), 1);
}

#[test]
fn a_resume_during_a_stop_runs_one_pass_and_stops_again() {
    // Setup
    let until = EIGHT + 1_000;
    let mut daemon = ClockedLoop::new(CLAUDE_ALWAYS, until).expect("loop");

    // Execute
    daemon
        .run(EIGHT, until, |swarm, _, sleep| {
            if sleep == 2 {
                swarm.set_polling_state(DaemonPollingState::Polling).expect("resume");
            }
        })
        .expect("run");

    // Assert
    let next = format!("Next pass by <{until}>.");
    let stopped = stopped_until(until);
    assert_eq!(daemon.polling_lines(), ["Pass started", &next, &stopped, RESTARTED, "Pass started", &next, &stopped]);
}

#[test]
fn a_cooldown_that_the_operator_ends_during_a_stop_starts_a_pass_at_once_and_no_other_stop() {
    // Setup
    let until = EIGHT + 1_000;
    let mut daemon = ClockedLoop::new(CLAUDE_ALWAYS, until).expect("loop");
    let ended_at = EIGHT + 60;

    // Execute
    daemon
        .run(EIGHT, ended_at + 300, |swarm, ledger, sleep| {
            if sleep == 2 {
                assert!(end_cooldown(swarm, ledger, &RecordingLog::new(), "claude", ended_at).expect("end"));
                swarm.request_pass().expect("request");
            }
        })
        .expect("run");

    // Assert
    let (before, after) = (format!("Next pass by <{until}>."), format!("Next pass by <{}>.", ended_at + 300));
    let stopped = stopped_until(until);
    assert_eq!(daemon.polling_lines(), ["Pass started", &before, &stopped, RESTARTED, "Pass started", &after]);
    assert_eq!(daemon.swarm.launch_stop(ended_at).expect("stop"), None);
}

#[test]
fn an_operators_pause_during_a_stop_outlasts_the_usage_limit() {
    // Setup
    let until = EIGHT + 1_000;
    let mut daemon = ClockedLoop::new(CLAUDE_ALWAYS, until).expect("loop");

    // Execute
    daemon
        .run(EIGHT, until + 600, |swarm, ledger, sleep| {
            if sleep == 2 {
                swarm.set_polling_state(DaemonPollingState::Paused).expect("pause");
                ledger.set_daemon_polling_state(DaemonPollingState::Paused, EIGHT).expect("record pause");
            }
        })
        .expect("run");

    // Assert
    let next = format!("Next pass by <{until}>.");
    assert_eq!(daemon.polling_lines(), ["Pass started", &next, &stopped_until(until), PAUSED]);
    assert_eq!(daemon.ledger.daemon_polling_state().expect("polling"), DaemonPollingState::Paused);
}

#[test]
fn a_pause_during_the_pass_records_the_stop_for_the_interface_without_logging_one() {
    // Setup
    let until = EIGHT + 1_000;
    let mut daemon = ClockedLoop::new(CLAUDE_ALWAYS, until).expect("loop");
    daemon.ledger.set_daemon_polling_state(DaemonPollingState::Paused, EIGHT).expect("pause");

    // Execute
    daemon.run(EIGHT, EIGHT + 1, |_, _, _| {}).expect("run");

    // Assert
    assert_eq!(daemon.polling_lines(), ["Pass started", &format!("Next pass by <{until}>.")]);
    assert_eq!(daemon.swarm.launch_stop(EIGHT).expect("stop"), Some(until));
}

/// A harness cooldown that has ended before any loop starts.
const NO_COOLDOWN: u64 = 0;

/// Builds a loop whose swarm the operator paused before it starts.
fn paused_loop() -> Result<ClockedLoop> {
    let daemon = ClockedLoop::new(CLAUDE_ALWAYS, NO_COOLDOWN)?;
    daemon.swarm.set_polling_state(DaemonPollingState::Paused)?;
    Ok(daemon)
}

#[test]
fn a_paused_daemon_observes_at_startup_and_then_at_each_interval() {
    // Setup
    let mut daemon = paused_loop().expect("loop");

    // Execute
    daemon.run(EIGHT, EIGHT + 601, |_, _, _| {}).expect("run");

    // Assert
    assert_eq!(daemon.launcher.list_calls.load(Ordering::Relaxed), 3, "at 0, 300, and 600 seconds");
    assert_eq!(daemon.polling_lines(), [PAUSED]);
}

#[test]
fn a_paused_daemon_holds_no_sleep_inhibitor_while_an_agent_works() {
    // Setup
    let mut daemon = paused_loop().expect("loop");
    daemon.launcher = FaultyLauncher::new(vec![Ok(vec![active_terminal()])]);

    // Execute
    daemon.run(EIGHT, EIGHT + 601, |_, _, _| {}).expect("run");

    // Assert
    assert!(!daemon.inhibitor.is_active());
}

#[test]
fn board_news_while_paused_starts_neither_a_pass_nor_an_early_observation() {
    // Setup
    let mut daemon = paused_loop().expect("loop");

    // Execute
    daemon.run(EIGHT, EIGHT + 601, |swarm, _, _| swarm.request_pass().expect("request")).expect("run");

    // Assert
    assert_eq!(daemon.launcher.list_calls.load(Ordering::Relaxed), 3);
    assert_eq!(daemon.polling_lines(), [PAUSED]);
}

/// Runs a pass at [`EIGHT`], pauses at the first step of the wait after it, and returns how many times the terminals
/// were listed by `end`.
fn listings_after_an_early_pause(end: u64) -> Result<usize> {
    let mut daemon = ClockedLoop::new(CLAUDE_ALWAYS, EIGHT + 10_000)?;
    let mut paused = Ok(());
    daemon.run(EIGHT, end, |swarm, _, sleep| {
        if sleep == 1 {
            paused = swarm.set_polling_state(DaemonPollingState::Paused);
        }
    })?;
    paused?;
    Ok(daemon.launcher.list_calls.load(Ordering::Relaxed))
}

#[test]
fn a_pause_after_a_pass_observes_one_interval_after_that_pass() {
    // Setup
    let (before_the_interval, after_it) = (EIGHT + 299, EIGHT + 301);

    // Execute
    let listings = [before_the_interval, after_it].map(|end| listings_after_an_early_pause(end).expect("run"));

    // Assert
    assert_eq!(listings, [1, 2], "the pass alone, then the pass and an observation");
}

#[test]
fn a_resume_after_observations_runs_one_pass_at_once() {
    // Setup
    let mut daemon = paused_loop().expect("loop");
    let resumed_at = EIGHT + 400;

    // Execute
    daemon
        .run(EIGHT, resumed_at + 1, |swarm, _, sleep| {
            if sleep == 200 {
                swarm.set_polling_state(DaemonPollingState::Polling).expect("resume");
            }
        })
        .expect("run");

    // Assert
    let next = format!("Next pass by <{}>.", resumed_at + 300);
    assert_eq!(daemon.polling_lines(), [PAUSED, "Daemon polling resumed.", "Pass started", &next]);
    assert_eq!(daemon.launcher.list_calls.load(Ordering::Relaxed), 3, "two observations and the pass");
}
