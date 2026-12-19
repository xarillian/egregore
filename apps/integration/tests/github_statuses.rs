//! A GitHub repository moves off its stage labels: `egregore sync` turns each open issue's stage label into its status
//! and deletes the labels, and `egregore diagnose` reads the statuses issues can take.

mod support;

use std::sync::{Arc, Mutex};

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_rules::issue_status::IssueStatus;
use egregore_factory_rules::ports::RepoId;
use support::{MockServer, RecordedRequest, github_status_moves, github_status_reply};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// What the fake repository holds: open issues with their labels and status, and the repository's labels.
struct Repository {
    issues: Vec<serde_json::Value>,
    labels: Vec<&'static str>,
}

fn issue(number: u64, labels: &[&str], status: Option<&str>) -> serde_json::Value {
    let labels: Vec<_> = labels.iter().map(|name| serde_json::json!({ "name": name })).collect();
    serde_json::json!({
        "id": format!("I_{number}"),
        "number": number,
        "labels": { "nodes": labels },
        "status": status.map(|name| serde_json::json!({ "name": name }))
    })
}

fn fake(repository: &Arc<Mutex<Repository>>) -> TestResult<MockServer> {
    let served = Arc::clone(repository);
    Ok(MockServer::start(move |req| reply(req, &served))?)
}

fn reply(req: &RecordedRequest, repository: &Mutex<Repository>) -> (u16, String) {
    if let Some(reply) = github_status_reply(req) {
        return reply;
    }
    let Ok(repository) = repository.lock() else {
        return (500, "{}".to_owned());
    };
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/graphql") if req.body.contains("states: OPEN") => (200, issue_page(&req.body, &repository.issues)),
        ("GET", "/repos/acme/app/labels?per_page=100") => {
            let labels: Vec<_> = repository
                .labels
                .iter()
                .map(|name| serde_json::json!({ "name": name, "color": "ededed", "description": null }))
                .collect();
            (200, serde_json::Value::from(labels).to_string())
        }
        ("DELETE", path) if path.starts_with("/repos/acme/app/labels/") => (204, String::new()),
        _ => (404, "{}".to_owned()),
    }
}

/// Serves one issue per page, so retiring has to read every page.
fn issue_page(body: &str, issues: &[serde_json::Value]) -> String {
    let after = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|body| body["variables"]["after"].as_str().and_then(|cursor| cursor.parse::<usize>().ok()));
    let start = after.unwrap_or(0);
    let page: Vec<_> = issues.iter().skip(start).take(1).collect();
    let page_info =
        serde_json::json!({ "hasNextPage": start + 1 < issues.len(), "endCursor": (start + 1).to_string() });
    serde_json::json!({ "data": { "repository": { "issues": { "pageInfo": page_info, "nodes": page } } } }).to_string()
}

fn adapter(server: &MockServer) -> TestResult<GitHubAdapter> {
    let base = &server.base_url;
    Ok(GitHubAdapter::with_urls(RepoId::parse("acme/app")?, base, format!("{base}/graphql"), "tok"))
}

fn deleted_labels(server: &MockServer) -> Vec<String> {
    server
        .requests()
        .into_iter()
        .filter(|req| req.method == "DELETE")
        .filter_map(|req| req.path.strip_prefix("/repos/acme/app/labels/").map(str::to_owned))
        .collect()
}

#[test]
fn retiring_moves_each_labelled_issue_to_its_status_and_deletes_the_stage_labels_once() -> TestResult {
    let repository = Arc::new(Mutex::new(Repository {
        issues: vec![
            issue(1, &["egregore:in-progress"], Some("Todo")),
            issue(2, &["egregore:implementation", "p1"], Some("Backlog")),
            issue(3, &["egregore:triage"], None),
            issue(4, &["egregore:in-progress"], Some("In review")),
            issue(5, &["egregore:triage"], Some("In progress")),
        ],
        labels: vec!["egregore:triage", "egregore:in-progress", "egregore:awaiting-decision", "p1"],
    }));
    let server = fake(&repository)?;

    let report = adapter(&server)?.retire_stage_labels()?;

    let moves = vec![(1, "In progress".to_owned()), (2, "Todo".to_owned()), (3, "Todo".to_owned())];
    assert_eq!(github_status_moves(&server.requests()), moves);
    assert_eq!(report.moved, vec![(1, IssueStatus::InProgress), (2, IssueStatus::Todo), (3, IssueStatus::Todo)]);
    let deleted = ["egregore%3Atriage", "egregore%3Ain-progress", "egregore%3Aawaiting-decision"];
    assert_eq!(deleted_labels(&server), deleted);
    assert_eq!(report.deleted_labels, ["egregore:triage", "egregore:in-progress", "egregore:awaiting-decision"]);

    *repository.lock().map_err(|err| err.to_string())? = Repository { issues: Vec::new(), labels: vec!["p1"] };
    let before = server.requests().len();

    let again = adapter(&server)?.retire_stage_labels()?;

    let writes: Vec<_> = server.requests().into_iter().skip(before).filter(|req| req.method != "GET").collect();
    assert!(writes.iter().all(|req| !req.body.contains("setIssueStatus")), "{writes:?}");
    assert!(writes.iter().all(|req| req.method != "DELETE"), "{writes:?}");
    assert!(again.moved.is_empty() && again.deleted_labels.is_empty());
    Ok(())
}

#[test]
fn issue_statuses_lists_the_names_the_repository_offers() -> TestResult {
    let server = fake(&Arc::new(Mutex::new(Repository { issues: Vec::new(), labels: Vec::new() })))?;

    let statuses = adapter(&server)?.issue_statuses()?;

    assert_eq!(statuses, ["Backlog", "Todo", "In progress", "In review", "Done"]);
    Ok(())
}
