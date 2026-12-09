mod support;

use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::gitlab::GitLabAdapter;
use egregore_domain::config::TrackerKind;
use egregore_domain::labels::EgregoreLabel;
use egregore_domain::ports::{IssueId, RepoId, Stage};
use egregore_domain::triage::label_gate::{AppliedLabel, StageGate};
use egregore_engine::triage::label_gate::gate_applied_label;
use support::{MockServer, RecordedRequest};

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

const ISSUE: &str = "/repos/xarillian/egregore/issues/31";

/// Answers issue 31's label, comment, and stage reads the way GitHub does for an issue that went from
/// `egregore:under-specified` to `egregore:implementation` at `sender`'s hand.
fn github_issue_mock(sender: &'static str) -> std::io::Result<MockServer> {
    MockServer::start(move |req| {
        match req.method.as_str() {
        "GET" if req.path == ISSUE => (
            200,
            serde_json::json!({ "state": "open", "labels": [{ "name": "egregore:implementation" }] }).to_string(),
        ),
        "GET" if req.path == format!("{ISSUE}/events?per_page=100") => (
            200,
            serde_json::json!([
                { "event": "labeled", "label": { "name": "egregore:under-specified" }, "actor": { "login": "github-actions[bot]" }, "created_at": "2026-12-08T10:00:00Z" },
                { "event": "unlabeled", "label": { "name": "egregore:under-specified" }, "actor": { "login": sender }, "created_at": "2026-12-08T11:00:00Z" },
                { "event": "labeled", "label": { "name": "egregore:implementation" }, "actor": { "login": sender }, "created_at": "2026-12-08T11:00:01Z" }
            ])
            .to_string(),
        ),
        "DELETE" if req.path.starts_with(&format!("{ISSUE}/labels/")) => (200, "[]".to_owned()),
        "POST" if req.path == format!("{ISSUE}/labels") => (200, "[]".to_owned()),
        "POST" if req.path == format!("{ISSUE}/comments") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    }
    })
}

fn apply_implementation(server: &MockServer, sender: &str) -> TestResult<StageGate> {
    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );
    let applied = AppliedLabel { label: EgregoreLabel::Implementation, sender, maintainer: "xarillian" };
    Ok(gate_applied_label(&tracker, TrackerKind::GitHub, &IssueId::GitHub(31), applied)?)
}

fn removed_labels(requests: &[RecordedRequest]) -> Vec<String> {
    requests
        .iter()
        .filter(|r| r.method == "DELETE")
        .filter_map(|r| r.path.strip_prefix(&format!("{ISSUE}/labels/")))
        .map(|encoded| encoded.replace("%3A", ":"))
        .collect()
}

fn added_labels(requests: &[RecordedRequest]) -> TestResult<Vec<String>> {
    let mut added = Vec::new();
    for request in requests.iter().filter(|r| r.method == "POST" && r.path == format!("{ISSUE}/labels")) {
        let body: serde_json::Value = serde_json::from_str(&request.body)?;
        added.extend(serde_json::from_value::<Vec<String>>(body["labels"].clone())?);
    }
    Ok(added)
}

fn comments(requests: &[RecordedRequest]) -> TestResult<Vec<String>> {
    requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == format!("{ISSUE}/comments"))
        .map(|r| {
            let body: serde_json::Value = serde_json::from_str(&r.body)?;
            Ok(serde_json::from_value::<String>(body["body"].clone())?)
        })
        .collect()
}

#[test]
fn maintainer_move_to_ready_stands_and_clears_the_other_stage_labels() {
    let github = github_issue_mock("xarillian").expect("github mock");

    let gate = apply_implementation(&github, "xarillian").expect("gate succeeds");

    assert_eq!(gate, StageGate::AllowMaintainerSkip);
    let requests = github.requests();
    assert_eq!(removed_labels(&requests), ["egregore:triage", "egregore:under-specified", "egregore:in-progress"]);
    assert_eq!(added_labels(&requests).expect("label bodies"), ["egregore:implementation"]);
    assert!(comments(&requests).expect("comment bodies").is_empty());
}

#[test]
fn agent_move_to_ready_is_reverted_to_the_previous_stage_with_a_comment() {
    let github = github_issue_mock("egregore-servitor[bot]").expect("github mock");

    let gate = apply_implementation(&github, "egregore-servitor[bot]").expect("gate succeeds");

    assert!(matches!(gate, StageGate::Revert { target: Stage::UnderSpecified, .. }), "{gate:?}");
    let requests = github.requests();
    assert!(removed_labels(&requests).contains(&"egregore:implementation".to_owned()));
    assert_eq!(added_labels(&requests).expect("label bodies"), ["egregore:under-specified"]);
    let comments = comments(&requests).expect("comment bodies");
    assert_eq!(comments.len(), 1);
    assert!(comments[0].contains("`egregore-servitor[bot]` moved this issue to ready"), "{}", comments[0]);
}

#[test]
fn issue_triage_move_to_ready_stands_without_a_call_to_github() {
    let github = github_issue_mock("github-actions[bot]").expect("github mock");

    let gate = apply_implementation(&github, "github-actions[bot]").expect("gate succeeds");

    assert_eq!(gate, StageGate::Allow);
    assert!(github.requests().is_empty());
}

const GITLAB_ISSUE: &str = "/projects/xarillian%2Fapp/issues/31";

/// Answers issue 31 the way GitLab does after `sender` swapped `egregore:under-specified` for
/// `egregore:implementation`, and records the label and note writes.
fn gitlab_issue_mock(sender: &'static str) -> std::io::Result<MockServer> {
    MockServer::start(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", GITLAB_ISSUE) => (
            200,
            serde_json::json!({
                "iid": 31,
                "title": "Ready work",
                "description": null,
                "state": "opened",
                "labels": ["egregore:implementation"],
                "issue_type": "issue",
                "created_at": "2026-12-08T09:00:00Z"
            })
            .to_string(),
        ),
        ("GET", "/projects/xarillian%2Fapp/issues/31/resource_label_events?per_page=100") => (
            200,
            serde_json::json!([
                { "action": "add", "label": { "name": "egregore:under-specified" }, "user": { "username": "egregore-bot" }, "created_at": "2026-12-08T10:00:00Z" },
                { "action": "remove", "label": { "name": "egregore:under-specified" }, "user": { "username": sender }, "created_at": "2026-12-08T11:00:00Z" },
                { "action": "add", "label": { "name": "egregore:implementation" }, "user": { "username": sender }, "created_at": "2026-12-08T11:00:00Z" }
            ])
            .to_string(),
        ),
        ("PUT", GITLAB_ISSUE) | ("POST", "/projects/xarillian%2Fapp/issues/31/notes") => (200, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    }
    })
}

fn apply_implementation_on_gitlab(server: &MockServer, sender: &str) -> TestResult<StageGate> {
    let tracker = GitLabAdapter::with_api_base(RepoId::parse("xarillian/app")?, &server.base_url, "glpat");
    let applied = AppliedLabel { label: EgregoreLabel::Implementation, sender, maintainer: "xarillian" };
    Ok(gate_applied_label(&tracker, TrackerKind::GitLab, &IssueId::GitLab(31), applied)?)
}

fn gitlab_writes(server: &MockServer, method: &str) -> TestResult<Vec<serde_json::Value>> {
    server.requests().iter().filter(|r| r.method == method).map(|r| Ok(serde_json::from_str(&r.body)?)).collect()
}

#[test]
fn maintainer_move_to_ready_stands_on_gitlab() {
    let gitlab = gitlab_issue_mock("xarillian").expect("gitlab mock");

    let gate = apply_implementation_on_gitlab(&gitlab, "xarillian").expect("gate succeeds");

    assert_eq!(gate, StageGate::AllowMaintainerSkip);
    let label_writes = gitlab_writes(&gitlab, "PUT").expect("label writes");
    assert_eq!(label_writes, [serde_json::json!({ "add_labels": "egregore:implementation" })]);
    assert!(gitlab_writes(&gitlab, "POST").expect("notes").is_empty());
}

#[test]
fn agent_move_to_ready_is_reverted_on_gitlab_with_a_note() {
    let gitlab = gitlab_issue_mock("egregore-bot").expect("gitlab mock");

    let gate = apply_implementation_on_gitlab(&gitlab, "egregore-bot").expect("gate succeeds");

    assert!(matches!(gate, StageGate::Revert { target: Stage::UnderSpecified, .. }), "{gate:?}");
    let label_writes = gitlab_writes(&gitlab, "PUT").expect("label writes");
    assert_eq!(
        label_writes,
        [serde_json::json!({ "add_labels": "egregore:under-specified", "remove_labels": "egregore:implementation" })]
    );
    let notes = gitlab_writes(&gitlab, "POST").expect("notes");
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0]["body"].as_str().is_some_and(|b| b.contains("`egregore-bot` moved this issue to ready")),
        "{notes:?}"
    );
}
