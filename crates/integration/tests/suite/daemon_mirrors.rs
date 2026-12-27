use crate::support;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages,
    write_standard_classifiers,
};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::effect::Intent;
use egregore_factory_rules::daemon::issue_triage::IssueTriage;
use egregore_factory_rules::daemon::reconciler::{CiRepair, ClaimRelease, Dispatch, Reconciler, WorktreeCleanup};
use egregore_factory_rules::daemon::world::{WorldDiff, WorldView};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{CodeForge, HeadCi, IssueId, IssueTracker, RepoId, Stage, WorktreeManager};
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, ProjectHandle, ReadPolicy, run_pass};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

/// Answers the issue reads of issue triage and of a launch's kickoff prompt.
fn issue_read_response() -> String {
    serde_json::json!({ "data": { "repository": { "issue": {
        "number": 1,
        "title": "Work",
        "body": "Do the work.",
        "status": { "name": "Todo" },
        "labels": { "nodes": [] },
        "blockedBy": { "nodes": [] },
        "comments": { "nodes": [] }
    } } } })
    .to_string()
}

fn github_adapter(slug: &str, server: &MockServer) -> Result<GitHubAdapter> {
    Ok(GitHubAdapter::with_urls(RepoId::parse(slug)?, &server.base_url, format!("{}/graphql", server.base_url), "tok"))
}

fn setup_repo(prefix: &str) -> Result<(TempRepo, TempRepo)> {
    let bare = TempRepo::new(&format!("{prefix}-origin"))?;
    bare.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new(prefix)?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.write("README.md", "ok\n")?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &bare.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    Ok((bare, work))
}

fn fake_hc(dir: &TempRepo) -> Result<PathBuf> {
    let path = dir.path.join("fake_hc.sh");
    create_executable_script(
        &dir.path,
        "fake_hc.sh",
        r#"#!/usr/bin/env sh
set -eu
case "$1" in
  ls) echo '{"terminals":[]}' ;;
  run) printf '%s\n' "$@" >> "$(dirname "$0")/hc_runs" ;;
  get) echo '{"address":"t10","parent":null,"status":{"state":"working","msg":"active"},"labels":{}}' ;;
  kill|rm) exit 0 ;;
esac
"#,
    )?;
    Ok(path)
}

/// A fake `hc` that lists each agent it ran as a working terminal, with the labels it ran with.
fn fake_hc_listing_its_agents(dir: &TempRepo) -> Result<PathBuf> {
    create_executable_script(
        &dir.path,
        "fake_hc.sh",
        r#"#!/usr/bin/env sh
set -eu
runs="$(dirname "$0")/hc_runs"
agent() {
  labels=$(sed -n 's/^\(egregore\.[a-z_]*\)=\(.*\)$/"\1":"\2"/p' "$runs" 2>/dev/null | paste -sd, -)
  printf '{"address":"t10","name":"agent","cwd":"/wt","state":"live","status":{"state":"working"},"labels":{%s}}' "$labels"
}
case "$1" in
  ls) if [ -e "$runs" ]; then echo "{\"terminals\":[$(agent)]}"; else echo '{"terminals":[]}'; fi ;;
  run) printf '%s\n' "$@" >> "$runs" ;;
  get) agent ;;
  kill|rm) exit 0 ;;
esac
"#,
    )?;
    Ok(dir.path.join("fake_hc.sh"))
}

fn daemon_config_for(repos: &[(&str, &TempRepo)]) -> Result<DaemonConfig> {
    let mut raw = String::from(
        "[harnesses.claude]\ndaytime_slots = 4\nnighttime_slots = 4\ndefault_model = \"sonnet\"\ndefault_effort = \"high\"\n",
    );
    for (slug, dir) in repos {
        raw.push_str(&format!("\n[projects.\"{slug}\"]\npath = \"{}\"\n", dir.path.display()));
    }
    DaemonConfig::parse(&raw)
}

fn todo_issue_node(number: u64, title: &str) -> serde_json::Value {
    serde_json::json!({
        "number": number,
        "title": title,
        "createdAt": "2026-12-02T00:00:00Z",
        "issueType": { "name": "Feature" },
        "status": { "name": "Todo" },
        "labels": { "nodes": [{ "name": "p1" }] },
        "blockedBy": { "nodes": [] }
    })
}

fn green_ci() -> (u16, String) {
    (
        200,
        serde_json::json!({
            "workflow_runs": [{
                "name": "CI",
                "html_url": "https://github.example/runs/1",
                "conclusion": "success",
                "created_at": "2026-12-04T00:00:00Z"
            }]
        })
        .to_string(),
    )
}

#[test]
fn restart_after_failed_claim_retries_claim_without_relaunching() {
    let (_bare, work) = setup_repo("restart-idempotency").expect("setup");
    let hc_bin = fake_hc_listing_its_agents(&work).expect("fake hc");
    let fail_claim = Arc::new(AtomicBool::new(true));
    let fail_claim_srv = Arc::clone(&fail_claim);

    let server = MockServer::github(move |req| {
        if req.body.contains("setIssueStatus") && fail_claim_srv.load(Ordering::Relaxed) {
            return (500, r#"{"message":"claim outage"}"#.to_owned());
        }
        if let Some(reply) = support::github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => green_ci(),
            ("GET", p) if p.contains("/pulls?head=") => (200, "[]".to_owned()),
            ("POST", "/graphql") if req.body.contains("issue(number:") => (200, issue_read_response()),
            ("POST", "/graphql") if req.body.contains("pullRequests(") => {
                (200, r#"{"data":{"repository":{"pullRequests":{"nodes":[]}}}}"#.to_owned())
            }
            ("POST", "/graphql") => (
                200,
                serde_json::json!({ "data": { "search": { "nodes": [todo_issue_node(11, "Fix bug")] } } }).to_string(),
            ),
            ("GET", p) if p.contains("/issues?state=closed") => (200, "[]".to_owned()),
            _ => (404, "{}".to_owned()),
        }
    })
    .expect("mock");

    let repo = RepoId::parse("acme/app").expect("repo");
    let cfg = daemon_config_for(&[("acme/app", &work)]).expect("cfg");
    let adapter = github_adapter("acme/app", &server).expect("adapter");
    let projects = [ProjectHandle {
        repo: repo.clone(),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("cfg"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let wt_mgr = LocalWorktreeManager;
    let launcher = support::fake_hc_launcher(&hc_bin);
    let ledger_path = work.path.join("ledger.db");
    let log = daemon_log_in(&work.path).expect("log");
    let swarm_state = egregore_swarm_core::InMemorySwarmState::new();
    let mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();

    {
        let ledger = SqliteLedger::open(&ledger_path).expect("open ledger");
        let deps = DaemonDeps {
            worktrees: &wt_mgr,
            launcher: &launcher,
            ledger: &ledger,
            runtime_state: &swarm_state,
            mirrors: &mirrors,
            specs: support::spec_store::empty_specs(),
            board: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
        };
        let summary =
            run_pass(&cfg, &projects, &deps, 14, 1_700_000_000, &PassContext::default()).expect("pass 1 finishes");
        assert_eq!(summary.launched.len(), 1);
        // Mirror cursors do not advance for a project whose reconciler hit a failure.
        assert_eq!(
            egregore_factory_rules::ports::MirrorStore::load_project_mirror(&mirrors, &repo)
                .expect("mirror")
                .comments_cursor,
            None
        );
    }

    fail_claim.store(false, Ordering::Relaxed);

    {
        let reopened = SqliteLedger::open(&ledger_path).expect("reopen ledger");
        let deps = DaemonDeps {
            worktrees: &wt_mgr,
            launcher: &launcher,
            ledger: &reopened,
            runtime_state: &swarm_state,
            mirrors: &mirrors,
            specs: support::spec_store::empty_specs(),
            board: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
        };
        let summary =
            run_pass(&cfg, &projects, &deps, 14, 1_700_000_060, &PassContext::default()).expect("pass 2 recovers");
        assert!(summary.launched.is_empty(), "must not relaunch an already launched episode");
        assert!(
            egregore_factory_rules::ports::MirrorStore::load_project_mirror(&mirrors, &repo)
                .expect("mirror")
                .comments_cursor
                .is_some()
        );
    }

    let launches = std::fs::read_to_string(work.path.join("hc_runs")).expect("hc runs");
    assert_eq!(launches.matches("--no-parent\n").count(), 1, "agent launched only once across restart: {launches}");
    assert_eq!(
        support::github_status_moves(&server.requests()),
        [(11, "In progress".to_owned()), (11, "In progress".to_owned())],
        "claim retried on pass 2"
    );
}

#[test]
fn failed_reconciler_skips_remaining_project_intents_while_other_project_proceeds() {
    let (_bare_bad, work_bad) = setup_repo("fault-bad").expect("setup");
    let (_bare_good, work_good) = setup_repo("fault-good").expect("setup");
    let hc_bin = fake_hc(&work_good).expect("fake hc");

    let server = MockServer::github(|req| {
        let claims_first_bad_issue = req.body.contains("setIssueStatus") && req.body.contains("\"I_1\"");
        if claims_first_bad_issue {
            return (500, "{}".to_owned());
        }
        if let Some(reply) = support::github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/bad/actions/runs?branch=main&per_page=20") => green_ci(),
            ("GET", "/repos/acme/good/actions/runs?branch=main&per_page=20") => green_ci(),
            ("POST", "/graphql") if req.body.contains("issue(number:") => (200, issue_read_response()),
            ("POST", "/graphql") if req.body.contains("pullRequests(") => {
                (200, r#"{"data":{"repository":{"pullRequests":{"nodes":[]}}}}"#.to_owned())
            }
            ("POST", "/graphql") if req.body.contains("repo:acme/bad ") => (
                200,
                serde_json::json!({
                    "data": { "search": { "nodes": [todo_issue_node(1, "First"), todo_issue_node(2, "Second")] } }
                })
                .to_string(),
            ),
            ("POST", "/graphql") if req.body.contains("repo:acme/good ") => (
                200,
                serde_json::json!({ "data": { "search": { "nodes": [todo_issue_node(3, "Healthy")] } } }).to_string(),
            ),
            ("GET", p) if p.contains("/issues?state=closed") => (200, "[]".to_owned()),
            _ => (404, "{}".to_owned()),
        }
    })
    .expect("mock");

    let cfg = daemon_config_for(&[("acme/bad", &work_bad), ("acme/good", &work_good)]).expect("cfg");
    let bad_repo = RepoId::parse("acme/bad").expect("repo");
    let good_repo = RepoId::parse("acme/good").expect("repo");
    let bad_adapter = github_adapter("acme/bad", &server).expect("adapter");
    let good_adapter = github_adapter("acme/good", &server).expect("adapter");
    let projects = [
        ProjectHandle {
            repo: bad_repo.clone(),
            path: work_bad.path.clone(),
            config: ProjectConfig::load_from_repo(&work_bad.path).expect("cfg"),
            tracker: &bad_adapter,
            forge: &bad_adapter,
        },
        ProjectHandle {
            repo: good_repo.clone(),
            path: work_good.path.clone(),
            config: ProjectConfig::load_from_repo(&work_good.path).expect("cfg"),
            tracker: &good_adapter,
            forge: &good_adapter,
        },
    ];

    let wt_mgr = LocalWorktreeManager;
    let launcher = support::fake_hc_launcher(&hc_bin);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let swarm_state = egregore_swarm_core::InMemorySwarmState::new();
    let mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let log = daemon_log_in(&work_good.path).expect("log");
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &swarm_state,
        mirrors: &mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
    };

    let summary = run_pass(&cfg, &projects, &deps, 14, 1_700_000_000, &PassContext::default())
        .expect("pass survives project failure");
    let launched_ids: Vec<_> =
        summary.launched.iter().map(|p| (p.issue.repo.clone(), p.issue.issue_id.clone())).collect();
    assert!(launched_ids.contains(&(good_repo.clone(), IssueId::GitHub(3))));
    assert!(!launched_ids.contains(&(bad_repo.clone(), IssueId::GitHub(2))), "must skip second launch on acme/bad");
    assert_eq!(
        egregore_factory_rules::ports::MirrorStore::load_project_mirror(&mirrors, &bad_repo)
            .expect("bad mirror")
            .comments_cursor,
        None
    );
    let good_mirror =
        egregore_factory_rules::ports::MirrorStore::load_project_mirror(&mirrors, &good_repo).expect("good mirror");
    assert!(good_mirror.comments_cursor.is_some());

    let messages = logged_messages(&work_good.path).expect("daemon log");
    assert!(
        messages.iter().any(|m| m.starts_with("dispatch: claim issue fault:") && m.ends_with("[bad]")),
        "{messages:?}"
    );
}

struct ReadOnlyObserver;

impl Reconciler for ReadOnlyObserver {
    fn name(&self) -> &'static str {
        "observer"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let _total_projects = world.snapshot.projects.len();
        Vec::new()
    }
}

#[test]
fn extra_reconciler_adds_zero_forge_calls_and_worktrees_reuse_open_prs() {
    let (_bare, work) = setup_repo("zero-extra-calls").expect("setup");
    let wt_mgr = LocalWorktreeManager;
    let _wt = wt_mgr.open_or_reuse(&work.path, "main", "open-pr", "feat/open-pr").expect("open wt");
    let hc_bin = fake_hc(&work).expect("fake hc");

    let server = MockServer::github(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => green_ci(),
        ("POST", "/graphql") if req.body.contains("issue(number:") => (200, issue_read_response()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            serde_json::json!({
                "data": {
                    "repository": {
                        "pullRequests": {
                            "nodes": [{
                                "number": 9,
                                "title": "Open PR",
                                "headRefOid": "sha-9",
                                "headRefName": "feat/open-pr",
                                "baseRefName": "main",
                                "labels": { "nodes": [] },
                                "commits": { "nodes": [{ "commit": { "status": null, "checkSuites": { "nodes": [] } } }] }
                            }]
                        }
                    }
                }
            })
            .to_string(),
        ),
        ("POST", "/graphql") => (
            200,
            serde_json::json!({ "data": { "search": { "nodes": [] } } }).to_string(),
        ),
        ("GET", p) if p.contains("/issues/comments") => (200, "[]".to_owned()),
        ("GET", p) if p.contains("/pulls?state=closed") => (200, "[]".to_owned()),
        ("GET", p) if p.contains("/issues?state=closed") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock");

    let cfg = daemon_config_for(&[("acme/app", &work)]).expect("cfg");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter = github_adapter("acme/app", &server).expect("adapter");
    let projects = [ProjectHandle {
        repo,
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("cfg"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = support::fake_hc_launcher(&hc_bin);
    let log = daemon_log_in(&work.path).expect("log");

    let ledger1 = SqliteLedger::open_in_memory().expect("ledger1");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps1 = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger1,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
    };
    run_pass(&cfg, &projects, &deps1, 14, 1_700_000_000, &PassContext::default()).expect("baseline pass");
    let baseline_requests: Vec<_> = server.requests().into_iter().map(|r| (r.method, r.path)).collect();
    assert!(
        !baseline_requests.iter().any(|(_, p)| p.contains("/pulls?head=")),
        "worktree matched open PR without extra lookup"
    );

    let ledger2 = SqliteLedger::open_in_memory().expect("ledger2");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps2 = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger2,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
    };
    run_pass(
        &cfg,
        &projects,
        &deps2,
        14,
        1_700_000_000,
        &PassContext {
            reconcilers: &[&WorktreeCleanup, &CiRepair, &Dispatch, &ReadOnlyObserver],
            ..PassContext::default()
        },
    )
    .expect("pass with extra reconciler");
    let after_requests: Vec<_> =
        server.requests().into_iter().skip(baseline_requests.len()).map(|r| (r.method, r.path)).collect();
    // The adapter asks who its credentials belong to once, in the first pass.
    let repeated: Vec<_> = baseline_requests.iter().filter(|(_, path)| path != "/user").cloned().collect();
    assert_eq!(after_requests, repeated);
}

#[test]
fn best_effort_read_policy_isolates_failing_project_and_logs_source_failure() {
    let (_bare_bad, work_bad) = setup_repo("best-effort-bad").expect("setup");
    let (_bare_good, work_good) = setup_repo("best-effort-good").expect("setup");
    let hc_bin = fake_hc(&work_good).expect("fake hc");

    let server = MockServer::github(|req| {
        if let Some(reply) = support::github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/bad/actions/runs?branch=main&per_page=20") => (500, "{}".to_owned()),
            ("GET", "/repos/acme/good/actions/runs?branch=main&per_page=20") => green_ci(),
            ("POST", "/graphql") if req.body.contains("issue(number:") => (200, issue_read_response()),
            ("POST", "/graphql") if req.body.contains("pullRequests(") => {
                (200, r#"{"data":{"repository":{"pullRequests":{"nodes":[]}}}}"#.to_owned())
            }
            ("POST", "/graphql") if req.body.contains("repo:acme/good ") => (
                200,
                serde_json::json!({ "data": { "search": { "nodes": [todo_issue_node(5, "Survive")] } } }).to_string(),
            ),
            ("POST", "/graphql") => (200, serde_json::json!({ "data": { "search": { "nodes": [] } } }).to_string()),
            ("GET", p) if p.contains("/issues?state=closed") => (200, "[]".to_owned()),
            _ => (404, "{}".to_owned()),
        }
    })
    .expect("mock");

    let cfg = daemon_config_for(&[("acme/bad", &work_bad), ("acme/good", &work_good)]).expect("cfg");
    let bad_adapter = github_adapter("acme/bad", &server).expect("adapter");
    let good_adapter = github_adapter("acme/good", &server).expect("adapter");
    let projects = [
        ProjectHandle {
            repo: RepoId::parse("acme/bad").expect("repo"),
            path: work_bad.path.clone(),
            config: ProjectConfig::load_from_repo(&work_bad.path).expect("cfg"),
            tracker: &bad_adapter,
            forge: &bad_adapter,
        },
        ProjectHandle {
            repo: RepoId::parse("acme/good").expect("repo"),
            path: work_good.path.clone(),
            config: ProjectConfig::load_from_repo(&work_good.path).expect("cfg"),
            tracker: &good_adapter,
            forge: &good_adapter,
        },
    ];
    let wt_mgr = LocalWorktreeManager;
    let launcher = support::fake_hc_launcher(&hc_bin);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&work_good.path).expect("log");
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
    };

    let summary = run_pass(
        &cfg,
        &projects,
        &deps,
        14,
        1_700_000_000,
        &PassContext {
            reconcilers: &[&IssueTriage, &Dispatch],
            policy: ReadPolicy::BestEffort,
            ..PassContext::default()
        },
    )
    .expect("best-effort pass completes");
    assert_eq!(summary.launched.len(), 1);
    assert_eq!(summary.launched[0].issue.issue_id, IssueId::GitHub(5));

    let messages = logged_messages(&work_good.path).expect("daemon log");
    assert!(
        messages.iter().any(|m| m.starts_with("read default branch CI fault:") && m.ends_with("[bad]")),
        "{messages:?}"
    );
}

struct DiffRecorder<'a>(&'a Mutex<Vec<WorldDiff>>);

impl Reconciler for DiffRecorder<'_> {
    fn name(&self) -> &'static str {
        "diff recorder"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        if let Ok(mut guard) = self.0.lock() {
            guard.push(world.diff.clone());
        }
        Vec::new()
    }
}

/// Serves pull request #7, whose CI passes and whose review triage is pending until `pass_two_srv` turns true.
fn tracked_pull_request(pass_two_srv: Arc<AtomicBool>) -> std::io::Result<MockServer> {
    MockServer::github(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => green_ci(),
        ("GET", p) if p.contains("/pulls?head=") => (200, "[]".to_owned()),
        ("POST", "/graphql") if req.body.contains("issue(number:") => (200, issue_read_response()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            let is_two = pass_two_srv.load(Ordering::Relaxed);
            let conclusion = if is_two { "FAILURE" } else { "SUCCESS" };
            let triage_state = if is_two { "SUCCESS" } else { "PENDING" };
            let triage_desc = if is_two { "Pass" } else { "Wait" };
            (
                200,
                serde_json::json!({
                    "data": {
                        "repository": {
                            "pullRequests": {
                                "nodes": [{
                                    "number": 7,
                                    "title": "Tracked PR",
                                    "headRefOid": "sha-7",
                                    "headRefName": "feat/7",
                                    "baseRefName": "main",
                                    "labels": { "nodes": [] },
                                    "commits": {
                                        "nodes": [{
                                            "commit": {
                                                "status": {
                                                    "contexts": [{
                                                        "context": "Review triage",
                                                        "state": triage_state,
                                                        "description": triage_desc,
                                                        "creator": { "__typename": "Bot", "login": "github-actions" }
                                                    }]
                                                },
                                                "checkSuites": {
                                                    "nodes": [{
                                                        "status": "COMPLETED",
                                                        "conclusion": conclusion,
                                                        "createdAt": "2026-12-07T00:00:00Z",
                                                        "updatedAt": "2026-12-07T00:01:00Z",
                                                        "workflowRun": { "url": "https://ci.example/7", "workflow": { "name": "CI" } }
                                                    }]
                                                }
                                            }
                                        }]
                                    }
                                }]
                            }
                        }
                    }
                })
                .to_string(),
            )
        }
        ("POST", "/graphql") => (200, r#"{"data":{"search":{"nodes":[]}}}"#.to_owned()),
        ("GET", p) if p.starts_with("/repos/acme/app/pulls?state=closed") => (
            200,
            serde_json::json!([{
                "number": 4,
                "head": { "ref": "feat/4" },
                "base": { "ref": "main" },
                "labels": [],
                "merged_at": "2026-12-07T00:02:00Z",
                "closed_at": "2026-12-07T00:02:00Z"
            }])
            .to_string(),
        ),
        ("GET", p) if p.contains("/issues?state=closed") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
}

#[test]
fn ci_triage_and_close_transitions_are_logged_across_passes() {
    let (_bare, work) = setup_repo("multi-pass-diff").expect("setup");
    let hc_bin = fake_hc(&work).expect("fake hc");
    let pass_two = Arc::new(AtomicBool::new(false));
    let pass_two_srv = Arc::clone(&pass_two);

    let server = tracked_pull_request(pass_two_srv).expect("mock");

    let cfg = daemon_config_for(&[("acme/app", &work)]).expect("cfg");
    let adapter = github_adapter("acme/app", &server).expect("adapter");
    let projects = [ProjectHandle {
        repo: RepoId::parse("acme/app").expect("repo"),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("cfg"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let wt_mgr = LocalWorktreeManager;
    let launcher = support::fake_hc_launcher(&hc_bin);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&work.path).expect("log");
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
    };

    let diffs = Mutex::new(Vec::new());
    let recorder = DiffRecorder(&diffs);

    // t = 1796601600 is 2026-12-07T00:00:00Z
    run_pass(
        &cfg,
        &projects,
        &deps,
        14,
        1_796_601_600,
        &PassContext { reconcilers: &[&recorder], ..PassContext::default() },
    )
    .expect("pass 1");
    pass_two.store(true, Ordering::Relaxed);
    run_pass(
        &cfg,
        &projects,
        &deps,
        14,
        1_796_601_720,
        &PassContext { reconcilers: &[&recorder], ..PassContext::default() },
    )
    .expect("pass 2");

    let recorded = diffs.lock().expect("lock").clone();
    assert_eq!(recorded.len(), 2);
    let p2 = &recorded[1].projects[0];
    assert_eq!(
        logged_messages(&work.path).expect("daemon log"),
        [
            "PR 7 state: open (for #7) [app]",
            "PR 7 CI passed → failed (CI in https://ci.example/7) [app]",
            "PR 7 review pending: Wait → success: Pass [app]",
        ]
    );
    assert_eq!(p2.closed_prs.len(), 1);
    assert_eq!(p2.closed_prs[0].number, 4);
    assert!(p2.closed_prs[0].merged);
}

#[test]
fn gitlab_mirror_lists_staged_open_issues_open_mrs_and_closed_mrs() {
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v4/projects/group%2Fapp/issues?state=opened&labels=egregore%3Atriage&assignee_id=None&per_page=100") => (
            200,
            serde_json::json!([{
                "iid": 2,
                "title": "Needs triage",
                "description": null,
                "labels": ["egregore:triage", "p2"],
                "issue_type": "issue",
                "created_at": "2026-12-07T00:00:00Z"
            }])
            .to_string(),
        ),
        (
            "GET",
            "/api/v4/projects/group%2Fapp/issues?state=opened&labels=egregore%3Aimplementation&assignee_id=None&per_page=100",
        ) => (
            200,
            serde_json::json!([{
                "iid": 3,
                "title": "Ready work",
                "description": null,
                "labels": ["egregore:implementation", "p1"],
                "issue_type": "issue",
                "created_at": "2026-12-07T00:00:00Z"
            }])
            .to_string(),
        ),
        ("GET", p) if p.contains("/issues?state=opened") => (200, "[]".to_owned()),
        ("GET", p) if p.ends_with("/links") || p.contains("/resource_label_events") => (200, "[]".to_owned()),
        (
            "GET",
            "/api/v4/projects/group%2Fapp/merge_requests?state=opened&per_page=50&with_merge_status_recheck=true",
        ) => (
            200,
            serde_json::json!([{
                "iid": 8,
                "title": "Fix widget",
                "sha": "sha-8",
                "source_branch": "egregore/3-widget",
                "target_branch": "main",
                "labels": ["p1"]
            }])
            .to_string(),
        ),
        ("GET", "/api/v4/projects/group%2Fapp/pipelines?sha=sha-8&per_page=20") => (
            200,
            serde_json::json!([{
                "status": "success",
                "web_url": "https://gitlab.example/p/1",
                "created_at": "2026-12-07T00:00:00Z"
            }])
            .to_string(),
        ),
        ("GET", "/api/v4/projects/group%2Fapp/repository/commits/sha-8/statuses?name=Review%20triage") => {
            (
                200,
                serde_json::json!([{ "id": 1, "name": "Review triage", "status": "success", "description": "Pass", "created_at": "2026-12-07T00:00:00Z" }])
                    .to_string(),
            )
        }
        ("GET", "/api/v4/projects/group%2Fapp/merge_requests/8/discussions?per_page=100&page=1") => {
            (200, serde_json::json!([{ "notes": [{ "resolvable": true, "resolved": true }] }]).to_string())
        }
        ("GET", p) if p.contains("/merge_requests?state=all") => (
            200,
            serde_json::json!([{
                "iid": 6,
                "state": "merged",
                "source_branch": "egregore/old",
                "target_branch": "main",
                "labels": [],
                "merged_at": "2026-12-07T00:05:00Z",
                "closed_at": "2026-12-07T00:05:00Z"
            }])
            .to_string(),
        ),
        _ => (404, "{}".to_owned()),
    })
    .expect("gitlab mock");

    let repo = RepoId::parse("group/app").expect("repo");
    let adapter = GitLabAdapter::with_api_base(repo, format!("{}/api/v4", server.base_url), "glpat");

    let issues = adapter.list_open_issues().expect("issues");
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].stage, Stage::Triage);
    assert_eq!(issues[1].stage, Stage::Ready);

    let open_mrs = adapter.list_open_pull_requests().expect("open MRs");
    assert_eq!(open_mrs.len(), 1);
    assert_eq!(open_mrs[0].base_ref, "main");
    assert_eq!(open_mrs[0].ci, HeadCi::Passed);
    assert_eq!(open_mrs[0].review_triage.as_ref().map(|v| v.state.as_str()), Some("success"));

    let closed_mrs = adapter.list_closed_pull_requests(1_796_601_600).expect("closed MRs");
    assert_eq!(closed_mrs.len(), 1);
    assert_eq!(closed_mrs[0].number, 6);
    assert!(closed_mrs[0].merged);
}

/// Answers a GitLab project whose issue 15 closed while it still carried `egregore:in-progress`.
fn gitlab_with_closed_claimed_issue(req: &support::RecordedRequest) -> (u16, String) {
    let Some(path) = req.path.strip_prefix("/api/v4/projects/acme%2Fapp") else {
        return (404, "{}".to_owned());
    };
    match (req.method.as_str(), path) {
        ("GET", p) if p.starts_with("/pipelines?") => (
            200,
            serde_json::json!([{ "status": "success", "web_url": "https://gitlab.example/p/1", "created_at": "2026-12-06T00:00:00Z" }])
                .to_string(),
        ),
        ("GET", "/issues?state=closed&labels=egregore%3Ain-progress&per_page=100") => (
            200,
            serde_json::json!([{
                "iid": 15,
                "closed_at": "2026-12-07T00:05:00Z",
                "labels": ["egregore:in-progress", "p1"]
            }])
            .to_string(),
        ),
        ("GET", p) if p.starts_with("/issues?") || p.starts_with("/merge_requests?") => (200, "[]".to_owned()),
        ("PUT", "/issues/15") => (200, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    }
}

#[test]
fn claim_release_removes_stage_labels_from_closed_gitlab_issues_once() {
    let (_bare, work) = setup_repo("claim-release").expect("setup");
    work.write(
        ".agents/egregore.toml",
        "default_branch = \"main\"\n\n[forge]\nkind = \"gitlab\"\n\n[tracker]\nkind = \"gitlab\"\n",
    )
    .expect("gitlab config");
    let hc_bin = fake_hc(&work).expect("fake hc");
    let server = MockServer::start(gitlab_with_closed_claimed_issue).expect("mock");

    let cfg = daemon_config_for(&[("acme/app", &work)]).expect("cfg");
    let adapter = GitLabAdapter::with_api_base(
        RepoId::parse("acme/app").expect("repo"),
        format!("{}/api/v4", server.base_url),
        "glpat",
    );
    let projects = [ProjectHandle {
        repo: RepoId::parse("acme/app").expect("repo"),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("cfg"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let wt_mgr = LocalWorktreeManager;
    let launcher = support::fake_hc_launcher(&hc_bin);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&work.path).expect("log");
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
    };

    let first = run_pass(
        &cfg,
        &projects,
        &deps,
        14,
        1_796_601_800,
        &PassContext { reconcilers: &[&ClaimRelease], ..PassContext::default() },
    )
    .expect("pass 1");
    assert_eq!(first.released_issues, vec![(RepoId::parse("acme/app").expect("repo"), IssueId::GitLab(15))]);

    let second = run_pass(
        &cfg,
        &projects,
        &deps,
        14,
        1_796_601_860,
        &PassContext { reconcilers: &[&ClaimRelease], ..PassContext::default() },
    )
    .expect("pass 2");
    assert!(second.released_issues.is_empty(), "same closed event must only release once");

    let releases: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.method == "PUT" && r.path == "/api/v4/projects/acme%2Fapp/issues/15")
        .map(|r| support::written_field(&r, "/remove_labels"))
        .collect();
    assert_eq!(releases, [Some("egregore:in-progress".to_owned())]);
}

fn label_event(label: &str, actor_type: &str, login: &str) -> serde_json::Value {
    serde_json::json!({
        "createdAt": "2026-12-04T00:00:00Z",
        "label": { "name": label },
        "actor": { "__typename": actor_type, "login": login },
    })
}

#[test]
fn a_label_change_on_a_claimed_issue_between_passes_is_logged_naming_who_changed_it() {
    let (_bare, work) = setup_repo("observed-labels").expect("setup");
    let hc_bin = fake_hc(&work).expect("fake hc");
    let reprioritised = Arc::new(AtomicBool::new(false));
    let reprioritised_srv = Arc::clone(&reprioritised);

    let server = MockServer::github(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => green_ci(),
        ("GET", p) if p.contains("/issues?state=closed") || p.contains("/pulls?state=closed") => (200, "[]".to_owned()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, r#"{"data":{"repository":{"pullRequests":{"nodes":[]}}}}"#.to_owned())
        }
        ("POST", "/graphql") => {
            let (labels, labeled, unlabeled) = if reprioritised_srv.load(Ordering::Relaxed) {
                (
                    vec![serde_json::json!({ "name": "p1" })],
                    vec![label_event("p2", "User", "xarillian"), label_event("p1", "Bot", "github-actions")],
                    vec![label_event("p2", "User", "xarillian")],
                )
            } else {
                (vec![serde_json::json!({ "name": "p2" })], vec![label_event("p2", "User", "xarillian")], Vec::new())
            };
            let issue = serde_json::json!({
                "number": 12,
                "title": "Add a flag",
                "createdAt": "2026-12-02T00:00:00Z",
                "issueType": null,
                "status": { "name": "In progress" },
                "labels": { "nodes": labels },
                "blockedBy": { "nodes": [] },
                "labeled": { "nodes": labeled },
                "unlabeled": { "nodes": unlabeled }
            });
            (200, serde_json::json!({ "data": { "search": { "nodes": [issue] } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    })
    .expect("mock");

    let cfg = daemon_config_for(&[("acme/app", &work)]).expect("cfg");
    let adapter = github_adapter("acme/app", &server).expect("adapter");
    let projects = [ProjectHandle {
        repo: RepoId::parse("acme/app").expect("repo"),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("cfg"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = support::fake_hc_launcher(&hc_bin);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&work.path).expect("log");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
    };

    run_pass(&cfg, &projects, &deps, 14, 1_700_000_000, &PassContext::default()).expect("first pass");
    let first = logged_messages(&work.path).expect("daemon log");
    reprioritised.store(true, Ordering::Relaxed);
    run_pass(&cfg, &projects, &deps, 14, 1_700_000_060, &PassContext::default()).expect("second pass");

    let second: Vec<String> = logged_messages(&work.path).expect("daemon log").split_off(first.len());
    assert!(!first.iter().any(|m| m.contains("label: p2")), "the first pass only records a baseline: {first:?}");
    assert_eq!(
        second,
        ["#12 label: p2 removed (by xarillian) [app]", "#12 label: p1 added (by github-actions[bot]) [app]"],
        "{second:?}"
    );
}

/// Serves pull request 7 as open, or as merged once `merged` is set, beside pull request 4, which merged long before.
fn pull_request_that_merges(merged: Arc<AtomicBool>) -> std::io::Result<MockServer> {
    let closed = |number: u64, at: &str| {
        serde_json::json!({
            "number": number, "head": { "ref": format!("feat/{number}") }, "base": { "ref": "main" }, "labels": [],
            "merged_at": at, "closed_at": at
        })
    };
    MockServer::github(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => green_ci(),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            let open = serde_json::json!([{
                "number": 7, "title": "Tracked PR", "headRefOid": "sha-7", "headRefName": "feat/7",
                "baseRefName": "main", "labels": { "nodes": [] }, "commits": { "nodes": [] }
            }]);
            let nodes = if merged.load(Ordering::Relaxed) { serde_json::json!([]) } else { open };
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": nodes } } } }).to_string())
        }
        ("POST", "/graphql") => (200, r#"{"data":{"search":{"nodes":[]}}}"#.to_owned()),
        ("GET", p) if p.starts_with("/repos/acme/app/pulls?state=closed") => {
            let listed = [closed(7, "2026-12-07T00:30:00Z"), closed(4, "2026-12-07T00:20:00Z")];
            (200, serde_json::json!(listed).to_string())
        }
        ("GET", p) if p.contains("/pulls?head=") || p.contains("/issues?state=closed") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
}

#[test]
fn a_restarted_daemon_records_the_merge_of_a_pull_request_it_left_open() {
    // Setup
    let (_bare, work) = setup_repo("merged-while-down").expect("setup");
    let hc_bin = fake_hc(&work).expect("fake hc");
    let merged = Arc::new(AtomicBool::new(false));
    let server = pull_request_that_merges(Arc::clone(&merged)).expect("mock");
    let config = daemon_config_for(&[("acme/app", &work)]).expect("config");
    let adapter = github_adapter("acme/app", &server).expect("adapter");
    let projects = [ProjectHandle {
        repo: RepoId::parse("acme/app").expect("repo"),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("project config"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = support::fake_hc_launcher(&hc_bin);
    let log = daemon_log_in(&work.path).expect("log");
    let database = work.path.join("egregore.db");
    let run_daemon = |passes: &[u64]| {
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger: &SqliteLedger::open(&database).expect("ledger"),
            runtime_state: &egregore_swarm_core::InMemorySwarmState::new(),
            mirrors: &egregore_factory_workflows::daemon::InMemoryMirrorStore::new(),
            specs: support::spec_store::empty_specs(),
            board: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
        };
        for now in passes {
            run_pass(&config, &projects, &deps, 14, *now, &PassContext::default()).expect("pass");
        }
    };
    run_daemon(&[1_796_601_600]);
    let before = logged_messages(&work.path).expect("log").len();

    // Execute
    merged.store(true, Ordering::Relaxed);
    run_daemon(&[1_796_605_200, 1_796_605_260]);

    // Assert
    let logged = logged_messages(&work.path).expect("log").split_off(before);
    assert_eq!(logged.iter().filter(|line| line.contains("PR 7") && line.contains("merged")).count(), 1, "{logged:?}");
    assert!(!logged.iter().any(|line| line.contains("PR 4")), "{logged:?}");
}

#[test]
fn a_restarted_daemon_logs_what_changed_while_it_was_down() {
    // Setup
    let (_bare, work) = setup_repo("changed-while-down").expect("setup");
    let hc_bin = fake_hc(&work).expect("fake hc");
    let changed = Arc::new(AtomicBool::new(false));
    let server = tracked_pull_request(Arc::clone(&changed)).expect("mock");
    let config = daemon_config_for(&[("acme/app", &work)]).expect("config");
    let adapter = github_adapter("acme/app", &server).expect("adapter");
    let projects = [ProjectHandle {
        repo: RepoId::parse("acme/app").expect("repo"),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("project config"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = support::fake_hc_launcher(&hc_bin);
    let log = daemon_log_in(&work.path).expect("log");
    let database = work.path.join("egregore.db");
    let run_daemon_once = |now: u64| {
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger: &SqliteLedger::open(&database).expect("ledger"),
            runtime_state: &egregore_swarm_core::InMemorySwarmState::new(),
            mirrors: &egregore_factory_workflows::daemon::InMemoryMirrorStore::new(),
            specs: support::spec_store::empty_specs(),
            board: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
        };
        run_pass(&config, &projects, &deps, 14, now, &PassContext::default()).expect("pass");
    };
    run_daemon_once(1_796_601_600);
    let before = logged_messages(&work.path).expect("log").len();

    // Execute
    changed.store(true, Ordering::Relaxed);
    run_daemon_once(1_796_605_200);

    // Assert
    assert_eq!(
        logged_messages(&work.path).expect("log").split_off(before),
        [
            "PR 7 CI passed → failed (CI in https://ci.example/7) [app]",
            "PR 7 review pending: Wait → success: Pass [app]",
        ]
    );
}
