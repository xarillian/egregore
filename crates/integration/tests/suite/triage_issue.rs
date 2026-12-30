use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use crate::support::{
    self, ClassifierSet, MockServer, RecordedRequest, TempRepo, TestResult, create_executable_script,
    github_status_moves, github_status_reply, write_standard_classifiers,
};
use egregore_factory_classify::harness_vote::HarnessClassifierAdapter;
use egregore_factory_classify::jev::JevAdapter;
use egregore_factory_forge::forgejo::{ForgejoAdapter, StagedForgejoTracker};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_ledger::{SqliteLedger, SqliteStageStore};
use egregore_factory_rules::config::{LinearStates, ProjectConfig, TrackerKind};
use egregore_factory_rules::daemon::Stage;
use egregore_factory_rules::ports::{IssueId, IssueTracker, RepoId, StageStore as _};
use egregore_factory_workflows::triage::issue::{IssueTriageOutcome, TriagedProject, run_issue_triage};
use egregore_factory_workflows::triage::operator_questions::TriageStores;
use rusqlite::Connection;

fn github_issue_graphql(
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
                    "status": { "name": "Todo" },
                    "labels": { "nodes": label_nodes },
                    "blockedBy": { "nodes": [] },
                    "comments": { "nodes": comments }
                }
            }
        }
    })
    .to_string()
}

fn linear_issue_graphql(identifier: &str, title: &str, description: &str, state: &str) -> String {
    serde_json::json!({
        "data": {
            "issue": {
                "id": "uuid-chr-197",
                "identifier": identifier,
                "title": title,
                "description": description,
                "state": { "name": state },
                "labels": { "nodes": [{ "name": "Feature" }] },
                "comments": { "nodes": [] },
                "inverseRelations": { "nodes": [] },
                "team": {
                    "id": "team-ops",
                    "key": "OPS",
                    "states": {
                        "nodes": [
                            { "id": "st-todo", "name": "Todo", "type": "unstarted" },
                            { "id": "st-queued", "name": "Queued", "type": "unstarted" },
                            { "id": "st-agent-queue", "name": "Agent Queue", "type": "unstarted" },
                            { "id": "st-in-progress", "name": "In Progress", "type": "started" }
                        ]
                    }
                }
            }
        }
    })
    .to_string()
}

#[test]
fn ready_github_issue_passes_jev_and_stays_in_todo_without_under_specified() {
    let repo = TempRepo::new("gh-issue-ready").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");

    let github_server = MockServer::start(|req| {
        if let Some(reply) = github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/graphql") => (
                200,
                github_issue_graphql(
                    12,
                    "Add sync command",
                    "# Description\n\nSync labels.\n\n# Acceptance Criteria\n\nAC1. Creates missing labels.",
                    &["egregore:under-specified"],
                    "Feature",
                    &serde_json::json!([]),
                ),
            ),
            ("DELETE", "/repos/xarillian/egregore/issues/12/labels/egregore%3Aunder-specified") => (204, String::new()),
            _ => (404, "{}".to_owned()),
        }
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

    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "key");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");

    let outcome = run_issue_triage(
        &tracker,
        Some(&jev),
        &RepoId::parse("xarillian/egregore").expect("repo"),
        &IssueId::GitHub(12),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path).expect("manifest"), path: &repo.path },
        Some(TriageStores { ledger: &ledger, board: support::spec_store::empty_specs(), now_epoch_secs: 1_000 }),
    )
    .expect("triage succeeds");

    assert_eq!(outcome, IssueTriageOutcome::Ready);
    assert_eq!(jev_server.requests().len(), 1);
    let requests = github_server.requests();
    assert!(requests.iter().any(|r| r.method == "DELETE" && r.path.ends_with("/labels/egregore%3Aunder-specified")));
    assert!(!requests.iter().any(adds_labels), "a ready issue gains no label: {requests:?}");
    assert!(github_status_moves(&requests).is_empty(), "the daemon claims a ready issue, so triage leaves it in Todo");
}

fn adds_labels(request: &RecordedRequest) -> bool {
    request.method == "POST" && request.path.ends_with("/labels")
}

#[test]
fn linear_issue_triage_moves_ready_to_in_progress_and_open_back_to_todo() {
    let repo = TempRepo::new("linear-issue").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");
    repo.write(
        ".agents/egregore.toml",
        "default_branch = \"master\"\n\n[tracker]\nkind = \"linear\"\nteam_key = \"CHR\"\n",
    )
    .expect("write config");

    let linear_server = MockServer::start(|req| {
        if req.body.contains("issueUpdate") {
            return (200, serde_json::json!({ "data": { "issueUpdate": { "success": true } } }).to_string());
        }
        if req.body.contains("commentCreate") {
            return (200, serde_json::json!({ "data": { "commentCreate": { "success": true } } }).to_string());
        }
        if req.body.contains("CHR-197") {
            return (
                200,
                linear_issue_graphql("CHR-197", "Ready Linear task", "## Description\n\nBounded work.", "Queued"),
            );
        }
        (
            200,
            linear_issue_graphql(
                "CHR-198",
                "Open Linear task",
                "## Description\n\nStuff.\n\n## Open\n\n- Unsettled choice.",
                "Queued",
            ),
        )
    })
    .expect("linear mock");

    let jev_server = MockServer::start(|_req| {
        (
            200,
            serde_json::json!({
                "model": "jev-1.14.0",
                "usage": { "input_tokens": 50 },
                "answers": {
                    "scope": {
                        "choice": "bounded",
                        "probabilities": { "bounded": 0.92, "unbounded": 0.08 }
                    }
                }
            })
            .to_string(),
        )
    })
    .expect("jev mock");

    let tracker = LinearAdapter::with_graphql_url(
        LinearAuth::ApiKey("lin_api_key".to_owned()),
        &linear_server.base_url,
        LinearStates::default(),
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "key");

    let ready = run_issue_triage(
        &tracker,
        Some(&jev),
        &RepoId::parse("xarillian/chorus-rust").expect("repo"),
        &IssueId::Linear("CHR-197".to_owned()),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path).expect("manifest"), path: &repo.path },
        None,
    )
    .expect("ready linear");
    assert_eq!(ready, IssueTriageOutcome::Ready);

    let not_ready = run_issue_triage(
        &tracker,
        Some(&jev),
        &RepoId::parse("xarillian/chorus-rust").expect("repo"),
        &IssueId::Linear("CHR-198".to_owned()),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path).expect("manifest"), path: &repo.path },
        None,
    )
    .expect("not ready linear");
    assert_eq!(not_ready, IssueTriageOutcome::NotReady(vec!["has 1 entry under Open".to_owned()]));

    let reqs = linear_server.requests();
    assert!(reqs.iter().any(|r| r.body.contains("st-agent-queue")));
    assert!(reqs.iter().any(|r| r.body.contains("st-todo")));
    assert!(reqs.iter().any(|r| r.body.contains("commentCreate") && r.body.contains("has 1 entry under Open")));
}

#[test]
fn harness_classifier_votes_across_samples_and_rejects_split_verdict_below_floor() {
    let repo = TempRepo::new("harness-classifier").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");
    let count_file = repo.path.join("sample_count.txt");
    let script_body = format!(
        "#!/usr/bin/env sh\n\
cat >/dev/null\n\
c=$(cat \"{0}\" 2>/dev/null || echo 0)\n\
c=$((c + 1))\n\
echo \"$c\" > \"{0}\"\n\
if [ \"$c\" -eq 3 ]; then\n\
  echo '{{\"answers\":{{\"scope\":\"unbounded\"}}}}'\n\
else\n\
  echo '{{\"answers\":{{\"scope\":\"bounded\"}}}}'\n\
fi\n",
        count_file.display()
    );
    create_executable_script(&repo.path, "mock_harness.sh", &script_body).expect("write script");

    let script_path = repo.path.join("mock_harness.sh").display().to_string();
    repo.write(
        ".agents/egregore.toml",
        &format!(
            "default_branch = \"main\"\n\n[classifier]\nbackend = \"harness\"\nmodel = \"claude\"\ncommand = [\"{script_path}\"]\nsamples = 3\n"
        ),
    )
    .expect("write config");

    let github_server = MockServer::start(|req| {
        if let Some(reply) = github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/graphql") => (
                200,
                github_issue_graphql(
                    20,
                    "Split vote issue",
                    "# Description\n\nBorderline scope.",
                    &[],
                    "Feature",
                    &serde_json::json!([]),
                ),
            ),
            ("POST", "/repos/xarillian/work/issues/20/labels") => (200, "[]".to_owned()),
            ("GET", "/repos/xarillian/work/issues/20/comments?per_page=100") => (200, "[]".to_owned()),
            ("POST", "/repos/xarillian/work/issues/20/comments") => (201, "{}".to_owned()),
            _ => (404, "{}".to_owned()),
        }
    })
    .expect("github mock");

    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/work").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let samples = NonZeroUsize::new(3).expect("3");
    let harness = HarnessClassifierAdapter::new(vec![script_path], samples, "claude").expect("harness");

    let outcome = run_issue_triage(
        &tracker,
        Some(&harness),
        &RepoId::parse("xarillian/work").expect("repo"),
        &IssueId::GitHub(20),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path).expect("manifest"), path: &repo.path },
        None,
    )
    .expect("harness triage runs");

    match outcome {
        IssueTriageOutcome::NotReady(reasons) => {
            assert_eq!(reasons.len(), 1);
            assert!(reasons[0].contains("Harness put 0.67"));
            assert!(reasons[0].contains("unbounded"));
        }
        outcome @ (IssueTriageOutcome::Ready
        | IssueTriageOutcome::Asked { .. }
        | IssueTriageOutcome::OutsideTriageStage(_)) => {
            panic!("expected 2/3 votes (0.67) to fall below 0.80 floor, not {outcome:?}")
        }
    }
}

#[test]
fn fixed_rules_only_backend_passes_clean_issue_without_model_call() {
    let repo = TempRepo::new("backend-none").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");
    repo.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[classifier]\nbackend = \"none\"\n")
        .expect("write config");

    let github_server = MockServer::start(|req| {
        if let Some(reply) = github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/graphql") => (
                200,
                github_issue_graphql(
                    21,
                    "Simple task",
                    "# Description\n\nNo open section.",
                    &[],
                    "Feature",
                    &serde_json::json!([]),
                ),
            ),
            ("DELETE", "/repos/xarillian/work/issues/21/labels/egregore%3Aunder-specified") => (204, String::new()),
            _ => (404, "{}".to_owned()),
        }
    })
    .expect("github mock");

    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/work").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );

    let outcome = run_issue_triage(
        &tracker,
        None,
        &RepoId::parse("xarillian/work").expect("repo"),
        &IssueId::GitHub(21),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path).expect("manifest"), path: &repo.path },
        None,
    )
    .expect("fixed rules pass");

    assert_eq!(outcome, IssueTriageOutcome::Ready);
}

#[test]
fn jev_hold_updates_existing_feedback_comment_and_excludes_bot_comments() {
    let repo = TempRepo::new("issue-jev-hold").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");

    let patched = Arc::new(Mutex::new(false));
    let patched_ref = Arc::clone(&patched);

    let github_server = MockServer::start(move |req| {
        if let Some(reply) = github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/graphql") => (
                200,
                github_issue_graphql(
                    14,
                    "Vague task",
                    "# Description\n\nImprove things.",
                    &[],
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
            ("POST", "/repos/xarillian/egregore/issues/14/labels") => (200, "[]".to_owned()),
            ("GET", "/repos/xarillian/egregore/issues/14/comments?per_page=100") => (
                200,
                serde_json::json!([{ "id": 777, "body": "<!-- egregore:triage-feedback -->\nOld feedback" }])
                    .to_string(),
            ),
            ("PATCH", "/repos/xarillian/egregore/issues/comments/777") => {
                if let Ok(mut guard) = patched_ref.lock() {
                    *guard = true;
                }
                (200, "{}".to_owned())
            }
            _ => (404, "{}".to_owned()),
        }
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

    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "key");

    let outcome = run_issue_triage(
        &tracker,
        Some(&jev),
        &RepoId::parse("xarillian/egregore").expect("repo"),
        &IssueId::GitHub(14),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path).expect("manifest"), path: &repo.path },
        None,
    )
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
            github_issue_graphql(
                15,
                "Good title",
                "# Description\n\nClear scope.",
                &[],
                "Feature",
                &serde_json::json!([]),
            ),
        ),
        _ => (500, "unexpected write".to_owned()),
    })
    .expect("github mock");

    let jev_server = MockServer::start(|_req| (502, "bad gateway".to_owned())).expect("jev mock");
    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "key");

    let result = run_issue_triage(
        &tracker,
        Some(&jev),
        &RepoId::parse("xarillian/egregore").expect("repo"),
        &IssueId::GitHub(15),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path).expect("manifest"), path: &repo.path },
        None,
    );
    assert!(result.is_err());
    assert_eq!(github_server.requests().len(), 1);
}

#[test]
fn classifier_handed_to_triage_runs_with_its_own_model_even_when_the_manifest_says_none() {
    let repo = TempRepo::new("issue-chosen-jev").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");
    repo.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[classifier]\nbackend = \"none\"\n")
        .expect("write config");
    let github_server = MockServer::start(|req| {
        if let Some(reply) = github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/graphql") => (
                200,
                github_issue_graphql(
                    22,
                    "Wide issue",
                    "# Description\n\nEverything.",
                    &[],
                    "Feature",
                    &serde_json::json!([]),
                ),
            ),
            ("POST", "/repos/xarillian/work/issues/22/labels") => (200, "[]".to_owned()),
            ("GET", "/repos/xarillian/work/issues/22/comments?per_page=100") => (200, "[]".to_owned()),
            ("POST", "/repos/xarillian/work/issues/22/comments") => (201, "{}".to_owned()),
            _ => (404, "{}".to_owned()),
        }
    })
    .expect("github mock");
    let jev_server = MockServer::start(|_req| {
        (
            200,
            serde_json::json!({
                "model": "jev-2.0.0",
                "answers": {
                    "scope": { "choice": "unbounded", "probabilities": { "bounded": 0.3, "unbounded": 0.7 } }
                }
            })
            .to_string(),
        )
    })
    .expect("jev mock");
    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/work").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "key").with_model("jev-2.0.0");

    let outcome = run_issue_triage(
        &tracker,
        Some(&jev),
        &RepoId::parse("xarillian/work").expect("repo"),
        &IssueId::GitHub(22),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path).expect("manifest"), path: &repo.path },
        None,
    )
    .expect("triage runs");

    let IssueTriageOutcome::NotReady(reasons) = outcome else { panic!("expected Jev to hold the issue") };
    assert!(reasons[0].contains("Jev put 0.30"), "{reasons:?}");
    let sent: serde_json::Value = serde_json::from_str(&jev_server.requests()[0].body).expect("request JSON");
    assert_eq!(sent["model"], "jev-2.0.0");
}

/// Triages `issue_id` with fixed rules in a project whose tracker is `kind`. Returns the outcome and how many verdicts
/// the ledger recorded.
fn triage_on(
    kind: TrackerKind,
    tracker: &dyn IssueTracker,
    issue_id: &IssueId,
) -> TestResult<(IssueTriageOutcome, i64)> {
    let kind_name = kind.as_str();
    let repo = TempRepo::new(&format!("outside-triage-{kind_name}"))?;
    let required = match kind {
        TrackerKind::GitHub | TrackerKind::GitLab => "",
        TrackerKind::Linear => "team_key = \"CHR\"\n",
        TrackerKind::Forgejo => "host = \"http://forge.example\"\n",
    };
    repo.write(
        ".agents/egregore.toml",
        &format!("default_branch = \"main\"\n\n[tracker]\nkind = \"{kind_name}\"\n{required}"),
    )?;
    let database = repo.path.join("egregore.db");
    let ledger = SqliteLedger::open(&database)?;
    let outcome = run_issue_triage(
        tracker,
        None,
        &RepoId::parse("acme/app")?,
        issue_id,
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path)?, path: &repo.path },
        Some(TriageStores { ledger: &ledger, board: support::spec_store::empty_specs(), now_epoch_secs: 1_000 }),
    )?;
    let verdicts = Connection::open(&database)
        .and_then(|connection| connection.query_row("SELECT COUNT(*) FROM triage_verdicts", [], |row| row.get(0)))?;
    Ok((outcome, verdicts))
}

/// Returns the method and path of each request that changes something: a GraphQL mutation, or a REST call that is not a `GET`.
fn writes(server: &MockServer) -> Vec<(String, String)> {
    let is_graphql_query = |req: &RecordedRequest| {
        serde_json::from_str::<serde_json::Value>(&req.body)
            .is_ok_and(|body| body["query"].as_str().is_some_and(|query| !query.contains("mutation")))
    };
    let requests = server.requests().into_iter().filter(|req| req.method != "GET" && !is_graphql_query(req));
    requests.map(|req| (req.method, req.path)).collect()
}

/// A body that the fixed rules fail, so an issue that triage judges is sent back.
const UNSETTLED_BODY: &str = "# Description\n\nAdd the flag.\n\n## Open\n\n- Which name?";

#[test]
fn a_github_issue_in_progress_is_not_judged_and_nothing_is_written() {
    // Setup
    let server = MockServer::start(|req| {
        if let Some(reply) = github_status_reply(req) {
            return reply;
        }
        let todo = github_issue_graphql(5, "Add the flag", UNSETTLED_BODY, &[], "Feature", &serde_json::json!([]));
        (200, todo.replace(r#"{"name":"Todo"}"#, r#"{"name":"In progress"}"#))
    })
    .expect("github mock");
    let graphql = format!("{}/graphql", server.base_url);
    let tracker = GitHubAdapter::with_urls(RepoId::parse("acme/app").expect("repo"), &server.base_url, graphql, "tok");

    // Execute
    let triaged = triage_on(TrackerKind::GitHub, &tracker, &IssueId::GitHub(5)).expect("triage runs");

    // Assert
    let description = "has status `In progress`, not `Todo`".to_owned();
    assert_eq!(triaged, (IssueTriageOutcome::OutsideTriageStage(description), 0));
    assert_eq!(writes(&server), []);
}

#[test]
fn a_linear_issue_outside_the_triage_state_is_not_judged_and_nothing_is_written() {
    // Setup
    let server =
        MockServer::start(|_req| (200, linear_issue_graphql("CHR-197", "Ready Linear task", UNSETTLED_BODY, "Todo")))
            .expect("linear mock");
    let auth = LinearAuth::ApiKey("lin_api_key".to_owned());
    let tracker = LinearAdapter::with_graphql_url(auth, &server.base_url, LinearStates::default());

    // Execute
    let triaged =
        triage_on(TrackerKind::Linear, &tracker, &IssueId::Linear("CHR-197".to_owned())).expect("triage runs");

    // Assert
    assert_eq!(triaged, (IssueTriageOutcome::OutsideTriageStage("is in Todo, not Queued".to_owned()), 0));
    assert_eq!(writes(&server), []);
}

#[test]
fn a_gitlab_issue_without_the_triage_label_is_not_judged_and_nothing_is_written() {
    // Setup
    let server = MockServer::start(|req| match req.path.as_str() {
        "/projects/acme%2Fapp/issues/5" => (
            200,
            serde_json::json!({
                "iid": 5,
                "title": "Add the flag",
                "description": UNSETTLED_BODY,
                "labels": ["Enhancement"],
                "issue_type": "issue",
                "state": "opened",
                "created_at": "2026-12-04T00:00:00Z"
            })
            .to_string(),
        ),
        _ => (200, "[]".to_owned()),
    })
    .expect("gitlab mock");
    let tracker = GitLabAdapter::with_api_base(RepoId::parse("acme/app").expect("repo"), &server.base_url, "gl-tok");

    // Execute
    let triaged = triage_on(TrackerKind::GitLab, &tracker, &IssueId::GitLab(5)).expect("triage runs");

    // Assert
    let description = "does not carry the `egregore:triage` label".to_owned();
    assert_eq!(triaged, (IssueTriageOutcome::OutsideTriageStage(description), 0));
    assert_eq!(writes(&server), []);
}

#[test]
fn a_forgejo_issue_in_progress_is_not_judged_and_nothing_is_written() {
    // Setup
    let server = MockServer::start(|req| match req.path.as_str() {
        "/api/v1/repos/acme/app/issues/5" => (
            200,
            serde_json::json!({
                "number": 5,
                "title": "Add the flag",
                "body": UNSETTLED_BODY,
                "state": "open",
                "created_at": "2026-12-04T00:00:00Z"
            })
            .to_string(),
        ),
        _ => (200, "[]".to_owned()),
    })
    .expect("forgejo mock");
    let repo = RepoId::parse("acme/app").expect("repo");
    let stages = Arc::new(SqliteStageStore::open_in_memory().expect("stage store"));
    stages.set_stage(&repo, &IssueId::Forgejo(5), Stage::InProgress).expect("record stage");
    let adapter = ForgejoAdapter::new(repo.clone(), format!("{}/api/v1", server.base_url), "token");
    let tracker = StagedForgejoTracker::new(adapter, Arc::<SqliteStageStore>::clone(&stages));

    // Execute
    let triaged = triage_on(TrackerKind::Forgejo, &tracker, &IssueId::Forgejo(5)).expect("triage runs");

    // Assert
    let description = "is in the `in-progress` stage, not the triage stage".to_owned();
    assert_eq!(triaged, (IssueTriageOutcome::OutsideTriageStage(description), 0));
    assert_eq!(writes(&server), []);
    let recorded = stages.stages(&repo, TrackerKind::Forgejo).expect("stages");
    assert_eq!(recorded.get(&IssueId::Forgejo(5)), Some(&Stage::InProgress));
}
