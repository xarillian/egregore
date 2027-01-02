//! Issue triage passes an issue on its text and names the open blockers that hold it back.

use crate::support::TestResult;
use crate::support::{
    ClassifierSet, FixedModel, MockServer, RecordedRequest, TempRepo, github_status_moves, github_status_reply,
    write_standard_classifiers,
};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_rules::config::{LinearStates, ProjectConfig};
use egregore_factory_rules::ports::{IssueId, RepoId};
use egregore_factory_workflows::triage::issue::{IssueTriageOutcome, TriagedProject, run_issue_triage};

/// What a passing triage run left behind: the tracker's requests and what the decision model was asked.
struct TriageRun {
    outcome: IssueTriageOutcome,
    tracker_requests: Vec<RecordedRequest>,
    model: FixedModel,
}

impl TriageRun {
    fn comment_writes(&self) -> Vec<&RecordedRequest> {
        self.tracker_requests.iter().filter(|r| writes_a_comment(r)).collect()
    }

    /// Returns whether any write to the tracker carried `needle`, such as the ready label or state.
    fn wrote(&self, needle: &str) -> bool {
        self.tracker_requests.iter().any(|r| r.method != "GET" && r.body.contains(needle))
    }

    /// Returns whether the run passed a GitHub issue as GitHub does: it lifts `egregore:under-specified` and leaves
    /// the issue in Todo for the daemon to claim.
    fn left_github_issue_in_todo(&self) -> bool {
        let lifted = self
            .tracker_requests
            .iter()
            .any(|r| r.method == "DELETE" && r.path.ends_with("/labels/egregore%3Aunder-specified"));
        lifted && github_status_moves(&self.tracker_requests).is_empty()
    }

    fn classifier_states(&self) -> Vec<String> {
        self.model.requests_seen().iter().map(|r| r.state.to_string()).collect()
    }
}

/// Matches GitHub comment and GitLab note writes over REST, and Linear's `commentCreate` mutation over GraphQL.
fn writes_a_comment(request: &RecordedRequest) -> bool {
    let rest_write = request.method != "GET" && (request.path.contains("/comments") || request.path.contains("/notes"));
    rest_write || request.body.contains("commentCreate")
}

fn passing_model() -> FixedModel {
    FixedModel::answering("scope", "bounded", 0.95, "unbounded")
}

fn triage_github(blockers: &[u64]) -> TestResult<TriageRun> {
    let repo = TempRepo::new("gh-blockers")?;
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
    let blocker_nodes: Vec<serde_json::Value> =
        blockers.iter().map(|n| serde_json::json!({ "number": n, "state": "OPEN", "repository": null })).collect();
    let issue = serde_json::json!({
        "data": { "repository": { "issue": {
            "number": 12,
            "title": "Add sync command",
            "body": "# Description\n\nSync labels.",
            "issueType": { "name": "Feature" },
            "status": { "name": "Todo" },
            "labels": { "nodes": [{ "name": "egregore:under-specified" }] },
            "blockedBy": { "nodes": blocker_nodes },
            "comments": { "nodes": [] }
        } } }
    })
    .to_string();
    let server = MockServer::start(move |req| {
        if let Some(reply) = github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/graphql") => (200, issue.clone()),
            ("DELETE", _) => (204, String::new()),
            ("GET", "/user") => (200, r#"{"login":"egregore-bot","type":"User"}"#.to_owned()),
            ("GET", "/repos/acme/app/issues/12/comments?per_page=100&page=1") => (
                200,
                serde_json::json!([{
                    "id": 777,
                    "body": "<!-- egregore:triage-feedback -->\nOld feedback",
                    "user": { "login": "egregore-bot" }
                }])
                .to_string(),
            ),
            ("PATCH", "/repos/acme/app/issues/comments/777") => (200, "{}".to_owned()),
            _ => (404, "{}".to_owned()),
        }
    })?;
    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("acme/app")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );
    let model = passing_model();

    let outcome = run_issue_triage(
        &tracker,
        Some(&model),
        &RepoId::parse("acme/app")?,
        &IssueId::GitHub(12),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path)?, path: &repo.path },
        None,
    )?;

    Ok(TriageRun { outcome, tracker_requests: server.requests(), model })
}

fn triage_gitlab(blockers: &[u64]) -> TestResult<TriageRun> {
    let repo = TempRepo::new("gl-blockers")?;
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
    repo.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[tracker]\nkind = \"gitlab\"\n")?;
    let links: Vec<serde_json::Value> = blockers
        .iter()
        .map(|iid| serde_json::json!({ "iid": iid, "state": "opened", "link_type": "is_blocked_by" }))
        .collect();
    let links = serde_json::Value::from(links).to_string();
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/projects/acme%2Fapp/issues/5") => (
            200,
            serde_json::json!({
                "iid": 5,
                "title": "Add GitLab sync",
                "description": "# Description\n\nSync labels.",
                "labels": ["egregore:triage", "Enhancement"],
                "issue_type": "issue",
                "created_at": "2026-12-04T00:00:00Z"
            })
            .to_string(),
        ),
        ("GET", "/projects/acme%2Fapp/issues/5/notes?sort=asc&per_page=100&page=1") => (200, "[]".to_owned()),
        ("GET", "/projects/acme%2Fapp/issues/5/links") => (200, links.clone()),
        ("PUT", "/projects/acme%2Fapp/issues/5") => (200, "{}".to_owned()),
        ("POST", "/projects/acme%2Fapp/issues/5/notes") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })?;
    let tracker = GitLabAdapter::with_api_base(RepoId::parse("acme/app")?, &server.base_url, "gl-tok");
    let model = passing_model();

    let outcome = run_issue_triage(
        &tracker,
        Some(&model),
        &RepoId::parse("acme/app")?,
        &IssueId::GitLab(5),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path)?, path: &repo.path },
        None,
    )?;

    Ok(TriageRun { outcome, tracker_requests: server.requests(), model })
}

fn triage_linear(blockers: &[&str]) -> TestResult<TriageRun> {
    let repo = TempRepo::new("linear-blockers")?;
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
    repo.write(
        ".agents/egregore.toml",
        "default_branch = \"main\"\n\n[tracker]\nkind = \"linear\"\nteam_key = \"CHR\"\n",
    )?;
    let relations: Vec<serde_json::Value> = blockers
        .iter()
        .map(
            |id| serde_json::json!({ "type": "blocks", "issue": { "identifier": id, "state": { "type": "started" } } }),
        )
        .collect();
    let issue = serde_json::json!({
        "data": { "issue": {
            "id": "uuid-chr-197",
            "identifier": "CHR-197",
            "title": "Ready Linear task",
            "description": "## Description\n\nBounded work.",
            "state": { "name": "Queued" },
            "labels": { "nodes": [{ "name": "Feature" }] },
            "comments": { "nodes": [] },
            "inverseRelations": { "nodes": relations },
            "team": { "id": "team-ops", "key": "OPS", "states": { "nodes": [
                { "id": "st-todo", "name": "Todo", "type": "unstarted" },
                { "id": "st-queued", "name": "Queued", "type": "unstarted" },
                { "id": "st-agent-queue", "name": "Agent Queue", "type": "unstarted" }
            ] } }
        } }
    })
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
    let model = passing_model();

    let outcome = run_issue_triage(
        &tracker,
        Some(&model),
        &RepoId::parse("acme/app")?,
        &IssueId::Linear("CHR-197".to_owned()),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path)?, path: &repo.path },
        None,
    )?;

    Ok(TriageRun { outcome, tracker_requests: server.requests(), model })
}

#[test]
fn github_pass_with_two_open_blockers_replaces_the_triage_comment_with_one_naming_both() {
    let run = triage_github(&[87, 47]).expect("triage runs");

    assert_eq!(run.outcome, IssueTriageOutcome::Ready);
    assert!(run.left_github_issue_in_todo(), "{:?}", run.tracker_requests);

    let writes = run.comment_writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0].method, "PATCH");
    assert!(writes[0].body.contains("egregore:triage-feedback"));
    assert!(writes[0].body.contains("#87") && writes[0].body.contains("#47"));
    assert!(writes[0].body.contains("once they all close"));
}

#[test]
fn github_pass_without_blockers_leaves_no_comment() {
    let run = triage_github(&[]).expect("triage runs");

    assert_eq!(run.outcome, IssueTriageOutcome::Ready);
    assert!(run.left_github_issue_in_todo(), "{:?}", run.tracker_requests);
    assert!(run.comment_writes().is_empty());
}

#[test]
fn github_blockers_never_reach_the_classifier() {
    let run = triage_github(&[87, 47]).expect("triage runs");

    let states = run.classifier_states();
    assert_eq!(states.len(), 1, "triage asks the model once");
    let state = &states[0];
    assert!(!state.contains("#87") && !state.contains("#47"), "{state}");
}

#[test]
fn gitlab_pass_with_two_open_blockers_posts_one_note_naming_both() {
    let run = triage_gitlab(&[87, 47]).expect("triage runs");

    assert_eq!(run.outcome, IssueTriageOutcome::Ready);
    assert!(run.wrote("egregore:implementation"));

    let writes = run.comment_writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0].method, "POST");
    assert!(writes[0].body.contains("egregore:triage-feedback"));
    assert!(writes[0].body.contains("#87") && writes[0].body.contains("#47"));
}

#[test]
fn gitlab_pass_without_blockers_leaves_no_note() {
    let run = triage_gitlab(&[]).expect("triage runs");

    assert_eq!(run.outcome, IssueTriageOutcome::Ready);
    assert!(run.wrote("egregore:implementation"));
    assert!(run.comment_writes().is_empty());
}

#[test]
fn gitlab_blockers_never_reach_the_classifier() {
    let run = triage_gitlab(&[87, 47]).expect("triage runs");

    let states = run.classifier_states();
    assert_eq!(states.len(), 1, "triage asks the model once");
    let state = &states[0];
    assert!(!state.contains("#87") && !state.contains("#47"), "{state}");
}

#[test]
fn linear_pass_with_two_open_blockers_posts_one_comment_naming_both() {
    let run = triage_linear(&["CHR-87", "CHR-47"]).expect("triage runs");

    assert_eq!(run.outcome, IssueTriageOutcome::Ready);
    assert!(run.wrote("st-agent-queue"));

    let writes = run.comment_writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(writes[0].body.contains("CHR-87") && writes[0].body.contains("CHR-47"));
}

#[test]
fn linear_pass_without_blockers_leaves_no_comment() {
    let run = triage_linear(&[]).expect("triage runs");

    assert_eq!(run.outcome, IssueTriageOutcome::Ready);
    assert!(run.wrote("st-agent-queue"));
    assert!(run.comment_writes().is_empty());
}

#[test]
fn linear_blockers_never_reach_the_classifier() {
    let run = triage_linear(&["CHR-87", "CHR-47"]).expect("triage runs");

    let states = run.classifier_states();
    assert_eq!(states.len(), 1, "triage asks the model once");
    let state = &states[0];
    assert!(!state.contains("CHR-87") && !state.contains("CHR-47"), "{state}");
}
