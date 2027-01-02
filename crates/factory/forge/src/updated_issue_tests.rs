//! What each tracker lists as updated since a time.

use std::sync::Arc;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::ports::{IssueId, IssueState, IssueTracker, RepoId, TrackedIssue};
use egregore_test_support::http::{MockHttpServer, MockResponse};
use serde_json::{Value, json};

use crate::forgejo::{ForgejoAdapter, StagedForgejoTracker};
use crate::github::GitHubAdapter;
use crate::gitlab::GitLabAdapter;
use crate::linear::{LinearAdapter, LinearAuth};
use crate::round_trip_tests::Stages;

/// 2026-12-22T20:00:00Z.
const SINCE: u64 = 1_797_969_600;

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn answering(body: &Value) -> MockHttpServer {
    let body = body.to_string();
    MockHttpServer::with_handler(move |_| MockResponse::json(200, body.clone())).expect("server")
}

/// Returns the issue numbered 7 that every tracker below lists: closed one minute after `SINCE`, and opened an hour
/// before it.
fn closed(id: IssueId) -> TrackedIssue {
    TrackedIssue {
        id,
        title: "Load the manifest".to_owned(),
        state: IssueState::Closed,
        opened_at: SINCE - 3_600,
        closed_at: Some(SINCE + 60),
        updated_at: SINCE + 60,
    }
}

fn numbered(number_field: &str, state: &str) -> Value {
    json!({ number_field: 7, "title": "Load the manifest", "state": state, "created_at": "2026-12-22T19:00:00Z",
            "closed_at": "2026-12-22T20:01:00Z", "updated_at": "2026-12-22T20:01:00Z" })
}

/// Returns the variables of the last GraphQL request.
fn variables(server: &MockHttpServer) -> Value {
    let body = server.requests().pop().expect("a request").body;
    serde_json::from_str::<Value>(&body).expect("GraphQL body")["variables"].clone()
}

fn last_path(server: &MockHttpServer) -> String {
    server.requests().pop().expect("a request").path
}

#[test]
fn github_lists_an_issue_closed_after_the_time_and_every_issue_without_one() {
    // Setup
    let node = json!({ "number": 7, "title": "Load the manifest", "state": "CLOSED",
                       "createdAt": "2026-12-22T19:00:00Z", "closedAt": "2026-12-22T20:01:00Z",
                       "updatedAt": "2026-12-22T20:01:00Z" });
    let page = json!({ "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [node] });
    let server = answering(&json!({ "data": { "repository": { "issues": page } } }));
    let github = GitHubAdapter::with_urls(repo(), server.base_url(), server.base_url(), "tok");

    // Execute
    let issues = github.list_issues_updated_since(Some(SINCE)).expect("issues");
    let asked = variables(&server);
    github.list_issues_updated_since(None).expect("every issue");
    let asked_for_all = variables(&server);

    // Assert
    assert_eq!(issues, [closed(IssueId::GitHub(7))]);
    assert_eq!(asked["filter"], json!({ "since": "2026-12-22T20:00:00Z" }));
    assert_eq!(asked_for_all["filter"], Value::Null);
}

#[test]
fn gitlab_lists_an_issue_closed_after_the_time_and_every_issue_without_one() {
    // Setup
    let server = answering(&json!([numbered("iid", "closed")]));
    let gitlab = GitLabAdapter::with_api_base(repo(), server.base_url(), "tok");

    // Execute
    let issues = gitlab.list_issues_updated_since(Some(SINCE)).expect("issues");
    let asked = last_path(&server);
    gitlab.list_issues_updated_since(None).expect("every issue");
    let asked_for_all = last_path(&server);

    // Assert
    assert_eq!(issues, [closed(IssueId::GitLab(7))]);
    assert!(asked.contains("/issues?scope=all&state=all&updated_after=2026-12-22T20"), "{asked}");
    assert!(!asked_for_all.contains("updated_after"), "{asked_for_all}");
}

#[test]
fn forgejo_lists_an_issue_closed_after_the_time_and_leaves_out_a_pull_request() {
    // Setup
    let mut pull_request = numbered("number", "closed");
    pull_request["number"] = json!(8);
    pull_request["pull_request"] = json!({ "merged": true });
    let server = answering(&json!([numbered("number", "closed"), pull_request]));
    let adapter = ForgejoAdapter::new(repo(), server.base_url(), "tok");
    let forgejo = StagedForgejoTracker::new(adapter, Arc::new(Stages::default()));

    // Execute
    let issues = forgejo.list_issues_updated_since(Some(SINCE)).expect("issues");
    let asked = last_path(&server);
    forgejo.list_issues_updated_since(None).expect("every issue");
    let asked_for_all = last_path(&server);

    // Assert
    assert_eq!(issues, [closed(IssueId::Forgejo(7))]);
    assert!(asked.contains("/issues?state=all&type=issues&since=2026-12-22T20"), "{asked}");
    assert!(!asked_for_all.contains("since"), "{asked_for_all}");
}

#[test]
fn linear_lists_a_canceled_issue_and_a_duplicate_as_closed_and_a_started_one_as_open() {
    // Setup
    let node = |identifier: &str, state: &str, canceled_at: Value| {
        json!({ "identifier": identifier, "title": "Load the manifest", "state": { "name": state, "type": state },
                "createdAt": "2026-12-22T19:00:00.120Z", "completedAt": null, "canceledAt": canceled_at,
                "updatedAt": "2026-12-22T20:01:00.500Z" })
    };
    let nodes = [
        node("OPS-7", "canceled", json!("2026-12-22T20:01:00.400Z")),
        node("OPS-8", "started", Value::Null),
        node("OPS-9", "duplicate", json!("2026-12-22T20:01:00.400Z")),
    ];
    let page = json!({ "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": nodes });
    let server = answering(&json!({ "data": { "issues": page } }));
    let config = ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n").expect("manifest");
    let auth = LinearAuth::ApiKey("lin_key".to_owned());
    let linear = LinearAdapter::with_graphql_url(auth, server.base_url(), config.tracker.states)
        .with_team_key(Some("OPS".to_owned()));

    // Execute
    let issues = linear.list_issues_updated_since(Some(SINCE)).expect("issues");
    let asked = variables(&server);
    linear.list_issues_updated_since(None).expect("every issue");
    let asked_for_all = variables(&server);

    // Assert
    let started =
        TrackedIssue { state: IssueState::Open, closed_at: None, ..closed(IssueId::Linear("OPS-8".to_owned())) };
    let canceled = |id: &str| closed(IssueId::Linear(id.to_owned()));
    assert_eq!(issues, [canceled("OPS-7"), started, canceled("OPS-9")]);
    let team = json!({ "key": { "eq": "OPS" } });
    assert_eq!(asked["filter"], json!({ "team": team, "updatedAt": { "gte": "2026-12-22T20:00:00Z" } }));
    assert_eq!(asked_for_all["filter"], json!({ "team": team }));
}
