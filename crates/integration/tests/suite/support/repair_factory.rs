//! A checkout of `acme/app` whose open pull requests need repairs, a fake `hc` that records launches and messages, and
//! GitHub and GitLab fakes whose tracker answers the pickup filter.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{CiConfig, ProjectConfig};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::world::FINGERPRINT_LABEL;
use egregore_factory_rules::fingerprint::{Fingerprint, with_marker};
use egregore_factory_rules::ports::{
    CodeForge, IssueId, IssueTracker, LedgerStore, PullRequestOrigin, RepoId, WorktreeManager,
};
use egregore_factory_rules::triage::review_rules::REVIEW_TRIAGE;
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, PassSummary, ProjectHandle, ReadPolicy, run_pass};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

use super::pickup_fakes::{self, FakeIssue};
use super::{
    ClassifierSet, MockServer, TempRepo, TestResult, create_executable_script, daemon_log_in, github_status_reply,
    logged_messages, recorded,
};

pub(crate) const NOW: u64 = 1_796_385_600;
const FAILED_AT: &str = "2026-12-04T11:40:00Z";
pub(crate) const HEAD_SHA: &str = "sha-red-ci";
/// Why review triage holds a head, as the `Review triage` status on GitLab says it.
pub(crate) const HOLD: &str = "Classifier held diff";
pub(crate) const RUN_URL: &str = "https://github.com/acme/app/actions/runs/47";

/// A live terminal the fake `hc` lists: its address, working directory, agent status, and the fingerprint it carries.
pub(crate) type Terminal<'a> = (&'a str, &'a Path, &'a str, Option<&'a Fingerprint>);

#[derive(Clone, Copy)]
pub(crate) enum Forge {
    GitHub,
    GitLab,
}

#[derive(Clone, Copy)]
enum JobLogs {
    Served,
    Failing,
}

/// What an open pull request needs repaired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fault {
    Nothing,
    FailedCi,
    Conflict,
}

/// An open pull request the fake forge lists.
#[derive(Debug, Clone)]
pub(crate) struct ServedPullRequest {
    pub(crate) number: u64,
    pub(crate) head_ref: String,
    pub(crate) body: String,
    pub(crate) fault: Fault,
    pub(crate) origin: PullRequestOrigin,
}

impl ServedPullRequest {
    pub(crate) fn new(number: u64, head_ref: &str, body: &str, fault: Fault) -> Self {
        Self {
            number,
            head_ref: head_ref.to_owned(),
            body: body.to_owned(),
            fault,
            origin: PullRequestOrigin::SameRepository,
        }
    }
}

/// How the fake tracker answers which issues pass `[pickup]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FilterQuery {
    Answers,
    Fails,
}

/// What the fake forge and its tracker hold. A test changes it between passes.
struct Served {
    main_tip: String,
    pull_requests: Vec<ServedPullRequest>,
    issues: Vec<FakeIssue>,
    filter_query: FilterQuery,
    job_logs: JobLogs,
    /// The jobs and commit statuses that failed the pipeline of every GitLab merge request.
    failed_jobs: Vec<&'static str>,
}

type SharedServed = Arc<Mutex<Served>>;

fn lock(served: &SharedServed) -> MutexGuard<'_, Served> {
    served.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A checkout of `acme/app` whose `[pickup]` takes issues labelled `agent`, with open pull requests that need repairs.
pub(crate) struct Factory {
    _origin: TempRepo,
    pub(crate) repo: TempRepo,
    pub(crate) main_checkout: PathBuf,
    forge: Forge,
    server: MockServer,
    served: SharedServed,
}

/// Returns the fingerprint egregore mints for issue `number` of acme/app.
pub(crate) fn minted(number: u64) -> TestResult<Fingerprint> {
    Ok(Fingerprint::mint(&RepoId::parse("acme/app")?, &IssueId::GitHub(number), &format!("Fix #{number}")))
}

impl Factory {
    /// Builds acme/app on GitHub with pull request `pr_number` red on `head_ref`, its body `body`.
    pub(crate) fn new(prefix: &str, pr_number: u64, head_ref: &str, body: &str) -> TestResult<Self> {
        Self::on(Forge::GitHub, prefix, pr_number, head_ref, body)
    }

    pub(crate) fn on(forge: Forge, prefix: &str, pr_number: u64, head_ref: &str, body: &str) -> TestResult<Self> {
        let red = ServedPullRequest::new(pr_number, head_ref, body, Fault::FailedCi);
        Self::serving(forge, prefix, vec![red], Vec::new())
    }

    /// Builds acme/app on `forge` with `pull_requests` open and `issues` in its tracker.
    pub(crate) fn serving(
        forge: Forge,
        prefix: &str,
        pull_requests: Vec<ServedPullRequest>,
        issues: Vec<FakeIssue>,
    ) -> TestResult<Self> {
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;

        let repo = TempRepo::new(prefix)?;
        super::write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
        if let Forge::GitLab = forge {
            repo.write(
                ".agents/egregore.toml",
                "default_branch = \"main\"\nverify_cmd = [\"cargo\", \"test\"]\n\n[forge]\nkind = \"gitlab\"\n\n\
                 [tracker]\nkind = \"gitlab\"\n\n[review]\nauto_merge = \"off\"\n",
            )?;
        }
        repo.write("README.md", "ok\n")?;
        let main_tip = repo.init_git_with_base("main")?;
        repo.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        repo.git(&["push", "--quiet", "-u", "origin", "main"])?;
        let main_checkout = fs::canonicalize(&repo.path)?;
        write_fake_hc(&repo.path)?;

        let served = Arc::new(Mutex::new(Served {
            main_tip,
            pull_requests,
            issues,
            filter_query: FilterQuery::Answers,
            job_logs: JobLogs::Served,
            failed_jobs: vec!["test"],
        }));
        let server = match forge {
            Forge::GitHub => github(&served)?,
            Forge::GitLab => gitlab(&served)?,
        };
        let factory = Self { _origin: origin, repo, main_checkout, forge, server, served };
        factory.set_terminals(&[])?;
        Ok(factory)
    }

    /// Builds acme/app whose pull request `pr_number` is factory work for issue `pr_number`: the ledger holds the
    /// fingerprint and the pull request body carries its marker.
    pub(crate) fn fingerprinted(prefix: &str, pr_number: u64, head_ref: &str) -> TestResult<(Self, Fingerprint)> {
        Self::fingerprinted_on(Forge::GitHub, prefix, pr_number, head_ref)
    }

    pub(crate) fn fingerprinted_on(
        forge: Forge,
        prefix: &str,
        pr_number: u64,
        head_ref: &str,
    ) -> TestResult<(Self, Fingerprint)> {
        let (repo, issue) = match forge {
            Forge::GitHub => (RepoId::parse("acme/app")?, IssueId::GitHub(pr_number)),
            Forge::GitLab => (RepoId::parse("acme/app")?, IssueId::GitLab(pr_number)),
        };
        let fingerprint = Fingerprint::mint(&repo, &issue, &format!("Fix #{pr_number}"));
        let body = with_marker(&format!("Closes #{pr_number}"), &fingerprint);
        let factory = Self::on(forge, prefix, pr_number, head_ref, &body)?;
        let recorded = factory.ledger()?.record_fingerprint(&repo, &issue, &fingerprint)?;
        assert_eq!(recorded, fingerprint);
        Ok((factory, fingerprint))
    }

    pub(crate) fn fail_job_logs(&self) {
        lock(&self.served).job_logs = JobLogs::Failing;
    }

    pub(crate) fn fail_gitlab_jobs(&self, names: &[&'static str]) {
        lock(&self.served).failed_jobs = names.to_vec();
    }

    pub(crate) fn answer_filter_queries(&self, filter_query: FilterQuery) {
        lock(&self.served).filter_query = filter_query;
    }

    /// Commits to a new `branch`, pushes it, and leaves it on `origin` only. Returns the pushed head.
    pub(crate) fn push_branch(&self, branch: &str) -> TestResult<String> {
        self.repo.git(&["checkout", "--quiet", "-b", branch])?;
        self.repo.write("feature.txt", &format!("pushed to {branch}\n"))?;
        self.repo.git(&["add", "feature.txt"])?;
        self.repo.git(&["commit", "--quiet", "-m", "pushed work"])?;
        let pushed = self.repo.git(&["rev-parse", "HEAD"])?;
        self.repo.git(&["push", "--quiet", "origin", branch])?;
        self.repo.git(&["checkout", "--quiet", "main"])?;
        self.repo.git(&["branch", "--quiet", "-D", branch])?;
        Ok(pushed)
    }

    /// Returns the worktree a repair opens for pull request `number`.
    pub(crate) fn pull_request_worktree(&self, number: u64) -> PathBuf {
        self.main_checkout.join(format!(".agents/worktrees/pr-{number}"))
    }

    pub(crate) fn set_terminals(&self, terminals: &[Terminal<'_>]) -> TestResult {
        let list: Vec<_> = terminals
            .iter()
            .map(|(address, cwd, status, fingerprint)| {
                let labels = fingerprint.map_or_else(
                    || serde_json::json!({}),
                    |fp| serde_json::json!({ "egregore.harness": "claude", (FINGERPRINT_LABEL): fp.as_str() }),
                );
                serde_json::json!({ "address": address, "cwd": cwd, "status": status, "labels": labels })
            })
            .collect();
        fs::write(self.repo.path.join("terminals.json"), serde_json::json!({ "terminals": list }).to_string())?;
        Ok(())
    }

    /// Adds a worktree on `branch` whose git directory carries `fingerprint`, as egregore leaves one it created.
    pub(crate) fn add_worktree(&self, slug: &str, branch: &str, fingerprint: &Fingerprint) -> TestResult<PathBuf> {
        let wt = self.main_checkout.join(".agents/worktrees").join(slug);
        self.repo.git(&["worktree", "add", "--quiet", "-b", branch, &wt.display().to_string()])?;
        LocalWorktreeManager.write_fingerprint(&wt, fingerprint)?;
        Ok(wt)
    }

    pub(crate) fn pass(&self, ledger: &SqliteLedger, max_attempts: u32) -> TestResult<PassSummary> {
        self.pass_with(ledger, max_attempts, ReadPolicy::Strict)
    }

    /// Runs a pass that goes on after a failed read, as a looping daemon does.
    pub(crate) fn best_effort_pass(&self, ledger: &SqliteLedger, max_attempts: u32) -> TestResult<PassSummary> {
        self.pass_with(ledger, max_attempts, ReadPolicy::BestEffort)
    }

    fn pass_with(&self, ledger: &SqliteLedger, max_attempts: u32, policy: ReadPolicy) -> TestResult<PassSummary> {
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n\
             [harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\n\
             default_model = \"claude-sonnet\"\ndefault_effort = \"high\"\n\n\
             [[role_slots]]\nrole = \"implementation\"\nharness = \"claude\"\ndaytime_slots = 2\n\
             nighttime_slots = 2\ncontext_limit = 230000\n",
            self.repo.path.display()
        ))?;
        let repo_id = RepoId::parse("acme/app")?;
        let pickup = ProjectConfig::parse("[pickup]\nlabels = [\"agent\"]\n")?.pickup_filter();
        match self.forge {
            Forge::GitHub => {
                let graphql = format!("{}/graphql", self.server.base_url);
                self.pass_on(
                    &GitHubAdapter::with_urls(repo_id, &self.server.base_url, graphql, "tok")
                        .with_pickup(pickup, "acme"),
                    &config,
                    ledger,
                    max_attempts,
                    policy,
                )
            }
            Forge::GitLab => self.pass_on(
                &GitLabAdapter::with_api_base(repo_id, &self.server.base_url, "gl-tok").with_pickup(pickup, "acme"),
                &config,
                ledger,
                max_attempts,
                policy,
            ),
        }
    }

    fn pass_on<F: CodeForge + IssueTracker>(
        &self,
        forge: &F,
        config: &DaemonConfig,
        ledger: &SqliteLedger,
        max_attempts: u32,
        policy: ReadPolicy,
    ) -> TestResult<PassSummary> {
        let projects = [ProjectHandle {
            repo: RepoId::parse("acme/app")?,
            path: self.repo.path.clone(),
            config: ProjectConfig {
                ci: CiConfig { max_repair_attempts: max_attempts, ..CiConfig::default() },
                ..ProjectConfig::load_from_repo(&self.repo.path)?
            },
            tracker: forge,
            forge,
        }];
        let launcher = super::fake_hc_launcher(&self.repo.path.join("fake_hc.sh"));
        let log = daemon_log_in(&self.repo.path)?;
        let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
        let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger,
            runtime_state: &test_swarm,
            mirrors: &test_mirrors,
            specs: super::spec_store::empty_specs(),
            board: super::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
            review: None,
        };
        Ok(run_pass(config, &projects, &deps, 14, NOW, &PassContext { policy, ..PassContext::default() })?)
    }

    pub(crate) fn ledger(&self) -> TestResult<SqliteLedger> {
        Ok(SqliteLedger::open(&self.repo.path.join("egregore.db"))?)
    }

    pub(crate) fn sends(&self) -> TestResult<Vec<String>> {
        Ok(recorded(&self.repo.path.join("sends.log"), "\n")?)
    }

    pub(crate) fn launches(&self) -> TestResult<Vec<String>> {
        Ok(recorded(&self.repo.path.join("runs.log"), "end-of-run\n")?)
    }

    pub(crate) fn log_messages(&self) -> TestResult<Vec<String>> {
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
  get) echo '{{"address":"t7r","parent":null,"status":{{"state":"working","msg":"repairing"}},"labels":{{}}}}' ;;
  send) printf '%s\n' "$*" >> '{shown}/sends.log' ;;
  run) printf '%s\n' "$*" end-of-run >> '{shown}/runs.log' ;;
esac
"#
    );
    create_executable_script(dir, "fake_hc.sh", &script)
}

fn github(served: &SharedServed) -> std::io::Result<MockServer> {
    let served = Arc::clone(served);
    MockServer::github(move |req| {
        if let Some(reply) = github_status_reply(req) {
            return reply;
        }
        let served = lock(&served);
        if let Some(reply) = pickup_fakes::github_search_reply(&served.issues, req) {
            let fails = served.filter_query == FilterQuery::Fails && pickup_fakes::is_filter_query(req);
            return if fails { (502, "{}".to_owned()) } else { reply };
        }
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", "/repos/acme/app/actions/runs/47/jobs?per_page=100") => (
            200,
            serde_json::json!({
                "jobs": [
                    { "id": 900, "name": "lint", "conclusion": "success" },
                    { "id": 901, "name": "test", "conclusion": "failure" }
                ]
            })
            .to_string(),
        ),
        ("GET", "/repos/acme/app/actions/jobs/901/logs") => match served.job_logs {
            JobLogs::Served => (
                200,
                "2026-12-08T20:56:20.1000000Z \u{1b}[36mrunning 1 test\u{1b}[0m\n\
                 2026-12-08T20:56:21.1000000Z     assertion `left == right` failed\n\
                 2026-12-08T20:56:22.7490096Z ##[error]Process completed with exit code 1.\n\
                 2026-12-08T20:56:23.0000000Z Post job cleanup.\n"
                    .to_owned(),
            ),
            JobLogs::Failing => (500, r#"{"message":"outage"}"#.to_owned()),
        },
        ("GET", p) if p.contains("/pulls?head=") => {
            let on_branch = |pr: &&ServedPullRequest| p.contains(&format!("%3A{}&", pr.head_ref.replace('/', "%2F")));
            let open = served.pull_requests.iter().filter(on_branch);
            let open = open.map(|pr| serde_json::json!({ "number": pr.number, "state": "open", "merged_at": null }));
            (200, open.collect::<serde_json::Value>().to_string())
        }
        ("GET", p)
            if p.contains("/pulls?state=closed")
                || p.contains("/issues?state=closed")
                || p.contains("/issues/comments")
                || p.contains("/pulls/comments")
                || p.contains("/reviews") =>
        {
            (200, "[]".to_owned())
        }
        ("GET", "/repos/acme/app/branches/main") => {
            (200, serde_json::json!({ "name": "main", "commit": { "sha": served.main_tip } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            let nodes: Vec<_> = served.pull_requests.iter().map(github_pull_request).collect();
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": nodes } } } }).to_string())
        }
        ("GET", p) if p.contains("/commits/") && p.contains("/statuses") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    }
    })
}

fn github_pull_request(pr: &ServedPullRequest) -> serde_json::Value {
    serde_json::json!({
        "number": pr.number,
        "title": format!("Fix #{}", pr.number),
        "body": pr.body,
        "headRefOid": HEAD_SHA,
        "isCrossRepository": pr.origin == PullRequestOrigin::Fork,
        "headRefName": pr.head_ref,
        "baseRefName": "main",
        "mergeable": if pr.fault == Fault::Conflict { "CONFLICTING" } else { "MERGEABLE" },
        "labels": { "nodes": [] },
        "commits": { "nodes": [{ "commit": { "status": null, "checkSuites": { "nodes": [{
            "status": "COMPLETED",
            "conclusion": if pr.fault == Fault::FailedCi { "FAILURE" } else { "SUCCESS" },
            "createdAt": FAILED_AT,
            "updatedAt": FAILED_AT,
            "workflowRun": { "databaseId": 47, "url": RUN_URL, "workflow": { "name": "CI" } }
        }] } } }] }
    })
}

/// Serves every pull request as a merge request with a failed pipeline.
fn gitlab(served: &SharedServed) -> std::io::Result<MockServer> {
    let served = Arc::clone(served);
    MockServer::start(move |req| {
        let served = lock(&served);
        if let Some(query) = req.path.strip_prefix("/projects/acme%2Fapp/issues?state=opened&") {
            return pickup_fakes::gitlab_listing_reply(&served.issues, query);
        }
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/projects/acme%2Fapp/merge_requests?state=opened&per_page=50&with_merge_status_recheck=true") => {
            (200, served.pull_requests.iter().map(gitlab_merge_request).collect::<serde_json::Value>().to_string())
        }
        ("GET", p) if p.contains(&format!("/pipelines?sha={HEAD_SHA}")) => (
            200,
            serde_json::json!([{ "id": 1, "status": "failed", "web_url": RUN_URL, "created_at": FAILED_AT, "name": "CI" }]).to_string(),
        ),
        ("GET", p) if p.starts_with("/projects/acme%2Fapp/merge_requests/") && p.ends_with("/approvals") => {
            (200, r#"{"approved_by":[]}"#.to_owned())
        }
        ("GET", p) if p.contains("/statuses?pipeline_id=1&") => (200, failed_statuses(served.failed_jobs.iter())),
        ("GET", p) if p.contains("/statuses?name=Review%20triage") => {
            (200, failed_statuses(served.failed_jobs.iter().filter(|name| **name == REVIEW_TRIAGE)))
        }
        ("GET", p) if p.contains("/pipelines?") => (
            200,
            serde_json::json!([{ "id": 1, "status": "success", "web_url": "https://gitlab.example/p/1", "created_at": "2026-12-04T00:00:00Z" }])
                .to_string(),
        ),
        ("GET", p)
            if p.contains("/issues?")
                || p.contains("/merge_requests?")
                || p.contains("/statuses")
                || p.contains("/notes?")
                || p.contains("/discussions?") =>
        {
            (200, "[]".to_owned())
        }
        ("GET", p) => {
            let asked = |pr: &&ServedPullRequest| p == format!("/projects/acme%2Fapp/merge_requests/{}", pr.number);
            let one = served.pull_requests.iter().find(asked).map(gitlab_merge_request);
            one.map_or_else(|| (404, "{}".to_owned()), |merge_request| (200, merge_request.to_string()))
        }
        _ => (404, "{}".to_owned()),
    }
    })
}

fn failed_statuses<'a>(names: impl Iterator<Item = &'a &'static str>) -> String {
    let failed = |name| {
        serde_json::json!({
            "id": 1, "name": name, "status": "failed", "description": HOLD, "created_at": FAILED_AT
        })
    };
    names.map(failed).collect::<serde_json::Value>().to_string()
}

fn gitlab_merge_request(pr: &ServedPullRequest) -> serde_json::Value {
    serde_json::json!({
        "iid": pr.number,
        "title": format!("Fix #{}", pr.number),
        "author": { "username": "servitor" },
        "description": pr.body,
        "sha": HEAD_SHA,
        "source_branch": pr.head_ref,
        "source_project_id": if pr.origin == PullRequestOrigin::Fork { 2 } else { 1 },
        "target_project_id": 1,
        "target_branch": "main",
        "labels": [],
        "has_conflicts": false,
        "merge_status": "can_be_merged",
        "detailed_merge_status": "mergeable"
    })
}
