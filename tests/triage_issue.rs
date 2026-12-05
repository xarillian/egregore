mod support;

use std::sync::{Arc, Mutex};

use egregore::github::{GitHubClient, RepoId};
use egregore::jev::JevClient;
use egregore::ledger::Ledger;
use egregore::triage::{IssueTriageOutcome, run_issue_triage};
use support::{ClassifierSet, MockServer, TempRepo, write_standard_classifiers};

fn issue_graphql_response(
    number: u64,
    title: &str,
    body: &str,
    labels: &[&str],
    issue_type: &str,
    comments: &serde_json::Value,
) -> String {
    let label_nodes: Vec<serde_json::Value> = labels.iter().map(|name| serde_json::json!({ "name": name })).collect();
    serde_json::json!({
        "data": {
            "repository": {
                "issue": {
                    "number": number,
                    "title": title,
                    "body": body,
                    "issueType": { "name": issue_type },
                    "labels": { "nodes": label_nodes },
                    "blockedBy": { "nodes": [] },
                    "comments": { "nodes": comments }
                }
            }
        }
    })
    .to_string()
}

#[test]
fn ready_issue_transitions_to_implementation_and_records_verdict() {
    let repo = TempRepo::new("issue-ready").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");

    let github_server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/graphql") => (
            200,
            issue_graphql_response(
                12,
                "Add sync command",
                "# Description\n\nSync labels.\n\n# Acceptance Criteria\n\nAC1. Creates missing labels.",
                &["egregore:triage", "egregore:under-specified"],
                "Feature",
                &serde_json::json!([]),
            ),
        ),
        ("DELETE", "/repos/xarillian/egregore/issues/12/labels/egregore%3Atriage")
        | ("DELETE", "/repos/xarillian/egregore/issues/12/labels/egregore%3Aunder-specified") => (204, String::new()),
        ("POST", "/repos/xarillian/egregore/issues/12/labels") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let jev_server = MockServer::start(|_req| {
        (
            200,
            serde_json::json!({
                "model": "jev-1.14.0",
                "usage": { "input_tokens": 100 },
                "answers": {
                    "scope": {
                        "choice": "bounded",
                        "probabilities": { "bounded": 0.95, "unbounded": 0.05 }
                    }
                }
            })
            .to_string(),
        )
    })
    .expect("jev mock");

    let github = GitHubClient::with_urls(&github_server.base_url, format!("{}/graphql", github_server.base_url), "tok");
    let jev = JevClient::with_endpoint_url(&jev_server.base_url, "key");
    let ledger = Ledger::open_in_memory().expect("ledger");

    let outcome = run_issue_triage(
        &github,
        &jev,
        &RepoId::parse("xarillian/egregore").expect("repo"),
        12,
        &repo.path,
        Some(&ledger),
    )
    .expect("triage succeeds");

    assert_eq!(outcome, IssueTriageOutcome::Ready);
    assert_eq!(jev_server.requests().len(), 1);
    let add_call = github_server
        .requests()
        .into_iter()
        .find(|r| r.method == "POST" && r.path.ends_with("/labels"))
        .expect("added label");
    assert!(add_call.body.contains("egregore:implementation"));
}

#[test]
fn fixed_rule_failure_moves_issue_to_under_specified_without_calling_jev() {
    let repo = TempRepo::new("issue-fixed-fail").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");

    let github_server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/graphql") => (
            200,
            issue_graphql_response(
                13,
                "Open question issue",
                "# Description\n\nNeeds decision.\n\n## Open\n\n- Which crate?",
                &["egregore:triage"],
                "Feature",
                &serde_json::json!([]),
            ),
        ),
        ("DELETE", "/repos/xarillian/egregore/issues/13/labels/egregore%3Atriage") => (204, String::new()),
        ("POST", "/repos/xarillian/egregore/issues/13/labels") => (200, "[]".to_owned()),
        ("GET", "/repos/xarillian/egregore/issues/13/comments?per_page=100") => (200, "[]".to_owned()),
        ("POST", "/repos/xarillian/egregore/issues/13/comments") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let jev_server = MockServer::start(|_req| (500, "should not be called".to_owned())).expect("jev mock");

    let github = GitHubClient::with_urls(&github_server.base_url, format!("{}/graphql", github_server.base_url), "tok");
    let jev = JevClient::with_endpoint_url(&jev_server.base_url, "key");

    let outcome =
        run_issue_triage(&github, &jev, &RepoId::parse("xarillian/egregore").expect("repo"), 13, &repo.path, None)
            .expect("triage completes");

    assert_eq!(outcome, IssueTriageOutcome::NotReady(vec!["has 1 entry under Open".to_owned()]));
    assert!(jev_server.requests().is_empty());

    let comment_post = github_server
        .requests()
        .into_iter()
        .find(|r| r.method == "POST" && r.path.ends_with("/comments"))
        .expect("posted feedback comment");
    assert!(comment_post.body.contains("egregore:under-specified"));
    assert!(comment_post.body.contains("has 1 entry under Open"));
}

#[test]
fn jev_hold_updates_existing_feedback_comment_and_excludes_bot_comments() {
    let repo = TempRepo::new("issue-jev-hold").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");

    let patched = Arc::new(Mutex::new(false));
    let patched_ref = Arc::clone(&patched);

    let github_server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/graphql") => (
            200,
            issue_graphql_response(
                14,
                "Vague task",
                "# Description\n\nImprove things.",
                &["egregore:triage"],
                "Enhancement",
                &serde_json::json!([
                    {
                        "body": "prior bot verdict",
                        "createdAt": "2026-12-04T00:00:00Z",
                        "author": { "__typename": "Bot", "login": "github-actions" }
                    },
                    {
                        "body": "human clarification",
                        "createdAt": "2026-12-04T01:00:00Z",
                        "author": { "__typename": "User", "login": "xarillian" }
                    }
                ]),
            ),
        ),
        ("DELETE", "/repos/xarillian/egregore/issues/14/labels/egregore%3Atriage") => (204, String::new()),
        ("POST", "/repos/xarillian/egregore/issues/14/labels") => (200, "[]".to_owned()),
        ("GET", "/repos/xarillian/egregore/issues/14/comments?per_page=100") => (
            200,
            serde_json::json!([{ "id": 777, "body": "<!-- egregore:triage-feedback -->\nOld feedback" }]).to_string(),
        ),
        ("PATCH", "/repos/xarillian/egregore/issues/comments/777") => {
            if let Ok(mut guard) = patched_ref.lock() {
                *guard = true;
            }
            (200, "{}".to_owned())
        }
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let jev_server = MockServer::start(|_req| {
        (
            200,
            serde_json::json!({
                "model": "jev-1.14.0",
                "usage": { "input_tokens": 90 },
                "answers": {
                    "scope": {
                        "choice": "unbounded",
                        "probabilities": { "bounded": 0.25, "unbounded": 0.75 }
                    }
                }
            })
            .to_string(),
        )
    })
    .expect("jev mock");

    let github = GitHubClient::with_urls(&github_server.base_url, format!("{}/graphql", github_server.base_url), "tok");
    let jev = JevClient::with_endpoint_url(&jev_server.base_url, "key");

    let outcome =
        run_issue_triage(&github, &jev, &RepoId::parse("xarillian/egregore").expect("repo"), 14, &repo.path, None)
            .expect("triage runs");

    assert!(matches!(outcome, IssueTriageOutcome::NotReady(reasons) if reasons.len() == 1));
    assert!(*patched.lock().expect("lock"));

    let jev_req = &jev_server.requests()[0];
    assert!(jev_req.body.contains("human clarification"));
    assert!(!jev_req.body.contains("prior bot verdict"));
}

#[test]
fn jev_server_error_leaves_issue_labels_and_comments_untouched() {
    let repo = TempRepo::new("issue-jev-error").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");

    let github_server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/graphql") => (
            200,
            issue_graphql_response(
                15,
                "Good title",
                "# Description\n\nClear scope.",
                &["egregore:triage"],
                "Feature",
                &serde_json::json!([]),
            ),
        ),
        _ => (500, "unexpected write".to_owned()),
    })
    .expect("github mock");

    let jev_server = MockServer::start(|_req| (502, "bad gateway".to_owned())).expect("jev mock");
    let github = GitHubClient::with_urls(&github_server.base_url, format!("{}/graphql", github_server.base_url), "tok");
    let jev = JevClient::with_endpoint_url(&jev_server.base_url, "key");

    let result =
        run_issue_triage(&github, &jev, &RepoId::parse("xarillian/egregore").expect("repo"), 15, &repo.path, None);
    assert!(result.is_err());
    assert_eq!(github_server.requests().len(), 1);
}
