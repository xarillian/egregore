//! How each tracker adapter reads the state of the issues the operator mentioned.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::ports::{IssueId, IssueState, IssueTracker, RepoId};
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
const TRANSFERRED: u64 = 10;
const UNKNOWN: u64 = 99;

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn states_among(tracker: &dyn IssueTracker, issue: impl Fn(u64) -> IssueId) -> BTreeMap<IssueId, IssueState> {
    let asked = [OPEN, CLOSED, PULL_REQUEST, UNKNOWN].map(issue).into();
    tracker.issue_states_among(&asked).expect("issue states")
}

fn open_and_closed(issue: impl Fn(u64) -> IssueId) -> BTreeMap<IssueId, IssueState> {
    BTreeMap::from([(issue(OPEN), IssueState::Open), (issue(CLOSED), IssueState::Closed)])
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
fn github_reads_an_open_and_a_closed_issue_and_leaves_out_a_pull_request_and_an_unknown_number() {
    // Setup
    let server = MockHttpServer::with_handler(one_issue).expect("server");
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");

    // Execute
    let states = states_among(&github, IssueId::GitHub);

    // Assert
    assert_eq!(states, open_and_closed(IssueId::GitHub));
}

#[test]
fn github_leaves_out_an_issue_that_was_transferred_to_another_repository() {
    // Setup
    // GitHub redirects the old number, and the answer is the issue at its new number.
    let moved = json!({ "number": 3, "state": "open" }).to_string();
    let server = MockHttpServer::with_responses([MockResponse::json(200, moved)]).expect("server");
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");

    // Execute
    let states = github.issue_states_among(&BTreeSet::from([IssueId::GitHub(TRANSFERRED)])).expect("issue states");

    // Assert
    assert_eq!(states, BTreeMap::new());
}

#[test]
fn forgejo_reads_an_open_and_a_closed_issue_and_leaves_out_a_pull_request_and_an_unknown_number() {
    // Setup
    let server = MockHttpServer::with_handler(one_issue).expect("server");
    let forgejo = ForgejoAdapter::new(repo(), server.base_url(), "tok");

    // Execute
    let states = states_among(&StagedForgejoTracker::new(forgejo, Arc::new(Stages::default())), IssueId::Forgejo);

    // Assert
    assert_eq!(states, open_and_closed(IssueId::Forgejo));
}

#[test]
fn gitlab_lists_the_issues_asked_about_in_any_state_and_leaves_out_an_unknown_number() {
    // Setup
    let issues = json!([{ "iid": OPEN, "state": "opened" }, { "iid": CLOSED, "state": "closed" }]);
    let listed = move |_: &RecordedRequest| MockResponse::json(200, issues.to_string());
    let server = MockHttpServer::with_handler(listed).expect("server");
    let gitlab = GitLabAdapter::with_api_base(repo(), server.base_url(), "tok");

    // Execute
    let states = states_among(&gitlab, IssueId::GitLab);

    // Assert
    assert_eq!(states, open_and_closed(IssueId::GitLab));
    let paths: Vec<String> = server.requests().into_iter().map(|request| request.path).collect();
    let query = "state=all&iids[]=7&iids[]=8&iids[]=9&iids[]=99&per_page=100&page=1";
    assert_eq!(paths, [format!("/projects/acme%2Fapp/issues?{query}")]);
}

fn linear(server: &MockHttpServer) -> LinearAdapter {
    let config = ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n").expect("manifest");
    let auth = LinearAuth::ApiKey("lin_key".to_owned());
    LinearAdapter::with_graphql_url(auth, server.base_url(), config.tracker.states)
        .with_team_key(Some("OPS".to_owned()))
}

/// Returns Linear's answer that lists `issues` by identifier and workflow state type.
fn linear_answer(issues: &[(&str, &str)]) -> String {
    let node = |(identifier, kind): &(&str, &str)| json!({ "identifier": identifier, "state": { "name": "Any", "type": kind } });
    let nodes: Vec<Value> = issues.iter().map(node).collect();
    let page_info = json!({ "hasNextPage": false, "endCursor": null });
    json!({ "data": { "issues": { "pageInfo": page_info, "nodes": nodes } } }).to_string()
}

#[test]
fn linear_reads_finished_and_archived_issues_as_closed_and_leaves_out_another_teams() {
    // Setup
    let answer = linear_answer(&[
        ("OPS-7", "started"),
        ("OPS-8", "completed"),
        ("OPS-9", "canceled"),
        ("OPS-99", "duplicate"),
        ("WEB-7", "started"),
    ]);
    let server = MockHttpServer::with_handler(move |_| MockResponse::json(200, answer.clone())).expect("server");

    // Execute
    let ops = |number: u64| IssueId::Linear(format!("OPS-{number}"));
    let states = states_among(&linear(&server), ops);

    // Assert
    let finished = [CLOSED, PULL_REQUEST, UNKNOWN].map(|number| (ops(number), IssueState::Closed));
    assert_eq!(states, finished.into_iter().chain([(ops(OPEN), IssueState::Open)]).collect());
    let asked = server.requests().pop().expect("a request").body;
    let asked: Value = serde_json::from_str(&asked).expect("GraphQL body");
    let filter = json!({ "team": { "key": { "eq": "OPS" } }, "number": { "in": [7, 8, 9, 99] } });
    assert_eq!(asked["variables"]["filter"], filter);
    assert!(asked["query"].as_str().is_some_and(|query| query.contains("includeArchived: true")));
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
    let states = states_among(&github, IssueId::GitHub);

    // Assert
    assert_eq!(states, BTreeMap::from([(IssueId::GitHub(CLOSED), IssueState::Closed)]));
}

#[test]
fn linear_leaves_out_an_identifier_whose_number_is_too_large_for_an_issue() {
    // Setup
    let answer = linear_answer(&[("OPS-8", "completed")]);
    let server = MockHttpServer::with_handler(move |_| MockResponse::json(200, answer.clone())).expect("server");
    let asked = ["OPS-8", "OPS-99999999999999999999999"].map(|id| IssueId::Linear(id.to_owned())).into();

    // Execute
    let states = linear(&server).issue_states_among(&asked).expect("issue states");

    // Assert
    assert_eq!(states, BTreeMap::from([(IssueId::Linear("OPS-8".to_owned()), IssueState::Closed)]));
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
    let states = trackers.map(|tracker| tracker.issue_states_among(&BTreeSet::new()).expect("issue states"));

    // Assert
    assert!(states.iter().all(BTreeMap::is_empty));
    assert!(server.requests().is_empty());
}
