//! On GitHub the daemon triages a Todo issue when it picks the issue up. An issue that passes is claimed and launched in
//! the same pass; one that fails goes back to Backlog with feedback, and no agent starts.

mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::reconciler::DEFAULT_RECONCILERS;
use egregore_factory_rules::error::Result as EgregoreResult;
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassificationResponse, ClassifierBackend, ClassifierUsage, DaemonPollingState, IssueId,
    LedgerStore as _, RepoId,
};
use egregore_factory_workflows::daemon::{
    DaemonDeps, DecisionModel, PassSummary, ProjectHandle, ReadPolicy, run_pass_with,
};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use support::{
    ClassifierSet, MockServer, RecordedRequest, TempRepo, create_executable_script, daemon_log_in, github_status_moves,
    github_status_reply, logged_messages,
};

/// 2026-12-07T00:10:00Z.
const NOW: u64 = 1_796_602_200;

const CLEAR_BODY: &str = "# Description\n\nAdd the flag.\n";
const OPEN_BODY: &str = "# Description\n\nAdd the flag.\n\n## Open\n\n- Which name should the flag take?\n";

/// The stage labels GitHub no longer carries, since an issue's status holds its stage there.
const RETIRED_LABELS: [&str; 4] =
    ["egregore:triage", "egregore:implementation", "egregore:in-progress", "egregore:awaiting-decision"];

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// A checkout of acme/app whose GitHub double offers issue 53 in Todo with `body`.
struct Factory {
    work: TempRepo,
    _origin: TempRepo,
    server: MockServer,
}

impl Factory {
    fn new(prefix: &str, body: &'static str) -> TestResult<Self> {
        let server = MockServer::github(move |req| github(req, body))?;
        let (origin, work) = setup_repo(prefix)?;
        Ok(Self { work, _origin: origin, server })
    }

    /// Runs one daemon pass with the default reconcilers and rule-only issue triage.
    fn pass(&self) -> TestResult<PassSummary> {
        self.pass_with(&|_| Ok(None))
    }

    /// Runs one daemon pass with the default reconcilers, judging issues with `decision_model`.
    fn pass_with(&self, decision_model: DecisionModel<'_>) -> TestResult<PassSummary> {
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n\
             [harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\n\
             default_model = \"sonnet\"\ndefault_effort = \"high\"\n",
            self.work.path.display()
        ))?;
        let repo = RepoId::parse("acme/app")?;
        let base = &self.server.base_url;
        let github = GitHubAdapter::with_urls(repo.clone(), base, format!("{base}/graphql"), "tok");
        let projects = [ProjectHandle {
            repo,
            path: self.work.path.clone(),
            config: ProjectConfig::load_from_repo(&self.work.path)?,
            tracker: &github,
            forge: &github,
        }];
        let launcher = HerdrAdapter::with_bin(
            self.work.path.join("fake_hc.sh").display().to_string(),
            Duration::from_secs(2),
            Duration::from_millis(20),
        )
        .with_command_builder(support::default_harness_builder());
        let ledger = SqliteLedger::open(&self.work.path.join("egregore.db"))?;
        let log = daemon_log_in(&self.work.path)?;
        let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
        let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger: &ledger,
            runtime_state: &test_swarm,
            mirrors: &test_mirrors,
            specs: support::spec_store::empty_specs(),
            log: &log,
            decision_model,
        };
        Ok(run_pass_with(&config, &projects, &deps, &DEFAULT_RECONCILERS, ReadPolicy::Strict, 14, NOW)?)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.server.requests()
    }

    fn log_messages(&self) -> TestResult<Vec<String>> {
        Ok(logged_messages(&self.work.path)?)
    }

    fn ledger_path(&self) -> PathBuf {
        self.work.path.join("egregore.db")
    }
}

/// A decision model that pauses the daemon while it judges, as the maintainer pressing `p` mid-triage does.
struct PausingModel {
    ledger: PathBuf,
}

impl ClassifierBackend for PausingModel {
    fn label(&self) -> &str {
        "pausing"
    }

    fn evaluate(&self, _request: &ClassificationRequest) -> EgregoreResult<ClassificationResponse> {
        SqliteLedger::open(&self.ledger)?.set_daemon_polling_state(DaemonPollingState::Paused, NOW)?;
        Ok(ClassificationResponse {
            model: "pausing".to_owned(),
            usage: ClassifierUsage::default(),
            answers: BTreeMap::new(),
        })
    }
}

fn setup_repo(prefix: &str) -> TestResult<(TempRepo, TempRepo)> {
    let origin = TempRepo::new(&format!("{prefix}-origin"))?;
    origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new(prefix)?;
    support::write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.write("README.md", "ok\n")?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        r#"#!/usr/bin/env sh
set -eu
case "$1" in
  ls) echo '{"terminals":[]}' ;;
  run) printf '%s\n' "$@" >> "$(dirname "$0")/hc_runs" ;;
  get) echo '{"address":"t10","parent":null,"status":{"state":"working","msg":"active"},"labels":{}}' ;;
  kill|rm) exit 0 ;;
esac
"#,
    )?;
    Ok((origin, work))
}

fn github(req: &RecordedRequest, body: &str) -> (u16, String) {
    if let Some(reply) = github_status_reply(req) {
        return reply;
    }
    let issue = serde_json::json!({
        "number": 53,
        "title": "Add the flag",
        "body": body,
        "createdAt": "2026-12-02T00:00:00Z",
        "status": { "name": "Todo" },
        "labels": { "nodes": [] },
        "blockedBy": { "nodes": [] },
        "comments": { "nodes": [] }
    });
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-06T00:00:00Z" }] })
                .to_string(),
        ),
        ("GET", p) if p.contains("/pulls?") || p.contains("/issues?state=closed") || p.ends_with("/comments?per_page=100") => {
            (200, "[]".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("search(") => {
            (200, serde_json::json!({ "data": { "search": { "nodes": [issue] } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("issue(number:") => {
            (200, serde_json::json!({ "data": { "repository": { "issue": issue } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": [] } } } }).to_string())
        }
        ("POST", "/repos/acme/app/issues/53/labels") => (200, "[]".to_owned()),
        ("POST", "/repos/acme/app/issues/53/comments") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    }
}

fn launched(summary: &PassSummary) -> Vec<IssueId> {
    summary.launched.iter().map(|plan| plan.issue.issue_id.clone()).collect()
}

fn moved(number: u64, status: &str) -> (u64, String) {
    (number, status.to_owned())
}

/// Returns whether `req` adds or removes `label`, over REST or in any other write that names it as a value.
fn writes_label(req: &RecordedRequest, label: &str) -> bool {
    let removes = req.path.ends_with(&format!("/labels/{}", label.replace(':', "%3A")));
    let names = req.body.contains(&format!("\"{label}\""));
    req.method != "GET" && (removes || names)
}

#[test]
fn todo_issue_that_passes_triage_is_claimed_and_launched_in_the_same_pass() -> TestResult {
    let factory = Factory::new("pickup-pass", CLEAR_BODY)?;

    let summary = factory.pass()?;

    assert_eq!(launched(&summary), [IssueId::GitHub(53)]);
    assert_eq!(github_status_moves(&factory.requests()), [moved(53, "In progress")]);
    let messages = factory.log_messages()?;
    assert!(messages.contains(&"Issue triage passed acme/app#53.".to_owned()), "{messages:?}");
    Ok(())
}

#[test]
fn todo_issue_with_an_open_question_goes_back_to_backlog_and_launches_nothing() -> TestResult {
    let factory = Factory::new("pickup-send-back", OPEN_BODY)?;

    let summary = factory.pass()?;

    assert_eq!(launched(&summary), []);
    let requests = factory.requests();
    assert_eq!(github_status_moves(&requests), [moved(53, "Backlog")], "no move to In progress");
    let labels_added: Vec<_> =
        requests.iter().filter(|r| r.method == "POST" && r.path == "/repos/acme/app/issues/53/labels").collect();
    assert!(labels_added.iter().any(|r| writes_label(r, "egregore:under-specified")), "{labels_added:?}");
    let feedback: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/repos/acme/app/issues/53/comments")
        .map(|r| r.body.as_str())
        .collect();
    assert_eq!(feedback.len(), 1, "{feedback:?}");
    assert!(feedback[0].contains("moved this issue to Backlog") && feedback[0].contains("has 1 entry under Open"));
    let messages = factory.log_messages()?;
    let sent_back = "Issue triage sent acme/app#53 back to the maintainer: has 1 entry under Open.";
    assert!(messages.contains(&sent_back.to_owned()), "{messages:?}");
    Ok(())
}

#[test]
fn triage_at_pickup_writes_no_retired_stage_label() -> TestResult {
    let passing = Factory::new("pickup-retired-pass", CLEAR_BODY)?;
    let failing = Factory::new("pickup-retired-fail", OPEN_BODY)?;

    passing.pass()?;
    failing.pass()?;

    let requests: Vec<_> = passing.requests().into_iter().chain(failing.requests()).collect();
    for label in RETIRED_LABELS {
        let writes: Vec<_> = requests.iter().filter(|r| writes_label(r, label)).collect();
        assert!(writes.is_empty(), "{label} was written: {writes:?}");
    }
    Ok(())
}

#[test]
fn a_pause_while_triage_judges_drops_the_verdict_and_ends_the_pass() -> TestResult {
    // Setup
    let factory = Factory::new("pickup-paused", CLEAR_BODY)?;
    let ledger = factory.ledger_path();
    let pausing = move |_: &ProjectConfig| -> EgregoreResult<Option<Box<dyn ClassifierBackend>>> {
        Ok(Some(Box::new(PausingModel { ledger: ledger.clone() })))
    };

    // Execute
    let summary = factory.pass_with(&pausing)?;

    // Assert
    assert_eq!(launched(&summary), [], "no agent starts");
    let requests = factory.requests();
    assert_eq!(github_status_moves(&requests), [], "the issue stays in Todo");
    let posted: Vec<_> = requests.iter().filter(|r| r.method == "POST" && r.path.starts_with("/repos/")).collect();
    assert!(posted.is_empty(), "nothing is posted: {posted:?}");
    let messages = factory.log_messages()?;
    assert!(!messages.iter().any(|m| m.contains("Issue triage")), "{messages:?}");
    Ok(())
}

#[test]
fn a_daemon_paused_before_its_pass_acts_applies_nothing_the_pass_planned() -> TestResult {
    // Setup
    let factory = Factory::new("pickup-paused-before", CLEAR_BODY)?;
    SqliteLedger::open(&factory.ledger_path())?.set_daemon_polling_state(DaemonPollingState::Paused, NOW)?;

    // Execute
    let summary = factory.pass()?;

    // Assert
    assert_eq!(launched(&summary), [], "no agent starts");
    let requests = factory.requests();
    assert_eq!(github_status_moves(&requests), [], "the issue stays in Todo");
    let messages = factory.log_messages()?;
    assert!(!messages.iter().any(|m| m.contains("Issue triage")), "{messages:?}");
    Ok(())
}
