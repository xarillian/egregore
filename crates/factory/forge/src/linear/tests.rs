use egregore_factory_rules::config::{LinearStates, TrackerConfig};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::labels::Priority;
use egregore_factory_rules::ports::{FinishedIssues, IssueDraft, IssueId, IssueTracker as _};
use egregore_factory_rules::triage::issue_rules::IssueType;
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};
use serde_json::{Value, json};

use super::types::{Nodes, RawTeam, RawWorkflowState};
use super::{LinearAdapter, LinearAuth};

/// Builds the team `OPS` from `(id, name, type)` states.
fn team(states: &[(&str, &str, &str)]) -> RawTeam {
    let nodes = states
        .iter()
        .map(|(id, name, kind)| RawWorkflowState {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            kind: (*kind).to_owned(),
        })
        .collect();
    RawTeam { id: "team-ops".to_owned(), key: "OPS".to_owned(), states: Nodes { nodes } }
}

/// Picks the unqueued state of `team` for a project that triages from `Inbox` and holds unready issues in `Todo`.
fn unqueued_state(team: &RawTeam) -> Result<String> {
    let states = LinearStates { triage: "Inbox".to_owned(), not_ready: "Todo".to_owned(), ..LinearStates::default() };
    LinearAdapter::new(LinearAuth::ApiKey("lin_key".to_owned()), states).unqueued_state_id(team).map(str::to_owned)
}

#[test]
fn a_new_issue_waits_in_the_not_ready_state_before_any_backlog_state() {
    // Setup
    let team = team(&[("st-icebox", "Icebox", "backlog"), ("st-todo", "Todo", "unstarted")]);

    // Execute
    let state = unqueued_state(&team).expect("state");

    // Assert
    assert_eq!(state, "st-todo");
}

#[test]
fn without_a_not_ready_state_a_new_issue_waits_in_a_backlog_state_no_stage_uses() {
    // Setup
    let team =
        team(&[("st-doing", "Doing", "started"), ("st-inbox", "Inbox", "backlog"), ("st-icebox", "Icebox", "backlog")]);

    // Execute
    let state = unqueued_state(&team).expect("state");

    // Assert
    assert_eq!(state, "st-icebox");
}

#[test]
fn a_team_with_no_unqueued_state_is_an_error_naming_the_setting() {
    // Setup
    let team = team(&[("st-doing", "Doing", "started"), ("st-inbox", "Inbox", "backlog")]);

    // Execute
    let err = unqueued_state(&team).expect_err("no state");

    // Assert
    assert!(err.to_string().contains("Linear team `OPS` has no `Todo` state"), "{err}");
    assert!(err.to_string().contains("tracker.not_ready_state"), "{err}");
}

fn adapter(server: &MockHttpServer) -> LinearAdapter {
    LinearAdapter::with_graphql_url(
        LinearAuth::ApiKey("lin_key".to_owned()),
        server.base_url(),
        LinearStates::default(),
    )
    .with_tracker(&TrackerConfig { team_key: Some("OPS".to_owned()), ..TrackerConfig::default() })
}

fn variables(request: &RecordedRequest) -> Value {
    serde_json::from_str::<Value>(&request.body).expect("GraphQL request")["variables"].clone()
}

#[test]
fn every_page_of_open_issues_is_listed_and_a_canceled_blocker_no_longer_blocks() {
    // Setup
    let blocker = |key: &str, state: &str| json!({ "type": "blocks", "issue": { "identifier": key, "state": { "type": state } } });
    let page = move |key: &str, next: Option<&str>| {
        json!({ "data": { "issues": {
            "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
            "nodes": [{
                "identifier": key, "title": "Work", "priority": 2, "createdAt": "2026-12-02T00:00:00Z",
                "branchName": "work", "history": { "nodes": [] }, "state": { "name": LinearStates::default().ready }, "labels": { "nodes": [] },
                "inverseRelations": { "nodes": [
                    blocker("OPS-7", "canceled"), blocker("OPS-8", "completed"), blocker("OPS-9", "started")
                ] }
            }]
        } } })
        .to_string()
    };
    let server = MockHttpServer::with_handler(move |request| match variables(request)["after"].as_str() {
        None => MockResponse::json(200, page("OPS-1", Some("cursor-1"))),
        Some("cursor-1") => MockResponse::json(200, page("OPS-2", None)),
        Some(other) => MockResponse::text(404, other),
    })
    .expect("linear");

    // Execute
    let issues = adapter(&server).list_open_issues().expect("issues");

    // Assert
    let listed: Vec<(IssueId, Vec<String>)> =
        issues.into_iter().map(|issue| (issue.issue_id, issue.open_blockers)).collect();
    let open = vec!["OPS-9".to_owned()];
    assert_eq!(
        listed,
        [(IssueId::Linear("OPS-1".to_owned()), open.clone()), (IssueId::Linear("OPS-2".to_owned()), open)]
    );
}

#[test]
fn a_new_issue_carries_its_labels_and_type_and_a_missing_label_is_created() {
    // Setup
    let server = MockHttpServer::with_handler(|request| {
        let data = if request.body.contains("teams(filter") {
            json!({ "teams": { "nodes": [{ "id": "team-ops", "key": "OPS", "states": { "nodes": [
                { "id": "st-todo", "name": "Todo", "type": "unstarted" }
            ] } }] } })
        } else if request.body.contains("issueLabels(filter") {
            let known = variables(request)["name"] == "Bug";
            let elsewhere = json!({ "id": "label-elsewhere", "team": { "id": "team-other" } });
            let own = json!({ "id": "label-bug", "team": { "id": "team-ops" } });
            let nodes = if known { json!([elsewhere, own]) } else { json!([elsewhere]) };
            json!({ "issueLabels": { "nodes": nodes } })
        } else if request.body.contains("issueLabelCreate") {
            json!({ "issueLabelCreate": { "success": true, "issueLabel": { "id": "label-new" } } })
        } else {
            json!({ "issueCreate": { "success": true, "issue": { "identifier": "OPS-12" } } })
        };
        MockResponse::json(200, json!({ "data": data }).to_string())
    })
    .expect("linear");
    let draft = IssueDraft {
        title: "Broken".to_owned(),
        body: "It is.".to_owned(),
        priority: Priority::P1,
        issue_type: Some(IssueType::Bug),
        labels: vec!["snag:repair".to_owned()],
        ready_for_triage: true,
    };

    // Execute
    adapter(&server).create_issue(&draft).expect("create");

    // Assert
    let sent =
        |name: &str| variables(server.requests().iter().find(|request| request.body.contains(name)).expect(name));
    assert_eq!(sent("issueCreate")["labelIds"], json!(["label-bug", "label-new"]));
    assert_eq!(sent("issueLabelCreate")["input"]["name"], "snag:repair");
}

#[test]
fn every_page_of_issues_is_graphed() {
    // Setup
    let page = |key: &str, next: Option<&str>| {
        json!({ "data": { "issues": {
            "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
            "nodes": [{
                "identifier": key, "title": "Work", "url": "https://linear.example/1",
                "state": { "name": "Todo", "type": "unstarted" }, "project": null, "team": { "key": "OPS" },
                "inverseRelations": { "nodes": [] }
            }]
        } } })
        .to_string()
    };
    let server = MockHttpServer::with_handler(move |request| {
        let next_page = variables(request)["after"] == "cursor-1";
        MockResponse::json(200, if next_page { page("OPS-2", None) } else { page("OPS-1", Some("cursor-1")) })
    })
    .expect("linear");

    // Execute
    let graphed = adapter(&server).list_blocking_relations(FinishedIssues::Blocking).expect("issues");

    // Assert
    assert_eq!(graphed.into_iter().map(|issue| issue.key).collect::<Vec<_>>(), ["OPS-1", "OPS-2"]);
}
