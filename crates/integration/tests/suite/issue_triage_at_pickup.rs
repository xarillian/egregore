//! On GitHub the daemon triages a Todo issue when it picks the issue up. An issue that passes is claimed and launched in
//! the same pass; one that fails goes back to Backlog with feedback, and its slot goes to the next Todo issue.

use crate::support;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::support::TestResult;
use crate::support::{
    ClassifierSet, MockServer, RecordedRequest, TempRepo, create_executable_script, daemon_log_in, github_status_moves,
    github_status_reply, logged_messages,
};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::Result as EgregoreResult;
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassificationResponse, ClassifierBackend, ClassifierUsage, DaemonPollingState, IssueId,
    LedgerStore as _, RepoId,
};
use egregore_factory_workflows::daemon::{
    DaemonDeps, DecisionModel, PassContext, PassSummary, ProjectHandle, run_pass,
};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

/// 2026-12-07T00:10:00Z.
const NOW: u64 = 1_796_602_200;

const CLEAR_BODY: &str = "# Description\n\nAdd the flag.\n";
const OPEN_BODY: &str = "# Description\n\nAdd the flag.\n\n## Open\n\n- Which name should the flag take?\n";

/// The stage labels GitHub no longer carries, since an issue's status holds its stage there.
const RETIRED_LABELS: [&str; 4] =
    ["egregore:triage", "egregore:implementation", "egregore:in-progress", "egregore:awaiting-decision"];

/// A checkout of acme/app whose GitHub double offers issues in Todo, oldest first.
struct Factory {
    work: TempRepo,
    _origin: TempRepo,
    server: MockServer,
}

impl Factory {
    fn new(prefix: &str, body: &'static str) -> TestResult<Self> {
        Self::offering(prefix, vec![(53, body)])
    }

    /// Offers `issues`, each a number and a body, in that order.
    fn offering(prefix: &str, issues: Vec<(u64, &'static str)>) -> TestResult<Self> {
        Self::offering_with_status(prefix, issues, |_| "Todo")
    }

    /// Lists `issues` in Todo, and reads a single issue by number at the status that `status_of` returns, as when the
    /// maintainer moves it after the listing.
    fn offering_with_status(
        prefix: &str,
        issues: Vec<(u64, &'static str)>,
        status_of: impl Fn(u64) -> &'static str + Send + Sync + 'static,
    ) -> TestResult<Self> {
        let server = MockServer::github(move |req| github(req, &issues, &status_of))?;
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
        let launcher = support::fake_hc_launcher(&self.work.path.join("fake_hc.sh"));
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
            board: support::spec_store::empty_specs(),
            log: &log,
            decision_model,
            review: None,
            archons: None,
            machine_templates: None,
        };
        Ok(run_pass(&config, &projects, &deps, 14, NOW, &PassContext::default())?)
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

/// A decision model that sets `moved` while it judges, as the maintainer moving the issue mid-triage does.
struct MovingModel {
    moved: Arc<AtomicBool>,
}

impl ClassifierBackend for MovingModel {
    fn label(&self) -> &str {
        "moving"
    }

    fn evaluate(&self, _request: &ClassificationRequest) -> EgregoreResult<ClassificationResponse> {
        self.moved.store(true, Ordering::SeqCst);
        Ok(ClassificationResponse {
            model: "moving".to_owned(),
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

/// Returns the GraphQL node of issue `number`, created `position` minutes after the first issue.
fn issue_node(position: usize, number: u64, body: &str) -> serde_json::Value {
    serde_json::json!({
        "number": number,
        "title": "Add the flag",
        "body": body,
        "createdAt": format!("2026-12-02T00:{position:02}:00Z"),
        "status": { "name": "Todo" },
        "labels": { "nodes": [] },
        "blockedBy": { "nodes": [] },
        "comments": { "nodes": [] }
    })
}

fn requested_issue(req: &RecordedRequest) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(&req.body).ok()?["variables"]["number"].as_u64()
}

fn github(req: &RecordedRequest, issues: &[(u64, &str)], status_of: &dyn Fn(u64) -> &'static str) -> (u16, String) {
    if let Some(reply) = github_status_reply(req) {
        return reply;
    }
    let nodes: Vec<_> =
        issues.iter().enumerate().map(|(position, (number, body))| issue_node(position, *number, body)).collect();
    let posts_to = |resource: &str| {
        issues.iter().any(|(number, _)| req.path == format!("/repos/acme/app/issues/{number}/{resource}"))
    };
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-06T00:00:00Z" }] })
                .to_string(),
        ),
        ("GET", p) if p.contains("/pulls?") || p.contains("/issues?state=closed") || p.ends_with("/comments?per_page=100") => {
            (200, "[]".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("search(") => {
            (200, serde_json::json!({ "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": nodes } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("issue(number:") => {
            let issue = requested_issue(req).and_then(|number| {
                let mut issue = nodes.iter().find(|node| node["number"].as_u64() == Some(number))?.clone();
                issue["status"]["name"] = status_of(number).into();
                Some(issue)
            });
            (200, serde_json::json!({ "data": { "repository": { "issue": issue } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } } }).to_string())
        }
        ("POST", _) if posts_to("labels") => (200, "[]".to_owned()),
        ("POST", _) if posts_to("comments") => (201, "{}".to_owned()),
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
    assert!(messages.contains(&"#53 issue triage: ready [app]".to_owned()), "{messages:?}");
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
    let sent_back = "#53 issue triage: sent back (has 1 entry under Open) [app]";
    assert!(messages.contains(&sent_back.to_owned()), "{messages:?}");
    Ok(())
}

#[test]
fn a_slot_goes_to_the_next_issue_until_one_passes_and_launches() -> TestResult {
    // Setup
    let issues = vec![(1, OPEN_BODY), (2, OPEN_BODY), (3, OPEN_BODY), (4, CLEAR_BODY)];
    let factory = Factory::offering("pickup-next", issues)?;

    // Execute
    let summary = factory.pass()?;

    // Assert
    assert_eq!(launched(&summary), [IssueId::GitHub(4)]);
    assert_eq!(
        github_status_moves(&factory.requests()),
        [moved(1, "Backlog"), moved(2, "Backlog"), moved(3, "Backlog"), moved(4, "In progress")]
    );
    Ok(())
}

/// Returns the requests that change issue `number`, over REST or in a GraphQL mutation that names its node id.
fn writes_about(requests: &[RecordedRequest], number: u64) -> Vec<&RecordedRequest> {
    let (path, node_id) = (format!("/repos/acme/app/issues/{number}"), format!("\"I_{number}\""));
    let is_about = |req: &&RecordedRequest| {
        let rest = req.path == path || req.path.starts_with(&format!("{path}/"));
        rest || (req.body.contains("mutation") && req.body.contains(&node_id))
    };
    requests.iter().filter(|req| req.method != "GET").filter(is_about).collect()
}

#[test]
fn an_issue_that_moved_to_in_progress_after_the_listing_is_left_alone_and_its_slot_goes_to_the_next() -> TestResult {
    // Setup
    let issues = vec![(1, OPEN_BODY), (2, CLEAR_BODY), (3, CLEAR_BODY)];
    let status_of = |number| if number == 1 { "In progress" } else { "Todo" };
    let factory = Factory::offering_with_status("pickup-moved", issues, status_of)?;

    // Execute
    let summary = factory.pass()?;

    // Assert
    assert_eq!(launched(&summary), [IssueId::GitHub(2), IssueId::GitHub(3)]);
    let requests = factory.requests();
    assert_eq!(github_status_moves(&requests), [moved(2, "In progress"), moved(3, "In progress")]);
    assert!(writes_about(&requests, 1).is_empty(), "{requests:?}");
    let messages = factory.log_messages()?;
    let not_judged: Vec<_> = messages.iter().filter(|m| m.contains("issue triage: not judged")).collect();
    assert_eq!(not_judged, ["#1 issue triage: not judged (has status `In progress`, not `Todo`) [app]"]);
    assert!(!messages.iter().any(|m| m.contains(" fault: ")), "{messages:?}");
    Ok(())
}

#[test]
fn an_issue_that_moves_to_in_progress_while_the_decision_model_judges_it_is_left_alone() -> TestResult {
    // Setup
    let in_progress = Arc::new(AtomicBool::new(false));
    let read = Arc::clone(&in_progress);
    let status_of = move |_| if read.load(Ordering::SeqCst) { "In progress" } else { "Todo" };
    let factory = Factory::offering_with_status("pickup-moved-midway", vec![(53, CLEAR_BODY)], status_of)?;
    let moving = move |_: &ProjectConfig| -> EgregoreResult<Option<Box<dyn ClassifierBackend>>> {
        Ok(Some(Box::new(MovingModel { moved: Arc::clone(&in_progress) })))
    };

    // Execute
    let summary = factory.pass_with(&moving)?;

    // Assert
    assert_eq!(launched(&summary), []);
    let requests = factory.requests();
    assert!(writes_about(&requests, 53).is_empty(), "{requests:?}");
    let messages = factory.log_messages()?;
    let triage_lines: Vec<_> = messages.iter().filter(|m| m.contains("issue triage")).collect();
    assert_eq!(triage_lines, ["#53 issue triage: not judged (has status `In progress`, not `Todo`) [app]"]);
    Ok(())
}

#[test]
fn a_pass_stops_after_triaging_ten_issues_and_logs_the_slots_it_only_planned() -> TestResult {
    // Setup
    let factory = Factory::offering("pickup-cap", (1..=13).map(|number| (number, OPEN_BODY)).collect())?;

    // Execute
    let summary = factory.pass()?;

    // Assert
    assert_eq!(launched(&summary), []);
    let requests = factory.requests();
    let sent_back: Vec<_> = (1..=10).map(|number| moved(number, "Backlog")).collect();
    assert_eq!(github_status_moves(&requests), sent_back);
    let untouched = |r: &&RecordedRequest| (11..=13).any(|n| r.path.contains(&format!("/issues/{n}/")));
    assert_eq!(requests.iter().filter(untouched).count(), 0, "{requests:?}");
    let messages = factory.log_messages()?;
    assert_eq!(messages.iter().filter(|m| m.contains(" issue triage: sent back ")).count(), 10, "{messages:?}");
    let waiting: Vec<_> = messages.iter().filter(|m| m.starts_with("#13 wait: ")).collect();
    assert_eq!(waiting.len(), 1, "{messages:?}");
    assert!(waiting[0].contains("no free claude slot (0 of 2 held, 2 planned for other issues)"), "{waiting:?}");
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
    assert!(!messages.iter().any(|m| m.contains("issue triage")), "{messages:?}");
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
    assert!(!messages.iter().any(|m| m.contains("issue triage")), "{messages:?}");
    Ok(())
}
