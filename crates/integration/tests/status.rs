mod support;

use std::time::Duration;

use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::ports::{HeldMessage, LedgerStore, ProjectMirrorState, RepoId, WorktreeManager};
use egregore_engine::daemon::{DaemonDeps, ProjectHandle};
use egregore_engine::status::collect_status;
use egregore_forge::github::GitHubAdapter;
use egregore_forge::gitlab::GitLabAdapter;
use egregore_ledger::SqliteLedger;
use egregore_runtime::daemon_log::DaemonLogWriter;
use egregore_runtime::herdr::HerdrAdapter;
use egregore_runtime::worktree::LocalWorktreeManager;
use support::pickup_fakes::{self, FakeIssue};
use support::{ClassifierSet, MockServer, TempRepo, create_executable_script, write_standard_classifiers};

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
    let git_in_wt7 = |args: &[&str]| {
        std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Egregore Test",
                "-c",
                "user.email=test@egregore.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&wt_stalled)
            .output()
            .expect("git output")
    };
    assert!(git_in_wt7(&["add", "-A"]).status.success());
    assert!(git_in_wt7(&["commit", "--quiet", "-m", "feat: first half"]).status.success());
    std::fs::write(wt_stalled.join("two.txt"), "2\n").expect("write two");
    assert!(git_in_wt7(&["add", "-A"]).status.success());
    assert!(git_in_wt7(&["commit", "--quiet", "-m", "feat: second half"]).status.success());
    let log_raw = git_in_wt7(&["log", "--format=%h", "origin/main..HEAD"]);
    assert!(log_raw.status.success());
    let log_out = String::from_utf8_lossy(&log_raw.stdout);
    let shas: Vec<&str> = log_out.lines().collect();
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
        ("GET", "/repos/xarillian/app/actions/runs?branch=main&per_page=20") => (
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
                            "nodes": [
                                {
                                    "number": 20,
                                    "title": "Add five",
                                    "headRefOid": "sha-20",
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
        "[[projects]]\nrepo = \"xarillian/app\"\npath = \"{}\"\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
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
    let launcher =
        HerdrAdapter::with_bin(hc_bin.display().to_string(), Duration::from_secs(2), Duration::from_millis(20));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = DaemonLogWriter::console_only(Vec::new());
    let deps = DaemonDeps {
        worktrees: &worktrees,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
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
            "  Pickup for xarillian/app: no [pickup] section, so egregore run will not start.".to_owned(),
            "  Agents".to_owned(),
            "    #5 in t1 [sgnd-5a5a5a]: claude, claude-opus, running 1h2m, working for 5m: Running tests; holds a claude slot"
                .to_owned(),
            "  Held messages: none".to_owned(),
            "  Awaiting decision: none".to_owned(),
            "  Stalled".to_owned(),
            "    #7 Half done: claimed, but no agent runs it, 2 unpushed on egregore/issue-7:".to_owned(),
            format!("      {} feat: second half", shas[0]),
            format!("      {} feat: first half", shas[1]),
            "    #8 Never started: claimed, but no agent runs it, no worktree".to_owned(),
            "  Queue".to_owned(),
            "    #10 Blocked work: blocked by #99, xarillian/lib#4".to_owned(),
            "    #11 Ready work: no free implementation slot: claude (no free claude slot (1 of 1 held))".to_owned(),
            "  Pull requests".to_owned(),
            "    #20 (egregore/issue-5): CI passed, review triage failure: Classifier held scope".to_owned(),
            "      review triage failed in https://github.com/xarillian/app/actions/runs/33".to_owned(),
        ]
    );
    assert_eq!(ledger.load_project_mirror(&repo).expect("mirror"), ProjectMirrorState::default());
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
        "default_branch = \"main\"\n\n[forge]\nkind = \"gitlab\"\n\n[tracker]\nkind = \"gitlab\"\n",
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
        ("GET", "/projects/acme%2Fapp/pipelines?ref=main&per_page=20") => {
            (200, serde_json::json!([{ "status": "success", "web_url": "https://gl.example/p/1", "created_at": "2026-12-04T00:00:00Z" }]).to_string())
        }
        ("GET", "/projects/acme%2Fapp/issues?state=opened&labels=egregore%3Ain-progress&per_page=100") => {
            (200, serde_json::json!([gitlab_issue(47, "Fix the parser"), gitlab_issue(48, "Add a flag")]).to_string())
        }
        ("GET", p) if p.starts_with("/projects/acme%2Fapp/issues?state=opened") => (200, "[]".to_owned()),
        ("GET", "/projects/acme%2Fapp/merge_requests?state=opened&per_page=50&with_merge_status_recheck=true") => (
            200,
            serde_json::json!([{ "iid": 47, "title": "Speed up CI", "sha": "sha-47", "source_branch": "ci/speed", "target_branch": "main", "labels": [] }])
                .to_string(),
        ),
        ("GET", p) if p.contains("/pipelines?sha=") || p.contains("/statuses") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("gitlab mock");

    let config = DaemonConfig::parse(&format!(
        "[[projects]]\nrepo = \"acme/app\"\npath = \"{}\"\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 2\nnighttime_slots = 2\n",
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
    let launcher = HerdrAdapter::with_bin(
        work.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = DaemonLogWriter::console_only(Vec::new());
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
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
            "  Pickup for acme/app: no [pickup] section, so egregore run will not start.".to_owned(),
            "  Agents".to_owned(),
            "    pull request #47 in t-fix [spdpc-474747]: claude, default model, working; holds a claude slot"
                .to_owned(),
            "    #48 being specced in t-spec [spcgtd-484848]: claude, default model, working; holds a claude slot"
                .to_owned(),
            "  Held messages: none".to_owned(),
            "  Awaiting decision: none".to_owned(),
            "  Stalled".to_owned(),
            "    #47 Fix the parser: claimed, but no agent runs it, no worktree".to_owned(),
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
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => (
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
        "[[projects]]\nrepo = \"acme/app\"\npath = \"{}\"\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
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
    let launcher = HerdrAdapter::with_bin(
        work.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let held = HeldMessage {
        terminal: "t6".to_owned(),
        about: "1 comment on pull request #30 and issue #6".to_owned(),
        reason: "no free claude slot (1 of 1 held)".to_owned(),
    };
    ledger.replace_held_messages("acme/app", &[held], NOW - 120).expect("seed held message");
    let log = DaemonLogWriter::console_only(Vec::new());
    let deps = DaemonDeps {
        worktrees: &worktrees,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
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
            "  Pickup for acme/app: no [pickup] section, so egregore run will not start.".to_owned(),
            "  Agents".to_owned(),
            "    #5 in t1 [wrkng-050505]: claude, default model, working; holds a claude slot".to_owned(),
            "    #6 in t6 [wtng-060606]: claude, default model, idle; waiting on review triage, holds no slot"
                .to_owned(),
            "  Held messages".to_owned(),
            "    t6: 1 comment on pull request #30 and issue #6: no free claude slot (1 of 1 held), held for 2m"
                .to_owned(),
            "  Awaiting decision: none".to_owned(),
            "  Stalled: none".to_owned(),
            "  Queue: none".to_owned(),
            "  Pull requests".to_owned(),
            "    #30 (egregore/issue-6): CI passed, review triage not posted".to_owned(),
        ]
    );
}

#[test]
fn status_shows_issues_awaiting_decision() {
    use egregore_domain::ports::{IssueId, NewDecision};

    let work = TempRepo::new("status-awaiting-decision").expect("work");
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly).expect("classifiers");
    work.init_git_with_base("main").expect("init");
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        "#!/usr/bin/env sh\nif [ \"$1\" = \"ls\" ]; then echo '{\"terminals\":[]}'; fi\n",
    )
    .expect("fake hc");

    let github = MockServer::github(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => {
            (200, serde_json::json!({ "workflow_runs": [] }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": [] } } } }).to_string())
        }
        ("POST", "/graphql") => (
            200,
            serde_json::json!({
                "data": {
                    "search": {
                        "nodes": [issue_node(12, "Choose storage", "In progress", &[])]
                    }
                }
            })
            .to_string(),
        ),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let config =
        DaemonConfig::parse(&format!("[[projects]]\nrepo = \"acme/app\"\npath = \"{}\"\n", work.path.display()))
            .expect("daemon cfg");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok");
    let projects = [ProjectHandle {
        repo: repo.clone(),
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("manifest"),
        tracker: &adapter,
        forge: &adapter,
    }];
    let launcher = HerdrAdapter::with_bin(
        work.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger
        .record_decision(&NewDecision {
            repo,
            issue: IssueId::GitHub(12),
            terminal: "t111".to_owned(),
            question: "SQLite or JSON?".to_owned(),
            why: String::new(),
            options: vec!["SQLite".to_owned(), "JSON".to_owned()],
            recommendation: "SQLite".to_owned(),
            context: String::new(),
            files: Vec::new(),
            links: egregore_domain::ports::DecisionLinks::default(),
            asked_at_epoch_secs: NOW - 180,
        })
        .expect("record decision");
    let log = DaemonLogWriter::console_only(Vec::new());
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };

    let status = collect_status(&config, &projects, &deps, 14, NOW).expect("status");

    assert!(
        status.lines().contains(&"    #12 Choose storage: awaiting decision (#1, 3m: SQLite or JSON?)".to_owned()),
        "{:?}",
        status.lines()
    );
}

/// Collects status for acme/app, whose manifest ends in `pickup`, over a GitHub fake that applies the filter to
/// `issues`, and returns its lines.
fn status_with_pickup(pickup: &str, issues: Vec<FakeIssue>) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let work = TempRepo::new("status-pickup")?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.write(".agents/egregore.toml", &format!("default_branch = \"main\"\n\n{pickup}"))?;
    work.init_git_with_base("main")?;
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        "#!/usr/bin/env sh\nif [ \"$1\" = \"ls\" ]; then echo '{\"terminals\":[]}'; fi\n",
    )?;
    let github = pickup_fakes::github_serving(issues, |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => {
            (200, serde_json::json!({ "workflow_runs": [] }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": [] } } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    })?;
    let config =
        DaemonConfig::parse(&format!("[[projects]]\nrepo = \"acme/app\"\npath = \"{}\"\n", work.path.display()))?;
    let repo = RepoId::parse("acme/app")?;
    let manifest = ProjectConfig::load_from_repo(&work.path)?;
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &github.base_url, format!("{}/graphql", github.base_url), "tok")
            .with_pickup(manifest.pickup_filter(), "austin");
    let projects =
        [ProjectHandle { repo, path: work.path.clone(), config: manifest, tracker: &adapter, forge: &adapter }];
    let launcher = HerdrAdapter::with_bin(
        work.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger = SqliteLedger::open_in_memory()?;
    let log = DaemonLogWriter::console_only(Vec::new());
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };

    Ok(collect_status(&config, &projects, &deps, 14, NOW)?.lines())
}

#[test]
fn status_counts_the_open_issues_that_pass_the_pickup_filter() {
    let issues = vec![
        FakeIssue::passing(1),
        FakeIssue::passing(2),
        FakeIssue { labels: Vec::new(), ..FakeIssue::passing(3) },
        FakeIssue { claimed: true, ..FakeIssue::passing(4) },
        FakeIssue { status: "Done", ..FakeIssue::passing(5) },
    ];

    let lines = status_with_pickup("[pickup]\nlabels = [\"agent\"]\n", issues).expect("status");

    assert!(lines.contains(&"  Pickup for acme/app: 2 open issues pass the filter.".to_owned()), "{lines:?}");
}

#[test]
fn status_says_a_project_without_a_pickup_section_will_not_run() {
    let lines = status_with_pickup("", vec![FakeIssue::passing(1)]).expect("status");

    assert!(
        lines.contains(&"  Pickup for acme/app: no [pickup] section, so egregore run will not start.".to_owned()),
        "{lines:?}"
    );
}
