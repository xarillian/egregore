use egregore_factory_rules::ports::Mergeability;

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
        author: GitLabUser { username: "Alice".to_owned(), bot: Some(false) },
    }];
    let stale_note = vec![GitLabNote {
        id: 2,
        body: "approved this merge request".to_owned(),
        created_at: "2026-12-13T01:30:00Z".to_owned(),
        system: true,
        author: GitLabUser { username: "alice".to_owned(), bot: Some(false) },
    }];
    let non_system_note = vec![GitLabNote {
        id: 3,
        body: "approved this merge request".to_owned(),
        created_at: "2026-12-13T02:05:00Z".to_owned(),
        system: false,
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
            MockResponse::json(200, r#"[{"status":"success","web_url":"http://gl/p/1","created_at":"2026-12-13T01:00:00Z"}]"#)
        }
        ("GET", p) if p.starts_with("/projects/acme%2Fapp/pipelines?ref=main") => {
            MockResponse::json(200, r#"[{"status":"failed","web_url":"http://gl/p/fail","created_at":"2026-12-13T01:00:00Z"}]"#)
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
fn finished_workflow_runs_keeps_the_merge_request_pipelines_that_passed_or_failed() {
    // Setup
    use egregore_factory_rules::ports::{
        Approval, CodeForge as _, FinishedRun, HeadCi, Mergeability, OpenPullRequest, PullRequestOrigin, RepoId,
        RunOutcome,
    };
    use egregore_test_support::http::{MockHttpServer, MockResponse};

    let pipeline = |status: &str, updated_at: Option<&str>| {
        serde_json::json!({
            "status": status,
            "web_url": "https://gl.example/p/1",
            "created_at": "2026-12-05T16:00:00Z",
            "updated_at": updated_at,
        })
    };
    let ended_at = Some("2026-12-05T16:01:00Z");
    let pipelines = serde_json::json!([
        pipeline("failed", ended_at),
        pipeline("success", None),
        pipeline("canceled", ended_at),
        pipeline("skipped", ended_at),
        pipeline("running", ended_at),
    ])
    .to_string();
    let server = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        "/projects/acme%2Fapp/merge_requests/7/pipelines?per_page=100" => MockResponse::json(200, pipelines.clone()),
        path => MockResponse::text(404, format!("unhandled {path}")),
    })
    .expect("server");
    let adapter =
        super::GitLabAdapter::with_api_base(RepoId::parse("acme/app").expect("repo"), server.base_url(), "tok");
    let pr = OpenPullRequest {
        number: 7,
        title: "Seven".to_owned(),
        head_sha: "sha-7".to_owned(),
        head_ref: "feat/7".to_owned(),
        base_ref: "main".to_owned(),
        labels: Vec::new(),
        ci: HeadCi::Unfinished,
        review_triage: None,
        lints: None,
        body: String::new(),
        label_actors: Vec::new(),
        mergeable: Mergeability::Clean,
        approval: Approval::None,
        origin: PullRequestOrigin::SameRepository,
        unresolved_threads: false,
    };

    // Execute
    let finished = adapter.finished_workflow_runs(&pr, "CI").expect("pipelines");

    // Assert
    let created_at_epoch_secs = 1_796_486_400;
    assert_eq!(
        finished,
        [
            FinishedRun {
                outcome: RunOutcome::Failed,
                created_at_epoch_secs,
                finished_at_epoch_secs: created_at_epoch_secs + 60,
            },
            FinishedRun {
                outcome: RunOutcome::Passed,
                created_at_epoch_secs,
                finished_at_epoch_secs: created_at_epoch_secs,
            },
        ]
    );
}
