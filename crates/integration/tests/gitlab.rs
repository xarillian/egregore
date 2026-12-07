mod support;

use egregore_adapters::git::{LocalGit, LocalRuleRunner};
use egregore_adapters::gitlab::GitLabAdapter;
use egregore_adapters::jev::JevAdapter;
use egregore_adapters::linear::{LinearAdapter, LinearAuth};
use egregore_domain::config::ForgeKind;
use egregore_domain::config::LinearStates;
use egregore_domain::ports::{IssueId, PullRequestDraft, RepoId};
use egregore_domain::triage::review_rules::CheckConclusion;
use egregore_engine::authoring::create_pr;
use egregore_engine::sync::sync_labels;
use egregore_engine::triage::issue::{IssueTriageOutcome, run_issue_triage};
use egregore_engine::triage::review::{CommitSource, ReviewDeps, ReviewTriageInput, run_review_triage};
use support::{ClassifierSet, MockServer, TempRepo, lint_deps_without_model, write_standard_classifiers};

#[test]
fn gitlab_mr_review_triage_supports_nested_groups_linear_issues_and_auto_merge() {
    let repo = TempRepo::new("gl-review").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview).expect("classifiers");
    repo.write(
        ".agents/egregore.toml",
        r#"
default_branch = "main"

[forge]
kind = "gitlab"
host = "https://gitlab.example.com"

[tracker]
kind = "linear"
team_key = "ENG"

[review]
max_diff_lines = 500
min_probability = 0.8
auto_merge = "squash"
"#,
    )
    .expect("write config");
    repo.write("src/lib.rs", "pub fn ready() -> bool { false }\n").expect("write base");
    let base_sha = repo.init_git_with_base("main").expect("init base");

    repo.write("src/lib.rs", "pub fn ready() -> bool { true }\n").expect("write head");
    let head_sha = repo.commit_branch("eng-197-gitlab", "feat: enable ready").expect("commit head");

    let gl_server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/projects/acme%2Fplatform%2Fpayments/merge_requests/14") => (
            200,
            serde_json::json!({
                "iid": 14,
                "title": "Enable ready",
                "description": "Implements ENG-197",
                "sha": head_sha,
                "source_branch": "eng-197-gitlab",
                "target_branch": "main",
                "author": { "username": "xarillian", "bot": false },
                "labels": [],
                "diff_refs": { "base_sha": base_sha, "head_sha": head_sha }
            })
            .to_string(),
        ),
        ("GET", "/projects/acme%2Fplatform%2Fpayments/merge_requests/14/changes") => (
            200,
            serde_json::json!({
                "changes": [{ "diff": "@@ -1 +1 @@\n-old\n+new\n" }]
            })
            .to_string(),
        ),
        ("GET", "/projects/acme%2Fplatform%2Fpayments/merge_requests/14/approvals") => {
            (200, serde_json::json!({ "approved_by": [] }).to_string())
        }
        ("GET", "/projects/acme%2Fplatform%2Fpayments/merge_requests/14/resource_label_events?per_page=100") => {
            (200, "[]".to_owned())
        }
        ("GET", p) if p.starts_with("/projects/acme%2Fplatform%2Fpayments/pipelines?sha=") => {
            (200, serde_json::json!([{ "status": "success", "created_at": "2026-12-04T00:00:00Z" }]).to_string())
        }
        ("POST", p) if p.starts_with("/projects/acme%2Fplatform%2Fpayments/statuses/") => (201, "{}".to_owned()),
        ("PUT", "/projects/acme%2Fplatform%2Fpayments/merge_requests/14/merge") => (200, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock gitlab");

    let linear_server = MockServer::start(|_req| {
        (
            200,
            serde_json::json!({
                "data": {
                    "issue": {
                        "id": "uuid-197",
                        "identifier": "ENG-197",
                        "title": "Enable ready on GitLab",
                        "description": "# Acceptance Criteria\nDone.\n\n# Open questions\n\n<details>\n\n</details>",
                        "state": { "name": "In Progress" },
                        "labels": { "nodes": [{ "name": "Enhancement" }] },
                        "comments": { "nodes": [] },
                        "inverseRelations": { "nodes": [] },
                        "team": { "states": { "nodes": [] } }
                    }
                }
            })
            .to_string(),
        )
    })
    .expect("mock linear");

    let jev_server = MockServer::start(|_req| {
        (
            200,
            serde_json::json!({
                "model": "jev-1.14.0",
                "usage": { "input_tokens": 100 },
                "answers": {
                    "diff": { "choice": "same_intent", "probabilities": { "same_intent": 0.96, "different": 0.04 } }
                }
            })
            .to_string(),
        )
    })
    .expect("mock jev");

    let repo_id = RepoId::parse("acme/platform/payments").expect("nested gitlab slug");
    let forge = GitLabAdapter::with_api_base(repo_id, &gl_server.base_url, "gl-tok");
    let tracker = LinearAdapter::with_graphql_url(
        LinearAuth::ApiKey("lin-key".to_owned()),
        linear_server.base_url.clone(),
        LinearStates::default(),
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "jev-key");
    let git = LocalGit::for_forge(ForgeKind::GitLab);
    let rules = LocalRuleRunner;

    let conclusion = run_review_triage(
        &ReviewDeps {
            forge: &forge,
            tracker: &tracker,
            classifier: Ok(Some(&jev)),
            git: &git,
            rules: &rules,
            ledger: None,
        },
        &ReviewTriageInput {
            pr_number: Some(14),
            head_sha: None,
            event_name: "pull_request_target".to_owned(),
            run_url: "https://gitlab.example.com/acme/platform/payments/-/pipelines/1".to_owned(),
            repo_path: repo.path.clone(),
            maintainer: "xarillian".to_owned(),
            commit_source: CommitSource::LocalRepo,
        },
    )
    .expect("review triage succeeds");
    assert_eq!(conclusion, CheckConclusion::Success);

    let reqs = gl_server.requests();
    let status_req = reqs.iter().find(|r| r.method == "POST" && r.path.contains("/statuses/")).expect("status commit");
    let status_json: serde_json::Value = serde_json::from_str(&status_req.body).expect("status json");
    assert_eq!(status_json["state"], "success");
    assert_eq!(status_json["name"], "Review triage");

    let merge_req = reqs.iter().find(|r| r.method == "PUT" && r.path.ends_with("/merge")).expect("merge request");
    let merge_json: serde_json::Value = serde_json::from_str(&merge_req.body).expect("merge json");
    assert_eq!(merge_json["merge_when_pipeline_succeeds"], true);
    assert_eq!(merge_json["squash"], true);
}

#[test]
fn gitlab_issue_triage_create_pr_and_sync_labels_work_end_to_end() {
    let repo = TempRepo::new("gl-issue-sync").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");
    repo.write(
        ".agents/egregore.toml",
        r#"
default_branch = "main"

[forge]
kind = "gitlab"

[tracker]
kind = "gitlab"

[classifier]
backend = "none"
"#,
    )
    .expect("config");

    let gl_server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/projects/xarillian%2Fgl-app/issues/5") => (
            200,
            serde_json::json!({
                "iid": 5,
                "title": "Add GitLab sync",
                "description": "# Acceptance Criteria\nWorks.\n\n# Open questions\n\n<details>\n\n</details>",
                "labels": ["egregore:triage", "Enhancement"],
                "issue_type": "issue",
                "created_at": "2026-12-04T00:00:00Z"
            })
            .to_string(),
        ),
        ("GET", "/projects/xarillian%2Fgl-app/issues/5/notes?per_page=100") => (200, "[]".to_owned()),
        ("GET", "/projects/xarillian%2Fgl-app/issues/5/links") => (200, "[]".to_owned()),
        ("PUT", "/projects/xarillian%2Fgl-app/issues/5") => (200, "{}".to_owned()),
        ("POST", "/projects/xarillian%2Fgl-app/merge_requests") => (
            201,
            serde_json::json!({
                "iid": 9,
                "web_url": "https://gitlab.com/xarillian/gl-app/-/merge_requests/9"
            })
            .to_string(),
        ),
        ("GET", "/projects/xarillian%2Fgl-app/labels?per_page=100") => (
            200,
            serde_json::json!([
                {
                    "name": "egregore:triage",
                    "color": "#FFFFFF",
                    "description": "Issue is ready for an agent to triage."
                },
                {
                    "name": "p0",
                    "color": "#000000",
                    "description": "Old"
                }
            ])
            .to_string(),
        ),
        ("POST", "/projects/xarillian%2Fgl-app/labels") => (201, "{}".to_owned()),
        ("PUT", "/projects/xarillian%2Fgl-app/labels/p0") => (200, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock gitlab");

    let repo_id = RepoId::parse("xarillian/gl-app").expect("repo");
    let adapter = GitLabAdapter::with_api_base(repo_id, &gl_server.base_url, "gl-tok");

    let outcome = run_issue_triage(&adapter, None, "xarillian/gl-app", &IssueId::GitLab(5), &repo.path, None)
        .expect("issue triage");
    assert_eq!(outcome, IssueTriageOutcome::Ready);

    let git = LocalGit::default();
    let mr = create_pr(
        &adapter,
        &repo.path,
        &PullRequestDraft {
            title: "Add GitLab sync".into(),
            body: "Closes #5\n\n# Description\nAdd GitLab adapter.\n\n## Differences from the issue\nNone.\n\n# Reversion\nRevert merge commit.\n".into(),
            head_branch: "egregore/issue-5".into(),
            base_branch: "main".into(),
        },
        &lint_deps_without_model(&git),
    )
    .expect("create mr");
    assert_eq!(mr.pull_request.number, 9);

    let sync_report = sync_labels(&adapter).expect("sync labels");
    assert_eq!(sync_report.unchanged_labels, vec!["egregore:triage"]);
    assert_eq!(sync_report.updated_labels, vec!["p0"]);
    assert_eq!(sync_report.created_labels.len(), 9);
}
