//! Each tracker hands the dependency graph its issues with their blockers, and the daemon keeps the graph's files on
//! disk matching what the tracker holds.

use std::collections::BTreeSet;

use crate::support::{MockServer, RecordedRequest, TempRepo};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{FinishedIssues, IssueTracker, Membership, Progress, RelatedIssue, RepoId};
use egregore_factory_workflows::daemon::ProjectHandle;
use egregore_factory_workflows::dependency_graph::{Publication, drawing_path, publish_graph};
use serde_json::{Value, json};

/// Returns the issue in `related` with `key`. A tracker may send a blocker it also listed, so this fails only when the
/// copies differ.
fn issue<'a>(related: &'a [RelatedIssue], key: &str) -> Option<&'a RelatedIssue> {
    let copies: Vec<&RelatedIssue> = related.iter().filter(|issue| issue.key == key).collect();
    assert!(copies.windows(2).all(|pair| pair[0] == pair[1]), "{key} comes back with different details: {copies:#?}");
    copies.first().copied()
}

/// Returns each key in `related` once, sorted.
fn keys(related: &[RelatedIssue]) -> Vec<String> {
    let mut keys: Vec<String> = related.iter().map(|issue| issue.key.clone()).collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Returns the issue the graph should get for `key`, whose fake gives every issue the title `Issue <key>`.
fn expected(
    key: &str,
    status: &str,
    progress: Progress,
    membership: Membership,
    url: &str,
    blocked_by: &[&str],
) -> RelatedIssue {
    RelatedIssue {
        key: key.to_owned(),
        title: format!("Issue {key}"),
        status: status.to_owned(),
        progress,
        membership,
        url: Some(url.to_owned()),
        blocked_by: blocked_by.iter().map(|&key| key.to_owned()).collect(),
    }
}

/// Returns the GraphQL variable `name` of every request sent to `server`, in order.
fn sent_variable(server: &MockServer, name: &str) -> Vec<Value> {
    server
        .requests()
        .iter()
        .map(|request| {
            serde_json::from_str::<Value>(&request.body)
                .map_or_else(|_| Value::String(request.body.clone()), |body| body["variables"][name].clone())
        })
        .collect()
}

fn acme_app() -> Result<RepoId> {
    RepoId::parse("acme/app")
}

/// Returns whether `tracker` lists `key` at the status that it names as under-specified.
fn lists_as_under_specified(tracker: &dyn IssueTracker, key: &str) -> Result<bool> {
    let related = tracker.list_blocking_relations(FinishedIssues::Blocking)?;
    let status = tracker.under_specified_status();
    Ok(issue(&related, key).is_some_and(|listed| listed.status.eq_ignore_ascii_case(status)))
}

// GitHub

/// Returns issue `number` of `repository` as GitHub sends it, with the ids of the issues that block it.
fn github_issue(repository: &str, number: u64, state: (&str, Option<&str>), blocked_by: &[(&str, u64)]) -> Value {
    let key = if repository == "acme/app" { format!("#{number}") } else { format!("{repository}#{number}") };
    let (state, status) = state;
    let blockers = blocked_by.iter().map(|(repository, number)| {
        json!({ "id": format!("{repository}#{number}"), "number": number, "repository": { "nameWithOwner": repository } })
    });
    json!({
        "id": format!("{repository}#{number}"), "number": number, "title": format!("Issue {key}"), "url": format!("https://github.com/{repository}/issues/{number}"),
        "state": state, "status": status.map(|name| json!({ "name": name })),
        "repository": { "nameWithOwner": repository }, "blockedBy": { "nodes": blockers.collect::<Vec<_>>() }
    })
}

/// Serves `acme/app` over two pages: #1 is in progress and blocked by #2 on the second page, by the closed #5, and by
/// `acme/lib#4`, which #3 blocks. Serves #5 and `acme/lib#4` only by id.
fn github_reply(request: &RecordedRequest) -> (u16, String) {
    let Ok(body) = serde_json::from_str::<Value>(&request.body) else {
        return (404, "{}".to_owned());
    };
    let data = if let Some(ids) = body["variables"]["ids"].as_array() {
        let closed = ("CLOSED", None);
        let by_id = ids.iter().map(|id| match id.as_str() {
            Some("acme/lib#4") => github_issue("acme/lib", 4, closed, &[("acme/app", 3)]),
            Some("acme/app#5") => github_issue("acme/app", 5, closed, &[]),
            _ => Value::Null,
        });
        json!({ "nodes": by_id.collect::<Vec<_>>() })
    } else {
        let (issue, next) = if body["variables"]["after"] == "page-2" {
            (github_issue("acme/app", 2, ("OPEN", Some("Todo")), &[]), None)
        } else {
            let blockers = [("acme/app", 2), ("acme/lib", 4), ("acme/app", 5)];
            (github_issue("acme/app", 1, ("OPEN", Some("In progress")), &blockers), Some("page-2"))
        };
        let page_info = json!({ "hasNextPage": next.is_some(), "endCursor": next });
        json!({ "repository": { "issues": { "pageInfo": page_info, "nodes": [issue] } } })
    };
    (200, json!({ "data": data }).to_string())
}

fn github(server: &MockServer) -> Result<GitHubAdapter> {
    let base = &server.base_url;
    Ok(GitHubAdapter::with_urls(acme_app()?, base, format!("{base}/graphql"), "tok"))
}

#[test]
fn github_lists_an_issue_with_its_open_blockers_its_closed_ones_and_those_of_other_repositories() {
    // Setup
    let server = MockServer::start(github_reply).expect("github mock");

    // Execute
    let related =
        github(&server).expect("adapter").list_blocking_relations(FinishedIssues::Blocking).expect("relations");

    // Assert
    assert_eq!(keys(&related), ["#1", "#2", "#5", "acme/lib#4"]);
    let one = expected(
        "#1",
        "In progress",
        Progress::Started,
        Membership::Inside,
        "https://github.com/acme/app/issues/1",
        &["#2", "acme/lib#4", "#5"],
    );
    let two =
        expected("#2", "Todo", Progress::NotStarted, Membership::Inside, "https://github.com/acme/app/issues/2", &[]);
    let five =
        expected("#5", "Closed", Progress::Finished, Membership::Inside, "https://github.com/acme/app/issues/5", &[]);
    let lib_four = expected(
        "acme/lib#4",
        "Closed",
        Progress::Finished,
        Membership::Outside,
        "https://github.com/acme/lib/issues/4",
        &["#3"],
    );
    assert_eq!(issue(&related, "#1"), Some(&one));
    assert_eq!(issue(&related, "#2"), Some(&two));
    assert_eq!(issue(&related, "#5"), Some(&five));
    assert_eq!(issue(&related, "acme/lib#4"), Some(&lib_four));
}

#[test]
fn github_counts_its_listed_issues_as_inside_when_it_spells_the_repository_in_another_case() {
    // Setup
    let server = MockServer::start(|_| {
        let nodes = [
            github_issue("Acme/App", 1, ("OPEN", None), &[("Acme/App", 2)]),
            github_issue("Acme/App", 2, ("OPEN", None), &[]),
        ];
        let page = json!({ "pageInfo": { "hasNextPage": false }, "nodes": nodes });
        (200, json!({ "data": { "repository": { "issues": page } } }).to_string())
    })
    .expect("github mock");

    // Execute
    let related =
        github(&server).expect("adapter").list_blocking_relations(FinishedIssues::Blocking).expect("relations");

    // Assert
    assert_eq!(keys(&related), ["#1", "#2"]);
    assert_eq!(related[0].blocked_by, ["#2"]);
    assert!(related.iter().all(|issue| issue.membership == Membership::Inside), "{related:#?}");
}

#[test]
fn github_reads_by_id_only_the_blockers_it_did_not_list_and_at_most_a_hundred_at_once() {
    // Setup
    let blockers: Vec<(&str, u64)> = (1..=101).map(|number| ("acme/lib", number)).collect();
    let listed = [
        github_issue("acme/app", 1, ("OPEN", None), &[("acme/app", 2)]),
        github_issue("acme/app", 2, ("OPEN", None), &blockers[..50]),
        github_issue("acme/app", 3, ("OPEN", None), &blockers[50..100]),
        github_issue("acme/app", 4, ("OPEN", None), &blockers[99..]),
    ];
    let server = MockServer::start(move |request| {
        let data = if request.body.contains("\"ids\"") {
            json!({ "nodes": [] })
        } else {
            json!({ "repository": { "issues": { "pageInfo": { "hasNextPage": false }, "nodes": listed } } })
        };
        (200, json!({ "data": data }).to_string())
    })
    .expect("github mock");

    // Execute
    github(&server).expect("adapter").list_blocking_relations(FinishedIssues::Blocking).expect("relations");

    // Assert
    let asked: Vec<Vec<Value>> =
        sent_variable(&server, "ids").iter().filter_map(|ids| ids.as_array().cloned()).collect();
    assert_eq!(asked.iter().map(Vec::len).collect::<Vec<_>>(), [100, 1]);
    let asked: BTreeSet<String> = asked.iter().flatten().filter_map(|id| id.as_str().map(str::to_owned)).collect();
    assert_eq!(asked, blockers.iter().map(|(repository, number)| format!("{repository}#{number}")).collect());
}

#[test]
fn github_asks_for_closed_issues_only_when_the_graph_lists_every_finished_issue() {
    // Setup
    let server = MockServer::start(github_reply).expect("github mock");
    let tracker = github(&server).expect("adapter");

    // Execute
    tracker.list_blocking_relations(FinishedIssues::Blocking).expect("blocking");
    tracker.list_blocking_relations(FinishedIssues::All).expect("all");

    // Assert
    let mut states = sent_variable(&server, "states");
    states.retain(|states| !states.is_null());
    states.dedup();
    assert_eq!(states, [json!(["OPEN"]), json!(["OPEN", "CLOSED"])]);
}

// GitLab

const GITLAB_LISTING: &str = "/projects/acme%2Fapp/issues?";

#[test]
fn github_lists_an_issue_in_backlog_at_its_under_specified_status() {
    // Setup
    let server = MockServer::start(|_: &RecordedRequest| {
        let nodes = [
            github_issue("acme/app", 1, ("OPEN", Some("Backlog")), &[]),
            github_issue("acme/app", 2, ("OPEN", Some("Todo")), &[]),
        ];
        let issues = json!({ "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": nodes });
        (200, json!({ "data": { "repository": { "issues": issues } } }).to_string())
    })
    .expect("github mock");
    let tracker = github(&server).expect("adapter");

    // Execute
    let listed = ["#1", "#2"].map(|key| lists_as_under_specified(&tracker, key).expect("relations"));

    // Assert
    assert_eq!(listed, [true, false]);
}

/// Returns a link from an issue to issue `iid` of `project`.
fn gitlab_link(project: &str, iid: u64, state: &str, link_type: &str) -> Value {
    let reference = format!("{project}#{iid}");
    let key = if project == "acme/app" { format!("#{iid}") } else { reference.clone() };
    json!({
        "iid": iid, "state": state, "link_type": link_type, "title": format!("Issue {key}"),
        "labels": [], "web_url": format!("https://gitlab.com/{project}/-/issues/{iid}"),
        "references": { "full": reference }
    })
}

/// Serves `acme/app`: #1 is in progress and blocked by #2 and by `acme/lib#4`, which `acme/app#3` blocks. #1 also
/// relates to #5, which blocks nothing.
fn gitlab_reply(request: &RecordedRequest) -> (u16, String) {
    let body = match request.path.as_str() {
        path if path.starts_with(GITLAB_LISTING) => json!([
            {
                "iid": 1, "title": "Issue #1", "state": "opened", "labels": ["egregore:in-progress", "p1"],
                "web_url": "https://gitlab.com/acme/app/-/issues/1"
            },
            {
                "iid": 2, "title": "Issue #2", "state": "opened", "labels": [],
                "web_url": "https://gitlab.com/acme/app/-/issues/2"
            }
        ]),
        "/projects/acme%2Fapp/issues/1/links" => json!([
            gitlab_link("acme/app", 2, "opened", "is_blocked_by"),
            gitlab_link("acme/lib", 4, "closed", "is_blocked_by"),
            gitlab_link("acme/app", 5, "opened", "relates_to")
        ]),
        "/projects/acme%2Fapp/issues/2/links" => json!([]),
        "/projects/acme%2Flib/issues/4/links" => json!([gitlab_link("acme/app", 3, "opened", "is_blocked_by")]),
        _ => return (404, "{}".to_owned()),
    };
    (200, body.to_string())
}

fn gitlab(server: &MockServer) -> Result<GitLabAdapter> {
    Ok(GitLabAdapter::with_api_base(acme_app()?, &server.base_url, "tok"))
}

#[test]
fn gitlab_lists_an_issue_with_its_blockers_in_the_project_and_beyond_it() {
    // Setup
    let server = MockServer::start(gitlab_reply).expect("gitlab mock");

    // Execute
    let related =
        gitlab(&server).expect("adapter").list_blocking_relations(FinishedIssues::Blocking).expect("relations");

    // Assert
    assert_eq!(keys(&related), ["#1", "#2", "acme/lib#4"]);
    let one = expected(
        "#1",
        "egregore:in-progress",
        Progress::Started,
        Membership::Inside,
        "https://gitlab.com/acme/app/-/issues/1",
        &["#2", "acme/lib#4"],
    );
    let two =
        expected("#2", "Open", Progress::NotStarted, Membership::Inside, "https://gitlab.com/acme/app/-/issues/2", &[]);
    let lib_four = expected(
        "acme/lib#4",
        "Closed",
        Progress::Finished,
        Membership::Outside,
        "https://gitlab.com/acme/lib/-/issues/4",
        &["#3"],
    );
    assert_eq!(issue(&related, "#1"), Some(&one));
    assert_eq!(issue(&related, "#2"), Some(&two));
    assert_eq!(issue(&related, "acme/lib#4"), Some(&lib_four));
}

#[test]
fn gitlab_asks_for_closed_issues_only_when_the_graph_lists_every_finished_issue() {
    // Setup
    let server = MockServer::start(gitlab_reply).expect("gitlab mock");
    let tracker = gitlab(&server).expect("adapter");

    // Execute
    tracker.list_blocking_relations(FinishedIssues::Blocking).expect("blocking");
    tracker.list_blocking_relations(FinishedIssues::All).expect("all");

    // Assert
    let listings: Vec<String> = server
        .requests()
        .into_iter()
        .map(|request| request.path)
        .filter(|path| path.starts_with(GITLAB_LISTING))
        .collect();
    assert_eq!(
        listings,
        [
            "/projects/acme%2Fapp/issues?state=opened&per_page=100&page=1",
            "/projects/acme%2Fapp/issues?state=all&per_page=100&page=1"
        ]
    );
}

#[test]
fn gitlab_lists_an_issue_with_the_under_specified_label_at_its_under_specified_status() {
    // Setup
    let server = MockServer::start(|request: &RecordedRequest| {
        if !request.path.starts_with(GITLAB_LISTING) {
            return (200, "[]".to_owned());
        }
        let listed = [(1, json!(["egregore:under-specified"])), (2, json!([]))].map(|(iid, labels)| {
            json!({ "iid": iid, "title": "Issue", "state": "opened", "labels": labels, "web_url": "https://gitlab.com" })
        });
        (200, json!(listed).to_string())
    })
    .expect("gitlab mock");
    let tracker = gitlab(&server).expect("adapter");

    // Execute
    let listed = ["#1", "#2"].map(|key| lists_as_under_specified(&tracker, key).expect("relations"));

    // Assert
    assert_eq!(listed, [true, false]);
}

// Linear

const ENG_TEAM: &str = "[tracker]\nkind = \"linear\"\nteam_key = \"ENG\"\n";

/// Returns a Linear issue of the team its identifier names, in workflow `state` (name, type), in `project`.
fn linear_issue(identifier: &str, state: (&str, &str), project: &str, inverse_relations: &[Value]) -> Value {
    let (name, kind) = state;
    let team = identifier.split_once('-').map_or(identifier, |(team, _)| team);
    json!({
        "identifier": identifier, "title": format!("Issue {identifier}"),
        "url": format!("https://linear.app/acme/issue/{identifier}"),
        "state": { "name": name, "type": kind }, "project": { "id": project }, "team": { "key": team },
        "inverseRelations": { "nodes": inverse_relations }
    })
}

fn relation(kind: &str, issue: &Value) -> Value {
    json!({ "type": kind, "issue": issue })
}

/// Serves the Graph project: ENG-1 is started and blocked by ENG-2 and by OPS-4 of another project, which ENG-3
/// blocks. ENG-1 also relates to ENG-7, which blocks nothing.
fn linear_reply(request: &RecordedRequest) -> (u16, String) {
    let data = if request.body.contains("projects(filter") {
        json!({ "projects": { "nodes": [{ "id": "proj-graph" }] } })
    } else {
        let two = linear_issue("ENG-2", ("Todo", "unstarted"), "proj-graph", &[]);
        let ops_four = linear_issue(
            "OPS-4",
            ("Done", "completed"),
            "proj-other",
            &[
                relation("blocks", &json!({ "identifier": "ENG-3" })),
                relation("related", &json!({ "identifier": "OPS-5" })),
            ],
        );
        let seven = linear_issue("ENG-7", ("Todo", "unstarted"), "proj-graph", &[]);
        let one = linear_issue(
            "ENG-1",
            ("In Progress", "started"),
            "proj-graph",
            &[relation("blocks", &two), relation("blocks", &ops_four), relation("related", &seven)],
        );
        json!({ "issues": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [one, two] } })
    };
    (200, json!({ "data": data }).to_string())
}

/// Builds the adapter the way the CLI does, from the `[tracker]` and `[pickup]` tables of `manifest`.
fn linear(manifest: &str, server: &MockServer) -> Result<LinearAdapter> {
    let config = ProjectConfig::parse(manifest)?;
    let auth = LinearAuth::ApiKey("lin_key".to_owned());
    Ok(LinearAdapter::with_graphql_url(auth, &server.base_url, config.tracker.states.clone())
        .with_tracker(&config.tracker)
        .with_pickup(config.pickup_filter()))
}

#[test]
fn linear_lists_an_issue_with_its_blockers_in_the_project_and_beyond_it() {
    // Setup
    let server = MockServer::start(linear_reply).expect("linear mock");
    let tracker = linear(&format!("{ENG_TEAM}[pickup]\nproject = \"Graph\"\n"), &server).expect("adapter");

    // Execute
    let related = tracker.list_blocking_relations(FinishedIssues::Blocking).expect("relations");

    // Assert
    assert_eq!(keys(&related), ["ENG-1", "ENG-2", "OPS-4"]);
    let one = expected(
        "ENG-1",
        "In Progress",
        Progress::Started,
        Membership::Inside,
        "https://linear.app/acme/issue/ENG-1",
        &["ENG-2", "OPS-4"],
    );
    let two =
        expected("ENG-2", "Todo", Progress::NotStarted, Membership::Inside, "https://linear.app/acme/issue/ENG-2", &[]);
    let ops_four = expected(
        "OPS-4",
        "Done",
        Progress::Finished,
        Membership::Outside,
        "https://linear.app/acme/issue/OPS-4",
        &["ENG-3"],
    );
    assert_eq!(issue(&related, "ENG-1"), Some(&one));
    assert_eq!(issue(&related, "ENG-2"), Some(&two));
    assert_eq!(issue(&related, "OPS-4"), Some(&ops_four));
}

#[test]
fn linear_asks_for_finished_issues_only_when_the_graph_lists_every_finished_issue() {
    // Setup
    let server = MockServer::start(linear_reply).expect("linear mock");
    let tracker = linear(ENG_TEAM, &server).expect("adapter");

    // Execute
    tracker.list_blocking_relations(FinishedIssues::Blocking).expect("blocking");
    tracker.list_blocking_relations(FinishedIssues::All).expect("all");

    // Assert
    assert_eq!(
        sent_variable(&server, "filter"),
        [
            json!({ "team": { "key": { "eq": "ENG" } }, "state": { "type": { "nin": ["completed", "canceled"] } } }),
            json!({ "team": { "key": { "eq": "ENG" } } })
        ]
    );
}

#[test]
fn linear_lists_an_issue_in_the_configured_state_at_its_under_specified_status() {
    // Setup: ENG-2 is in `Todo`, and ENG-1 is in `In Progress`.
    let server = MockServer::start(linear_reply).expect("linear mock");
    let manifest = format!("{ENG_TEAM}not_ready_state = \"Todo\"\n");
    let tracker = linear(&manifest, &server).expect("adapter");

    // Execute
    let listed = ["ENG-2", "ENG-1"].map(|key| lists_as_under_specified(&tracker, key).expect("relations"));

    // Assert
    assert_eq!(listed, [true, false]);
}

// Publishing

#[test]
fn publishing_writes_the_drawing_then_leaves_it_while_the_tracker_holds_the_same_issues() {
    // Setup
    let server = MockServer::start(github_reply).expect("github mock");
    let tracker = github(&server).expect("adapter");
    let checkout = TempRepo::new("graph-checkout").expect("checkout");
    let graphs = TempRepo::new("graph-files").expect("graph dir");
    let drawing_file = drawing_path(&graphs.path, &acme_app().expect("repo"));
    let project = ProjectHandle {
        repo: acme_app().expect("repo"),
        path: checkout.path.clone(),
        config: ProjectConfig::parse("").expect("manifest"),
        tracker: &tracker,
        forge: &tracker,
    };

    // Execute
    let first = publish_graph(&project, &drawing_file, None).expect("first publication");
    let second = publish_graph(&project, &drawing_file, None).expect("second publication");

    // Assert
    assert_eq!(first, Publication::Written);
    assert_eq!(second, Publication::Unchanged);
    let drawing: Value = serde_json::from_str(&std::fs::read_to_string(&drawing_file).expect("drawing")).expect("JSON");
    assert!(drawing.to_string().contains("acme/lib#4"), "the drawing holds the outside blocker: {drawing}");
}
