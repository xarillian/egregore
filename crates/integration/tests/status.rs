//! `egregore status` reads the factory as a daemon pass would and reports it without acting on it.

mod support;

use std::time::Duration;

use egregore_adapters::daemon_log::DaemonLogWriter;
use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::herdr::HerdrAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::ports::{LedgerStore, RepoId, WorktreeManager};
use egregore_engine::daemon::{DaemonDeps, ProjectHandle};
use egregore_engine::status::collect_status;
use support::{ClassifierSet, MockServer, TempRepo, create_executable_script, write_standard_classifiers};

const NOW: u64 = 1_800_000_000;

#[test]
fn status_shows_running_agent_stalled_claims_waiting_issues_and_factory_pull_requests() {
    let origin = TempRepo::new("status-origin").expect("bare");
    origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"]).expect("bare init");
    let work = TempRepo::new("status-work").expect("work repo");
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly).expect("classifiers");
    work.init_git_with_base("main").expect("init base");
    work.git(&["remote", "add", "origin", &origin.path.display().to_string()]).expect("add origin");
    work.git(&["push", "--quiet", "-u", "origin", "main"]).expect("push main");

    // #5 has a live agent and an open pull request; #7's agent died, leaving two commits it never pushed.
    let worktrees = LocalWorktreeManager;
    let running_wt = worktrees.open_or_reuse(&work.path, "main", "issue-5", "egregore/issue-5").expect("wt 5");
    let stalled_wt = worktrees.open_or_reuse(&work.path, "main", "issue-7", "egregore/issue-7").expect("wt 7");
    let stalled_dir = stalled_wt.display().to_string();
    let mut unpushed = Vec::new();
    for subject in ["feat: first half", "feat: second half"] {
        work.git(&["-C", &stalled_dir, "commit", "--quiet", "--allow-empty", "-m", subject]).expect("commit");
        unpushed.push(work.git(&["-C", &stalled_dir, "rev-parse", "--short", "HEAD"]).expect("sha"));
    }

    let started_ms = (NOW - 3720) * 1000;
    let status_ms = (NOW - 300) * 1000;
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        &format!(
            r##"#!/usr/bin/env sh
case "$1" in
  ls) echo '{{"terminals":[{{"address":"t1","cwd":"{}","state":"live","status":"working"}}]}}' ;;
  get) echo '{{"address":"t1","parent":null,"created_ms":{started_ms},"status_ms":{status_ms},"status":{{"state":"working","msg":"Running tests"}},"labels":{{"egregore.repo":"xarillian/app","egregore.harness":"claude","egregore.issue":"#5","egregore.model":"claude-opus"}}}}' ;;
esac
"##,
            running_wt.display()
        ),
    )
    .expect("fake hc");

    let github = MockServer::start(|req| {
        let body = match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/xarillian/app/actions/runs?branch=main&per_page=20") => {
                serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/0", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] })
            }
            ("POST", "/graphql") => serde_json::json!({ "data": { "repository": { "issues": { "nodes": [
                issue(5, "Add five", "egregore:in-progress", &[]),
                issue(7, "Half done", "egregore:in-progress", &[]),
                issue(8, "Never started", "egregore:in-progress", &[]),
                issue(10, "Blocked work", "egregore:implementation", &[(99, "xarillian/app"), (4, "xarillian/lib")]),
                issue(11, "Ready work", "egregore:implementation", &[]),
            ] } } } }),
            ("GET", "/repos/xarillian/app/pulls?state=open&per_page=50") => serde_json::json!([
                { "number": 20, "labels": [], "head": { "sha": "sha-20", "ref": "egregore/issue-5" } },
                { "number": 21, "labels": [], "head": { "sha": "sha-21", "ref": "someone/branch" } }
            ]),
            ("GET", p) if p.contains("/pulls?head=") => serde_json::json!([]),
            ("GET", p) if p.contains("/actions/runs?head_sha=") => serde_json::json!({ "workflow_runs": [
                { "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }
            ] }),
            ("GET", "/repos/xarillian/app/commits/sha-20/status") => serde_json::json!({ "statuses": [
                { "context": "Review triage", "state": "failure", "description": "Classifier held scope" }
            ] }),
            ("GET", "/repos/xarillian/app/commits/sha-21/status") => serde_json::json!({ "statuses": [] }),
            ("GET", p) if p.contains("/issues?state=closed") => serde_json::json!([]),
            _ => return (404, "{}".to_owned()),
        };
        (200, body.to_string())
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
    let deps = DaemonDeps { worktrees: &worktrees, launcher: &launcher, ledger: &ledger, log: &log };

    let status = collect_status(&config, &projects, &deps, 14, NOW).expect("status");

    assert_eq!(
        status.lines(),
        vec![
            "xarillian/app (default branch green)".to_owned(),
            "  Agents".to_owned(),
            "    #5 in t1: claude, claude-opus, running 1h2m, working for 5m: Running tests".to_owned(),
            "  Stalled".to_owned(),
            "    #7 Half done: claimed, but no agent runs it; 2 unpushed on egregore/issue-7:".to_owned(),
            format!("      {} feat: second half", unpushed[1]),
            format!("      {} feat: first half", unpushed[0]),
            "    #8 Never started: claimed, but no agent runs it; no worktree".to_owned(),
            "  Queue".to_owned(),
            "    #10 Blocked work: blocked by #99, xarillian/lib#4".to_owned(),
            "    #11 Ready work: no free harness slot".to_owned(),
            "  Pull requests".to_owned(),
            "    #20 (egregore/issue-5): CI passed, review triage failure: Classifier held scope".to_owned(),
        ]
    );
    assert_eq!(ledger.last_pass_at().expect("last pass"), None, "a status read is not a pass");
}

fn issue(number: u64, title: &str, stage: &str, blockers: &[(u64, &str)]) -> serde_json::Value {
    let blockers: Vec<_> = blockers
        .iter()
        .map(|(number, repo)| serde_json::json!({ "number": number, "state": "OPEN", "repository": { "nameWithOwner": repo } }))
        .collect();
    serde_json::json!({
        "number": number,
        "title": title,
        "createdAt": format!("2026-12-0{}T00:00:00Z", number % 9 + 1),
        "issueType": null,
        "labels": { "nodes": [{ "name": stage }] },
        "blockedBy": { "nodes": blockers }
    })
}
