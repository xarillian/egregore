//! The daemon pass reads one snapshot, lets each watcher decide from it, and applies what they decide once per event.

mod support;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::herdr::HerdrAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::daemon::action::Action;
use egregore_domain::daemon::snapshot::Snapshot;
use egregore_domain::daemon::watchers::{DEFAULT_WATCHERS, Watcher};
use egregore_domain::error::Result;
use egregore_domain::ports::{LedgerStore, RepoId};
use egregore_engine::daemon::{DaemonDeps, PassSummary, ProjectHandle, run_pass_with};
use support::{
    ClassifierSet, MockServer, RecordedRequest, TempRepo, create_executable_script, daemon_log_in, stamped_lines,
    write_standard_classifiers,
};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

const PROJECTS: [&str; 2] = ["acme/one", "acme/two"];
const NOW: u64 = 1_796_385_600;

/// Issues each project has claimed, which the fake tracker reports as in progress from then on.
type Claims = Arc<Mutex<BTreeSet<(String, u64)>>>;

/// Two projects that each queue issues #5 and #6, a fake GitHub whose claims on `acme/one` fail while
/// `fail_claims` is set, and a fake `hc` that records each launch.
struct Factory {
    dir: TempRepo,
    repos: Vec<TempRepo>,
    _origins: Vec<TempRepo>,
    github: MockServer,
    fail_claims: Arc<AtomicBool>,
}

impl Factory {
    fn new(prefix: &str) -> TestResult<Self> {
        let dir = TempRepo::new(prefix)?;
        create_executable_script(
            &dir.path,
            "fake_hc.sh",
            r#"#!/usr/bin/env sh
case "$1" in
  ls) echo '{"terminals":[]}' ;;
  run) printf '%s
' "$*" >> "$(dirname "$0")/launches" ;;
  get) echo '{"address":"t1","parent":null,"status":{"state":"working","msg":"active"},"labels":{}}' ;;
esac
"#,
        )?;
        let (mut repos, mut origins) = (Vec::new(), Vec::new());
        for slug in PROJECTS {
            let origin = TempRepo::new(&format!("{prefix}-origin"))?;
            origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
            let repo = TempRepo::new(&format!("{prefix}-{}", slug.replace('/', "-")))?;
            write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
            repo.init_git_with_base("main")?;
            repo.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
            repo.git(&["push", "--quiet", "-u", "origin", "main"])?;
            repos.push(repo);
            origins.push(origin);
        }
        let fail_claims = Arc::new(AtomicBool::new(false));
        let github = fake_github(Arc::clone(&fail_claims))?;
        Ok(Self { dir, repos, _origins: origins, github, fail_claims })
    }

    fn config(&self) -> TestResult<DaemonConfig> {
        let mut toml = String::new();
        for (slug, repo) in PROJECTS.iter().zip(&self.repos) {
            toml.push_str(&format!("[[projects]]\nrepo = \"{slug}\"\npath = \"{}\"\n\n", repo.path.display()));
        }
        toml.push_str("[[harnesses]]\nname = \"claude\"\ndaytime_slots = 4\nnighttime_slots = 4\n");
        Ok(DaemonConfig::parse(&toml)?)
    }

    fn ledger(&self) -> Result<SqliteLedger> {
        SqliteLedger::open(&self.dir.path.join("ledger.db"))
    }

    fn launches(&self) -> TestResult<Vec<String>> {
        let recorded = std::fs::read_to_string(self.dir.path.join("launches"))?;
        Ok(recorded.lines().filter(|line| line.starts_with("run ")).map(str::to_owned).collect())
    }

    fn log_messages(&self) -> TestResult<Vec<String>> {
        let stdout = std::fs::read_to_string(self.dir.path.join("stdout"))?;
        Ok(stamped_lines(&stdout).into_iter().map(|(_, message)| message).collect())
    }

    /// Runs one pass with `watchers` and a ledger opened afresh, as a restarted daemon would.
    fn pass(&self, watchers: &[&dyn Watcher], now: u64) -> TestResult<PassSummary> {
        let forges: Vec<GitHubAdapter> = PROJECTS
            .iter()
            .map(|slug| {
                let repo = RepoId::parse(slug)?;
                let graphql = format!("{}/graphql", self.github.base_url);
                Ok(GitHubAdapter::with_urls(repo, &self.github.base_url, graphql, "tok"))
            })
            .collect::<Result<_>>()?;
        let projects = forges
            .iter()
            .zip(PROJECTS.iter().zip(&self.repos))
            .map(|(forge, (slug, repo))| {
                Ok(ProjectHandle {
                    repo: RepoId::parse(slug)?,
                    path: repo.path.clone(),
                    config: ProjectConfig::load_from_repo(&repo.path)?,
                    tracker: forge,
                    forge,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let launcher = HerdrAdapter::with_bin(
            self.dir.path.join("fake_hc.sh").display().to_string(),
            Duration::from_secs(2),
            Duration::from_millis(20),
        );
        let ledger = self.ledger()?;
        let log = daemon_log_in(&self.dir.path)?;
        let deps = DaemonDeps { worktrees: &LocalWorktreeManager, launcher: &launcher, ledger: &ledger, log: &log };
        Ok(run_pass_with(&self.config()?, &projects, &deps, watchers, 14, now)?)
    }
}

fn fake_github(fail_claims: Arc<AtomicBool>) -> std::io::Result<MockServer> {
    let claims: Claims = Arc::default();
    MockServer::start(move |req| route(req, &fail_claims, &claims))
}

fn route(req: &RecordedRequest, fail_claims: &AtomicBool, claims: &Claims) -> (u16, String) {
    let path = req.path.as_str();
    match req.method.as_str() {
        "GET" if path.contains("/actions/runs?branch=main") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        "GET" if path.contains("/pulls?") || path.contains("/issues/comments?") || path.contains("/issues?state=closed") => {
            (200, "[]".to_owned())
        }
        "POST" if path == "/graphql" => (200, issues_for(req, claims)),
        "DELETE" if path.contains("/labels/egregore%3Aimplementation") => {
            if path.starts_with("/repos/acme/one/") && fail_claims.load(Ordering::SeqCst) {
                return (500, r#"{"message":"Server Error"}"#.to_owned());
            }
            if let Some((repo, number)) = claimed_issue(path)
                && let Ok(mut claimed) = claims.lock()
            {
                claimed.insert((repo, number));
            }
            (204, String::new())
        }
        "POST" if path.ends_with("/labels") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    }
}

/// Reads `(owner/name, number)` out of `/repos/owner/name/issues/5/labels/...`.
fn claimed_issue(path: &str) -> Option<(String, u64)> {
    let mut parts = path.trim_start_matches("/repos/").split('/');
    let (owner, name, _issues, number) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    Some((format!("{owner}/{name}"), number.parse().ok()?))
}

fn issues_for(req: &RecordedRequest, claims: &Claims) -> String {
    let variables = serde_json::from_str::<serde_json::Value>(&req.body).map(|body| body["variables"].clone());
    let repo = variables.map(|v| format!("{}/{}", v["owner"].as_str().unwrap_or(""), v["name"].as_str().unwrap_or("")));
    let claimed = claims.lock().map_or_else(|poisoned| poisoned.into_inner().clone(), |claimed| claimed.clone());
    let node = |number: u64, created_at: &str| {
        let stage = match &repo {
            Ok(repo) if claimed.contains(&(repo.clone(), number)) => "egregore:in-progress",
            _ => "egregore:implementation",
        };
        serde_json::json!({
            "number": number,
            "title": format!("Issue {number}"),
            "createdAt": created_at,
            "issueType": { "name": "Feature" },
            "labels": { "nodes": [{ "name": stage }] },
            "blockedBy": { "nodes": [] }
        })
    };
    serde_json::json!({ "data": { "repository": { "issues": { "nodes": [
        node(5, "2026-12-01T00:00:00Z"),
        node(6, "2026-12-02T00:00:00Z")
    ] } } } })
    .to_string()
}

fn launched(summary: &PassSummary) -> Vec<String> {
    summary.launched.iter().map(|plan| format!("{}{}", plan.issue.repo, plan.issue.issue_id)).collect()
}

fn launches_of(launches: &[String], repo: &str, issue: u64) -> usize {
    let (repo_label, issue_label) = (format!("egregore.repo={repo}"), format!("egregore.issue=#{issue} "));
    launches.iter().filter(|line| line.contains(&repo_label) && line.contains(&issue_label)).count()
}

#[test]
fn a_failed_claim_skips_the_rest_of_dispatch_for_that_project_while_the_other_project_dispatches() -> TestResult {
    let factory = Factory::new("watchers-skip")?;
    factory.fail_claims.store(true, Ordering::SeqCst);

    let summary = factory.pass(&DEFAULT_WATCHERS, NOW)?;

    assert_eq!(launched(&summary), ["acme/one#5", "acme/two#5", "acme/two#6"]);
    let messages = factory.log_messages()?;
    let skipped: Vec<&String> = messages.iter().filter(|m| m.starts_with("Skipping")).collect();
    assert_eq!(skipped.len(), 1, "{messages:#?}");
    assert!(skipped[0].starts_with("Skipping dispatch for acme/one this pass: claim issue failed:"), "{messages:#?}");
    assert!(messages.iter().any(|m| m.starts_with("Relabelled acme/two#6")), "{messages:#?}");
    Ok(())
}

#[test]
fn after_a_restart_the_daemon_claims_a_launched_issue_without_launching_it_again() -> TestResult {
    let factory = Factory::new("watchers-restart")?;
    factory.fail_claims.store(true, Ordering::SeqCst);
    factory.pass(&DEFAULT_WATCHERS, NOW)?;
    factory.fail_claims.store(false, Ordering::SeqCst);

    let second = factory.pass(&DEFAULT_WATCHERS, NOW + 300)?;

    assert_eq!(launched(&second), ["acme/one#6"]);
    let launches = factory.launches()?;
    assert_eq!(launches_of(&launches, "acme/one", 5), 1, "{launches:#?}");
    assert_eq!(launches_of(&launches, "acme/two", 5), 1, "{launches:#?}");
    assert_eq!(launches.len(), 4, "{launches:#?}");
    let messages = factory.log_messages()?;
    assert!(
        messages
            .iter()
            .any(|m| m == "Relabelled acme/one#5: removed egregore:implementation, added egregore:in-progress."),
        "{messages:#?}"
    );
    let ledger = factory.ledger()?;
    assert_eq!(ledger.count_actions("claim", "acme/one #5")?, 1);
    Ok(())
}

/// Watcher that only counts the issues the snapshot holds.
#[derive(Debug, Default)]
struct IssueCounter {
    seen: Cell<usize>,
}

impl Watcher for IssueCounter {
    fn name(&self) -> &'static str {
        "issue counter"
    }

    fn watch(&self, _config: &DaemonConfig, snapshot: &Snapshot, _ledger: &dyn LedgerStore) -> Result<Vec<Action>> {
        self.seen.set(snapshot.projects.iter().map(|project| project.issues.len()).sum());
        Ok(Vec::new())
    }
}

#[test]
fn a_watcher_that_only_reads_the_snapshot_adds_no_forge_calls() -> TestResult {
    let (plain, probed) = (Factory::new("watchers-plain")?, Factory::new("watchers-probed")?);
    let counter = IssueCounter::default();
    let [release, cleanup, repair, dispatch] = DEFAULT_WATCHERS;

    plain.pass(&DEFAULT_WATCHERS, NOW)?;
    probed.pass(&[release, cleanup, repair, &counter, dispatch], NOW)?;

    let calls = |factory: &Factory| -> Vec<String> {
        factory.github.requests().into_iter().map(|r| format!("{} {}", r.method, r.path)).collect()
    };
    assert_eq!(counter.seen.get(), 4);
    assert_eq!(calls(&probed), calls(&plain));
    Ok(())
}
