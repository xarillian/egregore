use egregore_factory_rules::ports::{
    CodeForge as _, FinishedIssues, HeadCi, IssueReadinessState, IssueTracker as _, LabelActor, LabelChangeKind, RepoId,
};
use egregore_test_support::http::{MockHttpServer, MockResponse};

use super::{GitHubAdapter, GraphQlLabelEvent, GraphQlPrHeadCommit, latest_label_actors, parse_graphql_head_ci};

/// Builds a head commit from `(workflow, status, conclusion, updated_at)` suites.
fn head(suites: &[(&str, &str, Option<&str>, &str)]) -> GraphQlPrHeadCommit {
    head_of(&suites.iter().map(|suite| check_suite(*suite, &[])).collect::<Vec<_>>())
}

/// Builds a `(workflow, status, conclusion, updated_at)` suite whose jobs ended with the conclusions `jobs`.
fn check_suite(
    (workflow, status, conclusion, at): (&str, &str, Option<&str>, &str),
    jobs: &[&str],
) -> serde_json::Value {
    let jobs: Vec<_> = jobs.iter().map(|job| serde_json::json!({ "conclusion": job })).collect();
    serde_json::json!({
        "status": status,
        "conclusion": conclusion,
        "createdAt": "2026-12-08T10:00:00Z",
        "updatedAt": at,
        "workflowRun": { "url": format!("https://ci.example/{workflow}"), "workflow": { "name": workflow } },
        "checkRuns": { "nodes": jobs },
    })
}

fn head_of(suites: &[serde_json::Value]) -> GraphQlPrHeadCommit {
    serde_json::from_value(serde_json::json!({ "checkSuites": { "nodes": suites } })).expect("head commit")
}

fn ci(suites: &[(&str, &str, Option<&str>, &str)]) -> HeadCi {
    parse_graphql_head_ci(Some(&head(suites))).expect("head CI")
}

#[test]
fn a_head_passes_only_when_every_workflow_passed_and_none_still_runs() {
    // Setup
    let all_passed = [
        ("CI", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:00:00Z"),
        ("Docs", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:05:00Z"),
    ];
    let one_running = [
        ("CI", "IN_PROGRESS", None, "2026-12-08T11:00:00Z"),
        ("Docs", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:05:00Z"),
    ];

    // Execute
    let passed = ci(&all_passed);
    let running = ci(&one_running);

    // Assert
    assert_eq!(passed, HeadCi::Passed);
    assert_eq!(running, HeadCi::Unfinished);
}

#[test]
fn a_failed_workflow_is_not_hidden_by_another_that_passed_later() {
    // Setup
    let suites = [
        ("CI", "COMPLETED", Some("FAILURE"), "2026-12-08T11:00:00Z"),
        ("Docs", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:05:00Z"),
    ];

    // Execute
    let head_ci = ci(&suites);

    // Assert
    let HeadCi::Failed(failure) = head_ci else { panic!("expected a failure, got {head_ci:?}") };
    assert_eq!((failure.workflow_name.as_str(), failure.has_newer_run), ("CI", false));
}

#[test]
fn a_workflow_that_passed_on_a_later_run_no_longer_fails_the_head() {
    // Setup
    let suites = [
        ("CI", "COMPLETED", Some("FAILURE"), "2026-12-08T11:00:00Z"),
        ("CI", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:10:00Z"),
    ];

    // Execute
    let head_ci = ci(&suites);

    // Assert
    assert_eq!(head_ci, HeadCi::Passed);
}

#[test]
fn a_failed_triage_workflow_leaves_the_heads_ci_as_the_other_workflows_left_it() {
    // Setup
    let suites = [
        ("CI", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:00:00Z"),
        ("Egregore", "COMPLETED", Some("FAILURE"), "2026-12-08T11:05:00Z"),
    ];

    // Execute
    let head_ci = ci(&suites);

    // Assert
    assert_eq!(head_ci, HeadCi::Passed);
}

#[test]
fn a_failure_with_a_run_still_going_reports_the_newer_run() {
    // Setup
    let suites =
        [("CI", "COMPLETED", Some("FAILURE"), "2026-12-08T11:00:00Z"), ("CI", "QUEUED", None, "2026-12-08T11:10:00Z")];

    // Execute
    let head_ci = ci(&suites);

    // Assert
    let HeadCi::Failed(failure) = head_ci else { panic!("expected a failure, got {head_ci:?}") };
    assert!(failure.has_newer_run);
}

#[test]
fn parse_graphql_head_ci_carries_database_id_when_present_and_none_when_omitted() {
    // Setup
    let with_id: GraphQlPrHeadCommit = serde_json::from_value(serde_json::json!({
        "checkSuites": {
            "nodes": [{
                "status": "COMPLETED",
                "conclusion": "FAILURE",
                "createdAt": "2026-12-08T10:00:00Z",
                "updatedAt": "2026-12-08T11:00:00Z",
                "workflowRun": { "databaseId": 47, "url": "https://ci.example/CI", "workflow": { "name": "CI" } }
            }]
        }
    }))
    .expect("commit with id");
    let without_id = head(&[("CI", "COMPLETED", Some("FAILURE"), "2026-12-08T11:00:00Z")]);

    // Execute
    let ci_with_id = parse_graphql_head_ci(Some(&with_id)).expect("head CI with id");
    let ci_without_id = parse_graphql_head_ci(Some(&without_id)).expect("head CI without id");

    // Assert
    let HeadCi::Failed(with_failure) = ci_with_id else { panic!("expected failure, got {ci_with_id:?}") };
    assert_eq!(with_failure.run_id, Some(47));

    let HeadCi::Failed(without_failure) = ci_without_id else { panic!("expected failure, got {ci_without_id:?}") };
    assert_eq!(without_failure.run_id, None);
}

/// 2026-12-05T16:00:00Z, when the first event in each `events` list happened.
const FIRST_EVENT_AT: u64 = 1_796_486_400;

/// Returns timeline events a minute apart, starting at `FIRST_EVENT_AT`.
fn events(changes: &[(&str, &str, &str)]) -> Vec<GraphQlLabelEvent> {
    let nodes = changes
        .iter()
        .enumerate()
        .map(|(minute, (label, actor_type, login))| {
            serde_json::json!({
                "createdAt": format!("2026-12-05T16:{minute:02}:00Z"),
                "label": { "name": label },
                "actor": { "__typename": actor_type, "login": login },
            })
        })
        .collect();
    serde_json::from_value(serde_json::Value::Array(nodes)).expect("timeline events")
}

fn actor(label: &str, change: LabelChangeKind, actor: &str, minute: u64) -> LabelActor {
    LabelActor { label: label.to_owned(), change, actor: actor.to_owned(), at_epoch_secs: FIRST_EVENT_AT + minute * 60 }
}

#[test]
fn the_latest_application_and_removal_of_each_label_names_its_actor_and_time() {
    // Setup
    let labeled =
        events(&[("egregore:triage", "User", "xarillian"), ("egregore:implementation", "Bot", "github-actions")]);
    let unlabeled = events(&[("egregore:triage", "User", "mallory"), ("egregore:triage", "Bot", "github-actions")]);

    // Execute
    let actors = latest_label_actors(labeled, unlabeled).expect("readable times");

    // Assert
    assert_eq!(
        actors,
        [
            actor("egregore:implementation", LabelChangeKind::Added, "github-actions[bot]", 1),
            actor("egregore:triage", LabelChangeKind::Added, "xarillian", 0),
            actor("egregore:triage", LabelChangeKind::Removed, "github-actions[bot]", 1),
        ]
    );
}

#[test]
fn a_label_event_with_an_unreadable_time_fails_the_read() {
    // Setup
    let labeled = serde_json::from_value(serde_json::json!([
        { "createdAt": "yesterday", "label": { "name": "egregore:triage" }, "actor": null }
    ]))
    .expect("timeline events");

    // Execute
    let actors = latest_label_actors(labeled, Vec::new());

    // Assert
    assert!(actors.is_err(), "{actors:?}");
}

#[test]
fn finished_workflow_runs_keeps_the_runs_of_one_workflow_on_the_pull_requests_own_branch_since_it_opened() {
    // Setup
    use crate::testing::open_pull_request;
    use egregore_factory_rules::ports::{CodeForge as _, FinishedRun, RepoId, RunOutcome};
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    let run = |name: &str, conclusion: Option<&str>, repo: Option<&str>| {
        serde_json::json!({
            "id": 1,
            "name": name,
            "html_url": "https://ci.example/1",
            "conclusion": conclusion,
            "head_sha": "sha-7",
            "run_attempt": 1,
            "run_started_at": "2026-12-05T16:00:00Z",
            "updated_at": "2026-12-05T16:01:00Z",
            "head_repository": repo.map(|full_name| serde_json::json!({ "full_name": full_name })),
        })
    };
    let runs = serde_json::json!({ "workflow_runs": [
        run("CI", Some("failure"), Some("Acme/app")),
        run("CI", Some("success"), Some("acme/app")),
        run("CI", Some("cancelled"), Some("acme/app")),
        run("CI", None, Some("acme/app")),
        run("Docs", Some("success"), Some("acme/app")),
        run("CI", Some("success"), Some("mallory/app")),
        run("CI", Some("success"), None),
    ] })
    .to_string();
    let server = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        "/repos/acme/app/pulls/7" => MockResponse::json(200, r#"{"created_at":"2026-12-05T15:00:00Z"}"#),
        "/repos/acme/app/actions/runs?branch=feat%2F7&created=%3E%3D2026-12-05T15%3A00%3A00Z&per_page=100" => {
            MockResponse::json(200, runs.clone())
        }
        path => MockResponse::text(404, format!("unhandled {path}")),
    })
    .expect("server");
    let repo = RepoId::parse("acme/app").expect("repo");
    let graphql = format!("{}/graphql", server.base_url());
    let adapter = super::GitHubAdapter::with_urls(repo, server.base_url(), graphql, "tok");
    let pr = open_pull_request(7, "feat/7");

    // Execute
    let finished = adapter.finished_workflow_runs(&pr, "CI").expect("runs");

    // Assert
    let ended = |outcome| FinishedRun {
        outcome,
        head_sha: "sha-7".to_owned(),
        started_at_epoch_secs: FIRST_EVENT_AT,
        finished_at_epoch_secs: FIRST_EVENT_AT + 60,
    };
    assert_eq!(finished, [ended(RunOutcome::Failed), ended(RunOutcome::Passed)]);
}

#[test]
fn finished_workflow_runs_counts_each_attempt_of_a_re_run_with_its_own_times() {
    // Setup
    use egregore_factory_rules::ports::{CodeForge as _, RepoId, RunOutcome};
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    use crate::testing::open_pull_request;

    let attempt = |number: u64, conclusion: &str| {
        serde_json::json!({
            "id": 5,
            "name": "CI",
            "html_url": "https://ci.example/5",
            "conclusion": conclusion,
            "head_sha": "sha-7",
            "run_attempt": number,
            "run_started_at": format!("2026-12-05T16:0{number}:00Z"),
            "updated_at": format!("2026-12-05T16:0{number}:30Z"),
            "head_repository": { "full_name": "acme/app" },
        })
    };
    let runs = serde_json::json!({ "workflow_runs": [attempt(3, "success")] }).to_string();
    let (first, second) = (attempt(1, "failure").to_string(), attempt(2, "cancelled").to_string());
    let server = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        "/repos/acme/app/pulls/7" => MockResponse::json(200, r#"{"created_at":"2026-12-05T15:00:00Z"}"#),
        "/repos/acme/app/actions/runs/5/attempts/1" => MockResponse::json(200, first.clone()),
        "/repos/acme/app/actions/runs/5/attempts/2" => MockResponse::json(200, second.clone()),
        path if path.starts_with("/repos/acme/app/actions/runs?branch=") => MockResponse::json(200, runs.clone()),
        path => MockResponse::text(404, format!("unhandled {path}")),
    })
    .expect("server");
    let repo = RepoId::parse("acme/app").expect("repo");
    let graphql = format!("{}/graphql", server.base_url());
    let adapter = super::GitHubAdapter::with_urls(repo, server.base_url(), graphql, "tok");

    // Execute
    let finished = adapter.finished_workflow_runs(&open_pull_request(7, "feat/7"), "CI").expect("runs");

    // Assert
    let times: Vec<_> =
        finished.iter().map(|run| (run.outcome, run.started_at_epoch_secs, run.finished_at_epoch_secs)).collect();
    assert_eq!(
        times,
        [
            (RunOutcome::Failed, FIRST_EVENT_AT + 60, FIRST_EVENT_AT + 90),
            (RunOutcome::Passed, FIRST_EVENT_AT + 180, FIRST_EVENT_AT + 210),
        ]
    );
}

#[test]
fn a_cancelled_run_newer_than_a_passed_one_of_its_workflow_leaves_the_head_cancelled() {
    // Setup
    let suites = [
        ("CI", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:00:00Z"),
        ("CI", "COMPLETED", Some("CANCELLED"), "2026-12-08T11:10:00Z"),
        ("Docs", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:20:00Z"),
    ];

    // Execute
    let head_ci = ci(&suites);

    // Assert
    assert_eq!(head_ci, HeadCi::Other("cancelled".to_owned()));
}

#[test]
fn a_run_that_succeeded_with_a_cancelled_job_leaves_the_head_cancelled_until_a_later_run_passes() {
    // Setup
    let tolerated =
        check_suite(("CI", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:00:00Z"), &["SUCCESS", "CANCELLED"]);
    let passed = check_suite(("CI", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:10:00Z"), &["SUCCESS", "SKIPPED"]);
    let runs = [tolerated, passed];
    let (cancelled, passed_later) = (head_of(&runs[..1]), head_of(&runs));

    // Execute
    let cancelled = parse_graphql_head_ci(Some(&cancelled)).expect("head CI");
    let passed_later = parse_graphql_head_ci(Some(&passed_later)).expect("head CI");

    // Assert
    assert_eq!(cancelled, HeadCi::Other("cancelled".to_owned()));
    assert_eq!(passed_later, HeadCi::Passed);
}

#[test]
fn a_failed_workflow_is_reported_over_one_with_a_cancelled_job() {
    // Setup
    let head = head_of(&[
        check_suite(("CI", "COMPLETED", Some("FAILURE"), "2026-12-08T11:00:00Z"), &["FAILURE", "CANCELLED"]),
        check_suite(("Docs", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:05:00Z"), &["CANCELLED"]),
    ]);

    // Execute
    let head_ci = parse_graphql_head_ci(Some(&head)).expect("head CI");

    // Assert
    let HeadCi::Failed(failure) = head_ci else { panic!("expected a failure, got {head_ci:?}") };
    assert_eq!(failure.workflow_name, "CI");
}

#[test]
fn issue_triage_may_judge_an_issue_only_while_its_status_is_todo() {
    // Setup
    let statuses = [Some("Todo"), Some("Backlog"), Some("In Progress"), None];

    // Execute
    let ready = statuses.map(|status| super::tracker::readiness_state(status) == IssueReadinessState::ReadyForTriage);

    // Assert
    assert_eq!(ready, [true, false, false, false]);
}

#[test]
fn every_page_of_open_pull_requests_is_listed() {
    // Setup
    let page = |number: u64, next: Option<&str>| {
        serde_json::json!({ "data": { "repository": { "pullRequests": {
            "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
            "nodes": [{
                "number": number, "title": "One", "headRefOid": "sha", "headRefName": "feat", "baseRefName": "main",
                "isDraft": false, "mergeable": "MERGEABLE", "reviewThreads": { "totalCount": 0, "nodes": [] },
                "labels": { "nodes": [] }, "labeled": { "nodes": [] }, "unlabeled": { "nodes": [] },
                "commits": { "nodes": [] }
            }]
        } } } })
        .to_string()
    };
    let server = MockHttpServer::with_handler(move |request| {
        let next_page = request.body.contains("cursor-1");
        MockResponse::json(200, if next_page { page(2, None) } else { page(1, Some("cursor-1")) })
    })
    .expect("github");
    let repo = RepoId::parse("acme/app").expect("repo");
    let github = GitHubAdapter::with_urls(repo, server.base_url(), format!("{}/graphql", server.base_url()), "tok");

    // Execute
    let listed = github.list_open_pull_requests().expect("pull requests");

    // Assert
    assert_eq!(listed.iter().map(|pr| pr.number).collect::<Vec<_>>(), [1, 2]);
}

#[test]
fn every_page_of_a_pull_requests_reviews_and_events_is_listed() {
    // Setup
    let server = MockHttpServer::with_handler(|request| {
        let last_page = request.path.ends_with("page=2");
        let count = if last_page { 1 } else { 100 };
        let item = serde_json::json!({
            "user": { "login": "maintainer" }, "state": if last_page { "APPROVED" } else { "COMMENTED" },
            "commit_id": "sha", "event": if last_page { "labeled" } else { "mentioned" },
            "label": null, "actor": null, "created_at": "2026-12-13T00:00:00Z"
        });
        MockResponse::json(200, serde_json::Value::from(vec![item; count]).to_string())
    })
    .expect("github");
    let repo = RepoId::parse("acme/app").expect("repo");
    let github = GitHubAdapter::with_urls(repo, server.base_url(), format!("{}/graphql", server.base_url()), "tok");

    // Execute
    let reviews = github.list_pr_reviews(7).expect("reviews");
    let events = github.list_issue_events(7).expect("events");

    // Assert
    assert_eq!((reviews.len(), events.len()), (101, 101));
    assert_eq!(reviews[100].state, "APPROVED");
    assert_eq!(events[100].event, "labeled");
}

#[test]
fn every_page_of_issues_is_graphed() {
    // Setup
    let page = |number: u64, next: Option<&str>| {
        serde_json::json!({ "data": { "repository": { "issues": {
            "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
            "nodes": [{
                "id": format!("issue-{number}"),
                "number": number, "title": "One", "url": "https://forge.example/1", "state": "OPEN", "status": null,
                "repository": { "nameWithOwner": "acme/app" },
                "blockedBy": { "nodes": [] }
            }]
        } } } })
        .to_string()
    };
    let server = MockHttpServer::with_handler(move |request| {
        let next_page = request.body.contains("cursor-1");
        MockResponse::json(200, if next_page { page(2, None) } else { page(1, Some("cursor-1")) })
    })
    .expect("github");
    let repo = RepoId::parse("acme/app").expect("repo");
    let github = GitHubAdapter::with_urls(repo, server.base_url(), format!("{}/graphql", server.base_url()), "tok");

    // Execute
    let graphed = github.list_blocking_relations(FinishedIssues::Blocking).expect("issues");

    // Assert
    assert_eq!(graphed.into_iter().map(|issue| issue.key).collect::<Vec<_>>(), ["#1", "#2"]);
}
