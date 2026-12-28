//! `[triage] on_fail` decides whether a failing issue verdict moves the issue, comments on it, or does both.

use crate::support::TestResult;
use crate::support::{MockServer, RecordedRequest, TempRepo, github_status_moves, github_status_reply};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_rules::config::{LinearStates, ProjectConfig};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::daemon_log::DaemonLog;
use egregore_factory_rules::error::Result as DomainResult;
use egregore_factory_rules::ports::{IssueId, RepoId};
use egregore_factory_workflows::triage::issue::{
    IssueTriageOutcome, TriagedProject, run_issue_triage, run_logged_issue_triage,
};
use std::sync::Mutex;

const OPEN_QUESTION: &str = "## Description\n\nBounded work.\n\n## Open\n\n- Unsettled choice.";

/// Collects the lines the daemon log would receive.
#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Lines {
    fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

impl DaemonLog for Lines {
    fn record(&self, event: &DaemonEvent<'_>) -> DomainResult<()> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(event.notice(&|_| String::new()).line);
        Ok(())
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }
}

/// One thing a failing run did to the tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    Moved,
    Commented,
    MarkedUnderSpecified,
}

/// Returns the effects whose flag is set, in order.
fn effects(seen: [(bool, Effect); 3]) -> Vec<Effect> {
    seen.into_iter().filter_map(|(happened, effect)| happened.then_some(effect)).collect()
}

fn manifest(tracker: &str, on_fail: &str) -> String {
    format!("default_branch = \"main\"\n\n[tracker]\n{tracker}\n\n[triage]\non_fail = \"{on_fail}\"\n")
}

fn failed_linear(on_fail: &str) -> Result<Vec<Effect>, Box<dyn std::error::Error>> {
    let repo = TempRepo::new("on-fail-linear")?;
    repo.write(".agents/egregore.toml", &manifest("kind = \"linear\"\nteam_key = \"CHR\"", on_fail))?;
    let issue = serde_json::json!({ "data": { "issue": {
        "id": "uuid-chr-197", "identifier": "CHR-197", "title": "Open Linear task", "description": OPEN_QUESTION,
        "state": { "name": "Queued" },
        "labels": { "nodes": [{ "name": "Feature" }] },
        "comments": { "nodes": [] },
        "inverseRelations": { "nodes": [] },
        "team": { "id": "team-ops", "key": "OPS", "states": { "nodes": [
            { "id": "st-todo", "name": "Todo", "type": "unstarted" },
            { "id": "st-queued", "name": "Queued", "type": "unstarted" }
        ] } }
    } } })
    .to_string();
    let server = MockServer::start(move |req| {
        if req.body.contains("issueUpdate") {
            return (200, serde_json::json!({ "data": { "issueUpdate": { "success": true } } }).to_string());
        }
        if req.body.contains("commentCreate") {
            return (200, serde_json::json!({ "data": { "commentCreate": { "success": true } } }).to_string());
        }
        (200, issue.clone())
    })?;
    let tracker = LinearAdapter::with_graphql_url(
        LinearAuth::ApiKey("lin_api_key".to_owned()),
        &server.base_url,
        LinearStates::default(),
    );

    let outcome = run_issue_triage(
        &tracker,
        None,
        &RepoId::parse("acme/app")?,
        &IssueId::Linear("CHR-197".to_owned()),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path)?, path: &repo.path },
        None,
    )?;

    assert_eq!(outcome, IssueTriageOutcome::NotReady(vec!["has 1 entry under Open".to_owned()]));
    let requests = server.requests();
    Ok(effects([
        (requests.iter().any(|r| r.body.contains("issueUpdate")), Effect::Moved),
        (requests.iter().any(|r| r.body.contains("commentCreate")), Effect::Commented),
        (false, Effect::MarkedUnderSpecified),
    ]))
}

fn failed_github(on_fail: &str) -> Result<Vec<Effect>, Box<dyn std::error::Error>> {
    let repo = TempRepo::new("on-fail-github")?;
    repo.write(".agents/egregore.toml", &manifest("kind = \"github\"", on_fail))?;
    let issue = serde_json::json!({ "data": { "repository": { "issue": {
        "number": 12, "title": "Open task", "body": OPEN_QUESTION,
        "issueType": { "name": "Feature" }, "status": { "name": "Todo" },
        "labels": { "nodes": [] }, "blockedBy": { "nodes": [] }, "comments": { "nodes": [] }
    } } } })
    .to_string();
    let server = MockServer::start(move |req| {
        if let Some(reply) = github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/graphql") => (200, issue.clone()),
            ("GET", _) => (200, "[]".to_owned()),
            _ => (200, "{}".to_owned()),
        }
    })?;
    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("acme/app")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );

    let outcome = run_issue_triage(
        &tracker,
        None,
        &RepoId::parse("acme/app")?,
        &IssueId::GitHub(12),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path)?, path: &repo.path },
        None,
    )?;

    assert_eq!(outcome, IssueTriageOutcome::NotReady(vec!["has 1 entry under Open".to_owned()]));
    let requests = server.requests();
    let writes = |needle: &str, r: &RecordedRequest| r.method != "GET" && r.path.contains(needle);
    Ok(effects([
        (!github_status_moves(&requests).is_empty(), Effect::Moved),
        (requests.iter().any(|r| writes("/comments", r)), Effect::Commented),
        (
            requests.iter().any(|r| writes("/labels", r) && r.body.contains("egregore:under-specified")),
            Effect::MarkedUnderSpecified,
        ),
    ]))
}

#[test]
fn linear_issue_failing_with_move_and_comment_moves_and_comments() -> TestResult {
    assert_eq!(failed_linear("move_and_comment")?, [Effect::Moved, Effect::Commented]);
    Ok(())
}

#[test]
fn linear_issue_failing_with_move_moves_without_a_comment() -> TestResult {
    assert_eq!(failed_linear("move")?, [Effect::Moved]);
    Ok(())
}

#[test]
fn linear_issue_failing_with_comment_comments_and_stays_put() -> TestResult {
    assert_eq!(failed_linear("comment")?, [Effect::Commented]);
    Ok(())
}

#[test]
fn linear_issue_failing_with_none_changes_nothing() -> TestResult {
    assert_eq!(failed_linear("none")?, []);
    Ok(())
}

#[test]
fn github_issue_failing_with_none_changes_nothing() -> TestResult {
    assert_eq!(failed_github("none")?, []);
    Ok(())
}

#[test]
fn a_failing_verdict_with_none_is_still_written_to_the_daemon_log() -> TestResult {
    let repo = TempRepo::new("on-fail-none-log")?;
    repo.write(".agents/egregore.toml", &manifest("kind = \"github\"", "none"))?;
    let issue = serde_json::json!({ "data": { "repository": { "issue": {
        "number": 12, "title": "Open task", "body": OPEN_QUESTION,
        "issueType": { "name": "Feature" }, "status": { "name": "Todo" },
        "labels": { "nodes": [] }, "blockedBy": { "nodes": [] }, "comments": { "nodes": [] }
    } } } })
    .to_string();
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/graphql") => (200, issue.clone()),
        ("GET", _) => (200, "[]".to_owned()),
        _ => (200, "{}".to_owned()),
    })?;
    let app = RepoId::parse("acme/app")?;
    let tracker =
        GitHubAdapter::with_urls(app.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let log = Lines::default();

    run_logged_issue_triage(
        &log,
        &tracker,
        None,
        &app,
        &IssueId::GitHub(12),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path)?, path: &repo.path },
        None,
    )?;

    assert_eq!(log.lines(), ["#12              issue triage: not ready, left alone (has 1 entry under Open) [app]"]);
    Ok(())
}

#[test]
fn github_issue_failing_with_move_and_comment_moves_and_comments() -> TestResult {
    assert_eq!(failed_github("move_and_comment")?, [Effect::Moved, Effect::Commented, Effect::MarkedUnderSpecified]);
    Ok(())
}

#[test]
fn github_issue_failing_with_move_moves_without_a_comment() -> TestResult {
    assert_eq!(failed_github("move")?, [Effect::Moved, Effect::MarkedUnderSpecified]);
    Ok(())
}

#[test]
fn github_issue_failing_with_comment_stays_in_todo_marked_under_specified() -> TestResult {
    assert_eq!(failed_github("comment")?, [Effect::Commented, Effect::MarkedUnderSpecified]);
    Ok(())
}
