use crate::support;
use crate::support::TestDaemonLog as DaemonLogWriter;
use crate::support::queue_fakes::{self, FakeIssue};
use crate::support::{ClassifierSet, MockServer, TempRepo, create_executable_script, write_standard_classifiers};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::ports::{HeldMessage, MirrorStore, ProjectMirrorState, RepoId, WorktreeManager};
use egregore_factory_workflows::daemon::{DaemonDeps, ProjectHandle};
use egregore_factory_workflows::status::collect_status;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use egregore_test_support::git::git_as_author;

const NOW: u64 = 1_796_601_600;

fn issue_node(number: u64, title: &str, status: &str, blockers: &[(u64, &str)]) -> serde_json::Value {
    let blockers: Vec<_> = blockers
        .iter()
        .map(|(num, repo)| serde_json::json!({ "number": num, "state": "OPEN", "repository": { "nameWithOwner": repo } }))
        .collect();
    serde_json::json!({
        "number": number,
        "title": title,
        "createdAt": format!("2026-12-0{}T00:00:00Z", number % 9 + 1),
        "issueType": null,
        "status": { "name": status },
        "labels": { "nodes": [] },
        "blockedBy": { "nodes": blockers }
    })
}

#[test]
fn collect_status_reports_agents_stalled_unpushed_queue_and_factory_prs_without_writing_mirrors() {
    let bare = TempRepo::new("status-bare").expect("bare");
    bare.git(&["init", "--bare", "--quiet", "--initial-branch=main"]).expect("bare init");

    let work = TempRepo::new("status-work").expect("work");
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly).expect("classifiers");
    work.write("README.md", "ok\n").expect("readme");
    work.init_git_with_base("main").expect("init base");
    work.git(&["remote", "add", "origin", &bare.path.display().to_string()]).expect("remote");
    work.git(&["push", "--quiet", "-u", "origin", "main"]).expect("push main");

    let worktrees = LocalWorktreeManager;
    let _wt_active = worktrees.open_or_reuse(&work.path, "main", "issue-5", "egregore/issue-5").expect("wt 5");
    let wt_stalled = worktrees.open_or_reuse(&work.path, "main", "issue-7", "egregore/issue-7").expect("wt 7");

    std::fs::write(wt_stalled.join("one.txt"), "1\n").expect("write one");
    let git_in_wt7 = |args: &[&str]| git_as_author(&wt_stalled, args).expect("git in wt 7");
    git_in_wt7(&["add", "-A"]);
    git_in_wt7(&["commit", "--quiet", "-m", "feat: first half"]);
    std::fs::write(wt_stalled.join("two.txt"), "2\n").expect("write two");
    git_in_wt7(&["add", "-A"]);
    git_in_wt7(&["commit", "--quiet", "-m", "feat: second half"]);
    let log = git_in_wt7(&["log", "--format=%h", "origin/main..HEAD"]);
    let shas: Vec<&str> = log.lines().collect();
    assert_eq!(shas.len(), 2);

    let hc_bin = work.path.join("fake_hc.sh");
    let started_ms = (NOW - 3_720) * 1_000;
    let status_ms = (NOW - 300) * 1_000;
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        &format!(
            r##"#!/usr/bin/env sh
set -eu
case "$1" in
  ls) echo '{{"terminals":[{{"address":"t1","name":"sig","cwd":"{}","status":"working"}}]}}' ;;
  get) echo '{{"address":"t1","parent":null,"created_ms":{started_ms},"status_ms":{status_ms},"status":{{"state":"working","msg":"Running tests"}},"labels":{{"egregore.repo":"xarillian/app","egregore.issue":"#5","egregore.harness":"claude","egregore.model":"claude-opus","egregore.fingerprint":"sgnd-5a5a5a"}}}}' ;;
esac
"##,
            work.path.join(".agents/worktrees/issue-5").display()
        ),
    )
    .expect("fake hc");

    let github = MockServer::github(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/xarillian/app/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/0", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] })
                .to_string(),
        ),
        ("GET", p) if p.contains("/pulls?head=") => (200, "[]".to_owned()),
        ("GET", "/repos/xarillian/app/actions/workflows/egregore.yml/runs?status=failure&per_page=100") => {
            let run = |id: u64, event: &str, head_sha: &str| {
                serde_json::json!({
                    "id": id,
                    "html_url": format!("https://github.com/xarillian/app/actions/runs/{id}"),
                    "head_sha": head_sha,
                    "event": event,
                    "display_title": "Add five",
                    "conclusion": "failure",
                    "pull_requests": [],
                    "created_at": "2026-12-05T16:00:00Z",
                })
            };
            let runs = [
                run(33, "workflow_run", "sha-20"),
                run(32, "issues", "sha-20"),
                run(31, "pull_request_target", "sha-21"),
                run(30, "workflow_run", "sha-19"),
            ];
            (200, serde_json::json!({ "workflow_runs": runs }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            serde_json::json!({
                "data": {
                    "repository": {
                        "pullRequests": {
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [
                                {
                                    "number": 20,
                                    "title": "Add five",
                                    "headRefOid": "sha-20",
                                    "isCrossRepository": false,
                                    "headRefName": "egregore/issue-5",
                                    "baseRefName": "main",
                                    "labels": { "nodes": [] },
                                    "commits": {
                                        "nodes": [{
                                            "commit": {
                                                "status": {
                                                    "contexts": [{
                                                        "context": "Review triage",
                                                        "state": "FAILURE",
                                                        "description": "Classifier held scope",
                                                        "creator": { "__typename": "Bot", "login": "github-actions" }
                                                    }]
                                                },
                                                "checkSuites": {
                                                    "nodes": [{
                                                        "status": "COMPLETED",
                                                        "conclusion": "SUCCESS",
                                                        "createdAt": "2026-12-04T00:00:00Z",
                                                        "updatedAt": "2026-12-04T00:01:00Z",
                                                        "workflowRun": { "url": "https://ci.example/1", "workflow": { "name": "CI" } }
                                                    }]
                                                }
                                            }
                                        }]
                                    }
                                },
                                {
                                    "number": 21,
                                    "title": "External PR",
                                    "headRefOid": "sha-21",
                                    "isCrossRepository": false,
                                    "headRefName": "someone/branch",
                                    "baseRefName": "main",
                                    "labels": { "nodes": [] },
                                    "commits": { "nodes": [{ "commit": { "status": null, "checkSuites": { "nodes": [] } } }] }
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
            serde_json::json!({
                "data": {
                    "search": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [
                            issue_node(5, "Add five", "In progress", &[]),
                            issue_node(7, "Half done", "In review", &[]),
                            issue_node(8, "Never started", "In progress", &[]),
                            issue_node(10, "Blocked work", "Todo", &[(99, "xarillian/app"), (4, "xarillian/lib")]),
                            issue_node(11, "Ready work", "Todo", &[]),
                        ]
                    }
                }
            })
            .to_string(),
        ),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let config = DaemonConfig::parse(&format!(
        "[projects.\"xarillian/app\"]\npath = \"{}\"\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n",
        work.path.display()
    ))
    .expect("daemon cfg");
    let repo = RepoId::parse("xarillian/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");
    let projects = [ProjectHandle {
        repo: repo.clone(),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("manifest"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = support::fake_hc_launcher(&hc_bin);
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = DaemonLogWriter::console_only(Vec::new());
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &worktrees,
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

    let status = collect_status(&config, &projects, &deps, 14, NOW).expect("status");

    assert_eq!(
        status.lines(),
        vec![
            "Daemon: polling".to_owned(),
            "Harness slots".to_owned(),
            "  claude: 1 of 1 held (t1)".to_owned(),
            "Role slots".to_owned(),
            "  spec: claude 0 of 1 held, from harness pools".to_owned(),
            "  implementation: claude 0 of 1 held, from harness pools".to_owned(),
            "xarillian/app (default branch green)".to_owned(),
            "  Queue for xarillian/app: no [queue] section, so egregore daemon run will not start.".to_owned(),
            "  Agents".to_owned(),
            "    #5 in t1 [sgnd-5a5a5a]: claude, claude-opus, running 1h2m, working for 5m: Running tests; holds a claude slot"
                .to_owned(),
            "  In progress".to_owned(),
"    #5 Add five: pull request; waits on the operator: review triage holds it: Classifier held scope; waits on an agent: answering review".to_owned(),
"    #7 Half done: implementation; waits on the operator: no agent runs it".to_owned(),
"  Held messages: none".to_owned(),
            "  Stalled".to_owned(),
            "    #7 Half done: egregore started it, but no agent runs it, 2 unpushed on egregore/issue-7:".to_owned(),
            format!("      {} feat: second half", shas[0]),
            format!("      {} feat: first half", shas[1]),
            "  Not in progress".to_owned(),
            "    #8 Never started: no agent is working on it".to_owned(),
            "  Queue".to_owned(),
            "    #10 Blocked work: blocked by #99, xarillian/lib#4".to_owned(),
            "    #11 Ready work: no free implementation slot: claude (no free claude slot (1 of 1 held))".to_owned(),
            "  Pull requests".to_owned(),
            "    #20 (egregore/issue-5): CI passed, review triage failure: Classifier held scope".to_owned(),
            "      review triage failed in https://github.com/xarillian/app/actions/runs/33".to_owned(),
        ]
    );
    assert_eq!(test_mirrors.load_project_mirror(&repo).expect("mirror"), ProjectMirrorState::default());
    let paths: Vec<_> = github.requests().into_iter().map(|r| r.path).collect();
    assert!(!paths.iter().any(|p| p.contains("/issues?state=closed")), "status skips closed issues: {paths:?}");
    assert!(!paths.iter().any(|p| p.contains("/issues/comments")), "status skips comments: {paths:?}");
    assert!(!paths.iter().any(|p| p.contains("/pulls?state=closed")), "status skips closed PRs: {paths:?}");
}

fn gitlab_issue(iid: u64, title: &str) -> serde_json::Value {
    serde_json::json!({
        "iid": iid,
        "title": title,
        "description": "Work.",
        "labels": ["egregore:in-progress"],
        "issue_type": "issue",
        "created_at": "2026-12-04T00:00:00Z"
    })
}

#[test]
fn status_tells_a_repair_agent_on_a_merge_request_from_the_agent_for_the_issue_with_the_same_number() {
    let work = TempRepo::new("status-gitlab").expect("work");
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly).expect("classifiers");
    work.write(
        ".agents/egregore.toml",
        "default_branch = \"main\"\n\n[forge]\nkind = \"gitlab\"\n\n[tracker]\nkind = \"gitlab\"\n\n[review]\nruns = \"ci\"\n",
    )
    .expect("manifest");
    work.init_git_with_base("main").expect("init base");
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        r##"#!/usr/bin/env sh
set -eu
case "$1" in
  ls) echo '{"terminals":[{"address":"t-fix","name":"fix","cwd":"/tmp/mr-47","status":"working","labels":{"egregore.repo":"acme/app","egregore.harness":"claude","egregore.stage":"repair","egregore.pull_request":"47","egregore.fingerprint":"spdpc-474747"}},{"address":"t-spec","name":"spec","cwd":"/tmp/issue-48","status":"working","labels":{"egregore.repo":"acme/app","egregore.harness":"claude","egregore.stage":"spec","egregore.issue":"#48","egregore.fingerprint":"spcgtd-484848"}}]}' ;;
  get) echo '{"address":"t-x","parent":null,"status":{"state":"working"},"labels":{}}' ;;
esac
"##,
    )
    .expect("fake hc");
    let gitlab = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/projects/acme%2Fapp/pipelines?ref=main&per_page=100") => {
            (200, serde_json::json!([{ "id": 1, "status": "success", "web_url": "https://gl.example/p/1", "created_at": "2026-12-04T00:00:00Z" }]).to_string())
        }
        ("GET", "/projects/acme%2Fapp/issues?state=opened&labels=egregore%3Ain-progress&per_page=100&page=1") => {
            (200, serde_json::json!([gitlab_issue(47, "Fix the parser"), gitlab_issue(48, "Add a flag")]).to_string())
        }
        ("GET", p) if p.starts_with("/projects/acme%2Fapp/issues?state=opened") && p.contains("iids") => {
            (200, serde_json::json!([gitlab_issue(47, "Fix the parser")]).to_string())
        }
        ("GET", p) if p.starts_with("/projects/acme%2Fapp/issues?state=opened") => (200, "[]".to_owned()),
        ("GET", "/projects/acme%2Fapp/merge_requests?state=opened&with_merge_status_recheck=true&per_page=100&page=1") => (
            200,
            serde_json::json!([{ "iid": 47, "title": "Speed up CI", "sha": "sha-47", "source_branch": "ci/speed", "source_project_id": 1, "target_project_id": 1, "target_branch": "main", "labels": [] }])
                .to_string(),
        ),
        ("GET", p) if p.contains("/pipelines?sha=") || p.contains("/statuses") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("gitlab mock");

    let config = DaemonConfig::parse(&format!(
        "[projects.\"acme/app\"]\npath = \"{}\"\n\n[harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\n",
        work.path.display()
    ))
    .expect("daemon cfg");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter = GitLabAdapter::with_api_base(repo.clone(), &gitlab.base_url, "gl-tok");
    let projects = [ProjectHandle {
        repo,
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("manifest"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = support::fake_hc_launcher(&work.path.join("fake_hc.sh"));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = DaemonLogWriter::console_only(Vec::new());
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
        review: None,
        archons: None,
        machine_templates: None,
    };

    let status = collect_status(&config, &projects, &deps, 14, NOW).expect("status");

    assert_eq!(
        status.lines(),
        vec![
            "Daemon: polling".to_owned(),
            "Harness slots".to_owned(),
            "  claude: 2 of 2 held (t-fix, t-spec)".to_owned(),
            "Role slots".to_owned(),
            "  spec: claude 1 of 2 held (t-spec), from harness pools".to_owned(),
            "  implementation: claude 1 of 2 held (t-fix), from harness pools".to_owned(),
            "acme/app (default branch green)".to_owned(),
            "  Queue for acme/app: no [queue] section, so egregore daemon run will not start.".to_owned(),
            "  Agents".to_owned(),
            "    pull request #47 in t-fix [spdpc-474747]: claude, default model, working; holds a claude slot"
                .to_owned(),
            "    #48 being specced in t-spec [spcgtd-484848]: claude, default model, working; holds a claude slot"
                .to_owned(),
            "  In progress".to_owned(),
            "    #48 Add a flag: implementation; waits on an agent: implementing".to_owned(),
            "  Held messages: none".to_owned(),
            "  Stalled: none".to_owned(),
            "  Not in progress".to_owned(),
            "    #47 Fix the parser: no agent is working on it".to_owned(),
            "  Queue: none".to_owned(),
            "  Pull requests: none".to_owned(),
        ]
    );
}

/// Open pull request whose CI passed and on which review triage has posted nothing yet.
fn untriaged_pull_request_node(number: u64, head_ref: &str) -> serde_json::Value {
    serde_json::json!({
        "number": number,
        "title": format!("Fix {number}"),
        "headRefOid": format!("sha-{number}"),
        "isCrossRepository": false,
        "headRefName": head_ref,
        "baseRefName": "main",
        "labels": { "nodes": [] },
        "commits": {
            "nodes": [{
                "commit": {
                    "status": null,
                    "checkSuites": {
                        "nodes": [{
                            "status": "COMPLETED",
                            "conclusion": "SUCCESS",
                            "createdAt": "2026-12-04T00:00:00Z",
                            "updatedAt": "2026-12-04T00:01:00Z",
                            "workflowRun": { "url": "https://ci.example/1", "workflow": { "name": "CI" } }
                        }]
                    }
                }
            }]
        }
    })
}

#[test]
fn status_shows_who_holds_each_slot_what_an_idle_agent_waits_on_and_the_messages_held_for_a_slot() {
    let bare = TempRepo::new("status-slots-bare").expect("bare");
    bare.git(&["init", "--bare", "--quiet", "--initial-branch=main"]).expect("bare init");
    let work = TempRepo::new("status-slots").expect("work");
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly).expect("classifiers");
    work.write("README.md", "ok\n").expect("readme");
    work.init_git_with_base("main").expect("init base");
    work.git(&["remote", "add", "origin", &bare.path.display().to_string()]).expect("remote");
    work.git(&["push", "--quiet", "-u", "origin", "main"]).expect("push main");
    let worktrees = LocalWorktreeManager;
    let working = worktrees.open_or_reuse(&work.path, "main", "issue-5", "egregore/issue-5").expect("wt 5");
    let waiting = worktrees.open_or_reuse(&work.path, "main", "issue-6", "egregore/issue-6").expect("wt 6");
    let labels = |issue: &str, fingerprint: &str| {
        format!(
            r#"{{"egregore.repo":"acme/app","egregore.harness":"claude","egregore.stage":"implement","egregore.issue":"{issue}","egregore.fingerprint":"{fingerprint}"}}"#
        )
    };
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        &format!(
            r#"#!/usr/bin/env sh
set -eu
case "$1" in
  ls) echo '{{"terminals":[{{"address":"t1","cwd":"{}","status":"working","labels":{}}},{{"address":"t6","cwd":"{}","status":"idle","labels":{}}}]}}' ;;
  get) echo '{{"address":"t-x","parent":null,"status":null,"labels":{{}}}}' ;;
esac
"#,
            working.display(),
            labels("#5", "wrkng-050505"),
            waiting.display(),
            labels("#6", "wtng-060606"),
        ),
    )
    .expect("fake hc");
    let github = MockServer::github(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/0", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] })
                .to_string(),
        ),
        ("GET", p) if p.contains("/pulls?head=") => (200, "[]".to_owned()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            serde_json::json!({
                "data": {
                    "repository": {
                        "pullRequests": {
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [untriaged_pull_request_node(30, "egregore/issue-6")]
                        }
                    }
                }
            })
            .to_string(),
        ),
        ("POST", "/graphql") => (
            200,
            serde_json::json!({
                "data": {
                    "search": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [
                            issue_node(5, "Add five", "In progress", &[]),
                            issue_node(6, "Add six", "In review", &[]),
                        ]
                    }
                }
            })
            .to_string(),
        ),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let config = DaemonConfig::parse(&format!(
        "[projects.\"acme/app\"]\npath = \"{}\"\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n",
        work.path.display()
    ))
    .expect("daemon cfg");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");
    let projects = [ProjectHandle {
        repo,
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("manifest"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = support::fake_hc_launcher(&work.path.join("fake_hc.sh"));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let held = HeldMessage {
        terminal: "t6".to_owned(),
        about: "1 comment on pull request #30 and issue #6".to_owned(),
        reason: "no free claude slot (1 of 1 held)".to_owned(),
    };
    let log = DaemonLogWriter::console_only(Vec::new());
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    use egregore_contracts::SwarmRuntimeState;
    test_swarm
        .replace_held_messages(&RepoId::parse("acme/app").expect("repo"), &[held], NOW - 120)
        .expect("seed held message");
    let deps = DaemonDeps {
        worktrees: &worktrees,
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

    let status = collect_status(&config, &projects, &deps, 14, NOW).expect("status");

    assert_eq!(
        status.lines(),
        vec![
            "Daemon: polling".to_owned(),
            "Harness slots".to_owned(),
            "  claude: 1 of 1 held (t1)".to_owned(),
            "Role slots".to_owned(),
            "  spec: claude 0 of 1 held, from harness pools".to_owned(),
            "  implementation: claude 1 of 1 held (t1), from harness pools".to_owned(),
            "acme/app (default branch green)".to_owned(),
            "  Queue for acme/app: no [queue] section, so egregore daemon run will not start.".to_owned(),
            "  Agents".to_owned(),
            "    #5 in t1 [wrkng-050505]: claude, default model, working; holds a claude slot".to_owned(),
            "    #6 in t6 [wtng-060606]: claude, default model, idle; waits on egregore: review triage; holds no slot"
                .to_owned(),
            "  In progress".to_owned(),
            "    #5 Add five: implementation; waits on an agent: implementing".to_owned(),
            "    #6 Add six: pull request; waits on egregore: review triage".to_owned(),
            "  Held messages".to_owned(),
            "    t6: 1 comment on pull request #30 and issue #6: no free claude slot (1 of 1 held), held for 2m"
                .to_owned(),
            "  Stalled: none".to_owned(),
            "  Not in progress: none".to_owned(),
            "  Queue: none".to_owned(),
            "  Pull requests".to_owned(),
            "    #30 (egregore/issue-6): CI passed, review triage not posted".to_owned(),
        ]
    );
}

/// Collects status for acme/app, whose manifest ends in `queue`, over a GitHub fake that applies the filter to
/// `issues`, and returns its lines.
fn status_with_queue(queue: &str, issues: Vec<FakeIssue>) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let work = TempRepo::new("status-queue")?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.write(".agents/egregore.toml", &format!("default_branch = \"main\"\n\n{queue}"))?;
    work.init_git_with_base("main")?;
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        "#!/usr/bin/env sh\nif [ \"$1\" = \"ls\" ]; then echo '{\"terminals\":[]}'; fi\n",
    )?;
    let github = queue_fakes::github_serving(issues, |req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => {
            (200, serde_json::json!({ "workflow_runs": [] }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    }
    })?;
    let config = DaemonConfig::parse(&format!("[projects.\"acme/app\"]\npath = \"{}\"\n", work.path.display()))?;
    let repo = RepoId::parse("acme/app")?;
    let manifest = ProjectConfig::load_from_repo(&work.path)?;
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok")
            .with_queue(manifest.queue_filter(), "austin");
    let projects =
        [ProjectHandle { repo, path: work.path.clone(), config: manifest, tracker: &adapter, forge: &adapter }];
    let launcher = support::fake_hc_launcher(&work.path.join("fake_hc.sh"));
    let ledger = SqliteLedger::open_in_memory()?;
    let log = DaemonLogWriter::console_only(Vec::new());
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
        review: None,
        archons: None,
        machine_templates: None,
    };

    Ok(collect_status(&config, &projects, &deps, 14, NOW)?.lines())
}

#[test]
fn status_counts_the_open_issues_that_pass_the_queue_filter() {
    let issues = vec![
        FakeIssue::passing(1),
        FakeIssue::passing(2),
        FakeIssue { labels: Vec::new(), ..FakeIssue::passing(3) },
        FakeIssue { claimed: true, ..FakeIssue::passing(4) },
        FakeIssue { status: "Done", ..FakeIssue::passing(5) },
    ];

    let lines = status_with_queue("[queue]\nlabels = [\"agent\"]\n", issues).expect("status");

    assert!(lines.contains(&"  Queue for acme/app: 2 open issues pass the filter.".to_owned()), "{lines:?}");
}

#[test]
fn status_lists_the_operators_and_unassigned_claimed_issues_as_not_in_progress_and_leaves_out_a_teammates() {
    // Setup
    let claimed = |number, assignee| FakeIssue { claimed: true, assignee, ..FakeIssue::passing(number) };
    let issues = vec![claimed(1, Some("austin")), claimed(2, None), claimed(3, Some("mallory"))];

    // Execute
    let lines = status_with_queue("[queue]\nassignee = [\"@maintainer\", \"@none\"]\n", issues).expect("status");

    // Assert
    let not_in_progress: Vec<&String> =
        lines.iter().filter(|line| line.ends_with("no agent is working on it")).collect();
    let [operators, unassigned] = not_in_progress[..] else { panic!("{lines:?}") };
    assert!(operators.contains("#1 ") && unassigned.contains("#2 "), "{lines:?}");
    assert!(!lines.iter().any(|line| line.contains("#3 ")), "{lines:?}");
    for heading in ["In progress", "Stalled"] {
        assert!(lines.contains(&format!("  {heading}: none")), "{lines:?}");
    }
}

#[test]
fn status_says_a_project_without_a_queue_section_will_not_run() {
    let lines = status_with_queue("", vec![FakeIssue::passing(1)]).expect("status");

    assert!(
        lines.contains(&"  Queue for acme/app: no [queue] section, so egregore daemon run will not start.".to_owned()),
        "{lines:?}"
    );
}
