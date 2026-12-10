//! Checks that a daemon pass over a Linear team leaves alone every issue its `[tracker]` assignee filter excludes.

mod support;

use std::time::Duration;

use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::herdr::HerdrAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::linear::{LinearAdapter, LinearAuth};
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::ports::{IssueId, RepoId};
use egregore_engine::daemon::{DaemonDeps, ProjectHandle, run_pass};
use serde_json::{Value, json};
use support::{
    ClassifierSet, MockServer, RecordedRequest, TempRepo, create_executable_script, daemon_log_in, logged_messages,
    write_standard_classifiers,
};

const VIEWER_ID: &str = "user-viewer";
const MANIFEST: &str = "default_branch = \"main\"\n\n[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nmaintainer = \
                        \"austin@example.com\"\nassignee = \"viewer\"\n";

/// One issue sitting in `Agent Queue` on the fake team.
struct ReadyIssue {
    number: u32,
    assignee: Option<&'static str>,
    moved_by: Value,
}

impl ReadyIssue {
    fn identifier(&self) -> String {
        format!("OPS-{}", self.number)
    }

    fn history(&self) -> Value {
        json!({ "nodes": [{
            "createdAt": "2026-12-03T00:00:00Z",
            "fromState": { "name": "Todo" },
            "toState": { "name": "Agent Queue" },
            "actor": self.moved_by
        }] })
    }

    fn listed(&self) -> Value {
        json!({
            "identifier": self.identifier(),
            "title": "Ready work",
            "priority": 2,
            "createdAt": "2026-12-02T00:00:00Z",
            "branchName": format!("ops-{}-ready-work", self.number),
            "state": { "name": "Agent Queue" },
            "labels": { "nodes": [] },
            "inverseRelations": { "nodes": [] },
            "history": self.history()
        })
    }

    fn fetched(&self) -> Value {
        json!({ "issue": {
            "id": format!("uuid-ops-{}", self.number),
            "identifier": self.identifier(),
            "title": "Ready work",
            "description": "Bounded work.",
            "state": { "name": "Agent Queue" },
            "assignee": self.assignee.map(|id| json!({ "id": id })),
            "labels": { "nodes": [] },
            "comments": { "nodes": [] },
            "inverseRelations": { "nodes": [] },
            "history": self.history(),
            "team": { "id": "team-ops", "key": "OPS", "states": { "nodes": [
                { "id": "st-todo", "name": "Todo", "type": "unstarted" },
                { "id": "st-agent-queue", "name": "Agent Queue", "type": "unstarted" },
                { "id": "st-in-progress", "name": "In Progress", "type": "started" }
            ] } }
        } })
    }
}

/// Applies an `IssueFilter`'s assignee clauses to an issue's assignee the way Linear does.
fn passes_filter(filter: &Value, assignee: Option<&str>) -> bool {
    let own = filter.get("assignee").is_none_or(|clause| matches_assignee(clause, assignee));
    let either = filter
        .get("or")
        .and_then(Value::as_array)
        .is_none_or(|clauses| clauses.iter().any(|clause| passes_filter(clause, assignee)));
    own && either
}

fn matches_assignee(clause: &Value, assignee: Option<&str>) -> bool {
    if clause["null"] == json!(true) {
        return assignee.is_none();
    }
    clause["isMe"]["eq"] == json!(true) && assignee == Some(VIEWER_ID)
}

fn listing(request: &RecordedRequest, issue: &ReadyIssue) -> Value {
    let body: Value = serde_json::from_str(&request.body).unwrap_or(Value::Null);
    let nodes: Vec<Value> =
        if passes_filter(&body["variables"]["filter"], issue.assignee) { vec![issue.listed()] } else { Vec::new() };
    json!({ "issues": { "nodes": nodes } })
}

/// What one daemon pass did: the issues it launched, the calls Linear saw, and the daemon log.
struct OwnershipPass {
    launched: Vec<IssueId>,
    linear_requests: Vec<RecordedRequest>,
    messages: Vec<String>,
}

impl OwnershipPass {
    fn requests_naming(&self, needle: &str) -> Vec<&str> {
        self.linear_requests.iter().map(|r| r.body.as_str()).filter(|body| body.contains(needle)).collect()
    }
}

/// Runs one daemon pass over a Linear team holding only `issue`, under a manifest that names the maintainer and
/// picks up only the viewer's issues.
fn ownership_pass(name: &str, issue: ReadyIssue) -> Result<OwnershipPass, Box<dyn std::error::Error>> {
    let origin_bare = TempRepo::new(&format!("{name}-origin"))?;
    origin_bare.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new(name)?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.write(".agents/egregore.toml", MANIFEST)?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &origin_bare.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        "#!/usr/bin/env sh\ncase \"$1\" in\n  ls) echo '{\"terminals\":[]}' ;;\n  get) echo '{\"address\":\"t5q\",\"parent\":null,\"status\":{\"state\":\"working\",\"msg\":\"active\"},\"labels\":{}}' ;;\nesac\n",
    )?;

    let github_server = MockServer::start(|req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/billing/actions/runs?branch=main&per_page=20") => (
            200,
            json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://github.example/runs/3", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?state=open") => (200, "[]".to_owned()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, json!({ "data": { "repository": { "pullRequests": { "nodes": [] } } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    }
    })?;
    let linear_server = MockServer::start(move |req| {
        let data = if req.body.contains("issueUpdate") {
            json!({ "issueUpdate": { "success": true } })
        } else if req.body.contains("commentCreate") {
            json!({ "commentCreate": { "success": true } })
        } else if req.body.contains("issues(first") {
            listing(req, &issue)
        } else if req.body.contains("viewer {") {
            json!({ "viewer": { "id": VIEWER_ID } })
        } else {
            issue.fetched()
        };
        (200, json!({ "data": data }).to_string())
    })?;

    let daemon_cfg = DaemonConfig::parse(&format!(
        "[[projects]]\nrepo = \"acme/billing\"\npath = \"{}\"\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"claude-sonnet\"\ndefault_effort = \"high\"\n",
        work.path.display()
    ))?;
    let repo = RepoId::parse("acme/billing")?;
    let forge = GitHubAdapter::with_urls(
        repo.clone(),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let config = ProjectConfig::load_from_repo(&work.path)?;
    let tracker = LinearAdapter::with_graphql_url(
        LinearAuth::ApiKey("lin_key".to_owned()),
        &linear_server.base_url,
        config.tracker.states.clone(),
    )
    .with_tracker(&config.tracker);
    let projects = [ProjectHandle { repo, path: work.path.clone(), config, tracker: &tracker, forge: &forge }];
    let launcher = HerdrAdapter::with_bin(
        work.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger = SqliteLedger::open_in_memory()?;
    let log = daemon_log_in(&work.path)?;
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };

    let summary = run_pass(&daemon_cfg, &projects, &deps, 14, 1_700_000_000)?;

    Ok(OwnershipPass {
        launched: summary.launched.iter().map(|plan| plan.issue.issue_id.clone()).collect(),
        linear_requests: linear_server.requests(),
        messages: logged_messages(&work.path)?,
    })
}

fn maintainer() -> Value {
    json!({ "name": "Austin", "email": "austin@example.com" })
}

fn colleague() -> Value {
    json!({ "name": "Colleague", "email": "colleague@example.com" })
}

#[test]
fn an_unassigned_issue_a_colleague_moved_to_ready_is_left_alone_under_the_viewer_filter() {
    let issue = ReadyIssue { number: 8, assignee: None, moved_by: colleague() };

    let pass = ownership_pass("linear-ownership-unassigned", issue).expect("pass");

    assert!(pass.launched.is_empty(), "{:?}", pass.launched);
    assert!(pass.requests_naming("issueUpdate").is_empty(), "no claim or revert");
    assert!(pass.requests_naming("commentCreate").is_empty(), "no revert comment");
    assert!(pass.requests_naming("OPS-8").is_empty() && pass.requests_naming("uuid-ops-8").is_empty(), "never fetched");
    assert!(!pass.messages.iter().any(|m| m.contains("OPS-8")), "{:?}", pass.messages);
}

#[test]
fn the_viewers_issue_the_maintainer_moved_to_ready_is_claimed_and_launched() {
    let issue = ReadyIssue { number: 9, assignee: Some(VIEWER_ID), moved_by: maintainer() };

    let pass = ownership_pass("linear-ownership-own", issue).expect("pass");

    assert_eq!(pass.launched, [IssueId::Linear("OPS-9".to_owned())]);
    let updates = pass.requests_naming("issueUpdate");
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert!(updates[0].contains("st-in-progress"), "claims into the claimed state: {}", updates[0]);
    assert!(pass.requests_naming("commentCreate").is_empty());
    assert!(pass.messages.iter().any(|m| m == "Moved acme/billing OPS-9 to In Progress."), "{:?}", pass.messages);
}

#[test]
fn the_viewers_issue_a_colleague_moved_to_ready_is_reverted_with_a_comment() {
    let issue = ReadyIssue { number: 9, assignee: Some(VIEWER_ID), moved_by: colleague() };

    let pass = ownership_pass("linear-ownership-reverted", issue).expect("pass");

    assert!(pass.launched.is_empty(), "{:?}", pass.launched);
    let updates = pass.requests_naming("issueUpdate");
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert!(updates[0].contains("st-todo"), "moves back to the previous state: {}", updates[0]);
    assert_eq!(pass.requests_naming("commentCreate").len(), 1);
    assert!(pass.messages.iter().any(|m| m.starts_with("Reverted acme/billing OPS-9")), "{:?}", pass.messages);
}
