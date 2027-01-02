use crate::support::{ClassifierSet, MockServer, TempRepo, lint_deps_without_model, write_standard_classifiers};
use egregore_factory_classify::jev::JevAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_rules::config::{ForgeKind, ProjectConfig};
use egregore_factory_rules::config::{LinearStates, TrackerKind};
use egregore_factory_rules::model_attribution::ModelAttribution;
use egregore_factory_rules::ports::{
    CodeForge, CommitStatus, IssueId, Mergeability, OpenPullRequest, PullRequestDraft, RepoId, StatusSource,
    StatusVerdict,
};
use egregore_factory_rules::triage::review_rules::CheckConclusion;
use egregore_factory_workflows::authoring::{PullRequestMarks, create_pr};
use egregore_factory_workflows::sync::sync_labels;
use egregore_factory_workflows::triage::issue::{IssueTriageOutcome, TriagedProject, run_issue_triage};
use egregore_factory_workflows::triage::review::{
    CommitSource, ReviewDeps, ReviewOutcome, ReviewTriageInput, run_review_triage,
};
use egregore_swarm_runtime::git::{LocalGit, LocalRuleRunner};

#[test]
fn gitlab_mr_review_triage_supports_nested_groups_and_linear_issues_without_merging() {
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
                "diff_refs": { "base_sha": base_sha, "head_sha": head_sha },
                "source_project_id": 42,
                "target_project_id": 42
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
            (200, serde_json::json!([{ "id": 1, "status": "success", "web_url": "https://gitlab.example/pipelines/1", "created_at": "2026-12-04T00:00:00Z" }]).to_string())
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
                        "team": { "id": "team-ops", "key": "OPS", "states": { "nodes": [] } }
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
            step_summary: None,
            repo_path: repo.path.clone(),
            maintainer: "xarillian".to_owned(),
            commit_source: CommitSource::LocalRepo,
        },
    )
    .expect("review triage succeeds");
    assert_eq!(conclusion, ReviewOutcome::Concluded(CheckConclusion::Success));

    let reqs = gl_server.requests();
    let status_req = reqs.iter().find(|r| r.method == "POST" && r.path.contains("/statuses/")).expect("status commit");
    let status_json: serde_json::Value = serde_json::from_str(&status_req.body).expect("status json");
    assert_eq!(status_json["state"], "success");
    assert_eq!(status_json["name"], "Review triage");

    assert!(
        !reqs.iter().any(|r| r.method == "PUT" && r.path.ends_with("/merge")),
        "review triage must leave merging to the daemon"
    );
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
        ("GET", "/projects/xarillian%2Fgl-app/issues/5/notes?sort=asc&per_page=100&page=1") => (200, "[]".to_owned()),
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

    let outcome = run_issue_triage(
        &adapter,
        None,
        &RepoId::parse("xarillian/gl-app").expect("repo"),
        &IssueId::GitLab(5),
        TriagedProject { config: &ProjectConfig::load_from_repo(&repo.path).expect("manifest"), path: &repo.path },
        None,
    )
    .expect("issue triage");
    assert_eq!(outcome, IssueTriageOutcome::Ready);

    let git = LocalGit::default();
    let config = ProjectConfig::load_or_default(&repo.path).expect("manifest");
    let mr = create_pr(&adapter, &repo.path, &config, &PullRequestDraft {
            title: "Add GitLab sync".into(),
            body: "Closes #5\n\n# Description\nAdd GitLab adapter.\n\n## Divergences\nNone.\n\n# Testing\n## Suite\nRan.\n## Benchmarks\nNot applicable.\n\n# Reversion\nRevert merge commit.\n\n# Detail Log\n# Detail\nMore.\n# Changelog\n- A file.\n".into(),
            head_branch: "egregore/issue-5".into(),
            base_branch: "main".into(),
        },
        &lint_deps_without_model(&git),
        PullRequestMarks::default(),
        &crate::support::shipped_body_rules(ModelAttribution::Refused),
    )
    .expect("create mr");
    assert_eq!(mr.pull_request.number, 9);

    let sync_report =
        sync_labels(&adapter, TrackerKind::GitLab, &egregore_factory_rules::labels::LabelNames::default())
            .expect("sync labels");
    assert_eq!(sync_report.unchanged_labels, vec!["egregore:triage"]);
    assert_eq!(sync_report.updated_labels, vec!["p0"]);
    assert_eq!(sync_report.created_labels.len(), 8);
    assert!(sync_report.created_labels.iter().any(|name| name == "duplicate"), "{:?}", sync_report.created_labels);
}

#[test]
fn gitlab_reads_open_merge_requests_and_the_latest_review_triage_status_on_a_head() {
    let gl_server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/projects/acme%2Fapp/merge_requests?state=opened&with_merge_status_recheck=true&per_page=100&page=1") => (
            200,
            serde_json::json!([{
                "iid": 7,
                "title": "Fix 7",
                "sha": "sha-7",
                "source_project_id": 1,
                "target_project_id": 1,
                "source_branch": "egregore/issue-7",
                "target_branch": "main",
                "labels": [],
                "has_conflicts": false,
                "merge_status": "can_be_merged"
            }])
            .to_string(),
        ),
        ("GET", "/projects/acme%2Fapp/merge_requests/7/discussions?per_page=100&page=1") => (
            200,
            serde_json::json!([
                { "notes": [{ "resolvable": false }] },
                { "notes": [{ "resolvable": true, "resolved": true }] },
                { "notes": [{ "resolvable": true, "resolved": false }, { "resolvable": true, "resolved": false }] }
            ])
            .to_string(),
        ),
        ("GET", "/projects/acme%2Fapp/pipelines?sha=sha-7&per_page=20") => (200, "[]".to_owned()),
        ("GET", "/projects/acme%2Fapp/repository/commits/sha-7/statuses?name=Review%20triage") => (
            200,
            serde_json::json!([
                { "id": 1, "name": "Review triage", "status": "failed", "description": "Classifier held diff", "target_url": "https://gl.example/jobs/1", "created_at": "2026-12-05T16:00:00.000Z" },
                { "id": 2, "name": "Review triage", "status": "success", "description": "Approved by the maintainer", "target_url": null, "created_at": "2026-12-05T16:05:00.000Z" }
            ])
            .to_string(),
        ),
        ("GET", "/projects/acme%2Fapp/repository/commits/sha-8/statuses?name=Review%20triage") => (200, "[]".to_owned()),
        ("GET", p) if p.ends_with("/statuses?name=Lints") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock gitlab");
    let forge = GitLabAdapter::with_api_base(RepoId::parse("acme/app").expect("slug"), &gl_server.base_url, "gl-tok");

    let open = forge.list_open_pull_requests().expect("open merge requests");
    let latest = forge.commit_status("sha-7", "Review triage").expect("status on sha-7");
    let missing = forge.commit_status("sha-8", "Review triage").expect("status on sha-8");

    let expected = StatusVerdict {
        state: "success".to_owned(),
        description: "Approved by the maintainer".to_owned(),
        source: StatusSource::Forge(None),
    };
    assert_eq!(
        open,
        [OpenPullRequest {
            opened_at: None,
            lints: None,
            number: 7,
            approval: egregore_factory_rules::ports::Approval::None,
            title: "Fix 7".to_owned(),
            head_sha: "sha-7".to_owned(),
            head_ref: "egregore/issue-7".to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: egregore_factory_rules::ports::HeadCi::Unfinished,
            review_triage: Some(expected.clone()),
            body: String::new(),
            label_actors: Vec::new(),
            mergeable: Mergeability::Clean,
            origin: egregore_factory_rules::ports::PullRequestOrigin::SameRepository,
            unresolved_threads: true,
        }]
    );
    assert_eq!(
        latest,
        Some(CommitStatus { verdict: expected, target_url: String::new(), created_at_epoch_secs: 1_796_486_700 })
    );
    assert_eq!(missing, None);
}
