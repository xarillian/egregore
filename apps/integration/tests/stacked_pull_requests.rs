//! The daemon moves a stacked pull request onto the base of the pull request underneath once that one merges, and tells
//! the stacked pull request's agent once, on GitHub and on GitLab, across a daemon restart. The stacked pull request is
//! factory work: the ledger holds its fingerprint, its body carries the marker, and its agent carries the label.

mod support;

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::reconciler::DEFAULT_RECONCILERS;
use egregore_factory_rules::daemon::world::FINGERPRINT_LABEL;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    BranchPullRequest, BranchPullRequestState, CodeForge, IssueId, IssueTracker, LedgerStore, RepoId,
};
use egregore_factory_workflows::daemon::{DaemonDeps, ProjectHandle, ReadPolicy, run_pass_with};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages, written_field,
};

const NOW: u64 = 1_796_385_600;
const MERGE_SHA: &str = "abc123";
const STACKED_BRANCH: &str = "egregore/issue-105";
const RECORDED_BASE: &str = "egregore/issue-87";

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// What the fake forge reports: whether #87 under #105 has merged, which branch #105 targets, the body of #105, and
/// whether another pull request sits open on `egregore/issue-90`, a branch whose pull request lookup fails.
struct Stack {
    underneath_merged: bool,
    stacked_base: String,
    stacked_body: String,
    unreadable_neighbour: Option<u64>,
}

type SharedStack = Arc<Mutex<Stack>>;

fn shared_stack(factory: &Factory) -> SharedStack {
    Arc::new(Mutex::new(Stack {
        underneath_merged: false,
        stacked_base: RECORDED_BASE.to_owned(),
        stacked_body: format!("Closes #105\n\n{}", factory.fingerprint.marker()),
        unreadable_neighbour: None,
    }))
}

fn lock(stack: &SharedStack) -> MutexGuard<'_, Stack> {
    stack.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The request a forge takes to change #105's base, and the JSON pointer to the new base in its body.
struct BaseChange {
    method: &'static str,
    path: &'static str,
    field: &'static str,
}

/// A checkout of `acme/app` with #87's and #105's branches in managed worktrees, and an idle agent carrying #105's
/// fingerprint.
struct Factory {
    repo: TempRepo,
    fingerprint: Fingerprint,
    swarm: egregore_swarm_core::InMemorySwarmState,
    mirrors: egregore_factory_workflows::daemon::InMemoryMirrorStore,
}

impl Factory {
    fn new(prefix: &str, issue: &IssueId) -> TestResult<Self> {
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let repo = TempRepo::new(prefix)?;
        support::write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
        repo.write("README.md", "ok\n")?;
        repo.init_git_with_base("main")?;
        repo.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        repo.git(&["push", "--quiet", "-u", "origin", "main"])?;
        write_fake_hc(&repo.path)?;

        let worktrees = fs::canonicalize(&repo.path)?.join(".agents/worktrees");
        let underneath = worktrees.join("issue-87");
        repo.git(&["worktree", "add", "--quiet", "-b", RECORDED_BASE, &underneath.display().to_string()])?;
        let worktree = worktrees.join("issue-105");
        repo.git(&["worktree", "add", "--quiet", "-b", STACKED_BRANCH, &worktree.display().to_string()])?;

        let repo_id = RepoId::parse("acme/app")?;
        let fingerprint = Fingerprint::mint(&repo_id, issue, "Pull request 105");
        let labels = serde_json::json!({ "egregore.harness": "claude", (FINGERPRINT_LABEL): fingerprint.as_str() });
        let terminals = serde_json::json!({
            "terminals": [{ "address": "t7", "cwd": worktree, "status": "idle", "labels": labels }]
        });
        fs::write(repo.path.join("terminals.json"), terminals.to_string())?;
        let factory = Self {
            repo,
            fingerprint,
            swarm: egregore_swarm_core::InMemorySwarmState::new(),
            mirrors: egregore_factory_workflows::daemon::InMemoryMirrorStore::new(),
        };
        factory.ledger()?.record_fingerprint(&repo_id, issue, &factory.fingerprint)?;
        Ok(factory)
    }

    fn pass<F: CodeForge + IssueTracker>(&self, forge: &F, ledger: &SqliteLedger) -> TestResult {
        self.pass_with(forge, ledger, ReadPolicy::Strict)
    }

    fn pass_with<F: CodeForge + IssueTracker>(
        &self,
        forge: &F,
        ledger: &SqliteLedger,
        policy: ReadPolicy,
    ) -> TestResult {
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n\
             [harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\
             default_model = \"claude-sonnet\"\ndefault_effort = \"high\"\n",
            self.repo.path.display()
        ))?;
        let projects = [ProjectHandle {
            repo: RepoId::parse("acme/app")?,
            path: self.repo.path.clone(),
            config: ProjectConfig::load_from_repo(&self.repo.path)?,
            tracker: forge,
            forge,
        }];
        let launcher = HerdrAdapter::with_bin(
            self.repo.path.join("fake_hc.sh").display().to_string(),
            Duration::from_secs(2),
            Duration::from_millis(20),
        )
        .with_command_builder(support::default_harness_builder());
        let log = daemon_log_in(&self.repo.path)?;
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger,
            runtime_state: &self.swarm,
            mirrors: &self.mirrors,
            specs: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
        };
        run_pass_with(&config, &projects, &deps, &DEFAULT_RECONCILERS, policy, 14, NOW)?;
        Ok(())
    }

    fn ledger(&self) -> TestResult<SqliteLedger> {
        Ok(SqliteLedger::open(&self.repo.path.join("egregore.db"))?)
    }

    fn sends(&self) -> TestResult<Vec<String>> {
        let path = self.repo.path.join("sends.log");
        if !path.exists() {
            return Ok(Vec::new());
        }
        Ok(fs::read_to_string(path)?.lines().map(str::to_owned).collect())
    }

    fn log_messages(&self) -> TestResult<Vec<String>> {
        Ok(logged_messages(&self.repo.path)?)
    }
}

fn write_fake_hc(dir: &Path) -> std::io::Result<()> {
    let shown = dir.display();
    let script = format!(
        r#"#!/usr/bin/env sh
set -eu
cmd=$1
shift
case "$cmd" in
  ls) cat '{shown}/terminals.json' ;;
  send) printf '%s\n' "$*" >> '{shown}/sends.log' ;;
esac
"#
    );
    create_executable_script(dir, "fake_hc.sh", &script)
}

/// Runs four passes: #87 still open, #87 merged, the pass after, and a pass on a reopened ledger standing in for a
/// daemon restart. Only the second changes #105's base or messages its agent.
fn settles_once_across_a_restart<F: CodeForge + IssueTracker>(
    factory: &Factory,
    forge: &F,
    server: &MockServer,
    stack: &SharedStack,
    change: &BaseChange,
) -> TestResult {
    let base_changes = || -> Vec<Option<String>> {
        server
            .requests()
            .iter()
            .filter(|r| r.method == change.method && r.path == change.path)
            .map(|r| written_field(r, change.field))
            .collect()
    };
    let ledger = factory.ledger()?;

    factory.pass(forge, &ledger)?;
    assert_eq!(base_changes(), Vec::<Option<String>>::new(), "nothing settles while #87 is open");
    assert_eq!(factory.sends()?, Vec::<String>::new());

    lock(stack).underneath_merged = true;
    factory.pass(forge, &ledger)?;

    assert_eq!(base_changes(), vec![Some("main".to_owned())]);
    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t7 "), "{}", sends[0]);
    for fact in ["pull request #105", "pull request #87", MERGE_SHA, "now targets `main`"] {
        assert!(sends[0].contains(fact), "{fact} missing from {}", sends[0]);
    }
    let messages = factory.log_messages()?;
    let moved =
        "Moved acme/app pull request #105 from egregore/issue-87 onto main because pull request #87 under it merged.";
    let told =
        format!("Told terminal t7 that acme/app pull request #87 under pull request #105 merged as {MERGE_SHA}.");
    assert_eq!(messages.iter().filter(|m| *m == moved).count(), 1, "{messages:?}");
    assert_eq!(messages.iter().filter(|m| **m == told).count(), 1, "{messages:?}");

    factory.pass(forge, &ledger)?;
    drop(ledger);
    factory.pass(forge, &factory.ledger()?)?;

    assert_eq!(base_changes().len(), 1, "the forge already shows #105 on main");
    assert_eq!(factory.sends()?.len(), 1, "the hand-over key holds across the restart");
    Ok(())
}

fn github_forge(stack: &SharedStack) -> std::io::Result<MockServer> {
    let served = Arc::clone(stack);
    MockServer::github(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?head=acme%3Aegregore%2Fissue-87&") => {
            (200, github_underneath(&lock(&served)).to_string())
        }
        ("GET", p) if p.contains("/pulls?head=acme%3Aegregore%2Fissue-90&") => (502, "{}".to_owned()),
        ("GET", p)
            if p.contains("/pulls?")
                || p.contains("/issues?state=closed")
                || p.contains("/comments?")
                || p.contains("/reviews?") =>
        {
            (200, "[]".to_owned())
        }
        ("PATCH", "/repos/acme/app/pulls/105") => {
            if let Some(base) = written_field(req, "/base") {
                lock(&served).stacked_base = base;
            }
            (200, "{}".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, github_open_pull_requests(&lock(&served)).to_string())
        }
        ("POST", "/graphql") => (200, r#"{"data":{"search":{"nodes":[]}}}"#.to_owned()),
        ("GET", p) if p.contains("/commits/") && p.contains("/statuses") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    }
    })
}

fn github_underneath(stack: &Stack) -> serde_json::Value {
    if stack.underneath_merged {
        serde_json::json!([{ "number": 87, "state": "closed", "merged_at": "2026-12-04T12:00:00Z", "merge_commit_sha": MERGE_SHA, "base": { "ref": "main" } }])
    } else {
        serde_json::json!([{ "number": 87, "state": "open", "merged_at": null, "merge_commit_sha": "test-merge", "base": { "ref": "main" } }])
    }
}

fn github_open_pull_requests(stack: &Stack) -> serde_json::Value {
    let mut nodes = vec![github_open_node(105, STACKED_BRANCH, &stack.stacked_base, &stack.stacked_body)];
    if !stack.underneath_merged {
        nodes.push(github_open_node(87, RECORDED_BASE, "main", ""));
    }
    if let Some(number) = stack.unreadable_neighbour {
        nodes.push(github_open_node(number, &format!("egregore/issue-{number}"), "egregore/issue-90", ""));
    }
    serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": nodes } } } })
}

fn github_open_node(number: u64, head: &str, base: &str, body: &str) -> serde_json::Value {
    serde_json::json!({
        "number": number,
        "title": format!("Pull request {number}"),
        "body": body,
        "headRefOid": format!("sha-{number}"),
        "headRefName": head,
        "baseRefName": base,
        "labels": { "nodes": [] },
        "commits": { "nodes": [{ "commit": { "status": null, "checkSuites": { "nodes": [{
            "status": "COMPLETED",
            "conclusion": "SUCCESS",
            "createdAt": "2026-12-04T11:00:00Z",
            "updatedAt": "2026-12-04T11:00:00Z",
            "workflowRun": { "url": format!("https://ci.example/{number}"), "workflow": { "name": "CI" } }
        }] } } }] }
    })
}

fn gitlab_forge(stack: &SharedStack) -> std::io::Result<MockServer> {
    let served = Arc::clone(stack);
    let pipeline = serde_json::json!([{ "status": "success", "web_url": "https://gitlab.example/p/1", "created_at": "2026-12-04T00:00:00Z" }]);
    MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", p) if p.contains("/pipelines?") => (200, pipeline.to_string()),
        ("GET", "/projects/acme%2Fapp/merge_requests?state=opened&per_page=50&with_merge_status_recheck=true") => {
            (200, gitlab_open_merge_requests(&lock(&served)).to_string())
        }
        ("GET", p) if p.contains("/merge_requests?source_branch=egregore%2Fissue-87&") => {
            (200, gitlab_underneath(&lock(&served)).to_string())
        }
        ("PUT", "/projects/acme%2Fapp/merge_requests/105") => {
            if let Some(base) = written_field(req, "/target_branch") {
                lock(&served).stacked_base = base;
            }
            (200, "{}".to_owned())
        }
        ("GET", p)
            if p.contains("/issues?")
                || p.contains("/merge_requests?")
                || p.contains("/statuses")
                || p.contains("/notes?")
                || p.contains("/discussions?") =>
        {
            (200, "[]".to_owned())
        }
        _ => (404, "{}".to_owned()),
    })
}

fn gitlab_open_merge_requests(stack: &Stack) -> serde_json::Value {
    let open = |iid: u64, source: &str, target: &str, body: &str| serde_json::json!({ "iid": iid, "title": format!("Merge request {iid}"), "description": body, "sha": format!("sha-{iid}"), "source_branch": source, "target_branch": target, "labels": [] });
    let mut mrs = vec![open(105, STACKED_BRANCH, &stack.stacked_base, &stack.stacked_body)];
    if !stack.underneath_merged {
        mrs.push(open(87, RECORDED_BASE, "main", ""));
    }
    serde_json::Value::Array(mrs)
}

fn gitlab_underneath(stack: &Stack) -> serde_json::Value {
    if stack.underneath_merged {
        serde_json::json!([{ "iid": 87, "state": "merged", "target_branch": "main", "merge_commit_sha": MERGE_SHA, "sha": "sha-87" }])
    } else {
        serde_json::json!([{ "iid": 87, "state": "opened", "target_branch": "main", "sha": "sha-87" }])
    }
}

#[test]
fn github_moves_a_stacked_pull_request_onto_main_and_tells_its_agent_once_when_the_one_underneath_merges() -> TestResult
{
    let factory = Factory::new("stack-github", &IssueId::GitHub(105))?;
    let stack = shared_stack(&factory);
    let server = github_forge(&stack)?;
    let repo = RepoId::parse("acme/app")?;
    let forge = GitHubAdapter::with_urls(repo, &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let change = BaseChange { method: "PATCH", path: "/repos/acme/app/pulls/105", field: "/base" };

    settles_once_across_a_restart(&factory, &forge, &server, &stack, &change)
}

#[test]
fn gitlab_moves_a_stacked_merge_request_onto_main_and_tells_its_agent_once_when_the_one_underneath_merges() -> TestResult
{
    // The fixture's manifest keeps the default GitHub tracker, so the issue the ledger keys lives there.
    let factory = Factory::new("stack-gitlab", &IssueId::GitHub(105))?;
    let stack = shared_stack(&factory);
    let server = gitlab_forge(&stack)?;
    let forge = GitLabAdapter::with_api_base(RepoId::parse("acme/app")?, &server.base_url, "gl-tok");
    let change = BaseChange { method: "PUT", path: "/projects/acme%2Fapp/merge_requests/105", field: "/target_branch" };

    settles_once_across_a_restart(&factory, &forge, &server, &stack, &change)
}

#[test]
fn a_stacked_pull_request_settles_while_another_ones_base_cannot_be_read() -> TestResult {
    let factory = Factory::new("stack-unreadable", &IssueId::GitHub(105))?;
    let stack = shared_stack(&factory);
    {
        let mut stack = lock(&stack);
        stack.underneath_merged = true;
        stack.unreadable_neighbour = Some(110);
    }
    let server = github_forge(&stack)?;
    let repo = RepoId::parse("acme/app")?;
    let forge = GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let ledger = factory.ledger()?;
    ledger.record_stacked_base(&repo, 105, RECORDED_BASE, NOW)?;
    ledger.record_stacked_base(&repo, 110, "egregore/issue-90", NOW)?;

    factory.pass_with(&forge, &ledger, ReadPolicy::BestEffort)?;

    assert_eq!(lock(&stack).stacked_base, "main");
    assert_eq!(factory.sends()?.len(), 1);
    Ok(())
}

#[test]
fn github_reports_the_open_pull_request_for_a_branch_over_newer_closed_ones() -> TestResult {
    let server = MockServer::github(|req| {
        match req.path.as_str() {
        "/repos/acme/app/pulls?head=acme%3Areopened&state=all&per_page=10" => (
            200,
            serde_json::json!([
                { "number": 9, "state": "closed", "merged_at": null, "merge_commit_sha": null, "base": { "ref": "main" } },
                { "number": 4, "state": "open", "merged_at": null, "merge_commit_sha": "test-merge", "base": { "ref": "dev" } }
            ])
            .to_string(),
        ),
        "/repos/acme/app/pulls?head=acme%3Amerged&state=all&per_page=10" => (
            200,
            serde_json::json!([
                { "number": 8, "state": "closed", "merged_at": "2026-12-04T12:00:00Z", "merge_commit_sha": MERGE_SHA, "base": { "ref": "main" } },
                { "number": 3, "state": "closed", "merged_at": null, "merge_commit_sha": null, "base": { "ref": "main" } }
            ])
            .to_string(),
        ),
        _ => (200, "[]".to_owned()),
    }
    })?;
    let repo = RepoId::parse("acme/app")?;
    let forge = GitHubAdapter::with_urls(repo, &server.base_url, format!("{}/graphql", server.base_url), "tok");

    let reopened = forge.pull_request_for_branch("reopened")?;
    let merged = forge.pull_request_for_branch("merged")?;
    let missing = forge.pull_request_for_branch("nothing")?;

    assert_eq!(
        reopened,
        Some(BranchPullRequest { number: 4, base_ref: "dev".to_owned(), state: BranchPullRequestState::Open })
    );
    let merged_state = BranchPullRequestState::Merged { merge_commit_sha: MERGE_SHA.to_owned() };
    assert_eq!(merged, Some(BranchPullRequest { number: 8, base_ref: "main".to_owned(), state: merged_state }));
    assert_eq!(missing, None);
    Ok(())
}

#[test]
fn gitlab_falls_back_to_the_squash_commit_then_the_head_for_a_merge_request_merged_without_a_merge_commit() -> TestResult
{
    let server = MockServer::start(|req| {
        let merged = |extra: serde_json::Value| {
            let mut mr =
                serde_json::json!({ "iid": 87, "state": "merged", "target_branch": "main", "sha": "head-sha" });
            if let (Some(mr), Some(extra)) = (mr.as_object_mut(), extra.as_object()) {
                mr.extend(extra.clone());
            }
            (200, serde_json::json!([mr]).to_string())
        };
        match req.path.as_str() {
            p if p.contains("source_branch=squashed&") => {
                merged(serde_json::json!({ "squash_commit_sha": "squash-sha" }))
            }
            p if p.contains("source_branch=fast-forward&") => merged(serde_json::json!({ "merge_commit_sha": null })),
            _ => (200, "[]".to_owned()),
        }
    })?;
    let forge = GitLabAdapter::with_api_base(RepoId::parse("acme/app")?, &server.base_url, "gl-tok");

    let sha = |branch: &str| -> TestResult<Option<String>> {
        Ok(forge.pull_request_for_branch(branch)?.and_then(|pr| match pr.state {
            BranchPullRequestState::Merged { merge_commit_sha } => Some(merge_commit_sha),
            BranchPullRequestState::Open | BranchPullRequestState::Closed => None,
        }))
    };

    assert_eq!(sha("squashed")?.as_deref(), Some("squash-sha"));
    assert_eq!(sha("fast-forward")?.as_deref(), Some("head-sha"));
    Ok(())
}
