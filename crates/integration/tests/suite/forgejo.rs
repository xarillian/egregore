//! Forgejo adapter against a fake Forgejo HTTP server.

use std::sync::Arc;

use crate::support::MockServer;
use egregore_factory_forge::forgejo::{ForgejoAdapter, StagedForgejoTracker};
use egregore_factory_ledger::{SqliteLedger, SqliteStageStore};
use egregore_factory_rules::config::MergeMethod;
use egregore_factory_rules::config::SnagPriorities;
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::Stage;
use egregore_factory_rules::labels::{LabelNames, Priority};
use egregore_factory_rules::ports::{
    CodeForge, HeadGuarded, IssueId, IssueReadinessState, IssueTracker, RepoId, SnagInput, SnagKind, StageStore,
};
use egregore_factory_rules::templates::SNAG;
use egregore_factory_workflows::snags::{SnagDestination, report_snag};

const ISSUE: &str = r#"{"number":7,"title":"Seven","body":"","state":"open","labels":[],"assignees":null,
"user":{"login":"xarillian"},"created_at":"2026-12-13T00:00:00Z","html_url":"http://forge/acme/app/issues/7",
"repository":{"full_name":"acme/app"}}"#;

fn tracker(server: &MockServer) -> Result<StagedForgejoTracker, egregore_factory_rules::error::Error> {
    let adapter = ForgejoAdapter::new(RepoId::parse("acme/app")?, format!("{}/api/v1", server.base_url), "token");
    Ok(StagedForgejoTracker::new(adapter, Arc::new(SqliteStageStore::open_in_memory()?)))
}

fn issue_server() -> std::io::Result<MockServer> {
    MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/user") => (200, r#"{"login":"servitor"}"#.to_owned()),
        ("GET", "/api/v1/repos/acme/app/issues?state=open&type=issues&limit=50&page=1") => (200, format!("[{ISSUE}]")),
        ("GET", "/api/v1/repos/acme/app/issues/7/comments?limit=50&page=1") => (200, "[]".to_owned()),
        ("GET", "/api/v1/repos/acme/app/issues/7/dependencies?limit=50&page=1") => (200, "[]".to_owned()),
        ("PATCH", "/api/v1/repos/acme/app/issues/7") => (200, ISSUE.to_owned()),
        _ => (404, "{}".to_owned()),
    })
}

#[test]
fn an_issue_queues_at_triage_then_reads_as_in_progress_once_claimed() {
    // Setup
    let server = issue_server().expect("mock forgejo");
    let tracker = tracker(&server).expect("tracker");

    // Execute
    let queued = tracker.list_open_issues().expect("queued issues");
    tracker.claim_issue(&IssueId::Forgejo(7)).expect("claim");
    let claimed = tracker.list_open_issues().expect("claimed issues");

    // Assert
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].stage, Stage::Triage);
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].stage, Stage::InProgress);
    let requests = server.requests();
    let assigned = requests.iter().filter(|req| req.method == "PATCH").any(|req| {
        serde_json::from_str::<serde_json::Value>(&req.body).ok().and_then(|body| body.get("assignees").cloned())
            == Some(serde_json::json!(["servitor"]))
    });
    assert!(assigned, "claiming assigns the servitor: {requests:?}");
}

#[test]
fn a_closed_issue_without_a_recorded_stage_is_outside_the_triage_stage() {
    // Setup
    let server = MockServer::start(|req| match req.path.as_str() {
        "/api/v1/repos/acme/app/issues/7" => (200, ISSUE.to_owned()),
        "/api/v1/repos/acme/app/issues/8" => (200, ISSUE.replace(r#""state":"open""#, r#""state":"closed""#)),
        _ => (200, "[]".to_owned()),
    })
    .expect("mock forgejo");
    let tracker = tracker(&server).expect("tracker");

    // Execute
    let open = tracker.get_issue(&IssueId::Forgejo(7)).expect("open issue");
    let closed = tracker.get_issue(&IssueId::Forgejo(8)).expect("closed issue");

    // Assert
    assert_eq!(open.readiness_state, IssueReadinessState::ReadyForTriage);
    let outside = "is in the `closed` stage, not the triage stage".to_owned();
    assert_eq!(closed.readiness_state, IssueReadinessState::OutsideTriageStage(outside));
}

#[test]
fn only_an_open_dependency_blocks_an_issue() {
    // Setup
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/repos/acme/app/issues/7/dependencies?limit=50&page=1") => {
            let closed = ISSUE.replace(r#""number":7"#, r#""number":5"#).replace("open", "closed");
            let open = ISSUE.replace(r#""number":7"#, r#""number":6"#);
            (200, format!("[{closed},{open}]"))
        }
        ("GET", "/api/v1/user") => (200, r#"{"login":"servitor"}"#.to_owned()),
        ("GET", "/api/v1/repos/acme/app/issues/7") => (200, ISSUE.to_owned()),
        ("GET", "/api/v1/repos/acme/app/issues?state=open&type=issues&limit=50&page=1") => (200, format!("[{ISSUE}]")),
        ("GET", "/api/v1/repos/acme/app/issues/7/comments?limit=50&page=1") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock forgejo");
    let tracker = tracker(&server).expect("tracker");

    // Execute
    let queued = tracker.list_open_issues().expect("queued issues");
    let issue = tracker.get_issue(&IssueId::Forgejo(7)).expect("issue");

    // Assert
    assert_eq!(queued[0].open_blockers, ["#6"]);
    assert_eq!(issue.open_blockers, ["#6"]);
}

#[test]
fn a_reported_snag_is_recorded_as_under_specified() {
    // Setup
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/repos/acme/app/labels?limit=50&page=1") => {
            (200, r#"[{"id":1,"name":"snag:repair"},{"id":2,"name":"p1"}]"#.to_owned())
        }
        ("POST", "/api/v1/repos/acme/app/labels") => (201, r#"{"id":3,"name":"Bug"}"#.to_owned()),
        ("POST", "/api/v1/repos/acme/app/issues") => (201, r#"{"number":8}"#.to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock forgejo");
    let repo = RepoId::parse("acme/app").expect("repo");
    let stages = Arc::new(SqliteStageStore::open_in_memory().expect("stage store"));
    let adapter = ForgejoAdapter::new(repo.clone(), format!("{}/api/v1", server.base_url), "token");
    let tracker = StagedForgejoTracker::new(adapter, Arc::<SqliteStageStore>::clone(&stages));
    let snag = SnagInput {
        kind: SnagKind::Repair,
        repo: "acme/app".into(),
        model: "claude-sonnet".into(),
        summary: "node is missing from PATH in daemon-launched shells".into(),
        hypothesis: None,
        reporter: None,
    };

    // Execute
    let outcome = report_snag(
        &SqliteLedger::open_in_memory().expect("ledger"),
        Some(SnagDestination {
            tracker: &tracker,
            priorities: SnagPriorities::default(),
            template: &SNAG.as_shipped(),
        }),
        &snag,
    )
    .expect("snag");

    // Assert
    assert_eq!(outcome.created_issue, Some(IssueId::Forgejo(8)));
    let recorded = stages.stages(&repo, TrackerKind::Forgejo).expect("stages");
    assert_eq!(recorded.get(&IssueId::Forgejo(8)), Some(&Stage::UnderSpecified));
}

#[test]
fn sync_creates_only_priority_and_duplicate_labels_on_forgejo() {
    // Setup
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/repos/acme/app/labels?limit=50&page=1") => (200, "[]".to_owned()),
        ("POST", "/api/v1/repos/acme/app/labels") => (201, r#"{"id":1,"name":"created"}"#.to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock forgejo");
    let adapter =
        ForgejoAdapter::new(RepoId::parse("acme/app").expect("repo"), format!("{}/api/v1", server.base_url), "token");

    // Execute
    let report = egregore_factory_workflows::sync::sync_labels(
        &adapter,
        TrackerKind::Forgejo,
        &egregore_factory_rules::labels::LabelNames::default(),
    )
    .expect("sync labels");

    // Assert
    assert_eq!(report.created_labels, ["duplicate", "p0", "p1", "p2", "p3"]);
}

#[test]
fn a_merge_names_the_head_it_expected_and_reads_a_moved_head_as_moved() {
    // Setup
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/v1/repos/acme/app/pulls/9/merge") => (409, r#"{"message":"head out of date"}"#.to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock forgejo");
    let forge =
        ForgejoAdapter::new(RepoId::parse("acme/app").expect("repo"), format!("{}/api/v1", server.base_url), "token");

    // Execute
    let outcome = forge.merge_pull_request(9, "abc123", MergeMethod::Squash).expect("merge");

    // Assert
    assert_eq!(outcome, HeadGuarded::HeadMoved);
    let request = server.requests().into_iter().find(|req| req.method == "POST").expect("merge request");
    let body: serde_json::Value = serde_json::from_str(&request.body).expect("merge payload");
    assert_eq!(body["head_commit_id"], serde_json::json!("abc123"));
    assert_eq!(body["Do"], serde_json::json!("squash"));
}

#[test]
fn an_issue_reads_a_priority_label_the_project_renamed() {
    // Setup
    let labelled = ISSUE.replace(r#""labels":[]"#, r#""labels":[{"id":3,"name":"urgent"}]"#);
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/user") => (200, r#"{"login":"servitor"}"#.to_owned()),
        ("GET", "/api/v1/repos/acme/app/issues?state=open&type=issues&limit=50&page=1") => {
            (200, format!("[{labelled}]"))
        }
        ("GET", "/api/v1/repos/acme/app/issues/7/comments?limit=50&page=1") => (200, "[]".to_owned()),
        ("GET", "/api/v1/repos/acme/app/issues/7/dependencies?limit=50&page=1") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock forgejo");
    let names = LabelNames::new("already-solved".to_owned(), ["urgent", "soon", "later"].map(str::to_owned).to_vec());
    let adapter =
        ForgejoAdapter::new(RepoId::parse("acme/app").expect("repo"), format!("{}/api/v1", server.base_url), "token")
            .with_labels(names);
    let tracker =
        StagedForgejoTracker::new(adapter, Arc::new(SqliteStageStore::open_in_memory().expect("stage store")));

    // Execute
    let queued = tracker.list_open_issues().expect("queued issues");

    // Assert
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].priority, Priority::Position(0));
}

#[test]
fn closing_as_solved_applies_the_duplicate_label_the_project_renamed() {
    // Setup
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/repos/acme/app/labels?limit=50&page=1") => {
            (200, r#"[{"id":9,"name":"already-solved"}]"#.to_owned())
        }
        ("POST", "/api/v1/repos/acme/app/issues/7/comments") => {
            (201, r#"{"id":1,"body":"","created_at":"2026-12-13T00:00:00Z"}"#.to_owned())
        }
        ("POST", "/api/v1/repos/acme/app/issues/7/labels") => (200, "[]".to_owned()),
        ("PATCH", "/api/v1/repos/acme/app/issues/7") => (200, ISSUE.to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock forgejo");
    let names = LabelNames::new("already-solved".to_owned(), vec!["p0".to_owned()]);
    let adapter =
        ForgejoAdapter::new(RepoId::parse("acme/app").expect("repo"), format!("{}/api/v1", server.base_url), "token")
            .with_labels(names);
    let tracker =
        StagedForgejoTracker::new(adapter, Arc::new(SqliteStageStore::open_in_memory().expect("stage store")));

    // Execute
    tracker.close_as_solved(&IssueId::Forgejo(7), "Already solved.").expect("close");

    // Assert
    let labelled =
        server.requests().into_iter().find(|req| req.path.ends_with("/issues/7/labels")).expect("label request");
    let body: serde_json::Value = serde_json::from_str(&labelled.body).expect("label payload");
    assert_eq!(body["labels"], serde_json::json!([9]));
}

#[test]
fn dispatching_triage_asks_for_the_head_on_the_default_branch() {
    // Setup
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/v1/repos/acme/app/actions/workflows/egregore.yml/dispatches") => (204, String::new()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock forgejo");
    let forge =
        ForgejoAdapter::new(RepoId::parse("acme/app").expect("repo"), format!("{}/api/v1", server.base_url), "token");

    // Execute
    forge.dispatch_review_triage(7, "abc123", "main").expect("dispatch");

    // Assert
    let request = server.requests().into_iter().find(|req| req.method == "POST").expect("dispatch request");
    let body: serde_json::Value = serde_json::from_str(&request.body).expect("dispatch payload");
    assert_eq!(body["ref"], serde_json::json!("main"));
    assert_eq!(body["inputs"]["pr_number"], serde_json::json!("7"));
    assert_eq!(body["inputs"]["head_sha"], serde_json::json!("abc123"));
}

#[test]
fn a_maintainer_approval_on_the_head_reads_as_sign_off() {
    // Setup
    let pull = r#"{"number":9,"title":"Nine","body":"","state":"open","merged":false,"mergeable":true,
"head":{"ref":"egregore/issue-9","sha":"abc","repo_id":1},"base":{"ref":"main","sha":"tip","repo_id":1},
"labels":[],"user":{"login":"egregore"},"created_at":"2026-12-13T00:00:00Z"}"#;
    let reviews = r#"[{"id":1,"user":{"login":"xarillian"},"state":"APPROVED","commit_id":"abc"}]"#;
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/repos/acme/app/pulls?state=open&limit=50&page=1") => (200, format!("[{pull}]")),
        ("GET", "/api/v1/repos/acme/app/commits/abc/status") => (200, r#"{"statuses":[]}"#.to_owned()),
        ("GET", "/api/v1/repos/acme/app/actions/runs?head_sha=abc&event=pull_request&limit=50") => {
            (200, r#"{"workflow_runs":[]}"#.to_owned())
        }
        ("GET", "/api/v1/repos/acme/app/pulls/9/reviews?limit=50&page=1") => (200, reviews.to_owned()),
        ("GET", "/api/v1/repos/acme/app/pulls/9/reviews/1/comments") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock forgejo");
    let forge =
        ForgejoAdapter::new(RepoId::parse("acme/app").expect("repo"), format!("{}/api/v1", server.base_url), "token")
            .with_queue(egregore_factory_rules::queue::QueueFilter::default(), "xarillian");

    // Execute
    let open = forge.list_open_pull_requests().expect("open pull requests");

    // Assert
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].approval, egregore_factory_rules::ports::Approval::Maintainer);
}

#[test]
fn opening_a_pull_request_asks_the_maintainer_to_review_it() {
    // Setup
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/user") => (200, r#"{"login":"egregore"}"#.to_owned()),
        ("POST", "/api/v1/repos/acme/app/pulls") => {
            (201, r#"{"number":9,"html_url":"http://forge/acme/app/pulls/9"}"#.to_owned())
        }
        ("POST", "/api/v1/repos/acme/app/pulls/9/requested_reviewers") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock forgejo");
    let forge =
        ForgejoAdapter::new(RepoId::parse("acme/app").expect("repo"), format!("{}/api/v1", server.base_url), "token")
            .with_maintainer("austin");

    // Execute
    forge
        .create_pull_request(&egregore_factory_rules::ports::PullRequestDraft {
            title: "Fix".to_owned(),
            body: "Closes #7".to_owned(),
            head_branch: "egregore/issue-7".to_owned(),
            base_branch: "main".to_owned(),
        })
        .expect("create pull request");

    // Assert
    let request =
        server.requests().into_iter().find(|req| req.path.ends_with("/requested_reviewers")).expect("reviewer request");
    let body: serde_json::Value = serde_json::from_str(&request.body).expect("reviewer payload");
    assert_eq!(body["reviewers"], serde_json::json!(["austin"]));
}

#[test]
fn a_branch_protection_refusal_is_an_error_not_a_moved_head() {
    // Setup
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/v1/repos/acme/app/pulls/9/merge") => (
            405,
            r#"{"message":"not allowed to merge [reason: Not all required status checks successful]"}"#.to_owned(),
        ),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock forgejo");
    let forge =
        ForgejoAdapter::new(RepoId::parse("acme/app").expect("repo"), format!("{}/api/v1", server.base_url), "token");

    // Execute
    let outcome = forge.merge_pull_request(9, "abc123", MergeMethod::Squash);

    // Assert
    assert!(outcome.is_err(), "a protection refusal is not a moved head");
}

#[test]
fn the_head_ci_run_is_found_even_though_forgejo_ignores_the_head_sha_filter() {
    // Setup
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/repos/acme/app/actions/runs?event=pull_request&limit=50") => (
            200,
            r#"{"workflow_runs":[{"id":4,"status":"success","event":"pull_request","commit_sha":"abc",
                "created":"2026-12-14T02:58:00Z","workflow_id":"ci.yml"}]}"#
                .to_owned(),
        ),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock forgejo");
    let forge =
        ForgejoAdapter::new(RepoId::parse("acme/app").expect("repo"), format!("{}/api/v1", server.base_url), "token");

    // Execute
    let run = forge.latest_ci_run("abc").expect("latest run");

    // Assert
    assert_eq!(run.and_then(|run| run.conclusion).as_deref(), Some("success"));
}
