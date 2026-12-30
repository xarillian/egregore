//! How each tracker adapter finds the closed ones among issues the operator mentioned.

use std::collections::BTreeSet;
use std::sync::Arc;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::ports::{IssueId, IssueTracker, RepoId};
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};
use serde_json::{Value, json};

use crate::forgejo::{ForgejoAdapter, StagedForgejoTracker};
use crate::github::GitHubAdapter;
use crate::gitlab::GitLabAdapter;
use crate::linear::{LinearAdapter, LinearAuth};
use crate::round_trip_tests::Stages;

const OPEN: u64 = 7;
const CLOSED: u64 = 8;
const PULL_REQUEST: u64 = 9;
const UNKNOWN: u64 = 99;

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn closed_among(tracker: &dyn IssueTracker, issue: impl Fn(u64) -> IssueId) -> Vec<IssueId> {
    let asked = [OPEN, CLOSED, PULL_REQUEST, UNKNOWN].map(issue).into_iter().collect();
    tracker.closed_issues_among(&asked).expect("closed issues").into_iter().collect()
}

/// Serves one issue or pull request at each path that ends in its number, as GitHub and Forgejo do.
fn one_issue(request: &RecordedRequest) -> MockResponse {
    let number = request.path.rsplit('/').next().and_then(|last| last.parse().ok()).unwrap_or(UNKNOWN);
    let state = if number == OPEN { "open" } else { "closed" };
    let mut issue =
        json!({ "number": number, "title": "Fix it", "state": state, "created_at": "2026-12-02T00:00:00Z" });
    if number == PULL_REQUEST {
        issue["pull_request"] = json!({ "url": "https://forge.example/pulls/9" });
    }
    let status = if number == UNKNOWN { 404 } else { 200 };
    MockResponse::json(status, issue.to_string())
}

#[test]
fn github_finds_the_closed_issue_and_leaves_out_an_open_one_a_pull_request_and_an_unknown_number() {
    // Setup
    let server = MockHttpServer::with_handler(one_issue).expect("server");
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");

    // Execute
    let closed = closed_among(&github, IssueId::GitHub);

    // Assert
    assert_eq!(closed, [IssueId::GitHub(CLOSED)]);
}

#[test]
fn forgejo_finds_the_closed_issue_and_leaves_out_an_open_one_a_pull_request_and_an_unknown_number() {
    // Setup
    let server = MockHttpServer::with_handler(one_issue).expect("server");
    let forgejo = ForgejoAdapter::new(repo(), server.base_url(), "tok");

    // Execute
    let closed = closed_among(&StagedForgejoTracker::new(forgejo, Arc::new(Stages::default())), IssueId::Forgejo);

    // Assert
    assert_eq!(closed, [IssueId::Forgejo(CLOSED)]);
}

#[test]
fn gitlab_lists_the_closed_ones_among_the_issues_asked_about() {
    // Setup
    let listed = |_: &RecordedRequest| MockResponse::json(200, json!([{ "iid": CLOSED }]).to_string());
    let server = MockHttpServer::with_handler(listed).expect("server");
    let gitlab = GitLabAdapter::with_api_base(repo(), server.base_url(), "tok");

    // Execute
    let closed = closed_among(&gitlab, IssueId::GitLab);

    // Assert
    assert_eq!(closed, [IssueId::GitLab(CLOSED)]);
    let paths: Vec<String> = server.requests().into_iter().map(|request| request.path).collect();
    let query = "state=closed&iids[]=7&iids[]=8&iids[]=9&iids[]=99&per_page=100";
    assert_eq!(paths, [format!("/projects/acme%2Fapp/issues?{query}")]);
}

fn linear(server: &MockHttpServer) -> LinearAdapter {
    let config = ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n").expect("manifest");
    let auth = LinearAuth::ApiKey("lin_key".to_owned());
    LinearAdapter::with_graphql_url(auth, server.base_url(), config.tracker.states)
        .with_team_key(Some("OPS".to_owned()))
}

#[test]
fn linear_asks_for_completed_and_canceled_issues_and_leaves_out_another_teams() {
    // Setup
    let nodes = json!([{ "identifier": "OPS-8" }, { "identifier": "WEB-7" }]);
    let answer = json!({ "data": { "issues": { "nodes": nodes } } }).to_string();
    let server = MockHttpServer::with_handler(move |_| MockResponse::json(200, answer.clone())).expect("server");

    // Execute
    let closed = closed_among(&linear(&server), |number| IssueId::Linear(format!("OPS-{number}")));

    // Assert
    assert_eq!(closed, [IssueId::Linear("OPS-8".to_owned())]);
    let asked = server.requests().pop().expect("a request").body;
    let asked: Value = serde_json::from_str(&asked).expect("GraphQL body");
    let filter = &asked["variables"]["filter"];
    assert_eq!(filter["state"], json!({ "type": { "in": ["completed", "canceled"] } }));
    assert_eq!(filter["team"], json!({ "key": { "eq": "OPS" } }));
}

#[test]
fn a_deleted_github_issue_keeps_no_other_issue_from_its_answer() {
    // Setup
    let gone = |request: &RecordedRequest| match request.path.rsplit('/').next() {
        Some("7") => MockResponse::json(410, json!({ "message": "This issue was deleted" }).to_string()),
        _ => one_issue(request),
    };
    let server = MockHttpServer::with_handler(gone).expect("server");
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");

    // Execute
    let closed = closed_among(&github, IssueId::GitHub);

    // Assert
    assert_eq!(closed, [IssueId::GitHub(CLOSED)]);
}

#[test]
fn linear_leaves_out_an_identifier_whose_number_is_too_large_for_an_issue() {
    // Setup
    let answer = json!({ "data": { "issues": { "nodes": [{ "identifier": "OPS-8" }] } } }).to_string();
    let server = MockHttpServer::with_handler(move |_| MockResponse::json(200, answer.clone())).expect("server");
    let asked = ["OPS-8", "OPS-99999999999999999999999"].map(|id| IssueId::Linear(id.to_owned())).into();

    // Execute
    let closed = linear(&server).closed_issues_among(&asked).expect("closed issues");

    // Assert
    assert_eq!(closed, BTreeSet::from([IssueId::Linear("OPS-8".to_owned())]));
}

#[test]
fn a_tracker_asked_about_no_issue_sends_no_request() {
    // Setup
    let server = MockHttpServer::with_handler(one_issue).expect("server");
    let base = server.base_url();
    let trackers: [Box<dyn IssueTracker>; 4] = [
        Box::new(GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok")),
        Box::new(GitLabAdapter::with_api_base(repo(), &base, "tok")),
        Box::new(StagedForgejoTracker::new(ForgejoAdapter::new(repo(), &base, "tok"), Arc::new(Stages::default()))),
        Box::new(linear(&server)),
    ];

    // Execute
    let closed = trackers.map(|tracker| tracker.closed_issues_among(&BTreeSet::new()).expect("closed issues"));

    // Assert
    assert!(closed.iter().all(BTreeSet::is_empty));
    assert!(server.requests().is_empty());
}
