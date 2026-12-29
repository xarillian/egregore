use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::PathBuf;

use crate::support::{
    COMMENTS_LINT, ClassifierSet, FixedModel, MockServer, TempRepo, create_executable_script,
    write_standard_classifiers,
};
use egregore_factory_classify::jev::JevAdapter;
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{LinearStates, ProjectConfig, TrackerKind};
use egregore_factory_rules::daemon::effect::{AppliedEffect, EffectKey, EffectKind};
use egregore_factory_rules::error::Error;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AgentObservation, BranchUpdate, Change, ChangeEntry, ClassifierBackend, ClassifierOverrideStat, ClosedObservation,
    DaemonPollingState, DigestSnapshot, FinishedTerminal, IssueId, LedgerStore, OverrideRecord, PullRequestObservation,
    PullRequestOrigin, RepoId, Resolution, SnagInput, SnagRecord, StackedBase, StateStore, StatusVerdict,
    StepObservation, StopRequest, TerminalInfo, TriageVerdict, TriageVerdictRecord, UsageLimitObservation,
    WaitObservation,
};
use egregore_factory_rules::triage::review_rules::CheckConclusion;
use egregore_factory_workflows::triage::review::{
    CommitSource, ReviewDecision, ReviewDeps, ReviewOutcome, ReviewTriageInput, ReviewVerdict, decide_review,
    run_review_triage,
};
use egregore_swarm_runtime::git::{LocalGit, LocalRuleRunner};

struct PrFixture<'a> {
    number: u64,
    author: &'a str,
    from_fork: bool,
    body: &'a str,
    base_sha: &'a str,
    head_sha: &'a str,
    head_ref: &'a str,
    labels: &'a [&'a str],
}

fn pr_payload(pr: &PrFixture<'_>) -> String {
    let label_objs: Vec<serde_json::Value> = pr.labels.iter().map(|n| serde_json::json!({ "name": n })).collect();
    let head_repo_id = if pr.from_fork { 2 } else { 1 };
    serde_json::json!({
        "node_id": "PR_kwDO123",
        "number": pr.number,
        "title": "Implement feature",
        "body": pr.body,
        "head": { "sha": pr.head_sha, "ref": pr.head_ref, "repo": { "id": head_repo_id } },
        "base": { "sha": pr.base_sha, "ref": "main", "repo": { "id": 1 } },
        "user": { "login": pr.author },
        "labels": label_objs
    })
    .to_string()
}

#[test]
fn passing_github_pr_with_auto_merge_publishes_success_and_leaves_merging_to_the_daemon() {
    let repo = TempRepo::new("review-pass").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview).expect("classifiers");
    repo.write(
        ".agents/egregore.toml",
        "default_branch = \"main\"\nverify_cmd = [\"cargo\", \"test\"]\n\n[review]\nmax_diff_lines = 500\nmin_probability = 0.8\nauto_merge = \"squash\"\n",
    )
    .expect("write config");
    repo.write("src/lib.rs", "pub fn ok() -> u8 { 1 }\n").expect("write base");
    let base_sha = repo.init_git_with_base("main").expect("init git");

    repo.write("src/lib.rs", "pub fn ok() -> u8 { 2 }\n").expect("write change");
    let head_sha = repo.commit_branch("egregore/12-update-ok", "feat: return 2").expect("commit");
    repo.git(&["checkout", "--quiet", "main"]).expect("checkout main");

    let base_clone = base_sha.clone();
    let head_clone = head_sha.clone();

    let github_server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", p) if p.contains("/commits/") && p.ends_with("/pulls") => {
            (200, serde_json::json!([{ "number": 42, "state": "open", "head": { "sha": head_clone } }]).to_string())
        }
        ("GET", "/repos/xarillian/egregore/pulls/42") => (
            200,
            pr_payload(&PrFixture {
                number: 42,
                author: "egregore-servitor[bot]",
                from_fork: false,
                body: "Closes #12",
                base_sha: &base_clone,
                head_sha: &head_clone,
                head_ref: "egregore/12-update-ok",
                labels: &[],
            }),
        ),
        ("GET", p) if p.contains("/actions/runs") => (
            200,
            serde_json::json!({
                "workflow_runs": [{ "name": "CI", "html_url": "https://github.example/runs/1", "conclusion": "success", "created_at": "2026-12-04T10:00:00Z" }]
            })
            .to_string(),
        ),
        ("GET", "/repos/xarillian/egregore/pulls/42/reviews?per_page=100")
        | ("GET", "/repos/xarillian/egregore/issues/42/events?per_page=100") => (200, "[]".to_owned()),
        ("POST", "/graphql") if req.body.contains("enablePullRequestAutoMerge") => (
            200,
            serde_json::json!({ "data": { "enablePullRequestAutoMerge": { "pullRequest": { "number": 42 } } } })
                .to_string(),
        ),
        ("POST", "/graphql") => (
            200,
            serde_json::json!({
                "data": {
                    "repository": {
                        "issue": {
                            "number": 12,
                            "title": "Return 2",
                            "body": "# Description\n\nReturn 2.",
                            "issueType": { "name": "Feature" },
                            "labels": { "nodes": [] },
                            "blockedBy": { "nodes": [] },
                            "comments": { "nodes": [] }
                        }
                    }
                }
            })
            .to_string(),
        ),
        ("POST", p) if p.starts_with("/repos/xarillian/egregore/statuses/") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let jev_server = MockServer::start(|_req| {
        (
            200,
            serde_json::json!({
                "model": "jev-1.14.0",
                "usage": { "input_tokens": 500 },
                "answers": {
                    "diff": {
                        "choice": "same_intent",
                        "probabilities": { "trivial": 0.0, "same_intent": 0.96, "different": 0.04 }
                    }
                }
            })
            .to_string(),
        )
    })
    .expect("jev mock");

    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "key");
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Ok(Some(&jev)),
        git: &git,
        rules: &rules,
        ledger: None,
    };

    let conclusion = run_review_triage(
        &deps,
        &ReviewTriageInput {
            pr_number: None,
            head_sha: Some(head_sha),
            event_name: "workflow_run".to_owned(),
            run_url: "https://example.invalid/run/1".to_owned(),
            step_summary: None,
            repo_path: repo.path.clone(),
            maintainer: "xarillian".to_owned(),
            commit_source: CommitSource::LocalRepo,
        },
    )
    .expect("review triage succeeds");

    assert_eq!(conclusion, ReviewOutcome::Concluded(CheckConclusion::Success));
    assert_eq!(jev_server.requests().len(), 1);
    let reqs = github_server.requests();
    assert!(
        reqs.iter()
            .any(|r| r.path.starts_with("/repos/xarillian/egregore/statuses/") && r.body.contains("\"success\""))
    );
    assert!(
        !reqs.iter().any(|r| r.body.contains("enablePullRequestAutoMerge")),
        "review triage must not turn on the forge's auto-merge"
    );
}

#[test]
fn github_pr_linked_to_linear_issue_passes_review_triage() {
    let repo = TempRepo::new("review-linear").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview).expect("classifiers");
    repo.write(
        ".agents/egregore.toml",
        "default_branch = \"main\"\n\n[tracker]\nkind = \"linear\"\nteam_key = \"ENG\"\n\n[review]\nauto_merge = \"off\"\n",
    )
    .expect("write config");
    repo.write("src/lib.rs", "pub fn ok() -> u8 { 1 }\n").expect("write");
    let base_sha = repo.init_git_with_base("main").expect("init");

    repo.write("src/lib.rs", "pub fn ok() -> u8 { 2 }\n").expect("write change");
    let head_sha = repo.commit_branch("feature/eng-197-return-2", "feat: return 2").expect("commit");
    repo.git(&["checkout", "--quiet", "main"]).expect("checkout");

    let base_clone = base_sha.clone();
    let head_clone = head_sha.clone();

    let github_server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/xarillian/work/pulls/7") => (
            200,
            pr_payload(&PrFixture {
                number: 7,
                author: "xarillian",
                from_fork: false,
                body: "Implements ENG-197",
                base_sha: &base_clone,
                head_sha: &head_clone,
                head_ref: "feature/eng-197-return-2",
                labels: &[],
            }),
        ),
        ("GET", p) if p.contains("/actions/runs") => (
            200,
            serde_json::json!({
                "workflow_runs": [{ "name": "CI", "html_url": "https://github.example/runs/2", "conclusion": "success", "created_at": "2026-12-04T10:00:00Z" }]
            })
            .to_string(),
        ),
        ("GET", "/repos/xarillian/work/pulls/7/reviews?per_page=100")
        | ("GET", "/repos/xarillian/work/issues/7/events?per_page=100") => (200, "[]".to_owned()),
        ("POST", p) if p.starts_with("/repos/xarillian/work/statuses/") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let linear_server = MockServer::start(|_req| {
        (
            200,
            serde_json::json!({
                "data": {
                    "issue": {
                        "id": "uuid-eng-197",
                        "identifier": "ENG-197",
                        "title": "Return 2",
                        "description": "## Description\n\nReturn 2.",
                        "state": { "name": "In Progress" },
                        "labels": { "nodes": [] },
                        "comments": { "nodes": [] },
                        "inverseRelations": { "nodes": [] },
                        "team": { "id": "team-ops", "key": "OPS", "states": { "nodes": [] } }
                    }
                }
            })
            .to_string(),
        )
    })
    .expect("linear mock");

    let jev_server = MockServer::start(|_req| {
        (
            200,
            serde_json::json!({
                "model": "jev-1.14.0",
                "usage": { "input_tokens": 300 },
                "answers": {
                    "diff": {
                        "choice": "same_intent",
                        "probabilities": { "trivial": 0.0, "same_intent": 0.91, "different": 0.09 }
                    }
                }
            })
            .to_string(),
        )
    })
    .expect("jev mock");

    let forge = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/work").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let tracker = LinearAdapter::with_graphql_url(
        LinearAuth::ApiKey("lin_key".to_owned()),
        &linear_server.base_url,
        LinearStates::default(),
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "key");
    let git = LocalGit::default();
    let rules = LocalRuleRunner;

    let deps = ReviewDeps {
        forge: &forge,
        tracker: &tracker,
        classifier: Ok(Some(&jev)),
        git: &git,
        rules: &rules,
        ledger: None,
    };

    let conclusion = run_review_triage(
        &deps,
        &ReviewTriageInput {
            pr_number: Some(7),
            head_sha: None,
            event_name: "workflow_dispatch".to_owned(),
            run_url: "https://example.invalid/run/linear".to_owned(),
            step_summary: None,
            repo_path: repo.path.clone(),
            maintainer: "xarillian".to_owned(),
            commit_source: CommitSource::LocalRepo,
        },
    )
    .expect("cross-system review succeeds");

    assert_eq!(conclusion, ReviewOutcome::Concluded(CheckConclusion::Success));
    assert_eq!(linear_server.requests().len(), 1);
    assert!(jev_server.requests()[0].body.contains("ENG-197"));
}

#[test]
fn maintainer_approval_fast_paths_without_jev_and_records_override_in_ledger() {
    let repo = TempRepo::new("review-approval").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview).expect("classifiers");
    repo.write("src/lib.rs", "pub fn ok() -> u8 { 1 }\n").expect("write");
    let base_sha = repo.init_git_with_base("main").expect("init");

    let head_sha = "deadbeef1234";
    let base_clone = base_sha.clone();

    let github_server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/xarillian/egregore/pulls/50") => (
            200,
            pr_payload(&PrFixture {
                number: 50,
                author: "xarillian",
                from_fork: false,
                body: "Closes #12",
                base_sha: &base_clone,
                head_sha,
                head_ref: "egregore/12-x",
                labels: &[],
            }),
        ),
        ("GET", p) if p.contains("/actions/runs") => (200, serde_json::json!({ "workflow_runs": [] }).to_string()),
        ("GET", "/repos/xarillian/egregore/pulls/50/reviews?per_page=100") => (
            200,
            serde_json::json!([{ "user": { "login": "xarillian" }, "state": "APPROVED", "commit_id": head_sha }])
                .to_string(),
        ),
        ("GET", "/repos/xarillian/egregore/issues/50/events?per_page=100") => (200, "[]".to_owned()),
        ("POST", p) if p.starts_with("/repos/xarillian/egregore/statuses/") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let jev_server = MockServer::start(|_req| (500, "must not call Jev".to_owned())).expect("jev mock");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger
        .record_triage_verdict(&TriageVerdictRecord {
            repo: RepoId::parse("xarillian/egregore").expect("repo"),
            verdict: TriageVerdict::Review {
                number: 50,
                head_sha: head_sha.to_owned(),
                conclusion: CheckConclusion::ActionRequired,
            },
            reasons: vec!["Classifier held diff".to_owned()],
            classifiers: vec!["diff".to_owned()],
        })
        .expect("seed verdict");

    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "key");
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Ok(Some(&jev)),
        git: &git,
        rules: &rules,
        ledger: Some(&ledger),
    };

    let conclusion = run_review_triage(
        &deps,
        &ReviewTriageInput {
            pr_number: Some(50),
            head_sha: None,
            event_name: "workflow_dispatch".to_owned(),
            run_url: "https://example.invalid/run/2".to_owned(),
            step_summary: None,
            repo_path: repo.path.clone(),
            maintainer: "xarillian".to_owned(),
            commit_source: CommitSource::LocalRepo,
        },
    )
    .expect("approval triage");

    assert_eq!(conclusion, ReviewOutcome::Concluded(CheckConclusion::Success));
    assert!(jev_server.requests().is_empty());

    let stats = ledger.classifier_override_stats().expect("stats");
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0].classifier, "diff");
    assert_eq!(stats[0].holds, 1);
    assert_eq!(stats[0].overrides, 1);
}

#[test]
fn fixed_rules_hold_protected_edits_fork_prs_and_project_rule_findings_without_jev() {
    let repo = TempRepo::new("review-fixed-hold").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview).expect("classifiers");
    repo.write(
        ".agents/egregore.toml",
        "default_branch = \"main\"\nverify_cmd = [\"cargo\", \"test\"]\nreview_rules_cmd = [\"./check_rules.sh\"]\n\n[review]\nmax_diff_lines = 10\nmin_probability = 0.8\nauto_merge = \"off\"\n",
    )
    .expect("write config");
    create_executable_script(
        &repo.path,
        "check_rules.sh",
        "#!/usr/bin/env sh\necho '{\"reason\":\"adds forbidden call\",\"findings\":[\"src/lib.rs:1\"]}'\n",
    )
    .expect("write script");
    repo.write("Cargo.toml", "[package]\nname = \"x\"\n").expect("write cargo");
    let base_sha = repo.init_git_with_base("main").expect("init");

    repo.write("Cargo.toml", "[package]\nname = \"y\"\n").expect("edit cargo");
    repo.write("notes.txt", &"note\n".repeat(24)).expect("write notes");
    let head_sha = repo.commit_branch("cleanup-branch", "edit Cargo.toml").expect("commit");
    repo.git(&["checkout", "--quiet", "main"]).expect("checkout");

    let base_clone = base_sha.clone();
    let head_clone = head_sha.clone();

    let github_server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/xarillian/egregore/pulls/51") => (
            200,
            pr_payload(&PrFixture {
                number: 51,
                author: "contributor",
                from_fork: true,
                body: "No issue link",
                base_sha: &base_clone,
                head_sha: &head_clone,
                head_ref: "cleanup-branch",
                labels: &[],
            }),
        ),
        ("GET", p) if p.contains("/actions/runs") => (
            200,
            serde_json::json!({
                "workflow_runs": [{ "name": "CI", "html_url": "https://github.example/runs/3", "conclusion": "failure", "created_at": "2026-12-04T10:00:00Z" }]
            })
            .to_string(),
        ),
        ("GET", "/repos/xarillian/egregore/pulls/51/reviews?per_page=100")
        | ("GET", "/repos/xarillian/egregore/issues/51/events?per_page=100") => (200, "[]".to_owned()),
        ("POST", p) if p.starts_with("/repos/xarillian/egregore/statuses/") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let jev_server = MockServer::start(|_req| (500, "must not call Jev".to_owned())).expect("jev mock");
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "key");
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Ok(Some(&jev)),
        git: &git,
        rules: &rules,
        ledger: None,
    };

    let conclusion = run_review_triage(
        &deps,
        &ReviewTriageInput {
            pr_number: Some(51),
            head_sha: None,
            event_name: "pull_request_target".to_owned(),
            run_url: "https://example.invalid/run/3".to_owned(),
            step_summary: Some(step_summary_path(&repo)),
            repo_path: repo.path.clone(),
            maintainer: "xarillian".to_owned(),
            commit_source: CommitSource::LocalRepo,
        },
    )
    .expect("fixed hold completes");

    assert_eq!(conclusion, ReviewOutcome::Concluded(CheckConclusion::ActionRequired));
    assert!(jev_server.requests().is_empty());

    let status = published_check(&github_server).expect("Review triage status published");
    assert_eq!(status["state"], "failure");
    let summary = step_summary(&repo).expect("job summary written");
    assert!(summary.contains("CI has not passed"), "{summary}");
    assert!(summary.contains("Changes protected files"), "{summary}");
    assert!(summary.contains("Adds forbidden call"), "{summary}");
    assert!(summary.contains("Names no tracked issue"), "{summary}");
    assert!(summary.contains("egregore:review"), "{summary}");
    assert!(summary.contains("over the limit of 10, so the maintainer reviews it"), "{summary}");
}

#[test]
fn bypass_added_by_someone_else_does_not_pass_and_jev_hold_posts_table() {
    let repo = TempRepo::new("review-jev-hold").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview).expect("classifiers");
    repo.write("src/lib.rs", "pub fn ok() -> u8 { 1 }\n").expect("write");
    let base_sha = repo.init_git_with_base("main").expect("init");

    repo.write("src/lib.rs", "pub fn ok() -> u8 { 99 }\n").expect("write");
    let head_sha = repo.commit_branch("egregore/12-something", "feat: 99").expect("commit");
    repo.git(&["checkout", "--quiet", "main"]).expect("checkout");

    let base_clone = base_sha.clone();
    let head_clone = head_sha.clone();

    let github_server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/xarillian/egregore/pulls/52") => (
            200,
            pr_payload(&PrFixture {
                number: 52,
                author: "xarillian",
                from_fork: false,
                body: "Closes #12",
                base_sha: &base_clone,
                head_sha: &head_clone,
                head_ref: "egregore/12-something",
                labels: &["egregore:bypass"],
            }),
        ),
        ("GET", p) if p.contains("/actions/runs") => (
            200,
            serde_json::json!({
                "workflow_runs": [{ "name": "CI", "html_url": "https://github.example/runs/4", "conclusion": "success", "created_at": "2026-12-04T11:00:00Z" }]
            })
            .to_string(),
        ),
        ("GET", "/repos/xarillian/egregore/pulls/52/reviews?per_page=100") => (200, "[]".to_owned()),
        ("GET", "/repos/xarillian/egregore/issues/52/events?per_page=100") => (
            200,
            serde_json::json!([{
                "event": "labeled",
                "label": { "name": "egregore:bypass" },
                "actor": { "login": "contributor" },
                "created_at": "2026-12-04T10:00:00Z"
            }])
            .to_string(),
        ),
        ("POST", "/graphql") => (
            200,
            serde_json::json!({
                "data": {
                    "repository": {
                        "issue": {
                            "number": 12,
                            "title": "Return 2",
                            "body": "# Description\n\nReturn 2.",
                            "issueType": { "name": "Feature" },
                            "labels": { "nodes": [] },
                            "blockedBy": { "nodes": [] },
                            "comments": { "nodes": [] }
                        }
                    }
                }
            })
            .to_string(),
        ),
        ("POST", p) if p.starts_with("/repos/xarillian/egregore/statuses/") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let jev_server = MockServer::start(|_req| {
        (
            200,
            serde_json::json!({
                "model": "jev-1.14.0",
                "usage": { "input_tokens": 420 },
                "answers": {
                    "diff": {
                        "choice": "different",
                        "probabilities": { "trivial": 0.0, "same_intent": 0.15, "different": 0.85 }
                    }
                }
            })
            .to_string(),
        )
    })
    .expect("jev mock");

    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "key");
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Ok(Some(&jev)),
        git: &git,
        rules: &rules,
        ledger: None,
    };

    let conclusion = run_review_triage(
        &deps,
        &ReviewTriageInput {
            pr_number: Some(52),
            head_sha: None,
            event_name: "pull_request_target".to_owned(),
            run_url: "https://example.invalid/run/4".to_owned(),
            step_summary: Some(step_summary_path(&repo)),
            repo_path: repo.path.clone(),
            maintainer: "xarillian".to_owned(),
            commit_source: CommitSource::LocalRepo,
        },
    )
    .expect("jev hold");

    assert_eq!(conclusion, ReviewOutcome::Concluded(CheckConclusion::ActionRequired));
    assert_eq!(jev_server.requests().len(), 1);

    let status = published_check(&github_server).expect("Review triage status published");
    assert_eq!(status["state"], "failure");
    let summary = step_summary(&repo).expect("job summary written");
    assert!(summary.contains("Full classifier breakdown"), "{summary}");
    assert!(summary.contains("| Hold | `diff` |"), "{summary}");
}

/// Starts a repository and GitHub mock whose pull request passes every fixed rule, so triage reaches the classifier.
fn pr_ready_for_classifier(name: &str) -> io::Result<(TempRepo, String, MockServer)> {
    auto_merging_pr(name, ForgeAnswers::PASSING)
}

/// Chooses how the GitHub mock in [`auto_merging_pr`] answers the requests review triage makes.
#[derive(Clone, Copy)]
struct ForgeAnswers {
    ci_conclusion: &'static str,
    commit_status: u16,
    disable_auto_merge_status: u16,
    /// Lines the pull request deletes, beside the one it adds.
    deletions: usize,
    /// Lines the pull request adds to a file `.gitattributes` on the base marks generated.
    generated_lines: usize,
    /// Lines the pull request adds under `tests/`.
    test_lines: usize,
    /// The pull request description.
    body: &'static str,
    /// The `.agents/egregore.toml` on the base.
    manifest: &'static str,
    /// The message of the pull request's commit.
    commit_message: &'static str,
    /// A file the pull request adds, besides its change to `src/lib.rs`.
    added_file: Option<&'static str>,
    origin: PullRequestOrigin,
}

impl ForgeAnswers {
    /// Passes CI and accepts every write.
    const PASSING: Self = Self {
        ci_conclusion: "success",
        commit_status: 201,
        disable_auto_merge_status: 200,
        deletions: 1,
        generated_lines: 0,
        test_lines: 0,
        body: "Closes #12",
        manifest: "default_branch = \"main\"\n\n[review]\nmax_diff_lines = 1500\n",
        commit_message: "feat: return 2",
        added_file: None,
        origin: PullRequestOrigin::SameRepository,
    };
    /// Fails CI, so fixed rules hold the pull request, and accepts every write.
    const FAILING_CI: Self = Self { ci_conclusion: "failure", ..Self::PASSING };
}

/// Starts a repository and GitHub mock whose pull request has auto-merge on from an earlier push.
fn auto_merging_pr(name: &str, answers: ForgeAnswers) -> io::Result<(TempRepo, String, MockServer)> {
    let ForgeAnswers {
        ci_conclusion,
        commit_status,
        disable_auto_merge_status,
        deletions,
        generated_lines,
        test_lines,
        body,
        manifest,
        commit_message,
        added_file,
        origin,
    } = answers;
    let repo = TempRepo::new(name)?;
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview)?;
    repo.write(".agents/egregore.toml", manifest)?;
    let removed = "// removed\n".repeat(deletions.saturating_sub(1));
    repo.write("src/lib.rs", &format!("pub fn ok() -> u8 {{ 1 }}\n{removed}"))?;
    repo.write(".gitattributes", "*.pb.go linguist-generated\n")?;
    let base_sha = repo.init_git_with_base("main")?;
    repo.write("src/lib.rs", "pub fn ok() -> u8 { 2 }\n")?;
    if generated_lines > 0 {
        repo.write("api/service.pb.go", &"// generated\n".repeat(generated_lines))?;
    }
    if test_lines > 0 {
        repo.write("tests/size.rs", &"// test\n".repeat(test_lines))?;
    }
    if let Some(path) = added_file {
        repo.write(path, "added\n")?;
    }
    let head_sha = repo.commit_branch("egregore/12-update-ok", commit_message)?;
    repo.git(&["checkout", "--quiet", "main"])?;

    let head_clone = head_sha.clone();
    let github_server = MockServer::start(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/xarillian/egregore/pulls/42") => with_auto_merge(&pr_payload(&PrFixture {
            number: 42,
            author: "xarillian",
            from_fork: origin == PullRequestOrigin::Fork,
            body,
            base_sha: &base_sha,
            head_sha: &head_clone,
            head_ref: "egregore/12-update-ok",
            labels: &[],
        })),
        ("GET", p) if p.contains("/actions/runs") => (
            200,
            serde_json::json!({
                "workflow_runs": [{ "name": "CI", "html_url": "https://github.example/runs/5", "conclusion": ci_conclusion, "created_at": "2026-12-04T10:00:00Z" }]
            })
            .to_string(),
        ),
        ("GET", "/repos/xarillian/egregore/pulls/42/reviews?per_page=100")
        | ("GET", "/repos/xarillian/egregore/issues/42/events?per_page=100") => (200, "[]".to_owned()),
        ("POST", "/graphql") if req.body.contains("disablePullRequestAutoMerge") => {
            (disable_auto_merge_status, serde_json::json!({ "data": {} }).to_string())
        }
        ("POST", "/graphql") => (
            200,
            serde_json::json!({
                "data": {
                    "repository": {
                        "issue": {
                            "number": 12,
                            "title": "Return 2",
                            "body": "# Description\n\nReturn 2.",
                            "issueType": { "name": "Feature" },
                            "labels": { "nodes": [] },
                            "blockedBy": { "nodes": [] },
                            "comments": { "nodes": [] }
                        }
                    }
                }
            })
            .to_string(),
        ),
        ("POST", p) if p.starts_with("/repos/xarillian/egregore/statuses/") => (commit_status, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    }
    })?;
    Ok((repo, head_sha, github_server))
}

fn with_auto_merge(payload: &str) -> (u16, String) {
    match serde_json::from_str::<serde_json::Value>(payload) {
        Ok(mut pr) => {
            pr["auto_merge"] = serde_json::json!({ "merge_method": "squash" });
            (200, pr.to_string())
        }
        Err(err) => (500, err.to_string()),
    }
}

fn disabled_auto_merge(server: &MockServer) -> bool {
    server.requests().iter().any(|r| r.path == "/graphql" && r.body.contains("disablePullRequestAutoMerge"))
}

fn dispatch_input(repo: &TempRepo) -> ReviewTriageInput {
    ReviewTriageInput {
        pr_number: Some(42),
        head_sha: None,
        event_name: "workflow_dispatch".to_owned(),
        run_url: "https://example.invalid/run/9".to_owned(),
        step_summary: Some(step_summary_path(repo)),
        repo_path: repo.path.clone(),
        maintainer: "xarillian".to_owned(),
        commit_source: CommitSource::LocalRepo,
    }
}

/// Returns the `Review triage` commit status review triage posted, with the commit it posted to under `sha`.
fn published_check(server: &MockServer) -> Option<serde_json::Value> {
    let request = server.requests().into_iter().find(|r| r.path.starts_with("/repos/xarillian/egregore/statuses/"))?;
    let mut status: serde_json::Value = serde_json::from_str(&request.body).ok()?;
    status["sha"] = request.path.rsplit('/').next()?.into();
    Some(status)
}

/// Where review triage writes `repo`'s job summary. It sits inside `.git`, so the change under review never sees it.
fn step_summary_path(repo: &TempRepo) -> PathBuf {
    repo.path.join(".git").join("step-summary.md")
}

fn step_summary(repo: &TempRepo) -> io::Result<String> {
    fs::read_to_string(step_summary_path(repo))
}

#[test]
fn missing_classifier_key_publishes_action_required_status_and_fails() {
    let (repo, head_sha, github_server) = pr_ready_for_classifier("review-no-key").expect("fixture");
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let missing_key = Error::Config("TYPESAFE_API_KEY must be set".to_owned());
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let ledger = VerdictLedger::default();
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Err(&missing_key),
        git: &git,
        rules: &rules,
        ledger: Some(&ledger),
    };

    let outcome = run_review_triage(&deps, &dispatch_input(&repo));

    assert!(outcome.is_err(), "triage must fail so the workflow run shows red");
    let check = published_check(&github_server).expect("Review triage check published");
    assert_eq!(check["context"], "Review triage");
    assert_eq!(check["sha"], head_sha.as_str());
    assert_eq!(check["target_url"], "https://example.invalid/run/9");
    assert_eq!(check["state"], "failure");
    let title = check["description"].as_str().expect("title");
    assert!(title.contains("TYPESAFE_API_KEY must be set"), "title names the reason: {title}");
    assert!(disabled_auto_merge(&github_server), "auto-merge from an earlier push must be turned off");
    let verdicts = ledger.verdicts.borrow();
    let [verdict] = verdicts.as_slice() else { panic!("expected one verdict, got {verdicts:?}") };
    assert_eq!(verdict.verdict, held_review(&head_sha));
    assert!(
        verdict.reasons.iter().any(|reason| reason.contains("TYPESAFE_API_KEY must be set")),
        "{:?}",
        verdict.reasons
    );
    assert!(verdict.classifiers.is_empty(), "{:?}", verdict.classifiers);
}

#[test]
fn rejected_classifier_key_publishes_the_failure_without_the_key() {
    let (repo, _head_sha, github_server) = pr_ready_for_classifier("review-rejected-key").expect("fixture");
    let secret = "sk-live-0123456789abcdef";
    let jev_server = MockServer::start(move |_req| {
        (401, serde_json::json!({ "error": format!("invalid API key {secret}") }).to_string())
    })
    .expect("jev mock");
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, secret);
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Ok(Some(&jev)),
        git: &git,
        rules: &rules,
        ledger: None,
    };

    let err =
        run_review_triage(&deps, &dispatch_input(&repo)).expect_err("triage must fail so the workflow run shows red");

    assert!(!err.to_string().contains(secret));
    let check = published_check(&github_server).expect("Review triage check published");
    assert_eq!(check["state"], "failure");
    let title = check["description"].as_str().expect("title");
    assert!(title.starts_with("Review triage could not classify: "), "{title}");
    assert!(title.contains("HTTP 401"), "title names the failure: {title}");
    assert!(!check.to_string().contains(secret), "check leaks the key: {check}");
    assert!(disabled_auto_merge(&github_server), "auto-merge from an earlier push must be turned off");
}

#[test]
fn diff_too_large_for_jev_is_held_for_the_maintainer_naming_its_size() {
    let (repo, head_sha, github_server) = pr_ready_for_classifier("review-too-large").expect("fixture");
    let jev_server = MockServer::start(|_req| {
        (400, serde_json::json!({ "detail": { "error_type": "max_tokens_exceeded" } }).to_string())
    })
    .expect("jev mock");
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let jev = JevAdapter::with_endpoint_url(&jev_server.base_url, "key");
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let ledger = VerdictLedger::default();
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Ok(Some(&jev)),
        git: &git,
        rules: &rules,
        ledger: Some(&ledger),
    };

    let outcome = run_review_triage(&deps, &dispatch_input(&repo)).expect("a size hold concludes triage");

    let reason =
        "changes 2 code lines (2 in all), more than Jev can judge in one request, so the maintainer reviews it";
    assert_eq!(outcome, ReviewOutcome::Concluded(CheckConclusion::ActionRequired));
    let check = published_check(&github_server).expect("Review triage check published");
    assert_eq!(check["state"], "failure");
    assert_eq!(check["description"], format!("Requires maintainer review: {reason}"));
    assert!(disabled_auto_merge(&github_server), "auto-merge must not merge a held pull request");
    let verdicts = ledger.verdicts.borrow();
    let [verdict] = verdicts.as_slice() else { panic!("expected one verdict, got {verdicts:?}") };
    assert_eq!(verdict.verdict, held_review(&head_sha));
    assert!(verdict.reasons.iter().any(|held| held.contains(reason)), "{:?}", verdict.reasons);
}

#[test]
fn classifier_failure_names_the_publish_failure_when_the_status_cannot_publish() {
    let (repo, _head_sha, github_server) =
        auto_merging_pr("review-no-key-no-check", ForgeAnswers { commit_status: 403, ..ForgeAnswers::PASSING })
            .expect("fixture");
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let missing_key = Error::Config("TYPESAFE_API_KEY must be set".to_owned());
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Err(&missing_key),
        git: &git,
        rules: &rules,
        ledger: None,
    };

    let err = run_review_triage(&deps, &dispatch_input(&repo)).expect_err("triage fails");

    let message = err.to_string();
    assert!(message.contains("TYPESAFE_API_KEY must be set"), "error names the classifier failure: {message}");
    assert!(message.contains("publishing the Review triage status failed"), "error names the publish: {message}");
    assert!(disabled_auto_merge(&github_server), "a failed publish must not leave auto-merge on");
}

#[test]
fn held_pull_request_turns_off_auto_merge_from_an_earlier_push() {
    let (repo, _head_sha, github_server) =
        auto_merging_pr("review-hold-auto-merge", ForgeAnswers::FAILING_CI).expect("fixture");
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let deps =
        ReviewDeps { forge: &github, tracker: &github, classifier: Ok(None), git: &git, rules: &rules, ledger: None };

    let conclusion = run_review_triage(&deps, &dispatch_input(&repo)).expect("triage holds");

    assert_eq!(conclusion, ReviewOutcome::Concluded(CheckConclusion::ActionRequired));
    assert!(disabled_auto_merge(&github_server), "auto-merge must not merge a held pull request");
}

#[test]
fn classifier_failure_names_the_ledger_failure_when_the_hold_cannot_be_recorded() {
    let (repo, _head_sha, github_server) = pr_ready_for_classifier("review-no-key-no-ledger").expect("fixture");
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let missing_key = Error::Config("TYPESAFE_API_KEY must be set".to_owned());
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let ledger = VerdictLedger { fail_writes: true, ..VerdictLedger::default() };
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Err(&missing_key),
        git: &git,
        rules: &rules,
        ledger: Some(&ledger),
    };

    let err = run_review_triage(&deps, &dispatch_input(&repo)).expect_err("triage fails");

    let message = err.to_string();
    assert!(message.contains("TYPESAFE_API_KEY must be set"), "error names the classifier failure: {message}");
    assert!(message.contains("recording the hold in the ledger also failed"), "error names the ledger: {message}");
}

/// Returns the verdict review triage records when it holds pull request #42 at `head_sha`.
fn held_review(head_sha: &str) -> TriageVerdict {
    TriageVerdict::Review { number: 42, head_sha: head_sha.to_owned(), conclusion: CheckConclusion::ActionRequired }
}

/// Records triage verdicts in memory, or refuses them when `fail_writes` is set.
///
/// Every other ledger method fails, since review triage reaches none of them on a classifier failure.
#[derive(Debug, Default)]
struct VerdictLedger {
    verdicts: RefCell<Vec<TriageVerdictRecord>>,
    fail_writes: bool,
}

fn unused_ledger_method() -> Error {
    Error::Database("not used by review triage on a classifier failure".to_owned())
}

impl StateStore for VerdictLedger {
    fn observe_agents(&self, _: &[AgentObservation], _: &[FinishedTerminal], _: u64) -> Result<Vec<Change>, Error> {
        Err(unused_ledger_method())
    }
    fn open_run_terminals(&self) -> Result<Vec<String>, Error> {
        Err(unused_ledger_method())
    }
    fn observe_steps(&self, _: &RepoId, _: &[StepObservation], _: u64) -> Result<(), Error> {
        Err(unused_ledger_method())
    }
    fn record_usage_limit(&self, _: &UsageLimitObservation, _: u64) -> Result<(), Error> {
        Err(unused_ledger_method())
    }
    fn record_run_start(&self, _: &AgentObservation, _: u64) -> Result<Change, Error> {
        Err(unused_ledger_method())
    }
    fn end_run(&self, _: &str, _: &str, _: u64) -> Result<Option<Change>, Error> {
        Err(unused_ledger_method())
    }
    fn observe_pull_requests(
        &self,
        _: &RepoId,
        _: &[PullRequestObservation],
        _: &[ClosedObservation],
        _: u64,
    ) -> Result<Vec<Change>, Error> {
        Err(unused_ledger_method())
    }
    fn observe_waits(&self, _: &RepoId, _: &[WaitObservation], _: u64) -> Result<Vec<Change>, Error> {
        Err(unused_ledger_method())
    }
    fn waits(&self, _: &RepoId) -> Result<Vec<WaitObservation>, Error> {
        Err(unused_ledger_method())
    }
    fn record_fault(&self, _: Option<&RepoId>, _: &str, _: &str, _: u64) -> Result<Option<Change>, Error> {
        Err(unused_ledger_method())
    }
    fn clear_faults(&self, _: u64, _: u64) -> Result<Vec<Change>, Error> {
        Err(unused_ledger_method())
    }
    fn agent_in(&self, _: &str) -> Result<Option<String>, Error> {
        Err(unused_ledger_method())
    }
    fn record_change(&self, _: &ChangeEntry, _: u64) -> Result<Change, Error> {
        Err(unused_ledger_method())
    }
    fn changes_after(&self, _: u64) -> Result<Vec<Change>, Error> {
        Err(unused_ledger_method())
    }
}

impl LedgerStore for VerdictLedger {
    fn record_triage_verdict(&self, record: &TriageVerdictRecord) -> Result<(), Error> {
        if self.fail_writes {
            return Err(Error::Database("disk I/O error".to_owned()));
        }
        self.verdicts.borrow_mut().push(record.clone());
        Ok(())
    }

    fn record_override(&self, _record: &OverrideRecord) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn record_fingerprint(
        &self,
        _repo: &RepoId,
        _issue: &IssueId,
        _fingerprint: &Fingerprint,
    ) -> Result<Fingerprint, Error> {
        Err(unused_ledger_method())
    }

    fn fingerprints(&self, _repo: &RepoId, _tracker: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>, Error> {
        Err(unused_ledger_method())
    }

    fn held_classifiers_for_sha(&self, _repo: &RepoId, _pr: u64, _sha: &str) -> Result<Option<Vec<String>>, Error> {
        Err(unused_ledger_method())
    }

    fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>, Error> {
        Err(unused_ledger_method())
    }

    fn record_resolution(&self, _resolution: &Resolution) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn resolution_on_branch(
        &self,
        _repo: &RepoId,
        _branch: &str,
        _tracker: TrackerKind,
    ) -> Result<Option<Resolution>, Error> {
        Err(unused_ledger_method())
    }

    fn ci_repair_attempts(&self, _repo: &RepoId, _pr: u64, _sha: &str) -> Result<u32, Error> {
        Err(unused_ledger_method())
    }

    fn record_ci_repair_attempt(
        &self,
        _repo: &RepoId,
        _pr: u64,
        _sha: &str,
        _workflow: &str,
        _failed_at: u64,
    ) -> Result<u32, Error> {
        Err(unused_ledger_method())
    }

    fn handed_over_verdict(&self, _repo: &RepoId, _pr: u64, _sha: &str) -> Result<Option<StatusVerdict>, Error> {
        Err(unused_ledger_method())
    }

    fn record_handed_over_verdict(
        &self,
        _repo: &RepoId,
        _pr: u64,
        _sha: &str,
        _verdict: &StatusVerdict,
    ) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn upsert_snag(&self, _fingerprint: &str, _input: &SnagInput) -> Result<SnagRecord, Error> {
        Err(unused_ledger_method())
    }

    fn link_snag_issue(&self, _fingerprint: &str, _issue: u64) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn list_recent_snags(&self, _limit: usize) -> Result<Vec<SnagRecord>, Error> {
        Err(unused_ledger_method())
    }

    fn last_digest_cursor(&self) -> Result<Option<String>, Error> {
        Err(unused_ledger_method())
    }

    fn record_digest_sent(&self, _sent_at: &str, _cursor_at: &str) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn digest_snapshot(&self, _since: Option<&str>) -> Result<DigestSnapshot, Error> {
        Err(unused_ledger_method())
    }

    fn is_effect_applied(&self, _key: &EffectKey) -> Result<bool, Error> {
        Err(unused_ledger_method())
    }

    fn record_effect(&self, _key: &EffectKey, _applied_at: u64) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn count_effects(&self, _kind: EffectKind, _subject: &str) -> Result<u64, Error> {
        Err(unused_ledger_method())
    }

    fn applied_effects(&self, _kind: EffectKind, _subject: &str) -> Result<Vec<AppliedEffect>, Error> {
        Err(unused_ledger_method())
    }

    fn record_stacked_base(&self, _repo: &RepoId, _pr: u64, _base: &str, _at: u64) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn stacked_bases(&self, _repo: &RepoId) -> Result<Vec<StackedBase>, Error> {
        Err(unused_ledger_method())
    }

    fn record_branch_update(&self, _repo: &RepoId, _update: &BranchUpdate) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn latest_branch_updates(&self, _repo: &RepoId) -> Result<Vec<BranchUpdate>, Error> {
        Err(unused_ledger_method())
    }

    fn daemon_polling_state(&self) -> Result<DaemonPollingState, Error> {
        Err(unused_ledger_method())
    }

    fn set_daemon_polling_state(&self, _state: DaemonPollingState, _updated_at: u64) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn stop_requests(&self) -> Result<Vec<StopRequest>, Error> {
        Err(unused_ledger_method())
    }

    fn record_stop_request(&self, _request: &StopRequest) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn clear_stop_request(&self, _terminal: &str) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn mark_stop_request_resumed(&self, _terminal: &str, _resumed_at: u64) -> Result<(), Error> {
        Err(unused_ledger_method())
    }

    fn drop_closed_stop_requests(&self, _live: &[TerminalInfo]) -> Result<(), Error> {
        Err(unused_ledger_method())
    }
}

#[test]
fn fixed_rules_hold_turns_off_auto_merge_when_the_status_cannot_publish() {
    let answers = ForgeAnswers { commit_status: 403, ..ForgeAnswers::FAILING_CI };
    let (repo, _head_sha, github_server) = auto_merging_pr("review-hold-no-check", answers).expect("fixture");
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let deps =
        ReviewDeps { forge: &github, tracker: &github, classifier: Ok(None), git: &git, rules: &rules, ledger: None };

    let err = run_review_triage(&deps, &dispatch_input(&repo)).expect_err("triage fails");

    let message = err.to_string();
    assert!(message.contains("publishing the Review triage status failed"), "error names the publish: {message}");
    assert!(disabled_auto_merge(&github_server), "a failed publish must not leave auto-merge on");
}

#[test]
fn hold_still_publishes_the_status_when_auto_merge_cannot_be_turned_off() {
    let answers = ForgeAnswers { disable_auto_merge_status: 502, ..ForgeAnswers::FAILING_CI };
    let (repo, _head_sha, github_server) = auto_merging_pr("review-hold-no-disable", answers).expect("fixture");
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let deps =
        ReviewDeps { forge: &github, tracker: &github, classifier: Ok(None), git: &git, rules: &rules, ledger: None };

    let err = run_review_triage(&deps, &dispatch_input(&repo)).expect_err("triage fails");

    let message = err.to_string();
    assert!(message.contains("turning off auto-merge failed"), "error names the auto-merge failure: {message}");
    assert!(!message.contains("publishing the Review triage status failed"), "the check published: {message}");
    let check = published_check(&github_server).expect("Review triage check published");
    assert_eq!(check["state"], "failure");
}

#[test]
fn workflow_run_for_a_commit_no_open_pull_request_heads_is_stale_and_publishes_nothing() {
    let (repo, head_sha, _pr_server) = auto_merging_pr("review-stale", ForgeAnswers::PASSING).expect("fixture");
    let merged = head_sha.clone();
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", p) if p.contains("/commits/") && p.ends_with("/pulls") => {
            (200, serde_json::json!([{ "number": 42, "state": "closed", "head": { "sha": merged } }]).to_string())
        }
        ("GET", p) if p.starts_with("/repos/xarillian/egregore/pulls?state=open") => {
            (200, serde_json::json!([{ "number": 43, "state": "open", "head": { "sha": "0123abc" } }]).to_string())
        }
        ("POST", p) if p.starts_with("/repos/xarillian/egregore/statuses/") => (201, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );
    let model = FixedModel::answering("diff", "same_intent", 0.95, "different");
    let git = LocalGit::default();
    let ledger = VerdictLedger::default();
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Ok(Some(&model)),
        git: &git,
        rules: &LocalRuleRunner,
        ledger: Some(&ledger),
    };
    let input = ReviewTriageInput {
        pr_number: None,
        head_sha: Some(head_sha.clone()),
        event_name: "workflow_run".to_owned(),
        ..dispatch_input(&repo)
    };

    let outcome = run_review_triage(&deps, &input).expect("a stale run is not an error");

    assert_eq!(outcome, ReviewOutcome::Stale { head_sha });
    assert_eq!(forge_writes(&server), Vec::<String>::new());
    assert!(ledger.verdicts.borrow().is_empty(), "a stale run records no verdict");
    assert!(model.requests_seen().is_empty());
}

/// Decides review triage on pull request 42 the way `triage review --dry-run --pr 42` does, with a ledger that would
/// show any verdict recorded.
fn dry_run(
    repo: &TempRepo,
    server: &MockServer,
    classifier: Option<&dyn ClassifierBackend>,
    ledger: &VerdictLedger,
) -> egregore_factory_rules::error::Result<ReviewVerdict> {
    Ok(decide(repo, server, classifier, ledger)?.0)
}

/// Returns [`dry_run`]'s verdict with the model attribution lines the pull request's marker let through.
fn decide(
    repo: &TempRepo,
    server: &MockServer,
    classifier: Option<&dyn ClassifierBackend>,
    ledger: &VerdictLedger,
) -> egregore_factory_rules::error::Result<(ReviewVerdict, Vec<String>)> {
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );
    let git = LocalGit::default();
    let rules = LocalRuleRunner;
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Ok(classifier),
        git: &git,
        rules: &rules,
        ledger: Some(ledger),
    };
    let config = ProjectConfig::load_from_repo(&repo.path)?;
    match decide_review(&deps, &dispatch_input(repo), &config)? {
        ReviewDecision::Decided { verdict, allowed_attribution, .. } => Ok((verdict, allowed_attribution)),
        ReviewDecision::Unclassified { failure, .. } => Err(failure),
        ReviewDecision::Stale { head_sha } => Err(Error::Validation(format!("{head_sha} is stale"))),
    }
}

/// Lists the requests that change something on the forge: anything but a read or a GraphQL query.
fn forge_writes(server: &MockServer) -> Vec<String> {
    server
        .requests()
        .into_iter()
        .filter(|r| r.method != "GET" && !(r.path == "/graphql" && !r.body.contains("mutation")))
        .map(|r| format!("{} {} {}", r.method, r.path, r.body))
        .collect()
}

#[test]
fn dry_run_holds_a_pull_request_without_turning_off_auto_merge_or_publishing_a_status() {
    let (repo, _head_sha, server) = auto_merging_pr("review-dry-run-hold", ForgeAnswers::FAILING_CI).expect("fixture");
    let ledger = VerdictLedger::default();

    let verdict = dry_run(&repo, &server, None, &ledger).expect("dry run decides");

    assert_eq!(verdict.conclusion(), CheckConclusion::ActionRequired);
    let lines = verdict.lines();
    assert!(lines.contains(&"[FAIL] fixed rules          CI has not passed".to_owned()), "{lines:?}");
    assert_eq!(forge_writes(&server), Vec::<String>::new());
    assert!(ledger.verdicts.borrow().is_empty(), "a dry run records no verdict");
}

#[test]
fn dry_run_passes_a_classified_pull_request_without_publishing_a_status() {
    let (repo, _head_sha, server) = pr_ready_for_classifier("review-dry-run-pass").expect("fixture");
    repo.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[review]\nauto_merge = \"squash\"\n")
        .expect("auto-merge config");
    let model = FixedModel::answering("diff", "same_intent", 0.95, "different");
    let ledger = VerdictLedger::default();

    let verdict = dry_run(&repo, &server, Some(&model), &ledger).expect("dry run decides");

    assert_eq!(verdict.conclusion(), CheckConclusion::Success);
    let lines = verdict.lines();
    assert!(lines.contains(&"[PASS] diff                 same_intent; passing choices 0.95".to_owned()), "{lines:?}");
    assert_eq!(lines.last().map(String::as_str), Some("Verdict: May merge on its own"));
    assert_eq!(model.diffs_seen().len(), 1, "the classifiers judged the pull request");
    assert_eq!(forge_writes(&server), Vec::<String>::new());
    assert!(ledger.verdicts.borrow().is_empty(), "a dry run records no verdict");
}

#[test]
fn pull_request_whose_description_carries_model_attribution_is_held_naming_the_line() {
    let answers = ForgeAnswers {
        body: "Closes #12\n\n_Generated by [Claude Code](https://claude.ai/code)_",
        ..ForgeAnswers::PASSING
    };
    let (repo, _head_sha, server) = auto_merging_pr("review-attribution", answers).expect("fixture");

    let verdict = dry_run(&repo, &server, None, &VerdictLedger::default()).expect("dry run decides");

    assert_eq!(
        verdict.lines(),
        [
            "[FAIL] fixed rules          carries model attribution: description: _Generated by [Claude \
             Code](https://claude.ai/code)_",
            "Verdict: Requires maintainer review",
        ]
    );
}

/// A pull request whose description carries the model attribution marker and whose commit is attributed to a model.
const MARKED_AND_ATTRIBUTED: ForgeAnswers = ForgeAnswers {
    body: "Closes #12\n\n<!-- egregore:model-attribution allowed -->",
    commit_message: "feat: return 2\n\nCo-Authored-By: Claude <noreply@anthropic.com>",
    ..ForgeAnswers::PASSING
};

/// Returns how review triage names the attribution line of [`MARKED_AND_ATTRIBUTED`]'s commit at `head_sha`.
fn attributed_line(repo: &TempRepo, head_sha: &str) -> io::Result<String> {
    let short = repo.git(&["log", "-1", "--format=%h", head_sha])?;
    Ok(format!("commit {short}: Co-Authored-By: Claude <noreply@anthropic.com>"))
}

#[test]
fn marked_internal_pull_request_passes_with_an_attributed_commit_that_the_summary_names() {
    // Setup
    let (repo, head_sha, server) = auto_merging_pr("review-marked", MARKED_AND_ATTRIBUTED).expect("fixture");
    let model = FixedModel::answering("diff", "same_intent", 0.95, "different");
    let line = attributed_line(&repo, &head_sha).expect("commit");

    // Execute
    let (verdict, allowed) = decide(&repo, &server, Some(&model), &VerdictLedger::default()).expect("dry run decides");
    let (published, _) = publish_on(&repo, &server, &model).expect("triage publishes");

    // Assert
    assert_eq!(verdict.conclusion(), CheckConclusion::Success);
    assert_eq!(allowed, [line.as_str()]);
    assert_eq!(published.status["description"], "May merge on its own");
    let note = format!("Model attribution allowed by the marker in the pull request body:\n\n- {line}\n");
    assert!(published.summary.contains(&note), "{}", published.summary);
}

#[test]
fn marker_lifts_only_the_attribution_hold_and_a_protected_file_still_holds() {
    // Setup
    let answers = ForgeAnswers { added_file: Some("Cargo.toml"), ..MARKED_AND_ATTRIBUTED };
    let (repo, head_sha, server) = auto_merging_pr("review-marked-protected", answers).expect("fixture");

    // Execute
    let (verdict, allowed) = decide(&repo, &server, None, &VerdictLedger::default()).expect("dry run decides");

    // Assert
    assert_eq!(
        verdict.lines(),
        ["[FAIL] fixed rules          changes protected files: Cargo.toml", "Verdict: Requires maintainer review"]
    );
    assert_eq!(allowed, [attributed_line(&repo, &head_sha).expect("commit")]);
}

#[test]
fn a_forks_marker_allows_no_model_attribution() {
    // Setup
    let answers = ForgeAnswers { origin: PullRequestOrigin::Fork, ..MARKED_AND_ATTRIBUTED };
    let (repo, _head_sha, server) = auto_merging_pr("review-marked-fork", answers).expect("fixture");

    // Execute
    let (verdict, allowed) = decide(&repo, &server, None, &VerdictLedger::default()).expect("dry run decides");

    // Assert
    let lines = verdict.lines();
    assert!(lines.iter().any(|line| line.contains("carries model attribution: commit ")), "{lines:?}");
    assert!(allowed.is_empty(), "{allowed:?}");
}

#[test]
fn a_person_credited_as_coauthor_passes_with_or_without_the_marker() {
    // Setup
    let person = "feat: return 2\n\nCo-Authored-By: Ada Lovelace <ada@example.com>";
    let model = FixedModel::answering("diff", "same_intent", 0.95, "different");

    for body in ["Closes #12", MARKED_AND_ATTRIBUTED.body] {
        let answers = ForgeAnswers { body, commit_message: person, ..ForgeAnswers::PASSING };
        let (repo, _head_sha, server) = auto_merging_pr("review-person", answers).expect("fixture");

        // Execute
        let (verdict, allowed) =
            decide(&repo, &server, Some(&model), &VerdictLedger::default()).expect("dry run decides");

        // Assert
        assert_eq!(verdict.conclusion(), CheckConclusion::Success, "{body}");
        assert!(allowed.is_empty(), "{allowed:?}");
    }
}

#[test]
fn pull_request_whose_code_lines_pass_the_limit_is_held_naming_both_counts() {
    let answers = ForgeAnswers { deletions: 1500, test_lines: 600, ..ForgeAnswers::PASSING };
    let (repo, _head_sha, server) = auto_merging_pr("review-over-limit", answers).expect("fixture");

    let verdict = dry_run(&repo, &server, None, &VerdictLedger::default()).expect("dry run decides");

    assert_eq!(
        verdict.lines(),
        [
            "[FAIL] fixed rules          changes 1501 code lines (2101 in all), over the limit of 1500, so the maintainer reviews it",
            "Verdict: Requires maintainer review",
        ]
    );
}

#[test]
fn pull_request_over_the_limit_only_with_its_tests_passes_the_size_rule() {
    let answers = ForgeAnswers { deletions: 1000, test_lines: 1000, ..ForgeAnswers::PASSING };
    let (repo, _head_sha, server) = auto_merging_pr("review-tests-uncounted", answers).expect("fixture");

    let verdict = dry_run(&repo, &server, None, &VerdictLedger::default()).expect("dry run decides");

    assert_eq!(verdict.conclusion(), CheckConclusion::Success, "{:?}", verdict.lines());
}

#[test]
fn size_exclude_in_the_manifest_replaces_the_default_exclusions() {
    let manifest = "default_branch = \"main\"\n\n[review]\nmax_diff_lines = 1500\nsize_exclude = [\"src/\"]\n";
    let source_left_out = ForgeAnswers { deletions: 1600, manifest, ..ForgeAnswers::PASSING };
    let tests_counted = ForgeAnswers { test_lines: 1600, manifest, ..ForgeAnswers::PASSING };
    let (source_repo, _head_sha, source_server) =
        auto_merging_pr("review-size-exclude-src", source_left_out).expect("fixture");
    let (tests_repo, _head_sha, tests_server) =
        auto_merging_pr("review-size-exclude-tests", tests_counted).expect("fixture");

    let source_verdict = dry_run(&source_repo, &source_server, None, &VerdictLedger::default()).expect("dry run");
    let tests_verdict = dry_run(&tests_repo, &tests_server, None, &VerdictLedger::default()).expect("dry run");

    assert_eq!(source_verdict.conclusion(), CheckConclusion::Success, "{:?}", source_verdict.lines());
    assert!(
        tests_verdict.lines().contains(
            &"[FAIL] fixed rules          changes 1600 code lines (1602 in all), over the limit of 1500, so the maintainer reviews it".to_owned()
        ),
        "{:?}",
        tests_verdict.lines()
    );
}

#[test]
fn generated_files_in_a_pull_request_do_not_count_toward_the_line_limit() {
    let answers = ForgeAnswers { deletions: 1499, generated_lines: 1600, ..ForgeAnswers::PASSING };
    let (repo, _head_sha, server) = auto_merging_pr("review-generated", answers).expect("fixture");

    let verdict = dry_run(&repo, &server, None, &VerdictLedger::default()).expect("dry run decides");

    assert_eq!(verdict.conclusion(), CheckConclusion::Success, "{:?}", verdict.lines());
}

#[test]
fn pull_request_at_the_line_limit_passes_the_size_rule() {
    let answers = ForgeAnswers { deletions: 1499, ..ForgeAnswers::PASSING };
    let (repo, _head_sha, server) = auto_merging_pr("review-at-limit", answers).expect("fixture");

    let verdict = dry_run(&repo, &server, None, &VerdictLedger::default()).expect("dry run decides");

    assert_eq!(verdict.conclusion(), CheckConclusion::Success, "{:?}", verdict.lines());
}

/// Publishes review triage on pull request 42, classified by `model`, and returns what it published and the verdict
/// the ledger recorded.
fn publish_classified(
    name: &str,
    model: &FixedModel,
) -> egregore_factory_rules::error::Result<(Published, TriageVerdictRecord)> {
    let (repo, _head_sha, server) = pr_ready_for_classifier(name)?;
    publish_on(&repo, &server, model)
}

/// Publishes review triage on pull request 42 in `repo`, whose checkout carries `COMMENTS_LINT`, judged by `model`.
fn publish_linted(
    name: &str,
    model: &FixedModel,
) -> egregore_factory_rules::error::Result<(Published, TriageVerdictRecord)> {
    let (repo, _head_sha, server) = pr_ready_for_classifier(name)?;
    repo.write(".agents/lints/comments.yml", COMMENTS_LINT)?;
    publish_on(&repo, &server, model)
}

fn publish_on(
    repo: &TempRepo,
    server: &MockServer,
    model: &FixedModel,
) -> egregore_factory_rules::error::Result<(Published, TriageVerdictRecord)> {
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );
    let git = LocalGit::default();
    let ledger = VerdictLedger::default();
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Ok(Some(model)),
        git: &git,
        rules: &LocalRuleRunner,
        ledger: Some(&ledger),
    };

    run_review_triage(&deps, &dispatch_input(repo))?;

    let status = published_check(server).ok_or_else(|| Error::Forge("no Review triage status published".to_owned()))?;
    let verdict =
        ledger.verdicts.borrow().first().cloned().ok_or_else(|| Error::Database("no verdict recorded".to_owned()))?;
    Ok((Published { status, summary: step_summary(repo)? }, verdict))
}

#[test]
fn classifier_hold_names_the_held_classifier_on_the_status_and_in_the_ledger() {
    let model = FixedModel::answering("diff", "different", 0.9, "same_intent");

    let (published, verdict) = publish_classified("review-classifier-hold", &model).expect("triage publishes");

    assert_eq!(published.status["state"], "failure");
    assert_eq!(published.status["description"], "Requires maintainer review: Classifier held diff");
    assert_eq!(verdict.reasons, ["Classifier held diff"]);
    assert_eq!(verdict.classifiers, ["diff"]);
}

#[test]
fn classifier_pass_publishes_no_hold_reason_and_records_no_held_classifier() {
    let model = FixedModel::answering("diff", "same_intent", 0.95, "different");

    let (published, verdict) = publish_classified("review-classifier-pass", &model).expect("triage publishes");

    assert_eq!(published.status["state"], "success");
    assert_eq!(published.status["description"], "May merge on its own");
    assert!(verdict.reasons.is_empty(), "{:?}", verdict.reasons);
    assert!(verdict.classifiers.is_empty(), "{:?}", verdict.classifiers);
}

/// Lets the review classifier pass and answers the comments lint `clean` at `probability`.
fn classifier_passing_and_lint_clean_at(probability: f64) -> FixedModel {
    FixedModel::answering("diff", "same_intent", 0.95, "different").and_answering(
        "comments",
        "clean",
        probability,
        "restates",
    )
}

/// What review triage published: the commit status, and the job summary its details link shows.
struct Published {
    status: serde_json::Value,
    summary: String,
}

#[test]
fn failing_lint_passes_published_triage_naming_the_lint_on_the_status_for_the_agent() {
    let model = classifier_passing_and_lint_clean_at(0.3);

    let (published, verdict) = publish_linted("review-lint-feedback", &model).expect("triage publishes");

    assert_eq!(published.status["state"], "success");
    assert_eq!(
        published.status["description"],
        "May merge on its own; lint:comments failed (clean; passing choices 0.30, needs 0.80)"
    );
    let summary = &published.summary;
    assert!(summary.contains("**Passed:** `diff` (95%)"), "{summary}");
    assert!(summary.contains("**1 of 1 lint fell below the 80% lint floor:**"), "{summary}");
    assert!(summary.contains("| Fail | `lint:comments` |"), "{summary}");
    assert!(!summary.contains("egregore:bypass"), "a lint needs no override: {summary}");
    assert!(verdict.reasons.is_empty(), "{:?}", verdict.reasons);
    assert!(verdict.classifiers.is_empty(), "{:?}", verdict.classifiers);
}

#[test]
fn lints_judge_only_the_diff_the_review_classifiers_see_on_the_same_model() {
    let model = classifier_passing_and_lint_clean_at(0.9);

    publish_linted("review-lint-request", &model).expect("triage publishes");

    let requests = model.requests_seen();
    let [classifiers, lints] = requests.as_slice() else { panic!("expected two requests, got {}", requests.len()) };
    assert!(classifiers.questions.contains_key("diff"));
    assert!(!classifiers.questions.contains_key("comments"), "classifiers and lints ask separately");
    assert_eq!(lints.questions.keys().collect::<Vec<_>>(), ["comments"]);
    assert!(classifiers.state["diff"].as_str().is_some_and(|diff| diff.contains("+pub fn ok() -> u8 { 2 }")));
    assert_eq!(lints.state, serde_json::json!({ "diff": classifiers.state["diff"] }));
}

#[test]
fn passing_lint_lets_published_triage_merge() {
    let model = classifier_passing_and_lint_clean_at(0.9);

    let (published, verdict) = publish_linted("review-lint-pass", &model).expect("triage publishes");

    assert_eq!(published.status["state"], "success");
    assert_eq!(published.status["description"], "May merge on its own");
    let summary = &published.summary;
    assert!(summary.contains("**Lints passed:** `lint:comments` (90%)"), "{summary}");
    assert!(summary.contains("Full lint breakdown"), "{summary}");
    assert!(verdict.reasons.is_empty(), "{:?}", verdict.reasons);
    assert!(verdict.classifiers.is_empty(), "{:?}", verdict.classifiers);
}

#[test]
fn classifier_hold_names_a_failing_lint_after_the_hold() {
    let model = FixedModel::answering("diff", "different", 0.9, "same_intent")
        .and_answering("comments", "clean", 0.3, "restates");

    let (published, verdict) = publish_linted("review-lint-and-classifier-hold", &model).expect("triage publishes");

    assert_eq!(
        published.status["description"],
        "Requires maintainer review: Classifier held diff; lint:comments failed (clean; passing choices 0.30, needs \
         0.80)"
    );
    assert_eq!(verdict.classifiers, ["diff"]);
}

#[test]
fn pull_request_without_lints_asks_the_model_once_and_shows_no_lints() {
    let model = FixedModel::answering("diff", "same_intent", 0.95, "different");

    let (published, _verdict) = publish_classified("review-no-lints", &model).expect("triage publishes");

    assert_eq!(model.requests_seen().len(), 1);
    let summary = &published.summary;
    assert!(!summary.contains("lint"), "{summary}");
}

/// Starts a pull request ready for the classifier whose checkout carries `COMMENTS_LINT` and `manifest`.
fn linted_pr(name: &str, manifest: &str) -> io::Result<(TempRepo, MockServer)> {
    let (repo, _head_sha, server) = pr_ready_for_classifier(name)?;
    repo.write(".agents/lints/comments.yml", COMMENTS_LINT)?;
    repo.write(".agents/egregore.toml", manifest)?;
    Ok((repo, server))
}

#[test]
fn dry_run_passes_a_pull_request_whose_lint_fails_without_publishing() {
    let (repo, server) = linted_pr("review-dry-run-lint", "default_branch = \"main\"\n").expect("fixture");
    let ledger = VerdictLedger::default();

    let verdict =
        dry_run(&repo, &server, Some(&classifier_passing_and_lint_clean_at(0.3)), &ledger).expect("dry run decides");

    assert_eq!(verdict.conclusion(), CheckConclusion::Success);
    assert_eq!(
        verdict.lines(),
        [
            "[PASS] fixed rules          none hold the change",
            "[PASS] diff                 same_intent; passing choices 0.95",
            "[FAIL] lint:comments        clean; passing choices 0.30, needs 0.80",
            "Verdict: May merge on its own",
        ]
    );
    assert_eq!(forge_writes(&server), Vec::<String>::new());
    assert!(ledger.verdicts.borrow().is_empty(), "a dry run records no verdict");
}

#[test]
fn lint_between_the_floors_fails_under_a_higher_lint_floor_without_holding() {
    let manifest = "default_branch = \"main\"\n[review]\nmin_probability = 0.5\n[lint]\nmin_probability = 0.9\n";
    let (repo, server) = linted_pr("review-lint-floor-high", manifest).expect("fixture");

    let verdict = dry_run(&repo, &server, Some(&classifier_passing_and_lint_clean_at(0.85)), &VerdictLedger::default())
        .expect("dry run decides");

    assert_eq!(verdict.conclusion(), CheckConclusion::Success);
    assert!(
        verdict.lines().contains(&"[FAIL] lint:comments        clean; passing choices 0.85, needs 0.90".to_owned()),
        "{:?}",
        verdict.lines()
    );
}

#[test]
fn lint_between_the_floors_passes_under_a_lower_lint_floor() {
    let manifest = "default_branch = \"main\"\n[review]\nmin_probability = 0.9\n[lint]\nmin_probability = 0.5\n";
    let (repo, server) = linted_pr("review-lint-floor-low", manifest).expect("fixture");

    let verdict = dry_run(&repo, &server, Some(&classifier_passing_and_lint_clean_at(0.6)), &VerdictLedger::default())
        .expect("dry run decides");

    assert_eq!(verdict.conclusion(), CheckConclusion::Success, "{:?}", verdict.lines());
    assert!(verdict.lines().contains(&"[PASS] lint:comments        clean; passing choices 0.60".to_owned()));
}

#[test]
fn fixed_rules_hold_before_any_lint_reaches_the_model() {
    let (repo, _head_sha, server) =
        auto_merging_pr("review-lint-held-first", ForgeAnswers::FAILING_CI).expect("fixture");
    repo.write(".agents/lints/comments.yml", COMMENTS_LINT).expect("lint");
    let model = classifier_passing_and_lint_clean_at(0.3);

    let verdict = dry_run(&repo, &server, Some(&model), &VerdictLedger::default()).expect("dry run decides");

    assert_eq!(
        verdict.lines(),
        ["[FAIL] fixed rules          CI has not passed", "Verdict: Requires maintainer review"]
    );
    assert!(model.requests_seen().is_empty());
}

/// Publishes review triage on a linted pull request with no decision model, returning what triage returned, the check,
/// and the ledger.
fn publish_without_a_model(
    repo: &TempRepo,
    server: &MockServer,
) -> egregore_factory_rules::error::Result<(
    egregore_factory_rules::error::Result<ReviewOutcome>,
    Option<serde_json::Value>,
    VerdictLedger,
)> {
    let github = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );
    let ledger = VerdictLedger::default();
    let git = LocalGit::default();
    let deps = ReviewDeps {
        forge: &github,
        tracker: &github,
        classifier: Ok(None),
        git: &git,
        rules: &LocalRuleRunner,
        ledger: Some(&ledger),
    };
    let outcome = run_review_triage(&deps, &dispatch_input(repo));
    Ok((outcome, published_check(server), ledger))
}

#[test]
fn lints_without_a_decision_model_publish_the_cannot_classify_hold_and_fail() {
    let (repo, server) = linted_pr("review-lint-no-model", "default_branch = \"main\"\n").expect("fixture");

    let (outcome, check, ledger) = publish_without_a_model(&repo, &server).expect("forge adapter");

    let Err(Error::Config(message)) = outcome else { panic!("expected a config error, got {outcome:?}") };
    assert!(message.contains("lints need a decision model"), "{message}");
    let check = check.expect("Review triage check published");
    assert_eq!(check["state"], "failure");
    assert_eq!(
        check["description"],
        "Review triage could not classify: Configuration error: lints need a decision model, but [classifier].backend \
         is `none`"
    );
    assert!(disabled_auto_merge(&server), "auto-merge from an earlier push must be turned off");
    assert_eq!(ledger.verdicts.borrow().len(), 1);
}

#[test]
fn project_without_lints_or_a_model_passes_on_fixed_rules_alone() {
    let (repo, _head_sha, server) = pr_ready_for_classifier("review-no-lints-no-model").expect("fixture");

    let (outcome, check, _ledger) = publish_without_a_model(&repo, &server).expect("forge adapter");

    assert_eq!(outcome.expect("triage concludes"), ReviewOutcome::Concluded(CheckConclusion::Success));
    assert_eq!(check.expect("check")["description"], "May merge on its own (fixed rules only)");
}

#[test]
fn invalid_lint_publishes_the_cannot_classify_hold_before_asking_the_model() {
    let (repo, server) = linted_pr("review-lint-invalid", "default_branch = \"main\"\n").expect("fixture");
    repo.write(".agents/lints/broken.yml", "instructions: Is it broken?\n").expect("broken lint");
    let model = classifier_passing_and_lint_clean_at(0.9);

    let outcome = publish_on(&repo, &server, &model);

    assert!(outcome.is_err(), "triage must fail so the workflow run shows red");
    let check = published_check(&server).expect("Review triage check published");
    assert_eq!(check["state"], "failure");
    let title = check["description"].as_str().unwrap_or_default();
    assert!(title.starts_with("Review triage could not classify: "), "{title}");
    assert!(title.contains("invalid lint `broken`"), "{title}");
    assert!(model.requests_seen().is_empty());
}
