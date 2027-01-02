use egregore_factory_rules::ports::{HeadCi, IssueId, IssueTracker as _, Mergeability, RepoId};
use egregore_test_support::http::{MockHttpServer, MockResponse};

use super::GitLabOpenMr;

fn mergeability(merge_status: &str, detailed_merge_status: &str) -> Mergeability {
    let mr: GitLabOpenMr = serde_json::from_value(serde_json::json!({
        "iid": 7,
        "title": "Seven",
        "sha": "sha-7",
        "source_branch": "egregore/issue-7",
        "merge_status": merge_status,
        "detailed_merge_status": detailed_merge_status,
    }))
    .expect("merge request");
    mr.mergeability()
}

#[test]
fn a_merge_request_waiting_on_the_maintainer_reads_as_blocked() {
    // Setup
    let statuses = ["not_approved", "draft_status", "blocked_status", "requested_changes"];

    // Execute
    let read: Vec<Mergeability> = statuses.iter().map(|status| mergeability("can_be_merged", status)).collect();

    // Assert
    assert!(read.iter().all(|merge| *merge == Mergeability::Blocked), "{read:?}");
}

#[test]
fn a_merge_request_the_daemon_can_bring_up_to_date_reads_as_clean() {
    // Setup
    let statuses = ["mergeable", "need_rebase", "ci_must_pass", "discussions_not_resolved"];

    // Execute
    let read: Vec<Mergeability> = statuses.iter().map(|status| mergeability("can_be_merged", status)).collect();

    // Assert
    assert!(read.iter().all(|merge| *merge == Mergeability::Clean), "{read:?}");
}

#[test]
fn gitlab_approval_commit_id_distinguishes_fresh_stale_and_single_version_approvals() {
    // Setup
    use super::types::{GitLabMrVersion, GitLabNote, GitLabUser, approval_commit_id};

    let versions = vec![
        GitLabMrVersion { head_commit_sha: "sha-new".to_owned(), created_at: "2026-12-13T02:00:00Z".to_owned() },
        GitLabMrVersion { head_commit_sha: "sha-old".to_owned(), created_at: "2026-12-13T01:00:00Z".to_owned() },
    ];
    let latest_at = crate::http::parse_rfc3339_epoch_secs("2026-12-13T02:00:00Z");
    let fresh_note = vec![GitLabNote {
        id: 1,
        body: "approved this merge request".to_owned(),
        created_at: "2026-12-13T02:05:00Z".to_owned(),
        system: true,
        updated_at: None,
        author: GitLabUser { username: "Alice".to_owned(), bot: Some(false) },
    }];
    let stale_note = vec![GitLabNote {
        id: 2,
        body: "approved this merge request".to_owned(),
        created_at: "2026-12-13T01:30:00Z".to_owned(),
        system: true,
        updated_at: None,
        author: GitLabUser { username: "alice".to_owned(), bot: Some(false) },
    }];
    let non_system_note = vec![GitLabNote {
        id: 3,
        body: "approved this merge request".to_owned(),
        created_at: "2026-12-13T02:05:00Z".to_owned(),
        system: false,
        updated_at: None,
        author: GitLabUser { username: "alice".to_owned(), bot: Some(false) },
    }];

    // Execute
    let fresh = approval_commit_id("sha-new", "alice", &versions, latest_at, &fresh_note);
    let stale = approval_commit_id("sha-new", "alice", &versions, latest_at, &stale_note);
    let no_sys_multi = approval_commit_id("sha-new", "alice", &versions, latest_at, &non_system_note);
    let no_sys_single = approval_commit_id("sha-new", "alice", &versions[..1], latest_at, &[]);
    let no_version_ts = approval_commit_id("sha-new", "alice", &versions, None, &[]);

    // Assert
    assert_eq!(fresh, "sha-new");
    assert_eq!(stale, "sha-old");
    assert_eq!(no_sys_multi, "sha-old");
    assert_eq!(no_sys_single, "sha-new");
    assert_eq!(no_version_ts, "sha-new");
}

#[test]
fn gitlab_stage_pipeline_issue_type_and_position_helpers_cover_all_branches() {
    // Setup
    use egregore_factory_rules::daemon::Stage;
    use egregore_factory_rules::ports::{CommentKind, CommentTarget};
    use egregore_factory_rules::triage::issue_rules::IssueType;

    use super::types::{
        GitLabDiscussion, GitLabLabelEvent, GitLabLabelName, GitLabPosition, GitLabUser, Noteable,
        gitlab_previous_stage, gitlab_stage_actor, infer_issue_type, map_pipeline_conclusion,
    };

    let triage_lbl = Stage::Triage.label().expect("triage").name().to_owned();
    let ready_lbl = Stage::Ready.label().expect("ready").name().to_owned();
    let events = vec![
        GitLabLabelEvent {
            action: "add".to_owned(),
            label: Some(GitLabLabelName { name: triage_lbl.clone() }),
            user: Some(GitLabUser { username: "alice".to_owned(), bot: None }),
            created_at: "2026-12-13T01:00:00Z".to_owned(),
        },
        GitLabLabelEvent {
            action: "add".to_owned(),
            label: Some(GitLabLabelName { name: ready_lbl }),
            user: Some(GitLabUser { username: "bob".to_owned(), bot: None }),
            created_at: "2026-12-13T01:05:00Z".to_owned(),
        },
    ];
    let new_pos = GitLabPosition {
        new_path: Some("src/new.rs".to_owned()),
        new_line: Some(12),
        old_path: Some("src/old.rs".to_owned()),
        old_line: Some(9),
    };
    let old_pos =
        GitLabPosition { new_path: None, new_line: None, old_path: Some("src/old.rs".to_owned()), old_line: Some(9) };
    let empty_pos = GitLabPosition { new_path: None, new_line: None, old_path: None, old_line: None };

    // Execute / Assert
    assert_eq!(Noteable::MergeRequest(4).path(), "merge_requests/4");
    assert_eq!(Noteable::Issue(5).path(), "issues/5");
    assert_eq!(Noteable::MergeRequest(4).target(), CommentTarget::PullRequest(4));
    assert_eq!(Noteable::Issue(5).target(), CommentTarget::Issue(5));
    assert_eq!(map_pipeline_conclusion("success").as_deref(), Some("success"));
    assert_eq!(map_pipeline_conclusion("failed").as_deref(), Some("failure"));
    assert_eq!(map_pipeline_conclusion("canceled").as_deref(), Some("failure"));
    assert_eq!(map_pipeline_conclusion("running"), None);
    assert_eq!(infer_issue_type(&["type::bug".to_owned()], None), Some(IssueType::Bug));
    assert_eq!(infer_issue_type(&["type:feature".to_owned()], None), Some(IssueType::Feature));
    assert_eq!(infer_issue_type(&[], Some("incident")), Some(IssueType::Other("incident".to_owned())));
    assert_eq!(infer_issue_type(&[], Some("issue")), None);
    assert_eq!(gitlab_stage_actor(Stage::Ready, &events).as_deref(), Some("bob"));
    assert_eq!(gitlab_previous_stage(Stage::Ready, &[], &events), Some(Stage::Triage));
    assert_eq!(gitlab_previous_stage(Stage::Ready, &[triage_lbl], &[]), Some(Stage::Triage));
    assert_eq!(GitLabDiscussion { individual_note: true, notes: vec![] }.kind(), CommentKind::Comment);
    assert_eq!(GitLabDiscussion { individual_note: false, notes: vec![] }.kind(), CommentKind::Discussion);
    let loc_new = new_pos.into_location().expect("new loc");
    assert_eq!((loc_new.path.as_str(), loc_new.line), ("src/new.rs", Some(12)));
    let loc_old = old_pos.into_location().expect("old loc");
    assert_eq!((loc_old.path.as_str(), loc_old.line), ("src/old.rs", Some(9)));
    assert!(empty_pos.into_location().is_none());
}

#[test]
fn gitlab_adapter_exercises_mr_pipeline_merge_and_branch_endpoints() {
    // Setup
    use egregore_factory_rules::config::MergeMethod;
    use egregore_factory_rules::ports::{BranchPullRequestState, CodeForge as _, HeadGuarded, RepoId};
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    let server = MockHttpServer::with_handler(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/user") => MockResponse::json(200, r#"{"username":"gl-bot","bot":true}"#),
        ("POST", "/projects/acme%2Fapp/merge_requests/5/notes") => MockResponse::json(201, r#"{"id":1}"#),
        ("GET", "/projects/acme%2Fapp/merge_requests/5") => MockResponse::json(
            200,
            r#"{
                "iid": 5,
                "title": "GL MR",
                "description": "Body",
                "sha": "sha-5",
                "source_branch": "feat/gl",
                "target_branch": "main",
                "author": {"username": "dev", "bot": false},
                "labels": ["bug"],
                "diff_refs": {"base_sha": "base-5", "head_sha": "head-5"},
                "source_project_id": 10,
                "target_project_id": 10,
                "merge_when_pipeline_succeeds": true
            }"#,
        ),
        ("GET", "/projects/acme%2Fapp/repository/commits/head-5/merge_requests") => {
            MockResponse::json(200, r#"[{"iid": 5, "state": "opened"}]"#)
        }
        ("GET", "/projects/acme%2Fapp/merge_requests/5/approvals") => {
            MockResponse::json(200, r#"{"approved_by":[{"user":{"username":"alice","bot":false}}]}"#)
        }
        ("GET", "/projects/acme%2Fapp/merge_requests/5/versions") => {
            MockResponse::json(200, r#"[{"head_commit_sha":"head-5","created_at":"2026-12-13T01:00:00Z"}]"#)
        }
        ("GET", p) if p.starts_with("/projects/acme%2Fapp/merge_requests/5/notes") => MockResponse::json(
            200,
            r#"[{"id":1,"body":"approved this merge request","created_at":"2026-12-13T01:05:00Z","system":true,"author":{"username":"alice","bot":false}}]"#,
        ),
        ("GET", p) if p.starts_with("/projects/acme%2Fapp/merge_requests/5/resource_label_events") => MockResponse::json(
            200,
            r#"[{"action":"add","label":{"name":"bug"},"user":{"username":"alice","bot":false},"created_at":"2026-12-13T01:00:00Z"}]"#,
        ),
        ("GET", p) if p.starts_with("/projects/acme%2Fapp/pipelines?sha=head-5") => {
            MockResponse::json(200, r#"[{"id":1,"status":"success","web_url":"http://gl/p/1","created_at":"2026-12-13T01:00:00Z"}]"#)
        }
        ("GET", p) if p.starts_with("/projects/acme%2Fapp/pipelines?ref=main") => {
            MockResponse::json(200, r#"[{"id":1,"status":"failed","web_url":"http://gl/p/fail","created_at":"2026-12-13T01:00:00Z"}]"#)
        }
        ("GET", p) if p.starts_with("/projects/acme%2Fapp/merge_requests?source_branch=feat%2Fmerged") => {
            MockResponse::json(
                200,
                r#"[{"iid":6,"state":"merged","target_branch":"main","merge_commit_sha":"m-6","squash_commit_sha":null,"sha":"h-6"}]"#,
            )
        }
        ("GET", "/projects/acme%2Fapp/repository/branches/main") => {
            MockResponse::json(200, r#"{"commit":{"id":"main-gl"}}"#)
        }
        ("GET", p) if p.starts_with("/projects/acme%2Fapp/repository/merge_base") => {
            MockResponse::json(200, r#"{"id":"anc-1"}"#)
        }
        ("PUT", "/projects/acme%2Fapp/merge_requests/5") => MockResponse::json(200, r#"{}"#),
        ("PUT", "/projects/acme%2Fapp/merge_requests/5/merge") => MockResponse::json(200, r#"{}"#),
        ("PUT", "/projects/acme%2Fapp/merge_requests/6/merge") => MockResponse::text(409, "head moved"),
        ("PUT", "/projects/acme%2Fapp/merge_requests/5/rebase") => MockResponse::json(200, r#"{}"#),
        _ => MockResponse::text(404, format!("unhandled {} {}", req.method, req.path)),
    })
    .expect("server");

    let adapter =
        super::GitLabAdapter::with_api_base(RepoId::parse("acme/app").expect("repo"), server.base_url(), "tok");

    // Execute
    let actor = adapter.authenticated_actor().expect("actor");
    adapter.comment_on_pull_request(5, "hello").expect("comment");
    let mr = adapter.get_pull_request(5).expect("mr");
    let open_num = adapter.find_open_pr_for_commit("head-5").expect("find");
    let reviews = adapter.list_pr_reviews(5).expect("reviews");
    let events = adapter.list_issue_events(5).expect("events");
    let ci = adapter.latest_ci_run("head-5").expect("ci").expect("some");
    let main_fail = adapter.default_branch_failure("main").expect("fail");
    let triage = adapter.list_failed_triage_runs().expect("triage");
    let first_err = adapter.first_error_line(1);
    let branch_pr = adapter.pull_request_for_branch("feat/merged").expect("branch pr").expect("some");
    let sha = adapter.branch_head_sha("main").expect("sha");
    let contains = adapter.contains_commit("desc", "anc-1").expect("contains");
    let not_contains = adapter.contains_commit("desc", "other").expect("not contains");
    adapter.change_pull_request_base(5, "dev").expect("base");
    let merged_ok = adapter.merge_pull_request(5, "head-5", MergeMethod::Squash).expect("merge ok");
    let merged_moved = adapter.merge_pull_request(6, "head-5", MergeMethod::Merge).expect("merge moved");
    let rebased = adapter.update_pull_request_branch(5, "head-5").expect("rebase");

    // Assert
    assert_eq!(actor.login, "gl-bot");
    assert!(actor.is_bot);
    assert_eq!(mr.head_sha, "head-5");
    assert!(mr.auto_merge_enabled);
    assert_eq!(open_num, Some(5));
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].commit_id, "head-5");
    assert_eq!(events.len(), 1);
    assert_eq!(ci.conclusion.as_deref(), Some("success"));
    assert_eq!(main_fail.as_deref(), Some("http://gl/p/fail"));
    assert!(triage.is_empty());
    assert!(first_err.is_err());
    assert_eq!(branch_pr.state, BranchPullRequestState::Merged { merge_commit_sha: "m-6".to_owned() });
    assert_eq!(sha, "main-gl");
    assert!(contains);
    assert!(!not_contains);
    assert_eq!(merged_ok, HeadGuarded::Applied);
    assert_eq!(merged_moved, HeadGuarded::HeadMoved);
    assert_eq!(rebased, HeadGuarded::Applied);
}

#[test]
fn finished_workflow_runs_keeps_the_pipelines_that_passed_or_failed_and_a_hold_alone_counts_as_a_pass() {
    // Setup
    use crate::testing::open_pull_request;
    use egregore_factory_rules::ports::{CodeForge as _, FinishedRun, RepoId, RunOutcome};
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    let (failed_by_a_job, failed_by_the_hold) = (1, 2);
    let pipeline = |id: u64, status: &str, updated_at: Option<&str>| {
        serde_json::json!({
            "id": id,
            "sha": "sha-7",
            "status": status,
            "web_url": "https://gl.example/p/1",
            "created_at": "2026-12-05T16:00:00Z",
            "updated_at": updated_at,
        })
    };
    let ended_at = Some("2026-12-05T16:01:00Z");
    let pipelines = serde_json::json!([
        pipeline(failed_by_a_job, "failed", ended_at),
        pipeline(failed_by_the_hold, "failed", ended_at),
        pipeline(3, "success", None),
        pipeline(4, "canceled", ended_at),
        pipeline(5, "skipped", ended_at),
        pipeline(6, "running", ended_at),
    ])
    .to_string();
    let failed = |name: &str| {
        let status = serde_json::json!({
            "id": 1,
            "name": name,
            "status": "failed",
            "created_at": "2026-12-05T16:01:00Z",
        });
        serde_json::json!([status]).to_string()
    };
    let (job, hold) = (failed("test"), failed("Review triage"));
    let server = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        "/projects/acme%2Fapp/merge_requests/7/pipelines?per_page=100" => MockResponse::json(200, pipelines.clone()),
        path if path.contains("/commits/sha-7/statuses?pipeline_id=1&") => MockResponse::json(200, job.clone()),
        path if path.contains("/commits/sha-7/statuses?pipeline_id=2&") => MockResponse::json(200, hold.clone()),
        path => MockResponse::text(404, format!("unhandled {path}")),
    })
    .expect("server");
    let adapter =
        super::GitLabAdapter::with_api_base(RepoId::parse("acme/app").expect("repo"), server.base_url(), "tok");
    let pr = open_pull_request(7, "feat/7");

    // Execute
    let finished = adapter.finished_workflow_runs(&pr, "CI").expect("pipelines");

    // Assert
    let at = 1_796_486_400;
    let ended = |outcome, finished_at_epoch_secs| FinishedRun {
        outcome,
        head_sha: "sha-7".to_owned(),
        started_at_epoch_secs: at,
        finished_at_epoch_secs,
    };
    assert_eq!(
        finished,
        [ended(RunOutcome::Failed, at + 60), ended(RunOutcome::Passed, at + 60), ended(RunOutcome::Passed, at)]
    );
}

/// Returns the CI state of a merge request whose head has one failed pipeline, which GitLab lists with `jobs`.
fn ci_of_failed_pipeline(jobs: &serde_json::Value) -> HeadCi {
    ci_of_pipelines(&["failed"], jobs)
}

/// Returns the CI state of a merge request whose head has a pipeline of each of `statuses`, newest first. GitLab lists
/// `jobs` for each pipeline.
fn ci_of_pipelines(statuses: &[&str], jobs: &serde_json::Value) -> HeadCi {
    use egregore_factory_rules::ports::{CodeForge as _, RepoId};
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    let merge_requests = serde_json::json!([{
        "iid": 7,
        "title": "Seven",
        "sha": "sha-7",
        "source_branch": "egregore/issue-7",
        "merge_status": "can_be_merged",
    }])
    .to_string();
    let pipelines: Vec<_> = (31..31 + statuses.len())
        .rev()
        .zip(statuses)
        .map(|(id, status)| {
            serde_json::json!({
                "id": id,
                "status": status,
                "web_url": format!("https://gl.example/p/{id}"),
                "created_at": "2026-12-05T16:00:00Z",
            })
        })
        .collect();
    let pipelines = serde_json::Value::from(pipelines).to_string();
    let jobs = jobs.to_string();
    let server = MockHttpServer::with_handler(move |req| {
        let body = match req.path.as_str() {
            path if path.starts_with("/projects/acme%2Fapp/merge_requests?state=opened") => merge_requests.clone(),
            path if path.starts_with("/projects/acme%2Fapp/pipelines?sha=sha-7") => pipelines.clone(),
            path if path.starts_with("/projects/acme%2Fapp/repository/commits/sha-7/statuses?pipeline_id=") => {
                jobs.clone()
            }
            _ => "[]".to_owned(),
        };
        MockResponse::json(200, body)
    })
    .expect("server");
    let adapter =
        super::GitLabAdapter::with_api_base(RepoId::parse("acme/app").expect("repo"), server.base_url(), "tok");
    adapter.list_open_pull_requests().expect("open merge requests").remove(0).ci
}

fn job(name: &str, status: &str) -> serde_json::Value {
    serde_json::json!({ "id": 1, "name": name, "status": status, "created_at": "2026-12-05T16:01:00Z" })
}

/// Returns a job with `allow_failure`, which leaves its pipeline passed however it ends.
fn tolerated_job(name: &str, status: &str) -> serde_json::Value {
    let mut job = job(name, status);
    job["allow_failure"] = true.into();
    job
}

#[test]
fn a_pipeline_that_passed_with_a_cancelled_job_leaves_the_head_cancelled() {
    // Setup
    let tolerated = tolerated_job("audit", "canceled");
    let passed = serde_json::json!([job("test", "success"), tolerated]);
    let held = serde_json::json!([job("Review triage", "failed"), tolerated]);

    // Execute
    let passed = ci_of_pipelines(&["success"], &passed);
    let held = ci_of_pipelines(&["failed"], &held);

    // Assert
    let cancelled = HeadCi::Other("cancelled".to_owned());
    assert_eq!((&passed, &held), (&cancelled, &cancelled));
}

#[test]
fn an_older_pipeline_that_passed_does_not_hide_a_newer_one_that_was_cancelled_or_still_runs() {
    // Setup
    let jobs = serde_json::json!([job("test", "success")]);
    let active = ["created", "waiting_for_resource", "preparing", "waiting_for_callback", "pending", "running"];

    // Execute
    let cancelled = ["canceled", "canceling"].map(|status| ci_of_pipelines(&[status, "success"], &jobs));
    let active = active.map(|status| ci_of_pipelines(&[status, "success"], &jobs));
    let passed_later = ["canceled", "pending"].map(|status| ci_of_pipelines(&["success", status], &jobs));

    // Assert
    assert!(cancelled.iter().all(|ci| matches!(ci, HeadCi::Failed(_))), "{cancelled:?}");
    assert!(active.iter().all(|ci| *ci == HeadCi::Unfinished), "{active:?}");
    assert_eq!(passed_later, [HeadCi::Passed, HeadCi::Passed]);
}

#[test]
fn a_failed_pipeline_passes_ci_only_when_the_review_triage_hold_is_all_that_failed_it() {
    // Setup
    let hold = job("Review triage", "failed");
    let held = [
        serde_json::json!([job("test", "success"), hold]),
        serde_json::json!([tolerated_job("audit", "failed"), hold]),
    ];
    let failed_by_a_job = [
        serde_json::json!([job("test", "failed")]),
        serde_json::json!([job("test", "failed"), hold]),
        serde_json::json!([job("test", "canceled"), hold]),
        serde_json::json!([job("Lints", "failed"), hold]),
    ];
    let failed_before_any_job_ran = serde_json::json!([]);

    // Execute
    let held = held.each_ref().map(ci_of_failed_pipeline);
    let failed_by_a_job = failed_by_a_job.each_ref().map(ci_of_failed_pipeline);
    let failed_before_any_job_ran = ci_of_failed_pipeline(&failed_before_any_job_ran);

    // Assert
    assert_eq!(held, [HeadCi::Passed, HeadCi::Passed]);
    assert!(failed_by_a_job.iter().all(|ci| matches!(ci, HeadCi::Failed(_))), "{failed_by_a_job:?}");
    assert!(matches!(failed_before_any_job_ran, HeadCi::Failed(_)), "{failed_before_any_job_ran:?}");
}

#[test]
fn a_closed_issue_that_kept_the_triage_label_is_outside_the_triage_stage() {
    // Setup
    use egregore_factory_rules::ports::{IssueId, IssueReadinessState, IssueTracker as _, RepoId};
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    let issue = |state: &str| {
        serde_json::json!({
            "iid": 5,
            "title": "Add the flag",
            "labels": ["egregore:triage"],
            "state": state,
            "created_at": "2026-12-04T00:00:00Z",
        })
        .to_string()
    };
    let (opened, closed) = (issue("opened"), issue("closed"));
    let server = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        path if path.ends_with("/issues/5") => MockResponse::json(200, opened.clone()),
        path if path.ends_with("/issues/6") => MockResponse::json(200, closed.clone()),
        _ => MockResponse::json(200, "[]"),
    })
    .expect("server");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter = super::GitLabAdapter::with_api_base(repo, server.base_url(), "tok");

    // Execute
    let opened = adapter.get_issue(&IssueId::GitLab(5)).expect("opened issue");
    let closed = adapter.get_issue(&IssueId::GitLab(6)).expect("closed issue");

    // Assert
    assert_eq!(opened.readiness_state, IssueReadinessState::ReadyForTriage);
    assert_eq!(closed.readiness_state, IssueReadinessState::OutsideTriageStage("is closed".to_owned()));
}

#[test]
fn a_new_stage_takes_off_only_the_labels_of_the_other_stages_that_the_issue_has() {
    // Setup
    use egregore_factory_rules::ports::{IssueId, IssueTracker as _, IssueTransition, RepoId, Stage};
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    let issue = serde_json::json!({
        "iid": 5,
        "title": "Add the flag",
        "labels": ["egregore:triage", "egregore:under-specified", "bug"],
        "created_at": "2026-12-04T00:00:00Z",
    });
    let server = MockHttpServer::with_handler(move |_| MockResponse::json(200, issue.to_string())).expect("server");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter = super::GitLabAdapter::with_api_base(repo, server.base_url(), "tok");

    // Execute
    let change = adapter.set_stage(&IssueId::GitLab(5), Stage::UnderSpecified).expect("stage");

    // Assert
    let [removed, added] =
        [["egregore:triage"], ["egregore:under-specified"]].map(|names| names.map(String::from).to_vec());
    assert_eq!(change, IssueTransition::Labels { removed, added });
}

fn gitlab(server: &MockHttpServer) -> super::GitLabAdapter {
    super::GitLabAdapter::with_api_base(RepoId::parse("acme/app").expect("repo"), server.base_url(), "tok")
}

#[test]
fn an_issues_comments_are_read_oldest_first_across_pages() {
    // Setup
    let note = |id: usize| {
        serde_json::json!({
            "id": id, "body": format!("note {id}"), "created_at": "2026-12-13T01:00:00Z", "system": false,
            "author": { "username": "alice", "bot": false }
        })
    };
    let page = move |ids: std::ops::Range<usize>| serde_json::Value::from_iter(ids.map(note)).to_string();
    let server = MockHttpServer::with_handler(move |request| match request.path.as_str() {
        "/projects/acme%2Fapp/issues/5" => MockResponse::json(
            200,
            r#"{"iid":5,"title":"Five","description":null,"labels":[],"issue_type":null,"created_at":"2026-12-13T01:00:00Z"}"#,
        ),
        "/projects/acme%2Fapp/issues/5/notes?sort=asc&per_page=100&page=1" => MockResponse::json(200, page(0..100)),
        "/projects/acme%2Fapp/issues/5/notes?sort=asc&per_page=100&page=2" => MockResponse::json(200, page(100..101)),
        _ => MockResponse::json(200, "[]"),
    })
    .expect("gitlab");

    // Execute
    let issue = gitlab(&server).get_issue(&IssueId::GitLab(5)).expect("issue");

    // Assert
    assert_eq!(issue.comments.len(), 101);
    assert_eq!(issue.comments.last().map(|comment| comment.body.as_str()), Some("note 100"));
}
