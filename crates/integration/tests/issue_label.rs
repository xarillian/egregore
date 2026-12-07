mod support;

use egregore_adapters::github::GitHubAdapter;
use egregore_domain::labels::EgregoreLabel;
use egregore_domain::ports::{IssueId, RepoId};
use egregore_domain::triage::label_gate::{AppliedLabel, LabelGate};
use egregore_engine::triage::label_gate::gate_applied_label;
use support::{MockServer, RecordedRequest};

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

const ISSUE: &str = "/repos/xarillian/egregore/issues/31";

/// Answers every label and comment call on issue 31 the way GitHub does.
fn github_issue_mock() -> std::io::Result<MockServer> {
    MockServer::start(|req| match req.method.as_str() {
        "DELETE" if req.path.starts_with(&format!("{ISSUE}/labels/")) => (200, "[]".to_owned()),
        "POST" if req.path == format!("{ISSUE}/labels") => (200, "[]".to_owned()),
        "POST" if req.path == format!("{ISSUE}/comments") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
}

fn apply(server: &MockServer, label: EgregoreLabel, sender: &str) -> TestResult<LabelGate> {
    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );
    let applied = AppliedLabel { label, sender, maintainer: "xarillian" };
    Ok(gate_applied_label(&tracker, &IssueId::GitHub(31), applied)?)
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
fn maintainer_bypass_moves_the_issue_to_implementation_and_records_the_skip() {
    let github = github_issue_mock().expect("github mock");

    let gate = apply(&github, EgregoreLabel::Bypass, "xarillian").expect("gate succeeds");

    assert!(matches!(gate, LabelGate::SkipTriage { .. }));
    let requests = github.requests();
    assert_eq!(removed_labels(&requests), ["egregore:bypass", "egregore:triage", "egregore:under-specified"]);
    assert_eq!(added_labels(&requests).expect("label bodies"), ["egregore:implementation"]);
    let comments = comments(&requests).expect("comment bodies");
    assert_eq!(comments.len(), 1);
    assert!(comments[0].contains("The maintainer skipped issue triage"), "{}", comments[0]);
}

#[test]
fn someone_elses_bypass_comes_off_and_leaves_the_other_labels_alone() {
    let github = github_issue_mock().expect("github mock");

    let gate = apply(&github, EgregoreLabel::Bypass, "mallory").expect("gate succeeds");

    assert!(matches!(gate, LabelGate::Refuse { .. }));
    let requests = github.requests();
    assert_eq!(removed_labels(&requests), ["egregore:bypass"]);
    assert!(added_labels(&requests).expect("label bodies").is_empty());
    let comments = comments(&requests).expect("comment bodies");
    assert_eq!(comments.len(), 1);
    assert!(comments[0].contains("Only the maintainer skips issue triage"), "{}", comments[0]);
}

#[test]
fn someone_elses_implementation_label_comes_off_pointing_at_triage() {
    let github = github_issue_mock().expect("github mock");

    let gate = apply(&github, EgregoreLabel::Implementation, "mallory").expect("gate succeeds");

    assert!(matches!(gate, LabelGate::Refuse { .. }));
    let requests = github.requests();
    assert_eq!(removed_labels(&requests), ["egregore:implementation"]);
    assert!(added_labels(&requests).expect("label bodies").is_empty());
    let comments = comments(&requests).expect("comment bodies");
    assert_eq!(comments.len(), 1);
    assert!(comments[0].contains("through `egregore:triage`"), "{}", comments[0]);
}

#[test]
fn maintainer_implementation_label_stays_without_a_call_to_github() {
    let github = github_issue_mock().expect("github mock");

    let gate = apply(&github, EgregoreLabel::Implementation, "xarillian").expect("gate succeeds");

    assert_eq!(gate, LabelGate::Allow);
    assert!(github.requests().is_empty());
}
