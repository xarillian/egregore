use crate::support;
use crate::support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages,
    write_standard_classifiers,
};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::LinearStates;
use egregore_factory_rules::config::{CiConfig, ProjectConfig, SnagPriorities};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::fingerprint::{Fingerprint, with_marker};
use egregore_factory_rules::ports::{
    AgentObservation, AgentStage, IssueId, LedgerStore, OverrideRecord, RepoId, RunWork, SnagInput, SnagKind,
    StateStore, TriageVerdict, TriageVerdictRecord,
};
use egregore_factory_rules::templates::SNAG;
use egregore_factory_rules::triage::review_rules::CheckConclusion;
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, ProjectHandle, run_pass};
use egregore_factory_workflows::digest::send_digest;
use egregore_factory_workflows::snags::{SnagDestination, report_snag};
use egregore_swarm_runtime::email::ResendEmailAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

#[test]
fn closed_loop_ci_repair_ignores_review_triage_waits_grace_period_and_caps_attempts() {
    let origin_bare = TempRepo::new("ci-repair-origin").expect("bare");
    origin_bare.git(&["init", "--bare", "--quiet", "--initial-branch=main"]).expect("bare init");

    let work_repo = TempRepo::new("ci-repair-work").expect("work repo");
    write_standard_classifiers(&work_repo, ClassifierSet::IssuesOnly).expect("classifiers");
    work_repo.write("README.md", "ok\n").expect("readme");
    let _base_sha = work_repo.init_git_with_base("main").expect("init");
    work_repo.git(&["remote", "add", "origin", &origin_bare.path.display().to_string()]).expect("remote");
    work_repo.git(&["push", "--quiet", "-u", "origin", "main"]).expect("push main");

    // Push PR branch #22 and #23 to origin so worktree checkout on head_ref works.
    work_repo.write("README.md", "stale ci change\n").expect("write stale");
    work_repo.commit_branch("fix/stale-ci", "wip: failing test").expect("commit stale branch");
    work_repo.git(&["push", "--quiet", "-u", "origin", "fix/stale-ci"]).expect("push stale");
    work_repo.git(&["checkout", "--quiet", "main"]).expect("checkout main");
    work_repo.write("README.md", "recent ci change\n").expect("write recent");
    work_repo.commit_branch("fix/recent-ci", "wip: fresh failure").expect("commit recent branch");
    work_repo.git(&["push", "--quiet", "-u", "origin", "fix/recent-ci"]).expect("push recent");
    work_repo.git(&["checkout", "--quiet", "main"]).expect("checkout main");

    let hc_bin = work_repo.path.join("fake_hc.sh");
    create_executable_script(
        &work_repo.path,
        "fake_hc.sh",
        r#"#!/usr/bin/env sh
set -eu
case "$1" in
  ls) echo '{"terminals":[]}' ;;
  run) printf '%s\n' "$@" >> "$(dirname "$0")/hc_runs" ;;
  get) echo '{"address":"t7r","parent":null,"status":{"state":"working","msg":"repairing"},"labels":{}}' ;;
  kill|rm) exit 0 ;;
esac
"#,
    )
    .expect("fake hc");

    // Epoch helper baseline: now = 2026-12-04T12:00:00Z = 1796385600
    // Stale failure at 11:40:00Z (20 mins ago > 10m delay) -> eligible.
    // Recent failure at 11:55:00Z (5 mins ago < 10m delay) -> skipped.
    // Review triage failure at 11:30:00Z -> ignored.
    let now_epoch = 1_796_385_600_u64;
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let [body_21, body_22, body_23, body_24] =
        [21, 22, 23, 24].map(|number| factory_body(&ledger, number).expect("factory body"));
    let github_server = MockServer::github(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/xarillian/app/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://github.example/runs/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?head=") => (
            200,
            serde_json::json!([{ "state": "open", "merged_at": null }]).to_string(),
        ),
        ("GET", "/repos/xarillian/app/pulls/23") => {
            (200, serde_json::json!({ "created_at": "2026-12-04T11:50:00Z" }).to_string())
        }
        ("GET", p) if p.starts_with("/repos/xarillian/app/actions/runs?branch=fix%2Frecent-ci&") => {
            (200, serde_json::json!({ "workflow_runs": [] }).to_string())
        }
        ("GET", p) if p.contains("/issues/comments") || p.contains("/pulls/comments") || p.contains("/reviews?") => {
            (200, "[]".to_owned())
        }
        ("GET", p) if p.contains("/pulls?state=closed") => (200, "[]".to_owned()),
        ("GET", p) if p.contains("/issues?state=closed") => (200, "[]".to_owned()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            serde_json::json!({
                "data": {
                    "repository": {
                        "pullRequests": {
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [
                                {
                                    "number": 21,
                                    "title": "Hold for review",
                                    "body": body_21,
                                    "headRefOid": "sha-review",
                                    "isCrossRepository": false,
                                    "headRefName": "fix/review-only",
                                    "baseRefName": "main",
                                    "labels": { "nodes": [] },
                                    "commits": { "nodes": [{ "commit": {
                                        "status": null,
                                        "checkSuites": { "nodes": [
                                            { "status": "COMPLETED", "conclusion": "FAILURE", "createdAt": "2026-12-04T11:30:00Z", "updatedAt": "2026-12-04T11:30:00Z", "workflowRun": { "url": "https://github.example/runs/2", "workflow": { "name": "Review triage" } } },
                                            { "status": "COMPLETED", "conclusion": "SUCCESS", "createdAt": "2026-12-04T11:25:00Z", "updatedAt": "2026-12-04T11:25:00Z", "workflowRun": { "url": "https://github.example/runs/3", "workflow": { "name": "CI" } } }
                                        ] }
                                    } }] }
                                },
                                {
                                    "number": 22,
                                    "title": "Fix the stale suite",
                                    "body": body_22,
                                    "headRefOid": "sha-stale",
                                    "isCrossRepository": false,
                                    "headRefName": "fix/stale-ci",
                                    "baseRefName": "main",
                                    "labels": { "nodes": [] },
                                    "commits": { "nodes": [{ "commit": {
                                        "status": null,
                                        "checkSuites": { "nodes": [
                                            { "status": "COMPLETED", "conclusion": "ACTION_REQUIRED", "createdAt": "2026-12-04T11:41:00Z", "updatedAt": "2026-12-04T11:41:00Z", "workflowRun": { "url": "https://github.example/runs/4", "workflow": { "name": "Review triage" } } },
                                            { "status": "COMPLETED", "conclusion": "FAILURE", "createdAt": "2026-12-04T11:39:00Z", "updatedAt": "2026-12-04T11:40:00Z", "workflowRun": { "url": "https://github.com/xarillian/app/actions/runs/22", "workflow": { "name": "CI" } } }
                                        ] }
                                    } }] }
                                },
                                {
                                    "number": 23,
                                    "title": "Fix a fresh failure",
                                    "body": body_23,
                                    "headRefOid": "sha-recent",
                                    "isCrossRepository": false,
                                    "headRefName": "fix/recent-ci",
                                    "baseRefName": "main",
                                    "labels": { "nodes": [] },
                                    "commits": { "nodes": [{ "commit": {
                                        "status": null,
                                        "checkSuites": { "nodes": [
                                            { "status": "COMPLETED", "conclusion": "FAILURE", "createdAt": "2026-12-04T11:54:00Z", "updatedAt": "2026-12-04T11:55:00Z", "workflowRun": { "url": "https://github.example/runs/6", "workflow": { "name": "CI" } } }
                                        ] }
                                    } }] }
                                },
                                {
                                    "number": 24,
                                    "title": "Rerun the suite",
                                    "body": body_24,
                                    "headRefOid": "sha-rerunning",
                                    "isCrossRepository": false,
                                    "headRefName": "fix/rerunning",
                                    "baseRefName": "main",
                                    "labels": { "nodes": [] },
                                    "commits": { "nodes": [{ "commit": {
                                        "status": null,
                                        "checkSuites": { "nodes": [
                                            { "status": "IN_PROGRESS", "conclusion": null, "createdAt": "2026-12-04T11:59:00Z", "updatedAt": "2026-12-04T11:59:00Z", "workflowRun": { "url": "https://github.example/runs/7", "workflow": { "name": "CI" } } },
                                            { "status": "COMPLETED", "conclusion": "FAILURE", "createdAt": "2026-12-04T11:30:00Z", "updatedAt": "2026-12-04T11:30:00Z", "workflowRun": { "url": "https://github.example/runs/8", "workflow": { "name": "CI" } } }
                                        ] }
                                    } }] }
                                }
                            ]
                        }
                    }
                }
            })
            .to_string(),
        ),
        ("POST", "/graphql") => (
            200,
            serde_json::json!({ "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } }).to_string(),
        ),
        ("GET", p) if p.contains("/commits/") && p.contains("/statuses") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let daemon_cfg = DaemonConfig::parse(&format!(
        r#"
[projects."xarillian/app"]
path = "{}"

[harnesses.claude]
daytime_slots = 2
nighttime_slots = 2
default_model = "claude-sonnet"
default_effort = "high"
"#,
        work_repo.path.display(),
    ))
    .expect("daemon cfg");

    let repo_id = RepoId::parse("xarillian/app").expect("repo");
    let adapter = GitHubAdapter::with_urls(
        repo_id.clone(),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let manifest = ProjectConfig::load_from_repo(&work_repo.path).expect("cfg");
    let projects = [ProjectHandle {
        repo: repo_id,
        path: work_repo.path.clone(),
        config: ProjectConfig { ci: CiConfig { max_repair_attempts: 1, ..CiConfig::default() }, ..manifest },
        tracker: &adapter,
        forge: &adapter,
    }];

    let wt_mgr = LocalWorktreeManager;
    let launcher = support::fake_hc_launcher(&hc_bin);
    let log = daemon_log_in(&work_repo.path).expect("daemon log");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };

    // Pass 1 repairs PR #22 and leaves PR #21/#23/#24 alone.
    let first = run_pass(&daemon_cfg, &projects, &deps, 14, now_epoch, &PassContext::default()).expect("pass 1");
    assert_eq!(first.repaired_prs, vec![22]);
    assert_eq!(first.active_runs, 1);
    assert_eq!(
        ledger.ci_repair_attempts(&RepoId::parse("xarillian/app").expect("repo"), 22, "sha-stale").expect("attempts"),
        1
    );
    let messages = logged_messages(&work_repo.path).expect("daemon log");
    assert!(
        messages.iter().any(|m| m == "PR 22/fxthsl repair: working (claude claude-sonnet high) [app]"),
        "{messages:?}"
    );

    let runs = std::fs::read_to_string(work_repo.path.join("hc_runs")).expect("hc runs");
    assert!(runs.contains("--name\nfxthsl\n"), "{runs}");
    assert!(runs.contains("--label\negregore.title=PR #22: Fix the stale suite\n"), "{runs}");

    // Pass 2 (+60s): PR #22 is capped by the manifest's [ci] max_repair_attempts = 1, and PR #23 is still inside the
    // 10m grace window.
    let second = run_pass(&daemon_cfg, &projects, &deps, 14, now_epoch + 60, &PassContext::default()).expect("pass 2");
    assert!(second.repaired_prs.is_empty());

    // Pass 3 (+10m): PR #23 has stayed failed past the delay and is now repaired; PR #22 remains capped.
    let third = run_pass(&daemon_cfg, &projects, &deps, 14, now_epoch + 600, &PassContext::default()).expect("pass 3");
    assert_eq!(third.repaired_prs, vec![23]);
}

/// Records the fingerprint egregore minted for issue `number` of xarillian/app and returns a pull request body
/// carrying its marker, which makes the pull request factory work.
fn factory_body(ledger: &SqliteLedger, number: u64) -> egregore_factory_rules::error::Result<String> {
    let repo = RepoId::parse("xarillian/app")?;
    let issue = IssueId::GitHub(number);
    let fingerprint = Fingerprint::mint(&repo, &issue, &format!("Issue #{number}"));
    ledger.record_fingerprint(&repo, &issue, &fingerprint)?;
    Ok(with_marker(&format!("Closes #{number}"), &fingerprint))
}

#[test]
fn repeated_snag_reports_file_one_issue_and_leave_it_in_backlog() {
    // Setup
    let gh_server = MockServer::github(|req| {
        support::github_status_reply(req).unwrap_or_else(|| match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/repos/xarillian/egregore/issues") => {
                (201, serde_json::json!({ "number": 77, "node_id": "I_77" }).to_string())
            }
            _ => (404, "{}".to_owned()),
        })
    })
    .expect("gh mock");
    let tracker = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &gh_server.base_url,
        format!("{}/graphql", gh_server.base_url),
        "tok",
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let snag = SnagInput {
        kind: SnagKind::Repair,
        repo: "xarillian/chorus-rust".into(),
        model: "claude-sonnet".into(),
        summary: "hook fails when target directory symlink points outside repo".into(),
        hypothesis: Some("Canonicalize symlink parent before prefix stripping.".into()),
        reporter: None,
    };

    // Execute
    let first = report_snag(
        &ledger,
        Some(SnagDestination {
            tracker: &tracker,
            priorities: SnagPriorities::default(),
            template: &SNAG.as_shipped(),
        }),
        &snag,
    )
    .expect("first snag");
    let second = report_snag(
        &ledger,
        Some(SnagDestination {
            tracker: &tracker,
            priorities: SnagPriorities::default(),
            template: &SNAG.as_shipped(),
        }),
        &snag,
    )
    .expect("repeat snag");

    // Assert
    assert_eq!(first.created_issue, Some(IssueId::GitHub(77)));
    assert_eq!(first.record.occurrences, 1);
    assert_eq!(second.created_issue, None);
    assert_eq!(second.record.occurrences, 2);
    assert_eq!(second.record.github_issue_number, Some(77));
    let requests = gh_server.requests();
    let created =
        requests.iter().filter(|r| r.method == "POST" && r.path == "/repos/xarillian/egregore/issues").count();
    assert_eq!(created, 1, "the repeat files nothing");
    // GitHub starts an issue in Backlog when nothing sets its status.
    assert!(support::github_status_moves(&requests).is_empty(), "{requests:?}");
}

/// Answers Linear's project lookup with `project_ids`, its team lookup with one team, and creates `OPS-12`.
fn linear_snag_server(project_ids: &'static [&'static str]) -> std::io::Result<MockServer> {
    MockServer::start(move |req| {
        let data = if req.body.contains("projects(filter") {
            let nodes: Vec<_> = project_ids.iter().map(|id| serde_json::json!({ "id": id })).collect();
            serde_json::json!({ "projects": { "nodes": nodes } })
        } else if req.body.contains("teams(filter") {
            serde_json::json!({ "teams": { "nodes": [{ "id": "team-ops", "key": "OPS", "states": { "nodes": [
                { "id": "st-todo", "name": "Todo", "type": "unstarted" }
            ] } }] } })
        } else if req.body.contains("issueCreate") {
            serde_json::json!({ "issueCreate": { "success": true, "issue": { "identifier": "OPS-12" } } })
        } else {
            return (404, "{}".to_owned());
        };
        (200, serde_json::json!({ "data": data }).to_string())
    })
}

fn linear_project_tracker(server: &MockServer) -> LinearAdapter {
    LinearAdapter::with_graphql_url(LinearAuth::ApiKey("lin_key".to_owned()), &server.base_url, LinearStates::default())
        .with_team_key(Some("OPS".to_owned()))
        .with_project(Some("Tech Debt".to_owned()))
}

#[test]
fn snag_filed_on_a_linear_project_joins_that_project() {
    // Setup
    let linear = linear_snag_server(&["proj-debt"]).expect("linear mock");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");

    // Execute
    let outcome = report_snag(
        &ledger,
        Some(SnagDestination {
            tracker: &linear_project_tracker(&linear),
            priorities: SnagPriorities::default(),
            template: &SNAG.as_shipped(),
        }),
        &support::path_snag(),
    )
    .expect("snag");

    // Assert
    assert_eq!(outcome.created_issue, Some(IssueId::Linear("OPS-12".to_owned())));
    let create = linear.requests().into_iter().find(|r| r.body.contains("issueCreate")).expect("issueCreate call");
    let variables = serde_json::from_str::<serde_json::Value>(&create.body).expect("json body")["variables"].clone();
    assert_eq!(variables["projectId"], "proj-debt");
    assert_eq!(variables["teamId"], "team-ops");
}

#[test]
fn snag_filed_on_a_missing_linear_project_creates_no_issue() {
    // Setup
    let linear = linear_snag_server(&[]).expect("linear mock");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");

    // Execute
    let err = report_snag(
        &ledger,
        Some(SnagDestination {
            tracker: &linear_project_tracker(&linear),
            priorities: SnagPriorities::default(),
            template: &SNAG.as_shipped(),
        }),
        &support::path_snag(),
    )
    .expect_err("unknown project");

    // Assert
    assert!(err.to_string().contains("Linear project `Tech Debt` was not found"), "{err}");
    assert!(!linear.requests().iter().any(|r| r.body.contains("issueCreate")));
}

#[test]
fn digest_renders_tuning_and_snag_sections_sends_via_resend_and_advances_cursor() {
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger
        .record_run_start(
            &AgentObservation {
                repo: RepoId::parse("xarillian/egregore").expect("repo"),
                work: RunWork::Issue("#5".into()),
                stage: AgentStage::Implement,
                agent: "ldthmrgp".into(),
                terminal: "t1".into(),
                harness: "claude".into(),
                model: Some("claude-sonnet".into()),
                effort: Some("high".into()),
                worktree: "/tmp/wt".into(),
                branch: Some("egregore/issue-5".into()),
                state: "working".into(),
                status_message: None,
            },
            // 2026-12-04T09:00:00Z
            1_796_374_800,
        )
        .expect("run");
    ledger
        .record_triage_verdict(&TriageVerdictRecord {
            repo: RepoId::parse("xarillian/chorus-rust").expect("repo"),
            verdict: TriageVerdict::Review {
                number: 290,
                head_sha: "abc".into(),
                conclusion: CheckConclusion::ActionRequired,
                description: "held diff".into(),
            },
            reasons: vec!["held diff".into()],
            classifiers: vec!["diff".into()],
        })
        .expect("verdict");
    ledger
        .record_override(&OverrideRecord {
            repo: RepoId::parse("xarillian/chorus-rust").expect("repo"),
            pr_number: 290,
            head_sha: "abc".into(),
            method: "approval".into(),
            classifiers: vec!["diff".into()],
        })
        .expect("override");
    let _snag = report_snag(
        &ledger,
        None,
        &SnagInput {
            kind: SnagKind::Improvement,
            repo: "xarillian/egregore".into(),
            model: "gemini-4-neon".into(),
            summary: "Cache xtask build between review runs".into(),
            hypothesis: None,
            reporter: None,
        },
    )
    .expect("snag");

    let resend = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/emails") => (200, r#"{"id":"email_123"}"#.to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("resend mock");
    let sender = ResendEmailAdapter::with_endpoint(format!("{}/emails", resend.base_url), "re_test_key");

    let delivered =
        send_digest(&ledger, &sender, "xarillian@example.com", "egregore@resend.dev", "2026-12-05T13:00:00Z")
            .expect("send digest");

    assert!(delivered.text_body.contains("Runs started: 1"));
    assert!(delivered.text_body.contains("xarillian/chorus-rust / diff: 1 overrides / 1 holds (100.0%)"));
    assert!(delivered.text_body.contains("Cache xtask build between review runs"));
    assert!(delivered.html_body.contains("Factory Tuning (Classifier Overrides)"));
    assert_eq!(ledger.last_digest_cursor().expect("cursor").as_deref(), Some("2026-12-05T13:00:00Z"));
    assert_eq!(resend.requests().len(), 1);
}
