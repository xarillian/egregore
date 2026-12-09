//! The daemon logs each failed triage workflow run on a tracked issue or pull request once.

mod support;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::gitlab::GitLabAdapter;
use egregore_adapters::herdr::HerdrAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::ports::{CodeForge, IssueTracker, RepoId};
use egregore_engine::daemon::{DaemonDeps, ProjectHandle, ReadPolicy, run_pass, run_pass_with};
use support::{ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const PR_HEAD: &str = "sha-151";
const ISSUE_TITLE: &str = "Log failed triage workflow runs in the daemon log";
const FORGE_ERROR: &str = "Error: Code forge error: GraphQL errors: Resource not accessible by integration";

/// Failed runs the fake forge lists, shared with the mock server.
type Runs = Arc<Mutex<Vec<serde_json::Value>>>;

/// A project with open pull request #151, whose head passed review triage, and issue #162 waiting in triage.
struct Factory {
    repo: TempRepo,
    runs: Runs,
    github: MockServer,
}

impl Factory {
    fn new(prefix: &str) -> TestResult<Self> {
        let repo = TempRepo::new(prefix)?;
        support::write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
        repo.init_git_with_base("main")?;
        write_fake_hc(&repo.path)?;
        let runs: Runs = Arc::new(Mutex::new(Vec::new()));
        let github = github_with_runs(Arc::clone(&runs))?;
        Ok(Self { repo, runs, github })
    }

    fn list_runs(&self, runs: Vec<serde_json::Value>) {
        match self.runs.lock() {
            Ok(mut guard) => *guard = runs,
            Err(poisoned) => *poisoned.into_inner() = runs,
        }
    }

    /// Runs one daemon pass on a freshly opened ledger file, as a restarted daemon would.
    fn pass(&self) -> TestResult {
        let ledger = SqliteLedger::open(&self.repo.path.join("egregore.db"))?;
        let forge = GitHubAdapter::with_urls(
            RepoId::parse("acme/app")?,
            &self.github.base_url,
            format!("{}/graphql", self.github.base_url),
            "tok",
        );
        let launcher = fake_launcher(&self.repo.path);
        let log = daemon_log_in(&self.repo.path)?;
        let deps = DaemonDeps { worktrees: &LocalWorktreeManager, launcher: &launcher, ledger: &ledger, log: &log };
        run_pass(&daemon_config(&self.repo.path)?, &[project(&self.repo.path, &forge, &forge)?], &deps, 14, NOW)?;
        Ok(())
    }

    /// Returns the logged lines that report a failed triage run.
    fn run_lines(&self) -> TestResult<Vec<String>> {
        Ok(logged_messages(&self.repo.path)?.into_iter().filter(|line| line.contains(" triage on acme/app")).collect())
    }

    fn requested(&self, path: &str) -> bool {
        self.github.requests().iter().any(|request| request.path == path)
    }
}

const NOW: u64 = 1_796_385_600;
/// Run whose jobs the fake forge fails to list.
const UNREADABLE_RUN: u64 = 9;

fn daemon_config(path: &Path) -> TestResult<DaemonConfig> {
    Ok(DaemonConfig::parse(&format!(
        "[[projects]]\nrepo = \"acme/app\"\npath = \"{}\"\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\n\
         nighttime_slots = 1\n",
        path.display()
    ))?)
}

fn project<'a>(path: &Path, tracker: &'a dyn IssueTracker, forge: &'a dyn CodeForge) -> TestResult<ProjectHandle<'a>> {
    Ok(ProjectHandle {
        repo: RepoId::parse("acme/app")?,
        path: path.to_path_buf(),
        config: ProjectConfig::load_from_repo(path)?,
        tracker,
        forge,
    })
}

fn fake_launcher(dir: &Path) -> HerdrAdapter {
    HerdrAdapter::with_bin(
        dir.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    )
}

fn write_fake_hc(dir: &Path) -> std::io::Result<()> {
    let script = r#"#!/usr/bin/env sh
set -eu
case "$1" in
  ls) echo '{"terminals":[]}' ;;
  run) exit 1 ;;
esac
"#;
    create_executable_script(dir, "fake_hc.sh", script)
}

fn run_url(id: u64) -> String {
    format!("https://github.com/acme/app/actions/runs/{id}")
}

/// A run of the Egregore workflow as GitHub lists it.
fn run(id: u64, event: &str, head_sha: &str, conclusion: &str) -> serde_json::Value {
    let display_title = if event == "issues" { ISSUE_TITLE } else { "CI" };
    serde_json::json!({
        "id": id,
        "html_url": run_url(id),
        "head_sha": head_sha,
        "event": event,
        "display_title": display_title,
        "conclusion": conclusion,
        "pull_requests": [],
    })
}

fn github_with_runs(runs: Runs) -> std::io::Result<MockServer> {
    MockServer::start(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", "/repos/acme/app/actions/workflows/egregore.yml/runs?status=failure&per_page=100") => {
            let listed = match runs.lock() {
                Ok(guard) => guard.clone(),
                Err(poisoned) => poisoned.into_inner().clone(),
            };
            (200, serde_json::json!({ "workflow_runs": listed }).to_string())
        }
        ("GET", p) if p.starts_with("/repos/acme/app/actions/runs/") && p.ends_with("/jobs") => {
            let run_id = p.trim_start_matches("/repos/acme/app/actions/runs/").trim_end_matches("/jobs");
            match run_id.parse::<u64>() {
                Ok(UNREADABLE_RUN) | Err(_) => (500, r#"{"message":"outage"}"#.to_owned()),
                Ok(id) => {
                    let jobs = [
                        serde_json::json!({ "id": 1, "conclusion": "skipped" }),
                        serde_json::json!({ "id": id * 10, "conclusion": "failure" }),
                    ];
                    (200, serde_json::json!({ "jobs": jobs }).to_string())
                }
            }
        }
        ("GET", "/repos/acme/app/actions/jobs/481592871680/logs") => (
            200,
            format!("2026-12-08T20:56:20.1000000Z Posting the verdict\n2026-12-08T20:56:22.7490096Z {FORGE_ERROR}\n"),
        ),
        ("GET", "/repos/acme/app/actions/jobs/481592870010/logs") => {
            (200, "2026-12-08T20:40:02.0000000Z \u{1b}[31mError: max_tokens_exceeded\u{1b}[0m\n".to_owned())
        }
        ("GET", p) if p.contains("/pulls?head=") => (200, "[]".to_owned()),
        ("GET", p)
            if p.contains("/pulls?state=closed")
                || p.contains("/issues?state=closed")
                || p.contains("/issues/comments?since=")
                || p.contains("/pulls/comments?since=") =>
        {
            (200, "[]".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (200, pull_request_151().to_string()),
        ("POST", "/graphql") => (
            200,
            serde_json::json!({ "data": { "repository": { "issues": { "nodes": [{
                "number": 162,
                "title": ISSUE_TITLE,
                "createdAt": "2026-12-08T00:00:00Z",
                "issueType": null,
                "labels": { "nodes": [{ "name": "egregore:triage" }] },
                "blockedBy": { "nodes": [] }
            }] } } } })
            .to_string(),
        ),
        _ => (404, "{}".to_owned()),
    }
    })
}

/// Pull request #151, whose head carries a passing `Review triage` status and no CI yet.
fn pull_request_151() -> serde_json::Value {
    serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": [{
        "number": 151,
        "title": "Fix 150",
        "headRefOid": PR_HEAD,
        "headRefName": "egregore/issue-150",
        "baseRefName": "main",
        "labels": { "nodes": [] },
        "commits": { "nodes": [{ "commit": {
            "status": { "contexts": [{
                "context": "Review triage",
                "state": "SUCCESS",
                "description": "May merge on its own",
                "creator": { "__typename": "Bot", "login": "github-actions" }
            }] },
            "checkSuites": { "nodes": [] }
        } }] }
    }] } } } })
}

#[test]
fn a_failed_review_triage_run_after_a_passing_status_says_the_verdict_may_not_have_taken_effect() -> TestResult {
    let factory = Factory::new("failed-review-triage")?;
    factory.list_runs(vec![run(48_159_287_168, "workflow_run", PR_HEAD, "failure")]);

    factory.pass()?;

    assert_eq!(
        factory.run_lines()?,
        vec![format!(
            "Review triage on acme/app pull request #151 failed in {}: {FORGE_ERROR}. The Review triage status on this \
             head (success: May merge on its own) may not have taken full effect.",
            run_url(48_159_287_168)
        )]
    );
    Ok(())
}

#[test]
fn a_failed_issue_triage_run_names_the_issue_with_its_title() -> TestResult {
    let factory = Factory::new("failed-issue-triage")?;
    factory.list_runs(vec![run(48_159_287_001, "issues", "sha-main", "failure")]);

    factory.pass()?;

    assert_eq!(
        factory.run_lines()?,
        vec![format!(
            "Issue triage on acme/app#162 failed in {}: Error: max_tokens_exceeded.",
            run_url(48_159_287_001)
        )]
    );
    Ok(())
}

#[test]
fn a_run_that_succeeded_logs_no_line() -> TestResult {
    let factory = Factory::new("succeeded-triage")?;
    factory.list_runs(vec![run(48_159_287_168, "workflow_run", PR_HEAD, "success")]);

    factory.pass()?;

    assert_eq!(factory.run_lines()?, Vec::<String>::new());
    assert!(!factory.requested("/repos/acme/app/actions/runs/48159287168/jobs"), "a succeeded run's log is not read");
    Ok(())
}

#[test]
fn a_run_logged_in_an_earlier_pass_logs_no_second_line() -> TestResult {
    let factory = Factory::new("triage-run-once")?;
    factory.list_runs(vec![run(48_159_287_168, "workflow_run", PR_HEAD, "failure")]);

    factory.pass()?;
    factory.pass()?;

    assert_eq!(factory.run_lines()?.len(), 1, "{:?}", factory.run_lines()?);
    Ok(())
}

#[test]
fn a_run_on_an_untracked_head_logs_no_line_until_it_matches_a_pull_request() -> TestResult {
    let factory = Factory::new("untracked-triage-run")?;
    factory.list_runs(vec![run(7, "pull_request_target", "sha-elsewhere", "failure")]);

    factory.pass()?;
    assert_eq!(factory.run_lines()?, Vec::<String>::new());

    let mut linked = run(7, "pull_request_review", "sha-elsewhere", "failure");
    linked["pull_requests"] = serde_json::json!([{ "number": 151 }]);
    factory.list_runs(vec![linked]);
    factory.pass()?;

    assert_eq!(
        factory.run_lines()?,
        vec![format!("Review triage on acme/app pull request #151 failed in {}.", run_url(7))],
        "a run left unrecorded is matched again, and the status on another head is not its verdict"
    );
    Ok(())
}

#[test]
fn a_run_whose_log_cannot_be_read_is_still_logged_once() -> TestResult {
    let factory = Factory::new("unreadable-triage-log")?;
    factory.list_runs(vec![run(UNREADABLE_RUN, "workflow_run", PR_HEAD, "failure")]);

    factory.pass()?;
    factory.pass()?;

    let lines = logged_messages(&factory.repo.path)?;
    let run_lines = factory.run_lines()?;
    assert_eq!(run_lines.len(), 1, "{run_lines:?}");
    assert!(
        run_lines[0].starts_with(&format!(
            "Review triage on acme/app pull request #151 failed in {}. ",
            run_url(UNREADABLE_RUN)
        ))
    );
    assert_eq!(lines.iter().filter(|line| line.starts_with("read triage run log failed for acme/app")).count(), 1);
    Ok(())
}

#[test]
fn a_gitlab_project_says_once_that_its_failed_triage_runs_are_not_reported() -> TestResult {
    let repo = TempRepo::new("gitlab-triage-runs")?;
    support::write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
    repo.write(
        ".agents/egregore.toml",
        "default_branch = \"main\"\n\n[forge]\nkind = \"gitlab\"\n\n[tracker]\nkind = \"gitlab\"\n",
    )?;
    repo.init_git_with_base("main")?;
    write_fake_hc(&repo.path)?;
    let gitlab = MockServer::start(|_| (404, "{}".to_owned()))?;
    let adapter = GitLabAdapter::with_api_base(RepoId::parse("acme/app")?, &gitlab.base_url, "gl-tok");
    let launcher = fake_launcher(&repo.path);
    let config = daemon_config(&repo.path)?;
    let projects = [project(&repo.path, &adapter, &adapter)?];

    for _ in 0..2 {
        let ledger = SqliteLedger::open(&repo.path.join("egregore.db"))?;
        let log = daemon_log_in(&repo.path)?;
        let deps = DaemonDeps { worktrees: &LocalWorktreeManager, launcher: &launcher, ledger: &ledger, log: &log };
        run_pass_with(&config, &projects, &deps, &[], ReadPolicy::BestEffort, 14, NOW)?;
    }

    let unsupported: Vec<String> =
        logged_messages(&repo.path)?.into_iter().filter(|line| line.contains("failed triage runs")).collect();
    assert_eq!(unsupported, vec!["acme/app is on GitLab, where the daemon does not report failed triage runs."]);
    Ok(())
}
