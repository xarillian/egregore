use crate::support;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use crate::support::spec_store::MemorySpecStore;
use crate::support::{
    ClassifierSet, MockServer, RecordedRequest, TempRepo, create_executable_script, daemon_log_in, logged_messages,
    recorded, write_standard_classifiers,
};
use egregore_contracts::time::rfc3339_utc;
use egregore_contracts::{Cooldown, SwarmRuntimeState as _};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_ledger::{SqliteLedger, StateReader};
use egregore_factory_rules::config::{LinearStates, ProjectConfig, SpecApproval};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind, issue_subject};
use egregore_factory_rules::daemon::world::FINGERPRINT_LABEL;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    IssueId, IssueTracker, KeepAwake, LedgerStore, Letter, OpenRequest, RepoId, RequestKind, SleepInhibitor,
    StallAnswer, WorktreeManager,
};
use egregore_factory_workflows::cooldown::end_cooldown;
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, PassSummary, ProjectHandle, run_once, run_pass};
use egregore_factory_workflows::spec::SpecDesk;
use egregore_factory_workflows::status::collect_status;
use egregore_harness_adapters::transcript::activity::SessionReader;
use egregore_harness_core::HarnessKind;
use egregore_swarm_core::{InMemorySwarmState, ReportedSession};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use jiff::tz::{self, TimeZone};

const T0: u64 = 1_700_000_000;
const MINUTE: u64 = 60;

/// Fake `hc`: lists the terminals in `terminals.json`, answers `get` for an address from `get-<address>.json` (or as
/// a freshly launched working agent) and `read` from `read-<address>.json` (or with nothing), and records each run,
/// send, and closed terminal. Removing a terminal empties the list.
const FAKE_HC: &str = r#"#!/usr/bin/env sh
set -eu
dir=$(dirname "$0")
cmd=$1
shift
case "$cmd" in
  ls) if [ -f "$dir/terminals.json" ]; then cat "$dir/terminals.json"; else echo '{"terminals":[]}'; fi ;;
  get)
    for arg in "$@"; do id=$arg; done
    if [ -f "$dir/get-$id.json" ]; then cat "$dir/get-$id.json"; else echo '{"address":"t-new","parent":null,"status":{"state":"working","msg":"active"},"labels":{}}'; fi ;;
  read)
    for arg in "$@"; do id=$arg; done
    if [ -f "$dir/read-$id.json" ]; then cat "$dir/read-$id.json"; fi ;;
  run) printf '%s\n' "$@" end-of-run >> "$dir/hc_runs" ;;
  send) printf '%s\n' "$@" end-of-send >> "$dir/hc_sends" ;;
  kill) echo "kill $1" >> "$dir/hc_closed" ;;
  rm) echo "rm $1" >> "$dir/hc_closed"; rm -f "$dir/terminals.json" ;;
esac
"#;

/// A managed repository with issue #21's worktree checked out on `egregore/issue-21`, carrying the issue's fingerprint.
struct Factory {
    _origin: TempRepo,
    work: TempRepo,
    worktree: PathBuf,
    fingerprint: Fingerprint,
}

impl Factory {
    fn new(prefix: &str, manifest: &str) -> std::io::Result<Self> {
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let work = TempRepo::new(prefix)?;
        write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
        work.write(".agents/egregore.toml", manifest)?;
        work.init_git_with_base("main")?;
        work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        work.git(&["push", "--quiet", "-u", "origin", "main"])?;
        create_executable_script(&work.path, "fake_hc.sh", FAKE_HC)?;
        let opened = LocalWorktreeManager
            .open_or_reuse(&work.path, "main", "issue-21", "egregore/issue-21")
            .map_err(std::io::Error::other)?;
        let worktree = std::fs::canonicalize(opened)?;
        let repo = RepoId::parse("acme/app").map_err(std::io::Error::other)?;
        let fingerprint = Fingerprint::mint(&repo, &IssueId::GitHub(21), "Add a flag");
        LocalWorktreeManager.write_fingerprint(&worktree, &fingerprint).map_err(std::io::Error::other)?;
        Ok(Self { _origin: origin, work, worktree, fingerprint })
    }

    fn daemon_config(&self) -> Result<DaemonConfig> {
        DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"claude-opus\"\ndefault_effort = \"high\"\nstall_minutes = 30\n",
            self.work.path.display()
        ))
    }

    fn launcher(&self) -> HerdrAdapter {
        support::fake_hc_launcher_with(
            &self.work.path.join("fake_hc.sh"),
            support::TestHarnessBuilder::under(&self.work.path).in_time_zone(TimeZone::fixed(tz::offset(-6))),
        )
    }

    /// Shows `text` on the screen of terminal `address`.
    fn show_screen(&self, address: &str, text: &str) -> std::io::Result<()> {
        self.work
            .write(&format!("read-{address}.json"), &serde_json::json!({ "complete": true, "text": text }).to_string())
    }

    /// Shows one agent on issue #21 in its worktree, in `state` since an hour before `T0`, with `message` and `argv` in
    /// its foreground.
    fn show_agent(&self, address: &str, stage: &str, state: &str, message: &str, argv: &[&str]) -> std::io::Result<()> {
        self.show_agent_since(T0 - 3_600, address, stage, state, message, argv)
    }

    /// Shows the agent as [`Self::show_agent`] does, in `state` since `status_since` (Unix epoch seconds).
    fn show_agent_since(
        &self,
        status_since: u64,
        address: &str,
        stage: &str,
        state: &str,
        message: &str,
        argv: &[&str],
    ) -> std::io::Result<()> {
        let listed = serde_json::json!({ "terminals": [{
            "address": address,
            "name": address,
            "cwd": self.worktree.display().to_string(),
            "status": state,
            "labels": {
                "egregore.repo": "acme/app",
                "egregore.harness": "claude",
                "egregore.stage": stage,
                "egregore.issue": "#21",
                (FINGERPRINT_LABEL): self.fingerprint.as_str()
            }
        }] });
        let detail = serde_json::json!({
            "address": address,
            "parent": null,
            "created_ms": (T0 - 3_600) * 1_000,
            "status_ms": status_since * 1_000,
            "status": { "state": state, "msg": message },
            "labels": {},
            "foreground": { "argv": argv, "name": argv.first(), "pid": 7 }
        });
        self.work.write("terminals.json", &listed.to_string())?;
        self.work.write(&format!("get-{address}.json"), &detail.to_string())
    }

    /// Shows the implementing agent `t-impl` on `harness` as Herdr reports it from the sandbox: `working` since an hour
    /// before `T0`, with no status message and `bwrap` in its foreground.
    fn show_working_agent_without_status(&self, harness: HarnessKind) -> std::io::Result<()> {
        self.show_agent("t-impl", "implement", "working", "", &["bwrap"])?;
        let mut listed = self.read_json("terminals.json")?;
        listed["terminals"][0]["labels"]["egregore.harness"] = harness.as_str().into();
        self.work.write("terminals.json", &listed.to_string())
    }

    fn read_json(&self, name: &str) -> std::io::Result<serde_json::Value> {
        Ok(serde_json::from_str(&std::fs::read_to_string(self.work.path.join(name))?)?)
    }

    /// Lists a second agent, at `address`, that shows what the one listed at `of` does.
    fn show_copy_of_agent(&self, of: &str, address: &str) -> std::io::Result<()> {
        let mut listed = self.read_json("terminals.json")?;
        let mut copy = listed["terminals"][0].clone();
        copy["address"] = address.into();
        copy["name"] = address.into();
        listed["terminals"] = serde_json::json!([listed["terminals"][0], copy]);
        let mut detail = self.read_json(&format!("get-{of}.json"))?;
        detail["address"] = address.into();
        self.work.write("terminals.json", &listed.to_string())?;
        self.work.write(&format!("get-{address}.json"), &detail.to_string())
    }

    /// Shows the aeon at rest since an hour before `T0`, carrying `labels`, with `screen` on its screen.
    fn show_resting_aeon(&self, labels: &serde_json::Value, screen: &str) -> std::io::Result<()> {
        self.show_resting_aeon_since(T0 - 3_600, labels, screen)
    }

    /// Shows the aeon as [`Self::show_resting_aeon`] does, at rest since `rested_at` (Unix epoch seconds).
    fn show_resting_aeon_since(&self, rested_at: u64, labels: &serde_json::Value, screen: &str) -> std::io::Result<()> {
        let listed = serde_json::json!({ "terminals": [{
            "address": "t-aeon", "name": "aeon", "cwd": self.work.path.display().to_string(), "status": "done",
            "labels": labels
        }] });
        let detail = serde_json::json!({
            "address": "t-aeon", "parent": null, "status_ms": rested_at * 1_000,
            "status": { "state": "done", "msg": "Waiting" }, "labels": {}
        });
        self.work.write("terminals.json", &listed.to_string())?;
        self.work.write("get-t-aeon.json", &detail.to_string())?;
        self.show_screen("t-aeon", screen)
    }

    /// Runs a pass at `at` over no projects, with an aeon on claude's fable that no watch prompt reaches.
    fn aeon_pass(&self, ledger: &SqliteLedger, swarm: &InMemorySwarmState, at: u64) -> Result<PassSummary> {
        let config = DaemonConfig::parse(
            "[aeon]\nwatch_minutes = 600\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\n\
             [[role_slots]]\nrole = \"aeon\"\nharness = \"claude\"\nmodel = \"fable\"\ndaytime_slots = 1\n\
             nighttime_slots = 1\n",
        )?;
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &self.launcher(),
            ledger,
            runtime_state: swarm,
            mirrors: &egregore_factory_workflows::daemon::InMemoryMirrorStore::new(),
            specs: support::spec_store::empty_specs(),
            board: support::spec_store::empty_specs(),
            log: &daemon_log_in(&self.work.path)?,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        run_pass(&config, &[], &deps, 14, at, &PassContext::default())
    }

    /// Where [`with_recording_pass`] keeps its ledger.
    fn ledger_path(&self) -> PathBuf {
        self.work.path.join("ledger.db")
    }

    /// Ends claude's cooldown at `at` as `egregore daemon end-cooldown claude` does, and returns whether one ran.
    fn end_claudes_cooldown(&self, swarm: &InMemorySwarmState, at: u64) -> Result<bool> {
        let ledger = SqliteLedger::open(&self.ledger_path())?;
        end_cooldown(swarm, &ledger, &daemon_log_in(&self.work.path)?, "claude", at)
    }

    fn aeon_pause_lines(&self) -> std::io::Result<Vec<String>> {
        Ok(self
            .daemon_messages()?
            .into_iter()
            .filter(|line| line.starts_with("aeon ") && line.contains("watch: paused"))
            .collect())
    }

    fn sends(&self) -> std::io::Result<Vec<String>> {
        recorded(&self.work.path.join("hc_sends"), "end-of-send\n")
    }

    fn closed(&self) -> std::io::Result<Vec<String>> {
        recorded(&self.work.path.join("hc_closed"), "\n")
    }

    fn runs(&self) -> std::io::Result<Vec<String>> {
        recorded(&self.work.path.join("hc_runs"), "end-of-run\n")
    }

    fn daemon_messages(&self) -> std::io::Result<Vec<String>> {
        logged_messages(&self.work.path)
    }
}

/// Issue #21 as the GitHub mock holds it.
struct Issue {
    /// The issue's GitHub status, which a status move replaces.
    status: String,
    body: String,
    /// Bodies of the comments posted on the issue, listed back as the maintainer's.
    comments: Vec<String>,
}

impl Issue {
    fn claimed(body: &str) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self { status: "In progress".to_owned(), body: body.to_owned(), comments: Vec::new() }))
    }
}

/// GitHub serving `issue`, no pull requests, and a green default branch. It records description writes, comments, and
/// status moves.
fn github(issue: &Arc<Mutex<Issue>>) -> std::io::Result<MockServer> {
    let issue = Arc::clone(issue);
    MockServer::github(move |req| {
        let mut issue = issue.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(reply) = support::github_status_reply(req) {
            if let Some((_, status)) = support::github_status_moves(std::slice::from_ref(req)).pop() {
                issue.status = status;
            }
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => (
                200,
                serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
            ),
            ("GET", p) if p.starts_with("/repos/acme/app/issues/comments?") => {
                let listed: Vec<_> = issue.comments.iter().zip(1_u64..).map(|(body, id)| serde_json::json!({
                    "id": id,
                    "issue_url": "https://api.github.example/repos/acme/app/issues/21",
                    "html_url": format!("https://github.example/acme/app/issues/21#issuecomment-{id}"),
                    "user": { "login": "maintainer" },
                    "body": body,
                    "created_at": "2023-11-14T23:16:20Z"
                })).collect();
                (200, serde_json::Value::Array(listed).to_string())
            }
            ("GET", "/repos/acme/app/collaborators/maintainer/permission") => {
                (200, serde_json::json!({ "permission": "admin" }).to_string())
            }
            ("GET", p) if p.contains("/pulls?") || p.contains("/pulls/comments?") || p.contains("/issues?state=closed") => {
                (200, "[]".to_owned())
            }
            ("POST", "/repos/acme/app/issues/21/comments") => {
                let Some(body) = written_field(req, "/body") else {
                    return (422, "{}".to_owned());
                };
                issue.comments.push(body);
                (201, "{}".to_owned())
            }
            ("POST", "/repos/acme/app/issues/21/labels") => (201, "{}".to_owned()),
            ("GET", "/repos/acme/app/issues/21") => (200, serde_json::json!({ "body": issue.body }).to_string()),
            ("PATCH", "/repos/acme/app/issues/21") => {
                let Some(body) = written_field(req, "/body") else {
                    return (422, "{}".to_owned());
                };
                issue.body = body;
                (200, "{}".to_owned())
            }
            ("POST", "/graphql") if req.body.contains("pullRequests(") => (
                200,
                serde_json::json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } } }).to_string(),
            ),
            ("POST", "/graphql") if req.body.contains("issue(number:") => (
                200,
                serde_json::json!({ "data": { "repository": { "issue": {
                    "number": 21,
                    "title": "Add a flag",
                    "body": issue.body,
                    "status": { "name": issue.status },
                    "labels": { "nodes": [] },
                    "blockedBy": { "nodes": [] },
                    "comments": { "nodes": [] }
                } } } })
                .to_string(),
            ),
            ("POST", "/graphql") => {
                let node = serde_json::json!({
                    "number": 21,
                    "title": "Add a flag",
                    "createdAt": "2026-12-02T00:00:00Z",
                    "issueType": { "name": "Feature" },
                    "status": { "name": issue.status },
                    "labels": { "nodes": [{ "name": "p1" }] },
                    "blockedBy": { "nodes": [] }
                });
                // The search excludes Backlog, as `-status:Backlog` does on GitHub.
                let nodes: Vec<_> = (issue.status != "Backlog").then_some(node).into_iter().collect();
                (200, serde_json::json!({ "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": nodes } } }).to_string())
            }
            _ => (404, "{}".to_owned()),
        }
    })
}

fn written_field(req: &RecordedRequest, pointer: &str) -> Option<String> {
    let body: serde_json::Value = serde_json::from_str(&req.body).ok()?;
    body.pointer(pointer)?.as_str().map(str::to_owned)
}

#[derive(Default)]
struct RecordingInhibitor {
    active: bool,
}

impl SleepInhibitor for RecordingInhibitor {
    fn acquire(&mut self, _keep_awake: KeepAwake, _reason: &str) -> Result<()> {
        self.active = true;
        Ok(())
    }

    fn release(&mut self) -> Result<()> {
        self.active = false;
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.active
    }
}

#[test]
fn a_spec_agent_nudged_to_submit_its_spec_hands_over_instead_of_being_stopped() {
    let factory = Factory::new("stall-spec", "default_branch = \"main\"\n\n[spec]\nenabled = true\n").expect("factory");
    let issue = Issue::claimed("# Description\n\nAdd a flag.");
    let server = github(&issue).expect("github mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let projects = [ProjectHandle {
        repo: repo.clone(),
        path: factory.work.path.clone(),
        config: ProjectConfig::load_from_repo(&factory.work.path).expect("manifest"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let (config, launcher) = (factory.daemon_config().expect("daemon config"), factory.launcher());
    let log = daemon_log_in(&factory.work.path).expect("daemon log");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let claim = EffectKey {
        kind: EffectKind::Claim,
        subject: issue_subject(&repo, &IssueId::GitHub(21)),
        event: "episode 0".to_owned(),
    };
    ledger.record_effect(&claim, T0 - 3_600).expect("claim");
    ledger.record_fingerprint(&repo, &IssueId::GitHub(21), &factory.fingerprint).expect("fingerprint");
    let specs = support::spec_store::MemorySpecStore::new();
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let pass = |at: u64| {
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger: &ledger,
            runtime_state: &test_swarm,
            mirrors: &test_mirrors,
            specs: &specs,
            board: &specs,
            log: &log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        run_pass(&config, &projects, &deps, 14, at, &PassContext::default()).expect("pass")
    };
    let spec_argv = ["claude", "--permission-mode", "auto", "# Spec #21 (acme/app)\n\nRead the issue."];
    factory.show_agent("t-spec", "spec", "idle", "Reading the issue", &spec_argv).expect("agent");

    // The spec agent goes idle without submitting a spec, and stays idle past its window.
    pass(T0);
    let nudged = pass(T0 + 31 * MINUTE);

    assert_eq!(nudged.nudged, ["t-spec"]);
    let sends = factory.sends().expect("sends");
    let [nudge] = sends.as_slice() else { panic!("one nudge: {sends:?}") };
    assert!(nudge.starts_with("t-spec\nEgregore stall watch: you are the spec agent for acme/app#21"), "{nudge}");
    assert!(nudge.contains("`egregore spec submit 21 --file <path>`"), "{nudge}");
    let messages = factory.daemon_messages().expect("daemon log");
    let nudge_line = "#21/t-spec watch: nudged (idle 31m with no spec submitted for claim episode 0) [app]";
    assert!(messages.iter().any(|m| m == nudge_line), "{messages:?}");

    // The nudge works: the agent submits its spec and rests again.
    let cli_logs = TempRepo::new("stall-spec-cli").expect("cli log dir");
    let cli_log = daemon_log_in(&cli_logs.path).expect("cli log");
    let desk =
        SpecDesk { tracker: &adapter, ledger: &ledger, specs: &specs, log: &cli_log, approval: SpecApproval::Aeon };
    desk.submit(&repo, &IssueId::GitHub(21), "1. Add `--flag`.", "abc123", 1_700_000_000).expect("submit");
    desk.review_approve(&repo, &IssueId::GitHub(21), "aeon", 1_700_000_000).expect("approve");
    factory.show_agent("t-spec", "spec", "idle", "Submitted the spec", &spec_argv).expect("agent");

    let handed = pass(T0 + 62 * MINUTE);

    assert!(handed.stopped.is_empty(), "{handed:?}");
    assert_eq!(
        factory.closed().expect("closed"),
        ["kill t-spec", "rm t-spec"],
        "only the spec handover closes the agent"
    );
    assert_eq!(handed.launched.len(), 1);
    assert!(
        factory.runs().expect("runs").iter().any(|run| run.contains("egregore.stage=implement\n")),
        "{:?}",
        factory.runs().expect("runs")
    );
    let carried = format!("{FINGERPRINT_LABEL}={}\n", factory.fingerprint);
    assert!(
        factory.runs().expect("runs").iter().any(|run| run.contains(&carried)),
        "the implementing agent takes over the spec agent's fingerprint: {:?}",
        factory.runs().expect("runs")
    );
    assert_eq!(support::github_status_moves(&server.requests()), [], "the claim stays");
    assert_eq!(factory.sends().expect("sends").len(), 1, "one nudge only");
}

/// Runs `test` over a pass of the daemon on `factory`, with `issue` served by GitHub. `test` also gets the swarm state
/// the pass writes, and a reader of its ledger.
fn with_recording_pass(
    factory: &Factory,
    issue: &Arc<Mutex<Issue>>,
    test: impl FnOnce(
        &dyn Fn(u64) -> Result<PassSummary>,
        &InMemorySwarmState,
        &StateReader,
    ) -> std::result::Result<(), Box<dyn std::error::Error>>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let server = github(issue)?;
    let repo = RepoId::parse("acme/app")?;
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let projects = [ProjectHandle {
        repo: repo.clone(),
        path: factory.work.path.clone(),
        config: ProjectConfig::load_from_repo(&factory.work.path)?,
        tracker: &adapter,
        forge: &adapter,
    }];
    let (config, launcher) = (factory.daemon_config()?, factory.launcher());
    let log = daemon_log_in(&factory.work.path)?;
    let ledger_path = factory.ledger_path();
    let ledger = SqliteLedger::open(&ledger_path)?;
    ledger.record_fingerprint(&repo, &IssueId::GitHub(21), &factory.fingerprint)?;
    let swarm = egregore_swarm_core::InMemorySwarmState::new();
    let mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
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
    let pass = |at: u64| run_pass(&config, &projects, &deps, 14, at, &PassContext::default());
    test(&pass, &swarm, &StateReader::open(&ledger_path)?)
}

/// Returns the rows of `sql`, each with its cells joined by spaces.
fn rows(state: &StateReader, sql: &str) -> Result<Vec<String>> {
    Ok(state.query(sql)?.rows.iter().map(|row| row.join(" ")).collect())
}

#[test]
fn a_run_whose_terminal_finished_between_passes_ends_when_herdr_says_it_finished() {
    let factory = Factory::new("stall-finished", "default_branch = \"main\"\n").expect("factory");
    with_recording_pass(&factory, &Issue::claimed(""), |pass, _, state| {
        factory.show_agent("t-impl", "implement", "working", "Running tests", &["claude"]).expect("agent");
        pass(T0).expect("pass");
        std::fs::remove_file(factory.work.path.join("terminals.json")).expect("unlist");
        let finished = serde_json::json!({ "address": "t-impl", "finished_ms": (T0 + 30) * 1_000 });
        factory.work.write("get-t-impl.json", &finished.to_string()).expect("finished terminal");

        pass(T0 + 5 * MINUTE).expect("pass");

        let ended = rows(state, "SELECT stage, outcome, ended_at FROM runs WHERE terminal = 't-impl'").expect("run");
        assert_eq!(ended, [format!("implement gone {}", rfc3339_utc(T0 + 30).expect("time"))]);
        Ok(())
    })
    .expect("factory pass");
}

#[test]
fn an_agent_paused_at_its_usage_limit_stores_the_harness_and_the_reset_time_once() {
    let factory = Factory::new("stall-limit-row", "default_branch = \"main\"\n").expect("factory");
    with_recording_pass(&factory, &Issue::claimed(""), |pass, _, state| {
        factory.show_agent("t-impl", "implement", "done", "Waiting", &["claude"]).expect("agent");
        factory.show_copy_of_agent("t-impl", "t-second").expect("second agent");
        for terminal in ["t-impl", "t-second"] {
            factory.show_screen(terminal, PAUSED_SCREEN).expect("screen");
        }

        pass(T0).expect("pass");

        let limits = rows(state, "SELECT harness, resets_at FROM usage_limits").expect("limits");
        assert_eq!(limits, [format!("claude {}", rfc3339_utc(RESET).expect("time"))]);
        assert_eq!(rows(state, "SELECT COUNT(*) FROM changes WHERE new = 'paused'").expect("changes"), ["2"]);
        Ok(())
    })
    .expect("factory pass");
}

#[test]
fn an_agent_that_does_not_start_in_time_neither_cools_its_harness_down_nor_stores_a_usage_limit() {
    let factory = Factory::new("stall-slow-start", "default_branch = \"main\"\n").expect("factory");
    let never_working = FAKE_HC.replace(r#""state":"working""#, r#""state":"idle""#);
    create_executable_script(&factory.work.path, "fake_hc.sh", &never_working).expect("stub hc");
    let ready = Issue::claimed("");
    ready.lock().unwrap_or_else(PoisonError::into_inner).status = "Todo".to_owned();
    with_recording_pass(&factory, &ready, |pass, _, state| {
        let summary = pass(T0).expect("pass");

        let none = Vec::<String>::new();
        assert_eq!(summary.rate_limited_harnesses, none);
        assert_eq!(rows(state, "SELECT harness FROM usage_limits").expect("limits"), none);
        let cooled = rows(state, "SELECT subject, field FROM changes WHERE field = 'rate limit'").expect("changes");
        assert_eq!(cooled, none);
        Ok(())
    })
    .expect("factory pass");
}

#[test]
fn an_agent_stuck_on_one_status_past_its_nudge_is_stopped_replaced_and_released_only_when_the_operator_says_so() {
    let factory = Factory::new("stall-stop", "default_branch = \"main\"\n").expect("factory");
    let head = factory.work.git(&["rev-parse", "egregore/issue-21"]).expect("head");
    let issue = Issue::claimed("");
    let server = github(&issue).expect("github mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let projects = [ProjectHandle {
        repo,
        path: factory.work.path.clone(),
        config: ProjectConfig::load_from_repo(&factory.work.path).expect("manifest"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let (config, launcher) = (factory.daemon_config().expect("daemon config"), factory.launcher());
    let log = daemon_log_in(&factory.work.path).expect("daemon log");
    let ledger_path = factory.ledger_path();
    let board = MemorySpecStore::new();
    let mut inhibitor = RecordingInhibitor::default();
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let mut pass = |ledger: &SqliteLedger, at: u64| -> PassSummary {
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger,
            runtime_state: &test_swarm,
            mirrors: &test_mirrors,
            specs: support::spec_store::empty_specs(),
            board: &board,
            log: &log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        let summary =
            run_once(&config, &projects, &deps, &mut inhibitor, || at, &PassContext::default()).expect("pass");
        assert_eq!(inhibitor.is_active(), summary.active_runs > 0, "the sleep block follows the active agents");
        summary
    };
    factory
        .show_agent("t-impl", "implement", "working", "Running tests", &["cargo", "test", "--workspace"])
        .expect("agent");
    let ledger = SqliteLedger::open(&ledger_path).expect("ledger");

    let agent_line = |ledger: &SqliteLedger, at: u64| -> String {
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger,
            runtime_state: &test_swarm,
            mirrors: &test_mirrors,
            specs: support::spec_store::empty_specs(),
            board: &board,
            log: &log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        let status = collect_status(&config, &projects, &deps, 14, at).expect("status");
        status.lines().into_iter().find(|line| line.contains("in t-impl")).expect("agent line")
    };

    // A working agent keeps one status and one foreground command, with no pull request, past its window.
    assert_eq!(pass(&ledger, T0).active_runs, 1);
    let stalled_line = agent_line(&ledger, T0 + 31 * MINUTE);
    let nudged = pass(&ledger, T0 + 31 * MINUTE);

    assert_eq!((nudged.nudged.as_slice(), nudged.active_runs), (&["t-impl".to_owned()][..], 1));
    let sends = factory.sends().expect("sends");
    let [nudge] = sends.as_slice() else { panic!("one nudge: {sends:?}") };
    assert!(nudge.contains("working 31m on the same status \"Running tests\" in cargo test --workspace"), "{nudge}");

    // A restarted daemon reads the nudge back from the ledger, so it neither nudges again nor stops early.
    drop(ledger);
    let ledger = SqliteLedger::open(&ledger_path).expect("reopened ledger");
    let waiting = pass(&ledger, T0 + 45 * MINUTE);

    assert!(waiting.nudged.is_empty() && waiting.stopped.is_empty(), "{waiting:?}");
    assert_eq!(factory.sends().expect("sends").len(), 1);
    assert!(
        stalled_line.ends_with(
            ": Running tests; stalled: working 31m on the same status \"Running tests\" in cargo test --workspace; \
             holds a claude slot"
        ),
        "{stalled_line}"
    );
    let nudged_line = agent_line(&ledger, T0 + 45 * MINUTE);
    assert!(
        nudged_line.ends_with(
            ": Running tests; nudged 14m ago: working 45m on the same status \"Running tests\" in cargo test \
             --workspace; holds a claude slot"
        ),
        "{nudged_line}"
    );

    // Still stuck a window after the nudge: the daemon stops the agent, and the issue keeps its status.
    let stopped = pass(&ledger, T0 + 62 * MINUTE);

    assert_eq!((stopped.stopped.as_slice(), stopped.active_runs), (&["t-impl".to_owned()][..], 0));
    assert_eq!(factory.closed().expect("closed"), ["kill t-impl", "rm t-impl"]);
    assert!(support::github_status_moves(&server.requests()).is_empty());
    let messages = factory.daemon_messages().expect("daemon log");
    let stop_line = "#21/t-impl watch: stopped (working 1h2m on the same status ";
    assert!(messages.iter().any(|m| m.starts_with(stop_line)), "{messages:?}");

    // The agent reported no session, so a new agent takes the work over in the same worktree.
    let replaced = pass(&ledger, T0 + 63 * MINUTE);

    assert_eq!(replaced.launched.len(), 1, "{replaced:?}");
    let runs = factory.runs().expect("runs");
    let [run] = runs.as_slice() else { panic!("one run: {runs:?}") };
    assert!(run.contains("## Earlier agent") && !run.contains("--resume"), "{run}");
    assert!(run.contains(&factory.worktree.display().to_string()), "{run}");

    // The new agent stalls too, which makes two in a row, and the operator sends the issue back.
    factory
        .show_agent_since(
            T0 + 63 * MINUTE,
            "t-new",
            "implement",
            "working",
            "Running tests",
            &["cargo", "test", "--workspace"],
        )
        .expect("agent");
    for minutes in [64, 95, 126, 127] {
        pass(&ledger, T0 + minutes * MINUTE);
    }
    assert_eq!(board.stall_questions().expect("questions").len(), 1);
    assert!(support::github_status_moves(&server.requests()).is_empty());
    let answer = StallAnswer::HandBack { note: String::new(), at: T0 + 128 * MINUTE };
    board.answer_stall_questions(&answer).expect("answer");
    pass(&ledger, T0 + 129 * MINUTE);

    assert_eq!(support::github_status_moves(&server.requests()), [(21, "Backlog".to_owned())]);
    let comments = issue.lock().unwrap_or_else(PoisonError::into_inner).comments.clone();
    let [comment] = comments.as_slice() else { panic!("one comment: {comments:?}") };
    assert!(comment.ends_with("\n\n<!-- egregore:agent issue-21 -->"), "comment handover skips it: {comment}");
    for part in [
        "Egregore stopped the implementing agent on this issue",
        "- **Stage:** implement\n",
        "- **Stall:** working 1h2m on the same status \"Running tests\" in cargo test --workspace\n",
        "- **Foreground command:** `cargo test --workspace`\n",
        "- **Nudge:** sent 31m before the stop\n",
        &format!("- **Last commit:** {head} on egregore/issue-21\n"),
        "- **Pull request:** none\n",
    ] {
        assert!(comment.contains(part), "{part} in {comment}");
    }

    // The released issue sits in Backlog, and comment handover reads the report as the stopped agent's own, so nothing
    // picks the issue up until the maintainer moves it back to Todo.
    let after = pass(&ledger, T0 + 140 * MINUTE);

    assert!(after.launched.is_empty(), "{after:?}");
    assert_eq!(factory.runs().expect("runs").len(), 1);
}

#[test]
fn a_stalled_agent_continues_its_session_unless_its_harness_left_the_pool() {
    with_long_turn("stall-resume", |turn, pass| {
        // Setup
        let harness = turn.session.harness;
        pass(T0).expect("pass");
        pass(T0 + 30 * MINUTE).expect("pass");
        turn.receive_nudge(T0 + 30 * MINUTE).expect("transcript");

        // Execute
        let stopped = pass(T0 + 60 * MINUTE).expect("pass");
        pass(T0 + 61 * MINUTE).expect("pass");

        // Assert
        assert_eq!(stopped.stopped, ["t-impl"], "{harness:?}");
        let runs = turn.factory.runs().expect("runs");
        let [run] = runs.as_slice() else { panic!("{harness:?}: one run: {runs:?}") };
        // Only claude is in the pool of the machine config.
        let is_in_pool = harness == HarnessKind::Claude;
        assert_eq!(
            run.contains("--resume\ns1\nEgregore stall watch: the daemon closed"),
            is_in_pool,
            "{harness:?}: {run}"
        );
        assert_eq!(run.contains("## Earlier agent"), !is_in_pool, "{harness:?}: {run}");
        assert!(run.contains("egregore.stage=implement"), "{harness:?}: {run}");
    })
    .expect("factory pass");
}

#[test]
fn an_agent_waiting_for_an_answer_is_left_alone_until_the_answer_wakes_it() {
    // Setup
    let factory = Factory::new("blocked", "default_branch = \"main\"\n").expect("factory");
    let issue = Issue::claimed("");
    let server = github(&issue).expect("github mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let projects = [ProjectHandle {
        repo,
        path: factory.work.path.clone(),
        config: ProjectConfig::load_from_repo(&factory.work.path).expect("manifest"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let (config, launcher) = (factory.daemon_config().expect("daemon config"), factory.launcher());
    let log = daemon_log_in(&factory.work.path).expect("daemon log");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let store = MemorySpecStore::new();
    let swarm = egregore_swarm_core::InMemorySwarmState::new();
    let mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &swarm,
        mirrors: &mirrors,
        specs: &store,
        board: &store,
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let pass = |at: u64| run_pass(&config, &projects, &deps, 14, at, &PassContext::default()).expect("pass");
    factory.show_agent("t-impl", "implement", "idle", "", &["claude"]).expect("agent");
    let approval = OpenRequest {
        id: "thr-7".to_owned(),
        agent: "t-impl".to_owned(),
        asked_at: T0,
        kind: RequestKind::Approval { title: "Bump the lockfile".to_owned() },
    };
    store.set_open_requests(vec![approval]).expect("request");

    // Execute
    let asked = pass(T0);
    let hours_later = [31, 62, 93, 300].map(|minutes| pass(T0 + minutes * MINUTE));
    store.set_open_requests(Vec::new()).expect("answered");
    let verdict = Letter {
        id: "event 9".to_owned(),
        subject: "thr-7".to_owned(),
        about: "a decline verdict from operator".to_owned(),
        text: "operator answered thread thr-7 with decline.".to_owned(),
        addressees: BTreeSet::new(),
    };
    store.send_letter("t-impl", verdict).expect("verdict");
    pass(T0 + 301 * MINUTE);
    pass(T0 + 302 * MINUTE);

    // Assert
    assert_eq!(asked.active_runs, 0, "a waiting agent holds no slot");
    for later in hours_later {
        assert!(later.nudged.is_empty() && later.stopped.is_empty(), "{later:?}");
    }
    let sends = factory.sends().expect("sends");
    let [woken] = sends.as_slice() else { panic!("one message: {sends:?}") };
    assert!(woken.contains("operator answered thread thr-7 with decline."), "{woken}");
    let messages = factory.daemon_messages().expect("daemon log");
    for line in
        ["#21/t-impl implement: blocked [app]", "thr-7 told: #21/t-impl (a decline verdict from operator) [app]"]
    {
        assert!(messages.iter().any(|message| message == line), "{line} in {messages:?}");
    }
}

/// The screen of implementing agent t14j on #171, waiting out Claude's usage limit.
const PAUSED_SCREEN: &str = "\
∷ Usage limit reached · set to continue automatically at 7pm

✻ Crunched for 35s · done 5:21 PM
───────────── (#21) Add a flag ─
❯
─────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← 1 agent
  ▰▱▱▱▱▱▱▱▱▱ 8%  $1.04  ◈ 91%  ◆ 99% 72%    ~/dev/app/.agents/worktrees/issue-21 · egregore/issue-21 · opus-5-5
";

/// When the limit on [`PAUSED_SCREEN`] resets for an agent that rested an hour before `T0`: 19:00 at -06:00, where
/// `T0` is 16:13.
const RESET: u64 = T0 + 10_000;

#[test]
fn an_agent_paused_at_its_usage_limit_is_left_to_resume_and_its_harness_cools_down_until_the_reset() {
    let factory = Factory::new("stall-usage-limit", "default_branch = \"main\"\n").expect("factory");
    let issue = Issue::claimed("");
    let server = github(&issue).expect("github mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let projects = [ProjectHandle {
        repo,
        path: factory.work.path.clone(),
        config: ProjectConfig::load_from_repo(&factory.work.path).expect("manifest"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let (config, launcher) = (factory.daemon_config().expect("daemon config"), factory.launcher());
    let log = daemon_log_in(&factory.work.path).expect("daemon log");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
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
    let pass = |at: u64| run_pass(&config, &projects, &deps, 14, at, &PassContext::default()).expect("pass");
    let pause_lines = || -> usize {
        factory.daemon_messages().expect("daemon log").iter().filter(|m| m.starts_with(PAUSE_LINE_PREFIX)).count()
    };
    factory
        .show_agent("t-impl", "implement", "done", "Waiting", &["claude", "--permission-mode", "auto"])
        .expect("agent");
    factory.show_screen("t-impl", PAUSED_SCREEN).expect("screen");

    // The daemon first sees the agent paused: one log line, and its harness cools down until the reset.
    let first = pass(T0);

    assert_eq!(pause_lines(), 1, "{:?}", factory.daemon_messages());
    assert_eq!(first.rate_limited_harnesses, ["claude"]);
    assert!(
        egregore_contracts::SwarmRuntimeState::is_harness_in_cooldown(&test_swarm, "claude", RESET - 1)
            .expect("cooldown")
    );
    assert!(
        !egregore_contracts::SwarmRuntimeState::is_harness_in_cooldown(&test_swarm, "claude", RESET).expect("cooldown")
    );

    // Past its stall window with no pull request, the agent still waits out the limit, and the line is not repeated.
    let waiting = pass(T0 + 31 * MINUTE);

    assert_eq!((pause_lines(), waiting.rate_limited_harnesses.as_slice()), (1, &["claude".to_owned()][..]));
    assert!(waiting.nudged.is_empty() && waiting.held_messages.is_empty() && waiting.stopped.is_empty(), "{waiting:?}");
    assert!(factory.sends().expect("sends").is_empty());
    assert!(factory.closed().expect("closed").is_empty());
    let status = collect_status(&config, &projects, &deps, 14, T0 + 31 * MINUTE).expect("status");
    let line = status.lines().into_iter().find(|line| line.contains("in t-impl")).expect("agent line");
    assert!(line.contains("paused at usage limit"), "{line}");

    // Once the reset time passes and the agent still rests without a pull request, it is judged as stalled again.
    let after_reset = pass(RESET + MINUTE);

    assert_eq!(after_reset.nudged, ["t-impl"]);
    assert!(after_reset.rate_limited_harnesses.is_empty(), "{after_reset:?}");
    let sends = factory.sends().expect("sends");
    let [nudge] = sends.as_slice() else { panic!("one nudge: {sends:?}") };
    assert!(nudge.contains("with no open pull request"), "{nudge}");
}

fn cooldown(until: u64) -> Cooldown {
    Cooldown { harness: "claude".to_owned(), model: None, until }
}

#[test]
fn an_aeon_at_its_usage_limit_cools_its_harness_down_once_logged_and_is_left_alone() {
    // Setup
    let factory = Factory::new("aeon-usage-limit", "default_branch = \"main\"\n").expect("factory");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let swarm = InMemorySwarmState::new();
    let reset = T0 + 10_000;
    let labels = serde_json::json!({ "egregore.role": "aeon", "egregore.aeon-harness": "claude" });
    factory.show_resting_aeon(&labels, PAUSED_SCREEN).expect("aeon");

    // Execute
    let first = factory.aeon_pass(&ledger, &swarm, T0).expect("first pass");
    let second = factory.aeon_pass(&ledger, &swarm, T0 + 62 * MINUTE).expect("second pass");

    // Assert
    let lines = factory.aeon_pause_lines().expect("log");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("(claude usage limit, until "), "{lines:?}");
    assert_eq!(swarm.cooldowns(T0).expect("cooldowns"), [cooldown(reset)]);
    assert_eq!(swarm.aeon_limit("t-aeon", T0).expect("aeon limit"), Some(reset));
    for summary in [&first, &second] {
        assert_eq!(summary.rate_limited_harnesses, ["claude"]);
        assert_eq!(summary.active_runs, 0, "the aeon holds no slot");
        assert!(summary.nudged.is_empty() && summary.stopped.is_empty(), "{summary:?}");
    }
    assert!(factory.sends().expect("sends").is_empty());
    assert!(factory.closed().expect("closed").is_empty());
}

#[test]
fn a_restarted_daemon_cools_an_unlabelled_aeons_harness_again_without_shortening_a_longer_cooldown() {
    // Setup
    let factory = Factory::new("aeon-limit-restart", "default_branch = \"main\"\n").expect("factory");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let (before, restarted, cooling_longer) =
        (InMemorySwarmState::new(), InMemorySwarmState::new(), InMemorySwarmState::new());
    let reset = T0 + 10_000;
    cooling_longer.set_harness_cooldown("claude", reset + 1).expect("longer cooldown");
    let labels = serde_json::json!({ "egregore.role": "aeon", "egregore.model": "fable" });
    factory.show_resting_aeon(&labels, PAUSED_SCREEN).expect("aeon");

    // Execute
    for swarm in [&before, &restarted, &cooling_longer] {
        factory.aeon_pass(&ledger, swarm, T0).expect("pass");
    }

    // Assert
    let ends = [&before, &restarted, &cooling_longer].map(|swarm| swarm.cooldowns(T0).expect("cooldowns"));
    assert_eq!(ends, [[cooldown(reset)], [cooldown(reset)], [cooldown(reset + 1)]]);
    assert_eq!(restarted.aeon_limit("t-aeon", T0).expect("aeon limit"), Some(reset));
    assert_eq!(factory.aeon_pause_lines().expect("log").len(), 1);
}

#[test]
fn an_aeon_limit_without_a_reset_time_cools_down_for_the_default_time_from_when_it_was_first_seen() {
    // Setup
    let factory = Factory::new("aeon-limit-no-reset", "default_branch = \"main\"\n").expect("factory");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let swarm = InMemorySwarmState::new();
    let labels = serde_json::json!({ "egregore.role": "aeon", "egregore.aeon-harness": "claude" });
    factory.show_resting_aeon(&labels, "Usage limit reached\n").expect("aeon");

    // Execute
    factory.aeon_pass(&ledger, &swarm, T0).expect("first pass");
    factory.aeon_pass(&ledger, &swarm, T0 + 10 * MINUTE).expect("second pass");

    // Assert
    assert_eq!(swarm.cooldowns(T0).expect("cooldowns"), [cooldown(T0 + 30 * MINUTE)]);
    assert_eq!(factory.aeon_pause_lines().expect("log").len(), 1);
}

#[test]
fn an_aeon_on_an_unknown_harness_shows_its_limit_and_cools_nothing_down() {
    // Setup
    let factory = Factory::new("aeon-limit-unknown", "default_branch = \"main\"\n").expect("factory");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let swarm = InMemorySwarmState::new();
    factory.show_resting_aeon(&serde_json::json!({ "egregore.role": "aeon" }), PAUSED_SCREEN).expect("aeon");

    // Execute
    let summary = factory.aeon_pass(&ledger, &swarm, T0).expect("pass");

    // Assert
    assert!(swarm.cooldowns(T0).expect("cooldowns").is_empty());
    assert_eq!(swarm.aeon_limit("t-aeon", T0).expect("aeon limit"), Some(T0 + 10_000));
    assert!(summary.rate_limited_harnesses.is_empty(), "{summary:?}");
    let lines = factory.aeon_pause_lines().expect("log");
    assert!(lines[0].ends_with("on an unknown harness, so none cools down)"), "{lines:?}");
}

const PAUSE_LINE_PREFIX: &str = "#21/t-impl watch: paused (claude usage limit, until ";

/// A notice the parser reads as a usage limit without a reset time.
const TIMELESS_NOTICE: &str = "⎿ You've hit your limit";

/// A factory whose daemon recorded the pause on [`PAUSED_SCREEN`] in a pass at `T0`.
struct PausedFactory<'a> {
    factory: &'a Factory,
    swarm: &'a egregore_swarm_core::InMemorySwarmState,
    pass: &'a dyn Fn(u64) -> Result<PassSummary>,
}

impl PausedFactory<'_> {
    fn show_agent(&self, state: &str, since: u64) -> std::io::Result<()> {
        let argv = ["claude", "--permission-mode", "auto"];
        self.factory.show_agent_since(since, "t-impl", "implement", state, "Waiting", &argv)
    }

    fn show_screen(&self, text: &str) -> std::io::Result<()> {
        self.factory.show_screen("t-impl", text)
    }

    fn cools_down_at(&self, at: u64) -> Result<bool> {
        egregore_contracts::SwarmRuntimeState::is_harness_in_cooldown(self.swarm, "claude", at)
    }

    /// Counts the daemon's lines on the agent's pauses, of which the pass at `T0` wrote the first.
    fn pause_lines(&self) -> std::io::Result<usize> {
        let messages = self.factory.daemon_messages()?;
        Ok(messages.iter().filter(|m| m.starts_with(PAUSE_LINE_PREFIX)).count())
    }
}

fn with_paused_factory(
    prefix: &str,
    test: impl FnOnce(&PausedFactory<'_>),
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let factory = Factory::new(prefix, "default_branch = \"main\"\n")?;
    with_recording_pass(&factory, &Issue::claimed(""), |pass, swarm, _| {
        let paused = PausedFactory { factory: &factory, swarm, pass };
        paused.show_agent("done", T0 - 3_600)?;
        paused.show_screen(PAUSED_SCREEN)?;
        assert_eq!(pass(T0)?.rate_limited_harnesses, ["claude"]);
        test(&paused);
        Ok(())
    })
}

#[test]
fn a_harness_whose_limit_has_reset_does_not_cool_down_again_from_what_its_agent_still_shows() {
    for (prefix, shown) in
        [("stall-has-reset", "∷ Usage limit has reset · enter to continue"), ("stall-timeless-notice", TIMELESS_NOTICE)]
    {
        with_paused_factory(prefix, |paused| {
            paused.show_screen(shown).expect("screen");

            let after_reset = (paused.pass)(RESET + MINUTE).expect("pass");

            assert_eq!(after_reset.nudged, ["t-impl"], "{shown}");
            assert!(after_reset.rate_limited_harnesses.is_empty(), "{shown}: {after_reset:?}");
            assert!(!paused.cools_down_at(RESET + MINUTE).expect("cooldown"), "{shown}");
            assert_eq!(paused.pause_lines().expect("daemon log"), 1, "{shown}");
        })
        .expect("paused factory");
    }
}

#[test]
fn an_agent_that_works_after_the_reset_and_reaches_a_limit_without_a_time_cools_its_harness_down() {
    with_paused_factory("stall-limited-again", |paused| {
        paused.show_screen(TIMELESS_NOTICE).expect("screen");
        (paused.pass)(RESET + MINUTE).expect("pass");
        paused.show_agent("working", RESET + 2 * MINUTE).expect("agent");
        (paused.pass)(RESET + 3 * MINUTE).expect("pass");
        paused.show_agent("done", RESET + 4 * MINUTE).expect("agent");
        let limited_again_at = RESET + 5 * MINUTE;

        let limited_again = (paused.pass)(limited_again_at).expect("pass");

        let cooldown_end = limited_again_at + 30 * MINUTE;
        assert_eq!(limited_again.rate_limited_harnesses, ["claude"]);
        assert!(paused.cools_down_at(cooldown_end - 1).expect("cooldown"));
        assert!(!paused.cools_down_at(cooldown_end).expect("cooldown"));
        assert_eq!(paused.pause_lines().expect("daemon log"), 2);
    })
    .expect("paused factory");
}

#[test]
fn after_the_operator_ends_a_cooldown_an_agents_old_notice_does_not_cool_its_harness_down_again() {
    with_paused_factory("stall-end-cooldown", |paused| {
        // Setup
        let ended_at = T0 + MINUTE;
        assert!(paused.factory.end_claudes_cooldown(paused.swarm, ended_at).expect("end"));

        // Execute
        let same_rest = (paused.pass)(T0 + 2 * MINUTE).expect("pass in the same rest");
        paused.show_agent("working", T0 + 3 * MINUTE).expect("agent");
        (paused.pass)(T0 + 4 * MINUTE).expect("pass while it works");
        paused.show_agent("done", T0 + 5 * MINUTE).expect("agent");
        let later_rest = (paused.pass)(T0 + 6 * MINUTE).expect("pass in a later rest");

        // Assert
        for summary in [same_rest, later_rest] {
            assert!(summary.rate_limited_harnesses.is_empty(), "{summary:?}");
            assert!(summary.nudged.is_empty() && summary.stopped.is_empty(), "{summary:?}");
        }
        assert!(!paused.cools_down_at(ended_at).expect("cooldown"));
        assert_eq!(paused.pause_lines().expect("daemon log"), 1);
        let messages = paused.factory.daemon_messages().expect("daemon log");
        let ends = messages.iter().filter(|line| *line == "claude cooldown: ended (by the operator)");
        assert_eq!(ends.count(), 1, "{messages:?}");
    })
    .expect("paused factory");
}

#[test]
fn after_the_operator_ends_a_cooldown_a_notice_with_another_reset_time_cools_the_harness_down() {
    with_paused_factory("stall-limited-anew", |paused| {
        // Setup
        assert!(paused.factory.end_claudes_cooldown(paused.swarm, T0 + MINUTE).expect("end"));
        paused.show_agent("done", T0 + 5 * MINUTE).expect("agent");
        paused.show_screen(&PAUSED_SCREEN.replace("7pm", "9pm")).expect("screen");

        // Execute
        let limited_again = (paused.pass)(T0 + 6 * MINUTE).expect("pass");

        // Assert
        assert_eq!(limited_again.rate_limited_harnesses, ["claude"]);
        assert_eq!(paused.swarm.cooldowns(T0).expect("cooldowns"), [cooldown(RESET + 120 * MINUTE)]);
        assert_eq!(paused.pause_lines().expect("daemon log"), 2);
    })
    .expect("paused factory");
}

#[test]
fn after_the_operator_ends_a_cooldown_the_aeons_old_notice_starts_none_even_in_a_restarted_daemon() {
    // Setup
    let factory = Factory::new("aeon-end-cooldown", "default_branch = \"main\"\n").expect("factory");
    let ledger = SqliteLedger::open(&factory.ledger_path()).expect("ledger");
    let (running, restarted) = (InMemorySwarmState::new(), InMemorySwarmState::new());
    let labels = serde_json::json!({ "egregore.role": "aeon", "egregore.aeon-harness": "claude" });
    factory.show_resting_aeon(&labels, PAUSED_SCREEN).expect("aeon");
    factory.aeon_pass(&ledger, &running, T0).expect("first pass");
    let cooled = running.cooldowns(T0).expect("cooldowns");

    // Execute
    assert!(factory.end_claudes_cooldown(&running, T0 + MINUTE).expect("end"));
    for swarm in [&running, &restarted] {
        factory.aeon_pass(&ledger, swarm, T0 + 2 * MINUTE).expect("pass in the same rest");
    }
    factory.show_resting_aeon_since(T0 + 3 * MINUTE, &labels, PAUSED_SCREEN).expect("aeon");
    for swarm in [&running, &restarted] {
        factory.aeon_pass(&ledger, swarm, T0 + 4 * MINUTE).expect("pass in a later rest");
    }

    // Assert
    assert_eq!(cooled, [cooldown(RESET)]);
    for swarm in [&running, &restarted] {
        assert_eq!(swarm.cooldowns(T0).expect("cooldowns"), []);
        assert_eq!(swarm.aeon_limit("t-aeon", T0).expect("aeon limit"), None);
    }
    assert_eq!(factory.aeon_pause_lines().expect("log").len(), 1);
}

#[test]
fn once_the_operator_ends_a_cooldown_the_next_pass_sends_the_message_it_held() {
    // Setup
    let factory = Factory::new("end-cooldown-message", "default_branch = \"main\"\n").expect("factory");
    with_recording_pass(&factory, &Issue::claimed(""), |pass, swarm, _| {
        factory.show_agent("t-impl", "implement", "done", "Waiting", &["claude"])?;
        swarm.set_harness_cooldown("claude", RESET)?;
        pass(T0)?;
        let held = pass(T0 + 31 * MINUTE)?;

        // Execute
        assert!(factory.end_claudes_cooldown(swarm, T0 + 32 * MINUTE)?);
        let sent = pass(T0 + 33 * MINUTE)?;

        // Assert
        assert!(held.nudged.is_empty() && !held.held_messages.is_empty(), "{held:?}");
        assert_eq!(sent.nudged, ["t-impl"]);
        assert!(sent.held_messages.is_empty(), "{sent:?}");
        Ok(())
    })
    .expect("recording pass");
}

#[test]
fn once_the_operator_ends_a_cooldown_the_next_pass_launches_an_agent_for_a_ready_issue() {
    // Setup
    let factory = Factory::new("end-cooldown-launch", "default_branch = \"main\"\n").expect("factory");
    let issue = Issue::claimed("");
    issue.lock().unwrap_or_else(PoisonError::into_inner).status = "Todo".to_owned();
    with_recording_pass(&factory, &issue, |pass, swarm, _| {
        swarm.set_harness_cooldown("claude", RESET)?;
        let held = pass(T0)?;

        // Execute
        assert!(factory.end_claudes_cooldown(swarm, T0 + MINUTE)?);
        let launched = pass(T0 + 2 * MINUTE)?;

        // Assert
        assert_eq!((held.launched.len(), launched.launched.len()), (0, 1), "{launched:?}");
        Ok(())
    })
    .expect("recording pass");
}

fn note_body(req: &RecordedRequest) -> Option<String> {
    written_field(req, "/body")
}

#[test]
fn a_gitlab_claim_is_dropped_by_moving_the_issue_to_the_not_ready_label_with_a_note() {
    let gitlab = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/projects/acme%2Fapp/issues/21") => (
            200,
            serde_json::json!({
                "iid": 21,
                "title": "Add a flag",
                "description": null,
                "labels": ["egregore:in-progress", "p1"],
                "created_at": "2026-12-02T00:00:00Z"
            })
            .to_string(),
        ),
        ("PUT", "/projects/acme%2Fapp/issues/21") => (200, "{}".to_owned()),
        ("POST", "/projects/acme%2Fapp/issues/21/notes") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("gitlab mock");
    let tracker = GitLabAdapter::with_api_base(RepoId::parse("acme/app").expect("repo"), &gitlab.base_url, "gl-tok");

    tracker.drop_claim(&IssueId::GitLab(21), "Egregore stopped the agent.").expect("drop claim");

    let requests = gitlab.requests();
    let relabel = requests.iter().find(|request| request.method == "PUT").expect("label update");
    let relabel: serde_json::Value = serde_json::from_str(&relabel.body).expect("JSON");
    assert_eq!(
        relabel,
        serde_json::json!({ "add_labels": "egregore:under-specified", "remove_labels": "egregore:in-progress" })
    );
    assert_eq!(requests.iter().filter_map(note_body).collect::<Vec<_>>(), ["Egregore stopped the agent."]);
}

#[test]
fn a_linear_claim_is_dropped_by_moving_the_issue_to_the_not_ready_state_with_a_comment() {
    let states = LinearStates::default();
    let not_ready = states.not_ready.clone();
    let linear = MockServer::start(move |req| {
        let data = if req.body.contains("commentCreate") {
            serde_json::json!({ "commentCreate": { "success": true } })
        } else if req.body.contains("issueUpdate") {
            serde_json::json!({ "issueUpdate": { "success": true } })
        } else {
            serde_json::json!({ "issue": {
                "id": "uuid-ops-7",
                "identifier": "OPS-7",
                "title": "Add a flag",
                "description": "Work.",
                "state": { "name": "In Progress" },
                "labels": { "nodes": [] },
                "comments": { "nodes": [] },
                "inverseRelations": { "nodes": [] },
                "team": { "id": "team-ops", "key": "OPS", "states": { "nodes": [
                    { "id": "st-in-progress", "name": "In Progress", "type": "started" },
                    { "id": "st-not-ready", "name": not_ready, "type": "unstarted" }
                ] } }
            } })
        };
        (200, serde_json::json!({ "data": data }).to_string())
    })
    .expect("linear mock");
    let tracker = LinearAdapter::with_graphql_url(LinearAuth::ApiKey("lin_key".to_owned()), &linear.base_url, states);

    tracker.drop_claim(&IssueId::Linear("OPS-7".to_owned()), "Egregore stopped the agent.").expect("drop claim");

    let requests = linear.requests();
    assert!(requests.iter().any(|r| r.body.contains("issueUpdate") && r.body.contains("st-not-ready")), "moved back");
    let comment = requests.iter().find(|r| r.body.contains("commentCreate")).expect("comment");
    assert_eq!(written_field(comment, "/variables/body").as_deref(), Some("Egregore stopped the agent."));
}

/// The implementing agent `t-impl` on one harness, which works through one turn. It shows no status message, and its
/// foreground command stays `bwrap`, so only its transcript tells whether it acts.
struct LongTurn<'a> {
    factory: &'a Factory,
    swarm: &'a InMemorySwarmState,
    session: ReportedSession,
}

impl LongTurn<'_> {
    /// Adds `record` to the transcript.
    fn write(&self, record: &serde_json::Value) -> std::io::Result<()> {
        use std::io::Write as _;
        let mut transcript = std::fs::OpenOptions::new().create(true).append(true).open(&self.session.transcript)?;
        writeln!(transcript, "{record}")
    }

    /// Adds a tool call at `at`, as the harness writes it.
    fn call_a_tool(&self, at: u64) -> std::io::Result<()> {
        let at = rfc3339_utc(at).map_err(std::io::Error::other)?;
        self.write(&match self.session.harness {
            HarnessKind::Claude => serde_json::json!({ "type": "assistant", "timestamp": at, "message": {
                "role": "assistant", "content": [{ "type": "tool_use", "id": "1", "name": "Bash", "input": {} }]
            } }),
            HarnessKind::Antigravity => serde_json::json!({
                "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": at,
                "tool_calls": [{ "name": "run_command", "args": {} }]
            }),
            HarnessKind::Pi => serde_json::json!({ "type": "message", "timestamp": at, "message": {
                "role": "assistant", "content": [{ "type": "toolCall", "id": "1", "name": "bash", "arguments": {} }]
            } }),
        })
    }

    /// Adds the record of a nudge that arrived at `at`, as the harness writes it.
    fn receive_nudge(&self, at: u64) -> std::io::Result<()> {
        let at = rfc3339_utc(at).map_err(std::io::Error::other)?;
        let nudge = "Egregore stall watch: you are the implementing agent";
        self.write(&match self.session.harness {
            HarnessKind::Claude => {
                serde_json::json!({ "type": "queue-operation", "operation": "enqueue", "timestamp": at, "content": nudge })
            }
            HarnessKind::Antigravity => serde_json::json!({
                "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE", "created_at": at, "content": nudge
            }),
            HarnessKind::Pi => serde_json::json!({ "type": "message", "timestamp": at, "message": {
                "role": "user", "content": [{ "type": "text", "text": nudge }]
            } }),
        })
    }

    /// Reads the transcript as the daemon's watcher does between two passes.
    fn read_transcript(&self) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let ReportedSession { harness, session_id, transcript, .. } = &self.session;
        let newest = SessionReader::default().newest_entry_at(*harness, transcript, session_id);
        newest.read?;
        if let Some(at) = newest.at {
            self.swarm.record_entry("t-impl", &self.session, at)?;
        }
        Ok(())
    }
}

/// Runs `test` over an agent of each harness that starts its turn at `T0`, with a pass that reads the transcript first.
fn with_long_turn(
    prefix: &str,
    test: impl Fn(&LongTurn<'_>, &dyn Fn(u64) -> std::result::Result<PassSummary, Box<dyn std::error::Error>>),
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    for harness in HarnessKind::ALL {
        let factory = Factory::new(&format!("{prefix}-{}", harness.as_str()), "default_branch = \"main\"\n")?;
        with_recording_pass(&factory, &Issue::claimed(""), |pass, swarm, _| {
            factory.show_working_agent_without_status(harness)?;
            let transcript = factory.work.path.join("s1.jsonl");
            let session =
                ReportedSession { harness, session_id: "s1".to_owned(), root_session_id: "s1".to_owned(), transcript };
            swarm.report_session("t-impl", session.clone())?;
            let turn = LongTurn { factory: &factory, swarm, session };
            turn.call_a_tool(T0)?;
            test(&turn, &|at| {
                turn.read_transcript()?;
                Ok(pass(at)?)
            });
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn an_agent_that_acts_through_a_turn_of_three_hours_is_neither_nudged_nor_stopped_on_any_harness() {
    with_long_turn("stall-long-turn", |turn, pass| {
        let harness = turn.session.harness;
        for minutes in (0..=180).step_by(10) {
            if minutes % 20 == 0 {
                turn.call_a_tool(T0 + minutes * MINUTE).expect("transcript");
            }

            let summary = pass(T0 + minutes * MINUTE).expect("pass");

            assert!(summary.nudged.is_empty() && summary.stopped.is_empty(), "{harness:?} at {minutes}m: {summary:?}");
        }
        assert!(turn.factory.sends().expect("sends").is_empty(), "{harness:?}");
    })
    .expect("factory pass");
}

#[test]
fn an_agent_silent_through_its_turn_is_nudged_and_then_stopped_on_any_harness() {
    with_long_turn("stall-silent-turn", |turn, pass| {
        let harness = turn.session.harness;
        let before_window = [0, 29].map(|minutes| pass(T0 + minutes * MINUTE).expect("pass"));
        let nudged = pass(T0 + 30 * MINUTE).expect("pass");
        turn.receive_nudge(T0 + 30 * MINUTE).expect("transcript");
        let after_nudge = [31, 59].map(|minutes| pass(T0 + minutes * MINUTE).expect("pass"));

        let stopped = pass(T0 + 60 * MINUTE).expect("pass");

        for summary in before_window.iter().chain(&after_nudge) {
            assert!(summary.nudged.is_empty() && summary.stopped.is_empty(), "{harness:?}: {summary:?}");
        }
        assert_eq!((nudged.nudged.as_slice(), nudged.stopped.len()), (&["t-impl".to_owned()][..], 0), "{harness:?}");
        assert_eq!(stopped.stopped, ["t-impl"], "{harness:?}");
        assert_eq!(turn.factory.closed().expect("closed"), ["kill t-impl", "rm t-impl"], "{harness:?}");
    })
    .expect("factory pass");
}
