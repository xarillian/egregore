//! Unit tests for the Forgejo adapter's payload mappings.

use egregore_factory_rules::ports::CheckSource;
use egregore_factory_rules::ports::{CodeForge as _, CommentTarget, HeadCi, Mergeability, RunOutcome};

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

#[test]
fn forgejo_branch_protection_and_action_run_helpers_cover_all_variants() {
    // Setup
    let by_branch: super::types::ForgejoBranchProtection = serde_json::from_value(serde_json::json!({
        "branch_name": "main",
        "enable_status_check": true,
        "status_check_contexts": ["ci"],
        "apply_to_admins": true,
    }))
    .expect("by_branch");
    let by_rule: super::types::ForgejoBranchProtection = serde_json::from_value(serde_json::json!({
        "rule_name": "release",
        "enable_status_check": false,
    }))
    .expect("by_rule");
    let cancelled_run: super::types::ForgejoActionRun = serde_json::from_value(serde_json::json!({
        "id": 10,
        "title": "Egregore",
        "status": "canceled",
        "created": "2026-12-13T00:00:00Z",
        "event_payload": "{\"issue\": {\"number\": 22}}",
    }))
    .expect("cancelled");
    let running_run: super::types::ForgejoActionRun = serde_json::from_value(serde_json::json!({
        "id": 11,
        "title": "CI",
        "status": "running",
    }))
    .expect("running");
    let issue: ForgejoIssue = serde_json::from_value(serde_json::json!({
        "number": 1,
        "title": "Closed",
        "state": "closed",
        "labels": [{"id": 1, "name": "bug"}],
        "assignees": [{"login": "alice"}],
        "created_at": "2026-12-13T00:00:00Z",
    }))
    .expect("issue");

    // Execute / Assert
    assert!(by_branch.matches_branch("main"));
    assert!(!by_branch.matches_branch("dev"));
    assert_eq!(by_branch.rule(), Some("main"));
    assert!(by_rule.matches_branch("release"));
    assert_eq!(by_rule.rule(), Some("release"));
    assert_eq!(cancelled_run.conclusion(), Some("cancelled"));
    assert!(cancelled_run.is_triage_run());
    assert_eq!(cancelled_run.pull_request_number(), Some(22));
    assert!(cancelled_run.created_epoch_secs() > 0);
    assert_eq!(running_run.conclusion(), None);
    assert!(!running_run.is_triage_run());
    assert_eq!(running_run.pull_request_number(), None);
    assert!(issue.is_closed());
    assert_eq!(issue.label_names(), ["bug"]);
    assert_eq!(issue.assignee_logins(), ["alice"]);
}

#[test]
fn forgejo_adapter_exercises_pull_request_ci_merge_rules_and_comment_endpoints() {
    // Setup
    use egregore_factory_rules::config::MergeMethod;
    use egregore_factory_rules::labels::LabelSpec;
    use egregore_factory_rules::ports::{
        Approval, BranchPullRequestState, CodeForge as _, CommitStatusRequest, HeadCi, HeadGuarded, PullRequestDraft,
        PullRequestOrigin, RequiredCheck, WatchedTargets,
    };
    use egregore_factory_rules::triage::review_rules::CheckConclusion;
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    let server = MockHttpServer::with_handler(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/user") => MockResponse::json(200, r#"{"login":"bot-user"}"#),
        ("GET", "/api/v1/repos/acme/app/pulls/7") => MockResponse::json(
            200,
            r#"{
                "number": 7,
                "title": "Fix bug",
                "body": "Details",
                "state": "open",
                "merged": false,
                "mergeable": true,
                "head": {"ref": "feat/x", "sha": "sha-head", "repo_id": 1},
                "base": {"ref": "main", "sha": "sha-base", "repo_id": 1},
                "labels": [{"id": 1, "name": "egregore:review"}],
                "user": {"login": "dev"}
            }"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/pulls?state=open") => MockResponse::json(
            200,
            r#"[
                {
                    "number": 7,
                    "title": "Fix bug",
                    "body": "Details",
                    "state": "open",
                    "merged": false,
                    "mergeable": true,
                    "head": {"ref": "feat/x", "sha": "sha-head", "repo_id": 1},
                    "base": {"ref": "main", "sha": "sha-base", "repo_id": 1},
                    "labels": [{"id": 1, "name": "egregore:review"}],
                    "user": {"login": "dev"}
                },
                {
                    "number": 10,
                    "title": "Failing CI",
                    "body": "Details",
                    "state": "open",
                    "merged": false,
                    "mergeable": false,
                    "head": {"ref": "feat/fail", "sha": "sha-fail", "repo_id": 1},
                    "base": {"ref": "main", "sha": "sha-base", "repo_id": 1},
                    "labels": [],
                    "user": {"login": "dev"}
                }
            ]"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/pulls?state=all") => MockResponse::json(
            200,
            r#"[
                {
                    "number": 7,
                    "title": "Open",
                    "state": "open",
                    "merged": false,
                    "head": {"ref": "feat/open", "sha": "s1"},
                    "base": {"ref": "main", "sha": "b1"}
                },
                {
                    "number": 8,
                    "title": "Merged",
                    "state": "closed",
                    "merged": true,
                    "merge_commit_sha": "m8",
                    "head": {"ref": "feat/merged", "sha": "s2"},
                    "base": {"ref": "main", "sha": "b1"}
                },
                {
                    "number": 9,
                    "title": "Closed",
                    "state": "closed",
                    "merged": false,
                    "head": {"ref": "feat/closed", "sha": "s3"},
                    "base": {"ref": "main", "sha": "b1"}
                }
            ]"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/pulls?state=closed") => MockResponse::json(
            200,
            r#"[{
                "number": 8,
                "title": "Merged",
                "body": "Done",
                "state": "closed",
                "merged": true,
                "merged_at": "2026-12-13T01:00:00Z",
                "head": {"ref": "feat/merged", "sha": "s2"},
                "base": {"ref": "main", "sha": "b1"},
                "labels": [{"id": 2, "name": "egregore:done"}]
            }]"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/pulls/7/reviews") => MockResponse::json(
            200,
            r#"[
                {
                    "id": 101,
                    "user": {"login": "maintainer"},
                    "body": "LGTM",
                    "state": "APPROVED",
                    "commit_id": "sha-head",
                    "submitted_at": "2026-12-13T02:00:00Z",
                    "stale": false,
                    "dismissed": false
                },
                {
                    "id": 102,
                    "user": {"login": "other"},
                    "body": "   ",
                    "state": "COMMENTED",
                    "commit_id": "sha-head",
                    "submitted_at": "2026-12-13T02:00:00Z"
                }
            ]"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/pulls/7/comments") => MockResponse::json(
            200,
            r#"[{
                "id": 201,
                "body": "Inline note",
                "created_at": "2026-12-13T02:00:00Z",
                "user": {"login": "maintainer"},
                "path": "src/lib.rs",
                "position": 5,
                "resolver": null
            }]"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/issues/7/comments") => MockResponse::json(
            200,
            r#"[{
                "id": 301,
                "body": "Thread note",
                "created_at": "2026-12-13T02:00:00Z",
                "user": {"login": "maintainer"},
                "html_url": "http://forge/7#c301"
            }]"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/issues/7/timeline") => MockResponse::json(
            200,
            r#"[
                {"type": "label", "user": {"login": "maintainer"}, "label": {"id": 1, "name": "egregore:review"}, "created_at": "2026-12-13T01:00:00Z"},
                {"type": "comment", "user": {"login": "maintainer"}, "created_at": "2026-12-13T01:00:00Z"}
            ]"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/collaborators/maintainer/permission") => {
            MockResponse::json(200, r#"{"permission":"admin"}"#)
        }
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/commits/sha-head/status") => MockResponse::json(
            200,
            r#"{"statuses":[{"id":1,"status":"success","description":"passed","target_url":"http://ci/1","context":"Review triage","creator":{"login":"bot"},"created_at":"2026-12-13T01:00:00Z"}]}"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/actions/runs?event=pull_request") => MockResponse::json(
            200,
            r#"{"workflow_runs":[
                {"id":1,"status":"failure","commit_sha":"sha-fail","created":"2026-12-13T01:00:00Z","html_url":"http://ci/fail"},
                {"id":2,"status":"running","commit_sha":"sha-fail","created":"2026-12-13T02:00:00Z","html_url":"http://ci/run"},
                {"id":3,"status":"success","commit_sha":"sha-head","created":"2026-12-13T01:00:00Z","html_url":"http://ci/ok"}
            ]}"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/actions/runs?ref=main") => MockResponse::json(
            200,
            r#"{"workflow_runs":[{"id":5,"status":"failure","commit_sha":"m1","created":"2026-12-13T03:00:00Z","html_url":"http://ci/main-fail"},{"id":7,"workflow_id":"egregore.yml","title":"Egregore","status":"failure","commit_sha":"m1","created":"2026-12-13T04:00:00Z","html_url":"http://ci/main-triage"}]}"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/actions/runs?status=failure") => MockResponse::json(
            200,
            r#"{"workflow_runs":[{"id":6,"workflow_id":"egregore.yml","title":"Egregore","event":"workflow_dispatch","status":"failure","commit_sha":"sha-head","created":"2026-12-13T03:00:00Z","html_url":"http://ci/triage","event_payload":"{\"pull_request\":{\"number\":7}}"}]}"#,
        ),
        ("GET", "/api/v1/repos/acme/app/branches/main") => MockResponse::json(200, r#"{"commit":{"id":"main-sha"}}"#),
        ("GET", "/api/v1/repos/acme/app/compare/desc...anc") => MockResponse::json(200, r#"{"total_commits":0}"#),
        ("GET", "/api/v1/repos/acme/app/compare/desc...other") => MockResponse::json(200, r#"{"total_commits":2}"#),
        ("POST", "/api/v1/repos/acme/app/pulls/7/merge") => MockResponse::json(200, r#"{}"#),
        ("POST", "/api/v1/repos/acme/app/pulls/8/merge") => MockResponse::text(409, "conflict"),
        ("POST", "/api/v1/repos/acme/app/pulls/7/update") => MockResponse::json(200, r#"{}"#),
        ("POST", "/api/v1/repos/acme/app/pulls/8/update") => MockResponse::text(409, "moved"),
        ("PATCH", "/api/v1/repos/acme/app/pulls/7") => MockResponse::json(
            200,
            r#"{"number":7,"title":"Fix bug","state":"open","head":{"ref":"feat/x","sha":"sha-head"},"base":{"ref":"dev","sha":"b2"}}"#,
        ),
        ("POST", "/api/v1/repos/acme/app/pulls") => {
            MockResponse::json(201, r#"{"number":12,"html_url":"http://forge/12"}"#)
        }
        ("POST", "/api/v1/repos/acme/app/pulls/12/requested_reviewers") => MockResponse::json(201, r#"{}"#),
        ("POST", "/api/v1/repos/acme/app/statuses/sha-head") => MockResponse::json(
            201,
            r#"{"id":9,"status":"success","description":"ok","context":"egregore/review-triage","created_at":"2026-12-13T01:00:00Z"}"#,
        ),
        ("POST", "/api/v1/repos/acme/app/actions/workflows/egregore.yml/dispatches") => {
            MockResponse::json(204, "")
        }
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/branch_protections") => MockResponse::json(
            200,
            r#"[{"branch_name":"main","rule_name":"main","enable_status_check":true,"status_check_contexts":["CI"],"apply_to_admins":false}]"#,
        ),
        ("PATCH", "/api/v1/repos/acme/app/branch_protections/main") => MockResponse::json(
            200,
            r#"{"branch_name":"main","rule_name":"main","enable_status_check":true,"status_check_contexts":["CI","egregore/review-triage"],"apply_to_admins":false}"#,
        ),
        ("POST", "/api/v1/repos/acme/app/branch_protections") => MockResponse::json(
            201,
            r#"{"branch_name":"dev","rule_name":"dev","enable_status_check":true,"status_check_contexts":["egregore/review-triage"],"apply_to_admins":false}"#,
        ),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/actions/secrets") => {
            MockResponse::json(200, r#"[{"name":"TOKEN_A"}]"#)
        }
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/pulls/10/reviews") => MockResponse::json(200, "[]"),
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/commits/sha-fail/status") => {
            MockResponse::json(200, r#"{"statuses":[]}"#)
        }
        ("GET", p) if p.starts_with("/api/v1/repos/acme/app/labels") => {
            MockResponse::json(200, r##"[{"id":5,"name":"egregore:ready","color":"#00ff00","description":"Ready"}]"##)
        }
        ("POST", "/api/v1/repos/acme/app/labels") => {
            MockResponse::json(201, r##"{"id":6,"name":"egregore:new","color":"#112233","description":"New"}"##)
        }
        ("PATCH", "/api/v1/repos/acme/app/labels/5") => {
            MockResponse::json(200, r##"{"id":5,"name":"egregore:ready","color":"#abcdef","description":"Updated"}"##)
        }
        _ => MockResponse::text(404, format!("unhandled {} {}", req.method, req.path)),
    })
    .expect("server");

    let mut adapter = ForgejoAdapter::new(
        egregore_factory_rules::ports::RepoId::parse("acme/app").expect("repo"),
        format!("{}/api/v1", server.base_url()),
        "tok",
    );
    adapter = adapter.with_maintainer("maintainer");

    // Execute
    let actor = adapter.authenticated_actor().expect("actor");
    let pr = adapter.get_pull_request(7).expect("pr");
    let found = adapter.find_open_pr_for_commit("sha-head").expect("found");
    let reviews = adapter.list_pr_reviews(7).expect("reviews");
    let events = adapter.list_issue_events(7).expect("events");
    let main_fail = adapter.default_branch_failure("main").expect("main fail");
    let triage_fails = adapter.list_failed_triage_runs().expect("triage fails");
    let branch_pr = adapter.pull_request_for_branch("feat/merged").expect("branch pr").expect("some");
    let main_sha = adapter.branch_head_sha("main").expect("sha");
    let reachable = adapter.contains_commit("desc", "anc").expect("reachable");
    let unreachable = adapter.contains_commit("desc", "other").expect("unreachable");
    let merged_ok = adapter.merge_pull_request(7, "sha-head", MergeMethod::Squash).expect("merge ok");
    let merged_moved = adapter.merge_pull_request(8, "sha-head", MergeMethod::Rebase).expect("merge moved");
    let upd_ok = adapter.update_pull_request_branch(7, "sha-head").expect("upd ok");
    let upd_moved = adapter.update_pull_request_branch(8, "sha-head").expect("upd moved");
    adapter.change_pull_request_base(7, "dev").expect("retarget");
    let open_prs = adapter.list_open_pull_requests().expect("open prs");
    let comments =
        adapter.list_comments_since(1, &WatchedTargets { pull_requests: vec![7], issues: vec![] }).expect("comments");
    let closed_prs = adapter.list_closed_pull_requests(1).expect("closed prs");
    let created = adapter
        .create_pull_request(&PullRequestDraft {
            title: "New".to_owned(),
            body: "Body".to_owned(),
            head_branch: "feat/new".to_owned(),
            base_branch: "main".to_owned(),
        })
        .expect("create pr");
    adapter
        .create_commit_status(&CommitStatusRequest {
            sha: "sha-head".to_owned(),
            context: "egregore/review-triage".to_owned(),
            state: CheckConclusion::Success.into(),
            description: "ok".to_owned(),
            target_url: "http://ci".to_owned(),
        })
        .expect("status");
    adapter.dispatch_review_triage(7, "sha-head", "main").expect("dispatch");
    let rulesets = adapter.branch_rulesets("main").expect("rulesets");
    adapter
        .add_merge_rule(
            rulesets[0].id,
            &RequiredCheck { context: "egregore/review-triage".to_owned(), source: CheckSource::ForgeCi },
        )
        .expect("add rule");
    let created_rule = adapter
        .create_merge_rule(
            "r",
            "dev",
            &RequiredCheck { context: "egregore/review-triage".to_owned(), source: CheckSource::ForgeCi },
        )
        .expect("create rule");
    let secrets = adapter.environment_secret_names("prod").expect("secrets");
    let auto_merge_err = adapter.disable_auto_merge("7");
    let labels = adapter.list_labels().expect("labels");
    adapter
        .create_label(LabelSpec { name: "egregore:new".to_owned(), color: "112233", description: "New".to_owned() })
        .expect("create lbl");
    adapter
        .update_label(LabelSpec {
            name: "egregore:ready".to_owned(),
            color: "abcdef",
            description: "Updated".to_owned(),
        })
        .expect("update lbl");

    // Assert
    assert_eq!(actor.login, "bot-user");
    assert_eq!(pr.origin, PullRequestOrigin::SameRepository);
    assert_eq!(found, Some(7));
    assert_eq!(reviews.len(), 2);
    assert_eq!(events.len(), 1);
    assert_eq!(main_fail.as_deref(), Some("http://ci/main-fail"));
    assert_eq!(triage_fails.len(), 1);
    assert_eq!(triage_fails[0].pull_requests, [7]);
    assert_eq!(branch_pr.state, BranchPullRequestState::Merged { merge_commit_sha: "m8".to_owned() });
    assert_eq!(main_sha, "main-sha");
    assert!(reachable);
    assert!(!unreachable);
    assert_eq!(merged_ok, HeadGuarded::Applied);
    assert_eq!(merged_moved, HeadGuarded::HeadMoved);
    assert_eq!(upd_ok, HeadGuarded::Applied);
    assert_eq!(upd_moved, HeadGuarded::HeadMoved);
    assert_eq!(open_prs.len(), 2);
    assert_eq!(open_prs[0].approval, Approval::Maintainer);
    assert_eq!(open_prs[0].ci, HeadCi::Passed);
    assert!(open_prs[0].unresolved_threads);
    assert!(matches!(&open_prs[1].ci, HeadCi::Failed(f) if f.has_newer_run));
    assert_eq!(comments.len(), 3);
    assert!(comments.iter().all(|c| c.author_can_write));
    assert_eq!(closed_prs.len(), 1);
    assert!(closed_prs[0].merged);
    assert_eq!(closed_prs[0].title, "Merged");
    assert_eq!(closed_prs[0].url, adapter.pull_request_url(closed_prs[0].number));
    assert_eq!(created.number, 12);
    assert_eq!(rulesets.len(), 1);
    assert_eq!(rulesets[0].required_checks.len(), 1);
    assert_eq!(created_rule, "dev");
    assert_eq!(secrets, Some(vec!["TOKEN_A".to_owned()]));
    assert!(auto_merge_err.is_err());
    assert_eq!(labels[0].color, "00ff00");
}

#[test]
fn finished_workflow_runs_keeps_the_pull_requests_runs_of_the_failed_workflow_that_passed_or_failed() {
    // Setup
    use crate::testing::open_pull_request;
    use egregore_factory_rules::ports::{CodeForge as _, FinishedRun, RepoId, RunOutcome};
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    let run = |status: &str, pull_request: u64, workflow_id: &str, created: &str| {
        serde_json::json!({
            "id": 1,
            "workflow_id": workflow_id,
            "status": status,
            "commit_sha": "sha-7",
            "created": created,
            "event_payload": serde_json::json!({ "pull_request": { "number": pull_request } }).to_string(),
        })
    };
    let runs = serde_json::json!({ "workflow_runs": [
        run("failure", 7, "ci.yml", "2026-12-05T16:02:00Z"),
        run("success", 7, "ci.yml", "2026-12-05T16:00:00Z"),
        run("cancelled", 7, "ci.yml", "2026-12-05T16:00:00Z"),
        run("running", 7, "ci.yml", "2026-12-05T16:03:00Z"),
        run("success", 8, "ci.yml", "2026-12-05T16:01:00Z"),
        run("success", 7, "docs.yml", "2026-12-05T16:01:00Z"),
    ] })
    .to_string();
    let server = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        "/api/v1/repos/acme/app/actions/runs?event=pull_request&limit=50" => MockResponse::json(200, runs.clone()),
        path => MockResponse::text(404, format!("unhandled {path}")),
    })
    .expect("server");
    let adapter =
        ForgejoAdapter::new(RepoId::parse("acme/app").expect("repo"), format!("{}/api/v1", server.base_url()), "tok");
    let pr = open_pull_request(7, "feat/7");

    // Execute
    let finished = adapter.finished_workflow_runs(&pr, "CI").expect("runs");

    // Assert
    let at = 1_796_486_400;
    let ended = |outcome, at| FinishedRun {
        outcome,
        head_sha: "sha-7".to_owned(),
        started_at_epoch_secs: at,
        finished_at_epoch_secs: at,
    };
    assert_eq!(finished, [ended(RunOutcome::Failed, at + 120), ended(RunOutcome::Passed, at)]);
}

/// Returns an adapter for a forge that lists `runs` as `(workflow file, status)` on the head `sha-7` of pull request #7,
/// oldest first and a minute apart. A run's ID is its position, from 1.
fn adapter_with_head_runs(runs: &[(&str, &str)]) -> (egregore_test_support::http::MockHttpServer, ForgejoAdapter) {
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    let runs: Vec<_> = (1..)
        .zip(runs)
        .map(|(id, (workflow_id, status)): (u64, _)| {
            serde_json::json!({
                "id": id,
                "workflow_id": workflow_id,
                "status": status,
                "commit_sha": "sha-7",
                "created": format!("2026-12-05T16:{id:02}:00Z"),
                "html_url": format!("https://ci.example/{id}"),
                "event_payload": r#"{"pull_request":{"number":7}}"#,
            })
        })
        .collect();
    let runs = serde_json::json!({ "workflow_runs": runs }).to_string();
    let pulls = serde_json::json!([{
        "number": 7,
        "title": "Seven",
        "state": "open",
        "head": { "ref": "feat/7", "sha": "sha-7", "repo_id": 1 },
        "base": { "ref": "main", "sha": "main", "repo_id": 1 },
    }])
    .to_string();
    let server = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        path if path.contains("/actions/runs?event=pull_request") => MockResponse::json(200, runs.clone()),
        path if path.contains("/pulls?state=open") => MockResponse::json(200, pulls.clone()),
        path if path.contains("/status") => MockResponse::json(200, r#"{"statuses":[]}"#),
        _ => MockResponse::json(200, "[]"),
    })
    .expect("server");
    let repo = egregore_factory_rules::ports::RepoId::parse("acme/app").expect("repo");
    let adapter = ForgejoAdapter::new(repo, format!("{}/api/v1", server.base_url()), "tok");
    (server, adapter)
}

fn ci_of_head_runs(runs: &[(&str, &str)]) -> HeadCi {
    let (_server, adapter) = adapter_with_head_runs(runs);
    adapter.list_open_pull_requests().expect("open pull requests").remove(0).ci
}

/// Returns the URL of the run that `ci` reports as failed, and whether a newer run is active.
fn reported_failure(ci: &HeadCi) -> Option<(&str, bool)> {
    match ci {
        HeadCi::Failed(failure) => Some((failure.run_url.as_str(), failure.has_newer_run)),
        HeadCi::Unfinished | HeadCi::Passed | HeadCi::Other(_) => None,
    }
}

#[test]
fn a_cancelled_workflow_fails_the_head_until_a_later_run_of_that_workflow_passes() {
    // Setup
    let hidden = [("ci.yml", "success"), ("ci.yml", "cancelled"), ("docs.yml", "success")];
    let passed_later = [("ci.yml", "cancelled"), ("docs.yml", "success"), ("ci.yml", "success")];

    // Execute
    let hidden = ci_of_head_runs(&hidden);
    let passed_later = ci_of_head_runs(&passed_later);

    // Assert
    assert_eq!(reported_failure(&hidden), Some(("https://ci.example/2", false)));
    assert_eq!(passed_later, HeadCi::Passed);
}

#[test]
fn a_failed_workflow_is_reported_over_one_that_was_cancelled_later() {
    // Setup
    let runs = [("ci.yml", "failure"), ("docs.yml", "cancelled")];

    // Execute
    let ci = ci_of_head_runs(&runs);

    // Assert
    assert_eq!(reported_failure(&ci), Some(("https://ci.example/1", false)));
}

#[test]
fn an_active_run_of_a_passed_workflow_leaves_the_head_unfinished() {
    // Setup
    let active = ["waiting", "running", "blocked"];

    // Execute
    let ci = active.map(|status| ci_of_head_runs(&[("ci.yml", "success"), ("ci.yml", status)]));

    // Assert
    assert_eq!(ci, [HeadCi::Unfinished, HeadCi::Unfinished, HeadCi::Unfinished]);
}

#[test]
fn only_an_active_run_counts_as_newer_than_the_failed_one() {
    // Setup
    let failed = ("ci.yml", "failure");

    // Execute
    let running = ci_of_head_runs(&[failed, ("ci.yml", "running")]);
    let skipped = ci_of_head_runs(&[failed, ("docs.yml", "skipped")]);

    // Assert
    assert_eq!(reported_failure(&running), Some(("https://ci.example/1", true)));
    assert_eq!(reported_failure(&skipped), Some(("https://ci.example/1", false)));
}

#[test]
fn a_skipped_workflow_and_a_failed_triage_run_leave_a_passed_head_passed() {
    // Setup
    let runs = [("ci.yml", "success"), ("docs.yml", "skipped"), ("egregore.yml", "failure")];

    // Execute
    let ci = ci_of_head_runs(&runs);

    // Assert
    assert_eq!(ci, HeadCi::Passed);
}

#[test]
fn finished_workflow_runs_reads_the_workflow_that_head_ci_reports_when_another_passed_later() {
    // Setup
    use crate::testing::open_pull_request;

    let pr = open_pull_request(7, "feat/7");
    let unsuccessful = |status| [("ci.yml", "failure"), ("ci.yml", status), ("docs.yml", "success")];
    let outcomes = |runs: &[(&str, &str)]| -> Vec<RunOutcome> {
        let (_server, adapter) = adapter_with_head_runs(runs);
        let finished = adapter.finished_workflow_runs(&pr, "CI").expect("runs");
        finished.iter().map(|run| run.outcome).collect()
    };

    // Execute
    let cancelled = outcomes(&unsuccessful("cancelled"));
    let failed = outcomes(&unsuccessful("failure"));
    let passed = outcomes(&unsuccessful("success"));

    // Assert
    assert_eq!(cancelled, [RunOutcome::Failed]);
    assert_eq!(failed, [RunOutcome::Failed, RunOutcome::Failed]);
    assert_eq!(passed, []);
}
