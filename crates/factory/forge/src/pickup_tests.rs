//! How each tracker adapter asks which issues pass `[pickup]`, and what it takes from the answer.

use std::collections::BTreeSet;
use std::sync::Arc;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::pickup::PickupFilter;
use egregore_factory_rules::ports::{IssueId, IssueTracker, RepoId, StageStore};
use egregore_factory_rules::stage::Stage;
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};
use serde_json::{Value, json};

use crate::forgejo::{ForgejoAdapter, StagedForgejoTracker};
use crate::github::GitHubAdapter;
use crate::gitlab::GitLabAdapter;
use crate::linear::{LinearAdapter, LinearAuth};
use crate::round_trip_tests::Stages;

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn filter(tracker: &str, pickup: &str) -> PickupFilter {
    let manifest = format!("[tracker]\nkind = \"{tracker}\"\nteam_key = \"OPS\"\n[pickup]\n{pickup}\n");
    ProjectConfig::parse(&manifest).expect("manifest").pickup_filter()
}

fn serving(answer: impl Fn(&RecordedRequest) -> Value + Send + Sync + 'static) -> MockHttpServer {
    MockHttpServer::with_handler(move |request| MockResponse::json(200, answer(request).to_string())).expect("server")
}

fn variables(request: &RecordedRequest) -> Value {
    let body: Value = serde_json::from_str(&request.body).expect("GraphQL body");
    body["variables"].clone()
}

fn asked(tracker: &dyn IssueTracker, issues: impl IntoIterator<Item = IssueId>) -> Vec<IssueId> {
    let passing = tracker.issues_passing_pickup(&issues.into_iter().collect()).expect("issues that pass the filter");
    passing.into_iter().collect()
}

/// Serves three pages of alice's issues and one page of unassigned ones.
fn github_pages(request: &RecordedRequest) -> Value {
    let variables = variables(request);
    let unassigned = variables["search"].as_str().is_some_and(|search| search.contains("no:assignee"));
    let (numbers, next) = match (unassigned, variables["after"].as_str()) {
        (true, _) => (vec![9], None),
        (false, None) => (vec![1, 2], Some("page-2")),
        (false, Some("page-2")) => (vec![7], Some("page-3")),
        (false, Some(_)) => (vec![8], None),
    };
    json!({ "data": { "search": {
        "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
        "nodes": numbers.into_iter().map(|number| json!({ "number": number })).collect::<Vec<_>>()
    } } })
}

#[test]
fn github_reads_the_pages_of_each_assignees_search_until_it_has_found_every_issue_asked_about() {
    // Setup
    let ask = |numbers: &[u64]| {
        let server = serving(github_pages);
        let base = server.base_url();
        let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok")
            .with_pickup(filter("github", "assignee = [\"alice\", \"@none\"]\nlabels = [\"agent\"]"), "austin");
        let passing = asked(&github, numbers.iter().copied().map(IssueId::GitHub));
        let pages = server.requests().into_iter().map(|request| variables(&request)).map(|page| {
            let search = page["search"].as_str().unwrap_or_default().to_owned();
            (search, page["after"].as_str().map(str::to_owned))
        });
        (passing, pages.collect::<Vec<_>>())
    };

    // Execute
    let (found, pages_to_found) = ask(&[7]);
    let (some_found, every_page) = ask(&[7, 9, 12]);

    // Assert
    let page = |assignee: &str, after: Option<&str>| {
        (format!("repo:acme/app is:issue is:open {assignee} label:agent"), after.map(str::to_owned))
    };
    let (first, second) = (page("assignee:alice", None), page("assignee:alice", Some("page-2")));
    assert_eq!((found, pages_to_found), (vec![IssueId::GitHub(7)], vec![first.clone(), second.clone()]));
    assert_eq!(some_found, [IssueId::GitHub(7), IssueId::GitHub(9)]);
    assert_eq!(every_page, [first, second, page("assignee:alice", Some("page-3")), page("no:assignee", None)]);
}

#[test]
fn github_lists_the_open_issues_on_every_page_of_a_search() {
    // Setup
    let server = serving(|request| {
        let (number, next) = if variables(request)["after"] == "page-2" { (8, None) } else { (7, Some("page-2")) };
        json!({ "data": { "search": {
            "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
            "nodes": [{
                "number": number, "title": "Issue", "createdAt": "2026-12-01T00:00:00Z", "status": { "name": "Todo" },
                "labels": { "nodes": [] }, "blockedBy": { "nodes": [] }
            }]
        } } })
    });
    let base = server.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok")
        .with_pickup(filter("github", "assignee = [\"@none\"]"), "austin");

    // Execute
    let listed = github.list_open_issues().expect("open issues");

    // Assert
    let ids: Vec<IssueId> = listed.into_iter().map(|issue| issue.issue_id).collect();
    assert_eq!(ids, [IssueId::GitHub(7), IssueId::GitHub(8)]);
}

#[test]
fn gitlab_asks_for_the_named_issues_at_any_stage_once_for_each_assignee() {
    // Setup
    let server = serving(|request| {
        if request.path.contains("assignee_username=alice") { json!([{ "iid": 7 }]) } else { json!([{ "iid": 9 }]) }
    });
    let gitlab = GitLabAdapter::with_api_base(repo(), server.base_url(), "tok")
        .with_pickup(filter("gitlab", "assignee = [\"alice\", \"@none\"]\nlabels = [\"agent\"]"), "austin");

    // Execute
    let passing = asked(&gitlab, [7, 8, 9].map(IssueId::GitLab));

    // Assert
    assert_eq!(passing, [IssueId::GitLab(7), IssueId::GitLab(9)]);
    let paths: Vec<String> = server.requests().into_iter().map(|request| request.path).collect();
    let query = |assignee: &str| {
        format!(
            "/projects/acme%2Fapp/issues?state=opened&labels=agent&{assignee}&iids[]=7&iids[]=8&iids[]=9&per_page=100"
        )
    };
    assert_eq!(paths, [query("assignee_username=alice"), query("assignee_id=None")]);
}

#[test]
fn gitlab_lists_claimed_issues_without_the_filter_and_the_unclaimed_stages_with_it() {
    // Setup
    let server = serving(|_| json!([]));
    let gitlab = GitLabAdapter::with_api_base(repo(), server.base_url(), "tok")
        .with_pickup(filter("gitlab", "assignee = [\"alice\"]\nlabels = [\"agent\"]"), "austin");

    // Execute
    gitlab.list_open_issues().expect("open issues");

    // Assert
    let queries: BTreeSet<String> = server
        .requests()
        .into_iter()
        .filter_map(|request| Some(request.path.split_once("issues?state=opened&")?.1.to_owned()))
        .collect();
    let unclaimed = ["triage", "under-specified", "implementation"]
        .map(|stage| format!("labels=egregore%3A{stage},agent&assignee_username=alice&per_page=100"));
    let expected = unclaimed.into_iter().chain(["labels=egregore%3Ain-progress&per_page=100".to_owned()]);
    assert_eq!(queries, expected.collect());
}

/// Answers the lookup of the project `Factory`, and any listing with issue 12 of teams `OPS` and `WEB`.
fn linear_team(request: &RecordedRequest) -> Value {
    if variables(request)["name"] == "Factory" {
        return json!({ "data": { "projects": { "nodes": [{ "id": "project-1" }] } } });
    }
    let issue = |identifier: &str| {
        json!({
            "identifier": identifier, "title": "Fix it", "priority": 2, "createdAt": "2026-12-02T00:00:00Z",
            "branchName": "ops-12", "state": { "name": "In Progress" }, "labels": { "nodes": [] },
            "inverseRelations": { "nodes": [] }
        })
    };
    json!({ "data": { "issues": { "nodes": [issue("OPS-12"), issue("WEB-12")] } } })
}

fn linear(server: &MockHttpServer) -> LinearAdapter {
    let config = ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n").expect("manifest");
    let auth = LinearAuth::ApiKey("lin_key".to_owned());
    LinearAdapter::with_graphql_url(auth, server.base_url(), config.tracker.states.clone())
        .with_pickup(filter("linear", "assignee = [\"@none\"]\nproject = \"Factory\""))
}

#[test]
fn linear_asks_for_the_named_issues_of_its_team_and_project_and_keeps_no_other_teams_issue() {
    // Setup
    let server = serving(linear_team);
    let linear = linear(&server).with_team_key(Some("OPS".to_owned()));

    // Execute
    let passing = asked(&linear, ["OPS-12", "OPS-13"].map(|id| IssueId::Linear(id.to_owned())));

    // Assert
    assert_eq!(passing, [IssueId::Linear("OPS-12".to_owned())]);
    let filter = variables(server.requests().last().expect("a listing"))["filter"].clone();
    assert_eq!((&filter["team"], &filter["number"]), (&json!({ "key": { "eq": "OPS" } }), &json!({ "in": [12, 13] })));
    assert_eq!(filter["state"], json!({ "type": { "nin": ["completed", "canceled"] } }));
    let narrowed =
        json!([{ "or": [{ "assignee": { "null": true } }] }, { "project": { "id": { "eq": "project-1" } } }]);
    assert_eq!(filter["and"], narrowed);
}

#[test]
fn linear_lists_the_open_issues_of_its_team_and_narrows_the_unclaimed_ones_to_the_project() {
    // Setup
    let server = serving(linear_team);

    // Execute
    let listed = linear(&server).with_team_key(Some("OPS".to_owned())).list_open_issues().expect("open issues");
    let without_team = linear(&server).with_team_key(None).list_open_issues();

    // Assert
    let ids: Vec<IssueId> = listed.into_iter().map(|issue| issue.issue_id).collect();
    assert!(ids.contains(&IssueId::Linear("OPS-12".to_owned())), "{ids:?}");
    let filter = variables(server.requests().last().expect("a listing"))["filter"].clone();
    assert_eq!(filter["team"], json!({ "key": { "eq": "OPS" } }));
    assert!(filter["or"].to_string().contains("project-1"), "{filter}");
    assert!(without_team.expect_err("no team").to_string().contains("tracker.team_key"));
}

#[test]
fn linear_refuses_an_identifier_without_a_number() {
    let server = serving(linear_team);
    let issue = BTreeSet::from([IssueId::Linear("OPS".to_owned())]);

    let refused = linear(&server).with_team_key(Some("OPS".to_owned())).issues_passing_pickup(&issue);

    assert!(refused.expect_err("no number").to_string().contains("ends in no issue number"));
}

#[test]
fn forgejo_keeps_the_issues_asked_about_that_the_filter_admits_whether_or_not_they_are_claimed() {
    // Setup
    let server = serving(|request| {
        if request.path == "/user" {
            return json!({ "login": "servitor" });
        }
        let issue = |number: u64, label: &str| {
            json!({
                "number": number, "title": "Fix it", "state": "open", "body": "", "created_at": "2026-12-02T00:00:00Z",
                "user": { "login": "bob" }, "labels": [{ "id": 1, "name": label }]
            })
        };
        json!([issue(7, "agent"), issue(8, "other"), issue(9, "agent"), issue(10, "agent")])
    });
    let forgejo = ForgejoAdapter::new(repo(), server.base_url(), "tok")
        .with_pickup(filter("github", "labels = [\"agent\"]"), "austin");

    let stages = Stages::default();
    stages.set_stage(&repo(), &IssueId::Forgejo(7), Stage::InProgress).expect("stage");

    // Execute
    let passing = asked(&StagedForgejoTracker::new(forgejo, Arc::new(stages)), [7, 8, 10].map(IssueId::Forgejo));

    // Assert
    assert_eq!(passing, [IssueId::Forgejo(7), IssueId::Forgejo(10)]);
}

#[test]
fn an_issue_that_two_listed_assignees_hold_counts_once() {
    // Setup
    let both = "assignee = [\"alice\", \"carol\"]";
    let page = json!({ "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [{ "number": 7 }] });
    let on_github = serving(move |_| json!({ "data": { "search": page.clone() } }));
    let on_gitlab = serving(|_| json!([{ "iid": 7 }]));
    let base = on_github.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok")
        .with_pickup(filter("github", both), "austin");
    let gitlab =
        GitLabAdapter::with_api_base(repo(), on_gitlab.base_url(), "tok").with_pickup(filter("gitlab", both), "austin");

    // Execute
    let counts = (github.count_passing_pickup().expect("count"), gitlab.count_passing_pickup().expect("count"));

    // Assert
    assert_eq!(counts, (1, 1));
    assert_eq!((on_github.requests().len(), on_gitlab.requests().len()), (2, 2), "one search for each assignee");
}

#[test]
fn the_choices_come_from_open_issues_alone_and_name_a_github_app_as_a_search_does() {
    // Setup
    let on_github = serving(|_| {
        let issue = |kind: &str, login: &str| json!({ "labels": { "nodes": [] }, "author": { "__typename": kind, "login": login } });
        let nodes =
            json!([issue("Bot", "servitor"), issue("User", "bob"), { "labels": { "nodes": [] }, "author": null }]);
        json!({ "data": { "repository": { "issues": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": nodes } } } })
    });
    let on_gitlab = serving(|_| json!([]));
    let base = on_github.base_url();
    let github = GitHubAdapter::with_urls(repo(), &base, format!("{base}/graphql"), "tok");
    let gitlab = GitLabAdapter::with_api_base(repo(), on_gitlab.base_url(), "tok");

    // Execute
    let choices = github.pickup_choices().expect("choices");
    let none = gitlab.pickup_choices().expect("choices");

    // Assert
    assert_eq!((choices.open, choices.creators), (3, vec!["app/servitor".to_owned(), "bob".to_owned()]));
    assert!(on_github.requests()[0].body.contains("states: OPEN"));
    assert_eq!(none.open, 0);
    assert_eq!(on_gitlab.requests()[0].path, "/projects/acme%2Fapp/issues?state=opened&per_page=100&page=1");
}

/// Serves five open issues and a pull request of a Forgejo repository. Two issues pass the filter
/// `labels = ["agent"], creator = "bob"` with the default assignees.
fn forgejo_issues(request: &RecordedRequest) -> Value {
    if request.path == "/user" {
        return json!({ "login": "servitor" });
    }
    let issue = |number: u64, label: &str, creator: &str, assignee: &str| {
        let assignees = if assignee.is_empty() { json!([]) } else { json!([{ "login": assignee }]) };
        json!({
            "number": number, "title": "Fix it", "state": "open", "body": "", "created_at": "2026-12-02T00:00:00Z",
            "user": { "login": creator }, "labels": [{ "id": 1, "name": label }], "assignees": assignees
        })
    };
    let mut pull_request = issue(11, "review", "dave", "");
    pull_request["pull_request"] = json!({ "merged": false });
    json!([
        issue(7, "agent", "bob", ""),
        issue(8, "other", "bob", "servitor"),
        issue(9, "agent", "carol", ""),
        issue(10, "agent", "bob", "erin"),
        issue(12, "agent", "bob", "servitor"),
        pull_request
    ])
}

#[test]
fn forgejo_counts_the_open_issues_that_the_filter_admits_at_any_stage_and_offers_them_all() {
    // Setup
    let server = serving(forgejo_issues);
    let pickup = filter("github", "labels = [\"agent\"]\ncreator = \"bob\"");
    let forgejo = ForgejoAdapter::new(repo(), server.base_url(), "tok").with_pickup(pickup, "austin");
    let stages = Stages::default();
    stages.set_stage(&repo(), &IssueId::Forgejo(7), Stage::InProgress).expect("stage");
    let tracker = StagedForgejoTracker::new(forgejo, Arc::new(stages));

    // Execute
    let passing = tracker.count_passing_pickup().expect("count");
    let choices = tracker.pickup_choices().expect("choices");

    // Assert
    assert_eq!(passing, 2);
    assert_eq!((choices.open, choices.labels), (5, vec!["agent".to_owned(), "other".to_owned()]));
    assert_eq!((choices.creators, choices.statuses), (vec!["bob".to_owned(), "carol".to_owned()], Vec::new()));
}

#[test]
fn linear_counts_nothing_without_an_assignee_and_asks_for_no_issue() {
    // Setup
    let server = serving(linear_team);
    let config = ProjectConfig::parse("[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n").expect("manifest");
    let auth = LinearAuth::ApiKey("lin_key".to_owned());
    let linear = LinearAdapter::with_graphql_url(auth, server.base_url(), config.tracker.states)
        .with_pickup(filter("linear", "assignee = [\"@maintainer\"]"))
        .with_team_key(Some("OPS".to_owned()));

    // Execute
    let passing = linear.count_passing_pickup().expect("count");

    // Assert
    assert_eq!(passing, 0);
    assert!(server.requests().is_empty());
}
