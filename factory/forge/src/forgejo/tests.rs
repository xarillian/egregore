//! Unit tests for the Forgejo adapter's payload mappings.

use egregore_factory_rules::ports::{CommentTarget, Mergeability};

use super::ForgejoAdapter;
use super::forge::{mergeability, rule_id};
use super::types::{ForgejoIssue, ForgejoReview};

fn adapter() -> ForgejoAdapter {
    ForgejoAdapter::new(
        egregore_factory_rules::ports::RepoId::parse("acme/app").expect("repo"),
        "http://forge.example/api/v1",
        "token",
    )
}

#[test]
fn a_mergeable_pull_request_is_clean_a_conflicting_one_is_conflicting_and_an_unknown_one_is_unknown() {
    // Setup
    let cases =
        [(Some(true), Mergeability::Clean), (Some(false), Mergeability::Conflicting), (None, Mergeability::Unknown)];

    // Execute
    let mapped: Vec<Mergeability> = cases.iter().map(|(mergeable, _)| mergeability(*mergeable)).collect();

    // Assert
    assert_eq!(mapped, cases.iter().map(|(_, expected)| *expected).collect::<Vec<_>>());
}

#[test]
fn a_dismissed_or_stale_review_never_reads_as_an_approval() {
    // Setup
    let review = |state: &str, dismissed: Option<bool>, stale: Option<bool>| ForgejoReview {
        id: 1,
        user: Some(super::types::ForgejoUser { login: "maintainer".to_owned() }),
        body: None,
        state: state.to_owned(),
        commit_id: Some("abc".to_owned()),
        submitted_at: Some("2026-12-13T00:00:00Z".to_owned()),
        stale,
        dismissed,
    };

    // Execute
    let live = review("APPROVED", None, None).into_pr_review();
    let dismissed = review("APPROVED", Some(true), None).into_pr_review();
    let stale = review("APPROVED", None, Some(true)).into_pr_review();

    // Assert
    assert_eq!(live.state, "APPROVED");
    assert_eq!(dismissed.state, "DISMISSED");
    assert_eq!(stale.state, "STALE");
}

#[test]
fn a_review_comment_carries_its_file_and_line_and_points_at_the_pull_request() {
    // Setup
    let comment = super::types::ForgejoReviewComment {
        id: 4,
        body: Some("Move this".to_owned()),
        created_at: "2026-12-13T00:00:00Z".to_owned(),
        user: Some(super::types::ForgejoUser { login: "maintainer".to_owned() }),
        path: Some("src/lib.rs".to_owned()),
        position: Some(12),
        resolver: None,
    };

    // Execute
    let view =
        comment.into_comment(CommentTarget::PullRequest(7), "http://forge.example/acme/app/pulls/7").expect("comment");

    // Assert
    assert_eq!(view.comment.kind, egregore_factory_rules::ports::CommentKind::Inline);
    assert_eq!(view.comment.target, CommentTarget::PullRequest(7));
    let location = view.comment.location.clone();
    assert_eq!(location.as_ref().and_then(|location| location.line), Some(12));
    assert_eq!(location.map(|location| location.path).as_deref(), Some("src/lib.rs"));
}

#[test]
fn a_branch_rule_identifier_is_the_same_each_time_sync_runs() {
    // Setup
    let rule = "Require review triage";

    // Execute
    let first = rule_id(rule);
    let second = rule_id(rule);

    // Assert
    assert_eq!(first, second);
    assert_ne!(first, rule_id("main"));
}

#[test]
fn an_issue_of_another_repository_reads_with_its_repository_in_the_key() {
    // Setup
    let adapter = adapter();
    let own: ForgejoIssue = serde_json::from_value(serde_json::json!({
        "number": 3,
        "title": "Own",
        "state": "open",
        "created_at": "2026-12-13T00:00:00Z",
        "repository": { "full_name": "acme/app" },
    }))
    .expect("own issue");
    let other: ForgejoIssue = serde_json::from_value(serde_json::json!({
        "number": 4,
        "title": "Other",
        "state": "open",
        "created_at": "2026-12-13T00:00:00Z",
        "repository": { "full_name": "acme/other" },
    }))
    .expect("other issue");

    // Execute
    let own_key = adapter.key_of(&own);
    let other_key = adapter.key_of(&other);

    // Assert
    assert_eq!(own_key, "#3");
    assert_eq!(other_key, "acme/other#4");
}

#[test]
fn a_triage_run_reads_the_pull_request_from_its_payload() {
    // Setup
    let run: super::types::ForgejoActionRun = serde_json::from_value(serde_json::json!({
        "id": 9,
        "workflow_id": "egregore.yml",
        "event": "workflow_dispatch",
        "status": "failure",
        "commit_sha": "abc",
        "event_payload": "{\"pull_request\": {\"number\": 14}}",
    }))
    .expect("run");

    // Execute
    let pull_request = run.pull_request_number();

    // Assert
    assert_eq!(pull_request, Some(14));
}
