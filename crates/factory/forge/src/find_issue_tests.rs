//! What each tracker adapter reads of issues that the operator named, and what a claim leaves on one at any stage.

use std::sync::Arc;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::ports::{IssueId, IssueTracker, RepoId, StageStore as _};
use egregore_factory_rules::queue::QueueFilter;
use egregore_factory_rules::stage::Stage;
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};
use serde_json::{Value, json};

use crate::forgejo::{ForgejoAdapter, StagedForgejoTracker};
use crate::github::GitHubAdapter;
use crate::gitlab::GitLabAdapter;
use crate::linear::{LinearAdapter, LinearAuth};
use crate::round_trip_tests::Stages;

const UNSTAGED: u64 = 7;
const SENT_BACK: u64 = 8;
const CLOSED: u64 = 9;

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

/// Returns a filter that none of the served issues matches.
fn filter(tracker: &str) -> QueueFilter {
    let manifest = format!("[tracker]\nkind = \"{tracker}\"\nteam_key = \"OPS\"\n[queue]\nlabels = [\"agent\"]\n");
    ProjectConfig::parse(&manifest).expect("manifest").queue_filter()
}

/// Returns the number, the stage, and whether the tracker has a stage for each issue found.
fn found(tracker: &dyn IssueTracker, issue: impl Fn(u64) -> IssueId) -> Vec<(IssueId, Stage, bool)> {
    let asked = [UNSTAGED, SENT_BACK, CLOSED].map(issue).into();
    let found = tracker.find_issues(&asked).expect("issues");
    let read = |issue: egregore_factory_rules::daemon::QueuedIssue| {
        let is_staged = !found.unstaged.contains(&issue.issue_id);
        (issue.issue_id, issue.stage, is_staged)
    };
    found.issues.into_iter().map(read).collect()
}

fn number_in(path: &str) -> u64 {
    path.split('/').find_map(|part| part.parse().ok()).unwrap_or_default()
}

fn state_of(number: u64) -> &'static str {
    if number == CLOSED { "closed" } else { "open" }
}

/// Returns the names of the labels that each write to `server` removes.
fn removed_labels(server: &MockHttpServer) -> Vec<String> {
    let removed = server.requests().into_iter().flat_map(|request| match request.method.as_str() {
        "DELETE" => request.path.rsplit('/').next().map(str::to_owned).into_iter().collect::<Vec<_>>(),
        "PUT" => {
            let body: Value = serde_json::from_str(&request.body).expect("JSON body");
            body["remove_labels"].as_str().unwrap_or_default().split(',').map(str::to_owned).collect()
        }
        _ => Vec::new(),
    });
    removed.collect()
}

fn github(request: &RecordedRequest) -> MockResponse {
    if request.path != "/graphql" {
        let number = number_in(&request.path);
        return MockResponse::json(200, json!({ "number": number, "state": state_of(number) }).to_string());
    }
    let body: Value = serde_json::from_str(&request.body).expect("GraphQL body");
    let number = body["variables"]["number"].as_u64().unwrap_or(UNSTAGED);
    let label = (number == SENT_BACK).then(|| json!({ "name": "egregore:under-specified" }));
    let issue = json!({
        "id": "I_1", "number": number, "title": "Fix it", "createdAt": "2026-12-02T00:00:00Z",
        "status": { "name": "Backlog" }, "labels": { "nodes": label.into_iter().collect::<Vec<_>>() },
        "blockedBy": { "nodes": [] }
    });
    let statuses = json!({ "nodes": [
        { "id": "S_1", "name": "In progress" }, { "id": "S_2", "name": "Todo" }
    ] });
    let data = json!({ "data": { "repository": { "issue": issue, "planningStatuses": statuses } } });
    MockResponse::json(200, data.to_string())
}

#[test]
fn github_finds_open_issues_outside_the_filter_and_says_which_have_no_stage() {
    // Setup
    let server = MockHttpServer::with_handler(github).expect("server");
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok")
        .with_queue(filter("github"), "austin");

    // Execute
    let found = found(&github, IssueId::GitHub);

    // Assert
    let expected =
        [(IssueId::GitHub(UNSTAGED), Stage::Triage, false), (IssueId::GitHub(SENT_BACK), Stage::UnderSpecified, true)];
    assert_eq!(found, expected);
}

#[test]
fn github_drops_the_under_specified_label_when_it_claims_an_issue_or_offers_it_for_triage() {
    // Setup
    let server = MockHttpServer::with_handler(github).expect("server");
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");

    // Execute
    github.claim_issue(&IssueId::GitHub(SENT_BACK)).expect("claim");
    github.set_stage(&IssueId::GitHub(SENT_BACK), Stage::Triage).expect("offer");

    // Assert
    assert_eq!(removed_labels(&server), ["egregore%3Aunder-specified", "egregore%3Aunder-specified"]);
}

fn gitlab(request: &RecordedRequest) -> MockResponse {
    if !request.path.contains("iids[]") {
        return MockResponse::json(200, "[]");
    }
    let issue = |iid: u64, labels: &[&str]| json!({ "iid": iid, "title": "Fix it", "labels": labels, "created_at": "2026-12-02T00:00:00Z" });
    let open = json!([issue(UNSTAGED, &[]), issue(SENT_BACK, &["egregore:under-specified"])]);
    MockResponse::json(200, open.to_string())
}

#[test]
fn gitlab_finds_open_issues_outside_the_filter_and_says_which_have_no_stage() {
    // Setup
    let server = MockHttpServer::with_handler(gitlab).expect("server");
    let gitlab = GitLabAdapter::with_api_base(repo(), server.base_url(), "tok").with_queue(filter("gitlab"), "austin");

    // Execute
    let found = found(&gitlab, IssueId::GitLab);

    // Assert
    let expected =
        [(IssueId::GitLab(UNSTAGED), Stage::Triage, false), (IssueId::GitLab(SENT_BACK), Stage::UnderSpecified, true)];
    assert_eq!(found, expected);
    let query =
        format!("/projects/acme%2Fapp/issues?state=opened&iids[]={UNSTAGED}&iids[]=8&iids[]=9&per_page=100&page=1");
    assert!(server.requests().iter().any(|request| request.path == query));
}

#[test]
fn gitlab_drops_every_other_stage_label_when_it_claims_an_issue() {
    // Setup
    let server = MockHttpServer::with_handler(|_| MockResponse::json(200, "{}")).expect("server");
    let gitlab = GitLabAdapter::with_api_base(repo(), server.base_url(), "tok");

    // Execute
    gitlab.claim_issue(&IssueId::GitLab(SENT_BACK)).expect("claim");

    // Assert
    assert_eq!(removed_labels(&server), ["egregore:triage", "egregore:under-specified", "egregore:implementation"]);
}

#[test]
fn linear_finds_open_issues_outside_the_filter_and_says_which_have_no_stage() {
    // Setup
    let states = ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n")
        .expect("manifest")
        .tracker
        .states
        .clone();
    let not_ready = states.not_ready.clone();
    let server = MockHttpServer::with_handler(move |_| {
        let issue = |identifier: &str, state: &str| {
            json!({
                "identifier": identifier, "title": "Fix it", "priority": 2, "createdAt": "2026-12-02T00:00:00Z",
                "branchName": "ops-7", "state": { "name": state }, "labels": { "nodes": [] },
                "inverseRelations": { "nodes": [] }
            })
        };
        let nodes = json!([issue("OPS-7", "Someday"), issue("WEB-7", "Someday"), issue("OPS-8", &not_ready)]);
        MockResponse::json(200, json!({ "data": { "issues": { "nodes": nodes } } }).to_string())
    })
    .expect("server");
    let linear = LinearAdapter::with_graphql_url(LinearAuth::ApiKey("key".to_owned()), server.base_url(), states)
        .with_queue(filter("linear"))
        .with_team_key(Some("OPS".to_owned()));
    let issue = |number: u64| IssueId::Linear(format!("OPS-{number}"));

    // Execute
    let found = found(&linear, issue);

    // Assert
    assert_eq!(found, [(issue(UNSTAGED), Stage::Triage, false), (issue(SENT_BACK), Stage::UnderSpecified, true)]);
    let asked: Value = serde_json::from_str(&server.requests()[0].body).expect("GraphQL body");
    let filter = &asked["variables"]["filter"];
    assert_eq!(filter["number"], json!({ "in": [UNSTAGED, SENT_BACK, CLOSED] }));
    assert_eq!(filter["state"], json!({ "type": { "nin": ["completed", "canceled"] } }));
}

#[test]
fn forgejo_finds_open_issues_outside_the_filter_at_the_stage_the_ledger_has() {
    // Setup
    let server = MockHttpServer::with_handler(|request| {
        if request.path.contains("/dependencies") {
            return MockResponse::json(200, "[]");
        }
        let number = number_in(&request.path);
        let issue = json!({
            "number": number, "title": "Fix it", "state": state_of(number), "created_at": "2026-12-02T00:00:00Z"
        });
        MockResponse::json(200, issue.to_string())
    })
    .expect("server");
    let stages = Arc::new(Stages::default());
    stages.set_stage(&repo(), &IssueId::Forgejo(SENT_BACK), Stage::UnderSpecified).expect("stage");
    let forgejo = ForgejoAdapter::new(repo(), server.base_url(), "tok").with_queue(filter("github"), "austin");

    // Execute
    let found = found(&StagedForgejoTracker::new(forgejo, stages), IssueId::Forgejo);

    // Assert
    let expected =
        [(IssueId::Forgejo(UNSTAGED), Stage::Triage, true), (IssueId::Forgejo(SENT_BACK), Stage::UnderSpecified, true)];
    assert_eq!(found, expected);
}
