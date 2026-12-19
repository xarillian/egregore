//! The daemon messages the agent carrying a pull request's fingerprint when its CI goes red, and otherwise launches
//! one in the checkout carrying that fingerprint or in a new `pr-<number>` worktree. A pull request without a
//! fingerprint gets no agent.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{CiConfig, ProjectConfig};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::world::FINGERPRINT_LABEL;
use egregore_factory_rules::fingerprint::{Fingerprint, with_marker};
use egregore_factory_rules::ports::{CodeForge, IssueId, IssueTracker, LedgerStore, RepoId, WorktreeManager};
use egregore_factory_workflows::daemon::{DaemonDeps, PassSummary, ProjectHandle, run_pass};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use support::{ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages};

const NOW: u64 = 1_796_385_600;
const FAILED_AT: &str = "2026-12-04T11:40:00Z";
const HEAD_SHA: &str = "sha-red-ci";
const RUN_URL: &str = "https://github.com/acme/app/actions/runs/47";

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// A live terminal the fake `hc` lists: its address, working directory, agent status, and the fingerprint it carries.
type Terminal<'a> = (&'a str, &'a Path, &'a str, Option<&'a Fingerprint>);

#[derive(Clone, Copy)]
enum Forge {
    GitHub,
    GitLab,
}

#[derive(Clone, Copy)]
enum JobLogs {
    Served,
    Failing,
}

struct Factory {
    _origin: TempRepo,
    repo: TempRepo,
    main_checkout: PathBuf,
    forge: Forge,
    server: MockServer,
}

/// Returns the fingerprint egregore mints for issue `number` of acme/app.
fn minted(number: u64) -> TestResult<Fingerprint> {
    Ok(Fingerprint::mint(&RepoId::parse("acme/app")?, &IssueId::GitHub(number), &format!("Fix #{number}")))
}

impl Factory {
    /// Builds acme/app on GitHub with pull request `pr_number` red on `head_ref`, its body `body`.
    fn new(prefix: &str, pr_number: u64, head_ref: &str, body: &str) -> TestResult<Self> {
        Self::on(Forge::GitHub, prefix, pr_number, head_ref, body)
    }

    fn on(forge: Forge, prefix: &str, pr_number: u64, head_ref: &str, body: &str) -> TestResult<Self> {
        Self::on_with_logs(forge, prefix, pr_number, head_ref, body, JobLogs::Served)
    }

    fn on_with_logs(
        forge: Forge,
        prefix: &str,
        pr_number: u64,
        head_ref: &str,
        body: &str,
        job_logs: JobLogs,
    ) -> TestResult<Self> {
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;

        let repo = TempRepo::new(prefix)?;
        support::write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
        if let Forge::GitLab = forge {
            repo.write(
                ".agents/egregore.toml",
                "default_branch = \"main\"\nverify_cmd = [\"cargo\", \"test\"]\n\n[forge]\nkind = \"gitlab\"\n\n\
                 [tracker]\nkind = \"gitlab\"\n\n[review]\nauto_merge = \"off\"\n",
            )?;
        }
        repo.write("README.md", "ok\n")?;
        repo.init_git_with_base("main")?;
        repo.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        repo.git(&["push", "--quiet", "-u", "origin", "main"])?;
        let main_checkout = fs::canonicalize(&repo.path)?;
        write_fake_hc(&repo.path)?;

        let server = match forge {
            Forge::GitHub => github_with_failed_pr(pr_number, head_ref.to_owned(), body.to_owned(), job_logs)?,
            Forge::GitLab => gitlab_with_failed_mr(pr_number, head_ref.to_owned(), body.to_owned())?,
        };
        let factory = Self { _origin: origin, repo, main_checkout, forge, server };
        factory.set_terminals(&[])?;
        Ok(factory)
    }

    /// Builds acme/app whose pull request `pr_number` is factory work for issue `pr_number`: the ledger holds the
    /// fingerprint and the pull request body carries its marker.
    fn fingerprinted(prefix: &str, pr_number: u64, head_ref: &str) -> TestResult<(Self, Fingerprint)> {
        Self::fingerprinted_with_logs(Forge::GitHub, prefix, pr_number, head_ref, JobLogs::Served)
    }

    fn fingerprinted_failing(prefix: &str, pr_number: u64, head_ref: &str) -> TestResult<(Self, Fingerprint)> {
        Self::fingerprinted_with_logs(Forge::GitHub, prefix, pr_number, head_ref, JobLogs::Failing)
    }

    fn fingerprinted_on(forge: Forge, prefix: &str, pr_number: u64, head_ref: &str) -> TestResult<(Self, Fingerprint)> {
        Self::fingerprinted_with_logs(forge, prefix, pr_number, head_ref, JobLogs::Served)
    }

    fn fingerprinted_with_logs(
        forge: Forge,
        prefix: &str,
        pr_number: u64,
        head_ref: &str,
        job_logs: JobLogs,
    ) -> TestResult<(Self, Fingerprint)> {
        let (repo, issue) = match forge {
            Forge::GitHub => (RepoId::parse("acme/app")?, IssueId::GitHub(pr_number)),
            Forge::GitLab => (RepoId::parse("acme/app")?, IssueId::GitLab(pr_number)),
        };
        let fingerprint = Fingerprint::mint(&repo, &issue, &format!("Fix #{pr_number}"));
        let body = with_marker(&format!("Closes #{pr_number}"), &fingerprint);
        let factory = Self::on_with_logs(forge, prefix, pr_number, head_ref, &body, job_logs)?;
        let recorded = factory.ledger()?.record_fingerprint(&repo, &issue, &fingerprint)?;
        assert_eq!(recorded, fingerprint);
        Ok((factory, fingerprint))
    }

    fn set_terminals(&self, terminals: &[Terminal<'_>]) -> TestResult {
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
    fn add_worktree(&self, slug: &str, branch: &str, fingerprint: &Fingerprint) -> TestResult<PathBuf> {
        let wt = self.main_checkout.join(".agents/worktrees").join(slug);
        self.repo.git(&["worktree", "add", "--quiet", "-b", branch, &wt.display().to_string()])?;
        LocalWorktreeManager.write_fingerprint(&wt, fingerprint)?;
        Ok(wt)
    }

    fn pass(&self, ledger: &SqliteLedger, max_attempts: u32) -> TestResult<PassSummary> {
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n\
             [harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\n\
             default_model = \"claude-sonnet\"\ndefault_effort = \"high\"\n",
            self.repo.path.display()
        ))?;
        let repo_id = RepoId::parse("acme/app")?;
        match self.forge {
            Forge::GitHub => {
                let graphql = format!("{}/graphql", self.server.base_url);
                self.pass_on(
                    &GitHubAdapter::with_urls(repo_id, &self.server.base_url, graphql, "tok"),
                    &config,
                    ledger,
                    max_attempts,
                )
            }
            Forge::GitLab => self.pass_on(
                &GitLabAdapter::with_api_base(repo_id, &self.server.base_url, "gl-tok"),
                &config,
                ledger,
                max_attempts,
            ),
        }
    }

    fn pass_on<F: CodeForge + IssueTracker>(
        &self,
        forge: &F,
        config: &DaemonConfig,
        ledger: &SqliteLedger,
        max_attempts: u32,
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
        let launcher = HerdrAdapter::with_bin(
            self.repo.path.join("fake_hc.sh").display().to_string(),
            Duration::from_secs(2),
            Duration::from_millis(20),
        )
        .with_command_builder(support::default_harness_builder());
        let log = daemon_log_in(&self.repo.path)?;
        let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
        let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger,
            runtime_state: &test_swarm,
            mirrors: &test_mirrors,
            specs: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
        };
        Ok(run_pass(config, &projects, &deps, 14, NOW)?)
    }

    fn ledger(&self) -> TestResult<SqliteLedger> {
        Ok(SqliteLedger::open(&self.repo.path.join("egregore.db"))?)
    }

    fn sends(&self) -> TestResult<Vec<String>> {
        read_lines(&self.repo.path.join("sends.log"))
    }

    fn launches(&self) -> TestResult<Vec<String>> {
        let path = self.repo.path.join("runs.log");
        if !path.exists() {
            return Ok(Vec::new());
        }
        Ok(fs::read_to_string(path)?
            .split("end-of-run\n")
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect())
    }

    fn log_messages(&self) -> TestResult<Vec<String>> {
        Ok(logged_messages(&self.repo.path)?)
    }
}

fn read_lines(path: &Path) -> TestResult<Vec<String>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(fs::read_to_string(path)?.lines().map(str::to_owned).collect())
}

fn write_fake_hc(dir: &Path) -> std::io::Result<()> {
    let dir = dir.display();
    let script = format!(
        r#"#!/usr/bin/env sh
set -eu
cmd=$1
shift
case "$cmd" in
  ls) cat '{dir}/terminals.json' ;;
  get) echo '{{"address":"t7r","parent":null,"status":{{"state":"working","msg":"repairing"}},"labels":{{}}}}' ;;
  send) printf '%s\n' "$*" >> '{dir}/sends.log' ;;
  run) printf '%s\n' "$*" end-of-run >> '{dir}/runs.log' ;;
esac
"#
    );
    create_executable_script(Path::new(&dir.to_string()), "fake_hc.sh", &script)
}

fn github_with_failed_pr(
    pr_number: u64,
    head_ref: String,
    body: String,
    job_logs: JobLogs,
) -> std::io::Result<MockServer> {
    MockServer::github(move |req| {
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
        ("GET", "/repos/acme/app/actions/jobs/901/logs") => match job_logs {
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
            (200, serde_json::json!([{ "state": "open", "merged_at": null }]).to_string())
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
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            serde_json::json!({
                "data": {
                    "repository": {
                        "pullRequests": {
                            "nodes": [{
                                "number": pr_number,
                                "title": format!("Fix #{pr_number}"),
                                "body": body,
                                "headRefOid": HEAD_SHA,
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
                                                    "conclusion": "FAILURE",
                                                    "createdAt": FAILED_AT,
                                                    "updatedAt": FAILED_AT,
                                                    "workflowRun": { "databaseId": 47, "url": RUN_URL, "workflow": { "name": "CI" } }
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
        ),
        ("POST", "/graphql") => (200, r#"{"data":{"search":{"nodes":[]}}}"#.to_owned()),
        ("GET", p) if p.contains("/commits/") && p.contains("/statuses") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    }
    })
}

fn gitlab_with_failed_mr(iid: u64, source_branch: String, description: String) -> std::io::Result<MockServer> {
    MockServer::start(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/projects/acme%2Fapp/merge_requests?state=opened&per_page=50&with_merge_status_recheck=true") => (
            200,
            serde_json::json!([{
                "iid": iid,
                "title": format!("Fix #{iid}"),
                "description": description,
                "sha": HEAD_SHA,
                "source_branch": source_branch,
                "target_branch": "main",
                "labels": [],
                "has_conflicts": false,
                "merge_status": "can_be_merged",
                "detailed_merge_status": "mergeable"
            }])
            .to_string(),
        ),
        ("GET", p) if p.contains(&format!("/pipelines?sha={HEAD_SHA}")) => (
            200,
            serde_json::json!([{ "status": "failed", "web_url": RUN_URL, "created_at": FAILED_AT, "name": "CI" }]).to_string(),
        ),
        ("GET", p) if p.contains("/pipelines?") => (
            200,
            serde_json::json!([{ "status": "success", "web_url": "https://gitlab.example/p/1", "created_at": "2026-12-04T00:00:00Z" }])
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
        _ => (404, "{}".to_owned()),
    }
    })
}

#[test]
fn red_pr_messages_the_done_agent_carrying_its_fingerprint_once_and_respects_attempt_cap_across_restart() -> TestResult
{
    let (factory, fingerprint) = Factory::fingerprinted("ci-msg-wt", 22, "egregore/issue-22")?;
    let wt = factory.add_worktree("issue-22", "egregore/issue-22", &fingerprint)?;
    factory.set_terminals(&[("t22", &wt, "done", Some(&fingerprint))])?;

    let first = factory.pass(&factory.ledger()?, 1)?;
    assert_eq!(first.repaired_prs, vec![22]);
    assert_eq!(factory.launches()?, Vec::<String>::new());

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t22 "), "{}", sends[0]);
    assert!(sends[0].contains("acme/app pull request #22"), "{}", sends[0]);
    assert!(sends[0].contains(HEAD_SHA), "{}", sends[0]);
    assert!(sends[0].contains("`CI`"), "{}", sends[0]);
    assert!(sends[0].contains(RUN_URL), "{}", sends[0]);

    let messages = factory.log_messages()?;
    assert!(
        messages
            .iter()
            .any(|m| m == &format!("Told terminal t22 that CI failed on acme/app pull request #22 in {RUN_URL}.")),
        "{messages:?}"
    );

    let reopened = factory.ledger()?;
    assert_eq!(reopened.ci_repair_attempts("acme/app", 22, HEAD_SHA)?, 1);

    // Re-running with the reopened ledger hits the manifest's [ci] max_repair_attempts = 1 and sends no second
    // message.
    let second = factory.pass(&reopened, 1)?;
    assert!(second.repaired_prs.is_empty());
    assert_eq!(factory.sends()?.len(), 1);
    assert_eq!(factory.launches()?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_red_pull_request_without_a_fingerprint_gets_no_message_no_agent_and_no_worktree() -> TestResult {
    // A hand-made pull request checked out in the main checkout, with an idle hand-started agent beside it.
    let factory = Factory::new("ci-unfingerprinted", 25, "hand/ci-fix", "Fixes the build.")?;
    factory.repo.git(&["checkout", "--quiet", "-b", "hand/ci-fix"])?;
    let subdir = factory.main_checkout.join(".agents");
    factory.set_terminals(&[("t-hand", &subdir, "idle", None)])?;
    let ledger = factory.ledger()?;

    let summary = factory.pass(&ledger, 2)?;

    assert!(summary.repaired_prs.is_empty());
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert!(!factory.main_checkout.join(".agents/worktrees/pr-25").exists());
    assert_eq!(ledger.ci_repair_attempts("acme/app", 25, HEAD_SHA)?, 0);
    Ok(())
}

#[test]
fn a_marker_copied_into_a_pull_request_the_ledger_never_minted_gets_no_agent() -> TestResult {
    let copied = minted(26)?;
    let factory = Factory::new("ci-copied-marker", 26, "hand/copied", &copied.marker())?;

    let summary = factory.pass(&factory.ledger()?, 2)?;

    assert!(summary.repaired_prs.is_empty());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert!(!factory.main_checkout.join(".agents/worktrees/pr-26").exists());
    Ok(())
}

#[test]
fn busy_agent_holds_repair_until_a_later_pass_when_it_becomes_idle() -> TestResult {
    let (factory, fingerprint) = Factory::fingerprinted("ci-busy-wait", 28, "egregore/issue-28")?;
    let wt = factory.add_worktree("issue-28", "egregore/issue-28", &fingerprint)?;
    let ledger = factory.ledger()?;

    factory.set_terminals(&[("t-busy", &wt, "working", Some(&fingerprint))])?;
    let first = factory.pass(&ledger, 2)?;
    assert!(first.repaired_prs.is_empty());
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert_eq!(ledger.ci_repair_attempts("acme/app", 28, HEAD_SHA)?, 0);

    factory.set_terminals(&[("t-busy", &wt, "idle", Some(&fingerprint))])?;
    let second = factory.pass(&ledger, 2)?;
    assert_eq!(second.repaired_prs, vec![28]);
    assert_eq!(factory.sends()?.len(), 1);
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert_eq!(ledger.ci_repair_attempts("acme/app", 28, HEAD_SHA)?, 1);
    Ok(())
}

#[test]
fn with_no_live_agent_the_repair_launches_in_the_worktree_carrying_its_fingerprint() -> TestResult {
    let (factory, fingerprint) = Factory::fingerprinted("ci-fallback-wt", 30, "egregore/issue-30")?;
    let wt = factory.add_worktree("issue-30", "egregore/issue-30", &fingerprint)?;

    let summary = factory.pass(&factory.ledger()?, 2)?;

    assert_eq!(summary.repaired_prs, vec![30], "{:?}", factory.log_messages()?);
    assert_eq!(factory.sends()?, Vec::<String>::new());
    let launches = factory.launches()?;
    assert_eq!(launches.len(), 1, "{launches:?}");
    assert!(launches[0].contains(&format!("--cwd {}", wt.display())), "{}", launches[0]);
    assert!(launches[0].contains("--name (PR #30) Fix #30 "), "repair heading: {}", launches[0]);
    assert!(launches[0].contains(&format!("--label {FINGERPRINT_LABEL}={fingerprint}")), "{}", launches[0]);
    assert!(launches[0].contains("<!-- egregore:agent issue-30 -->"), "{}", launches[0]);
    assert!(!factory.main_checkout.join(".agents/worktrees/pr-30").exists());
    Ok(())
}

#[test]
fn an_agent_that_stopped_on_an_error_keeps_its_work_so_no_second_agent_starts_beside_it() -> TestResult {
    let (factory, fingerprint) = Factory::fingerprinted("ci-errored", 32, "egregore/issue-32")?;
    let wt = factory.add_worktree("issue-32", "egregore/issue-32", &fingerprint)?;
    factory.set_terminals(&[("t-err", &wt, "error", Some(&fingerprint))])?;

    let summary = factory.pass(&factory.ledger()?, 2)?;

    assert!(summary.repaired_prs.is_empty());
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    let messages = factory.log_messages()?;
    let waiting = "Waiting: CI repair for pull request #32 on acme/app: agent t-err carries its fingerprint and stopped \
                   on an error; close it to free the work.";
    assert!(messages.iter().any(|m| m == waiting), "{messages:?}");
    Ok(())
}

#[test]
fn a_fingerprinted_pull_request_with_no_checkout_gets_a_worktree_at_its_pushed_head() -> TestResult {
    let (factory, fingerprint) = Factory::fingerprinted("ci-pr-worktree", 31, "feature/x")?;
    factory.repo.git(&["checkout", "--quiet", "-b", "feature/x"])?;
    factory.repo.write("feature.txt", "pushed\n")?;
    factory.repo.git(&["add", "feature.txt"])?;
    factory.repo.git(&["commit", "--quiet", "-m", "pushed work"])?;
    let pushed = factory.repo.git(&["rev-parse", "HEAD"])?;
    factory.repo.git(&["push", "--quiet", "origin", "feature/x"])?;
    factory.repo.git(&["checkout", "--quiet", "main"])?;
    factory.repo.git(&["branch", "--quiet", "-D", "feature/x"])?;

    let summary = factory.pass(&factory.ledger()?, 2)?;

    assert_eq!(summary.repaired_prs, vec![31], "{:?}", factory.log_messages()?);
    let wt = factory.main_checkout.join(".agents/worktrees/pr-31");
    let in_wt = |args: &[&str]| -> TestResult<String> {
        let out = std::process::Command::new("git").args(args).current_dir(&wt).output()?;
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    };
    assert_eq!(in_wt(&["rev-parse", "HEAD"])?, pushed);
    assert_eq!(in_wt(&["rev-parse", "--abbrev-ref", "@{upstream}"])?, "origin/feature/x");
    assert_eq!(LocalWorktreeManager.read_fingerprint(&wt)?, Some(fingerprint.clone()));
    let launches = factory.launches()?;
    assert_eq!(launches.len(), 1, "{launches:?}");
    assert!(launches[0].contains(&format!("--cwd {}", wt.display())), "{}", launches[0]);
    assert!(launches[0].contains(&format!("--label {FINGERPRINT_LABEL}={fingerprint}")), "{}", launches[0]);
    Ok(())
}

#[test]
fn a_red_gitlab_merge_request_reaches_the_agent_carrying_its_fingerprint() -> TestResult {
    let (factory, fingerprint) = Factory::fingerprinted_on(Forge::GitLab, "ci-gitlab", 40, "egregore/issue-40")?;
    let wt = factory.add_worktree("issue-40", "egregore/issue-40", &fingerprint)?;
    factory.set_terminals(&[("t40", &wt, "idle", Some(&fingerprint))])?;

    let summary = factory.pass(&factory.ledger()?, 2)?;

    assert_eq!(summary.repaired_prs, vec![40], "{:?}", factory.log_messages()?);
    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t40 "), "{}", sends[0]);
    assert!(sends[0].contains(RUN_URL), "{}", sends[0]);
    assert_eq!(factory.launches()?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_red_gitlab_merge_request_without_a_fingerprint_gets_no_agent() -> TestResult {
    let factory = Factory::on(Forge::GitLab, "ci-gitlab-bare", 41, "hand/gitlab-fix", "Fixes the build.")?;
    factory.repo.git(&["checkout", "--quiet", "-b", "hand/gitlab-fix"])?;
    factory.set_terminals(&[("t-hand", &factory.main_checkout, "idle", None)])?;

    let summary = factory.pass(&factory.ledger()?, 2)?;

    assert!(summary.repaired_prs.is_empty(), "{:?}", factory.log_messages()?);
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert!(!factory.main_checkout.join(".agents/worktrees/pr-41").exists());
    Ok(())
}

#[test]
fn fetched_job_log_tail_appears_cleaned_in_the_ci_repair_prompt() -> TestResult {
    // Setup
    let (factory, fingerprint) = Factory::fingerprinted("ci-log-tail", 30, "egregore/issue-30")?;
    factory.add_worktree("issue-30", "egregore/issue-30", &fingerprint)?;

    // Execute
    let summary = factory.pass(&factory.ledger()?, 2)?;

    // Assert
    assert_eq!(summary.repaired_prs, vec![30], "{:?}", factory.log_messages()?);
    let launches = factory.launches()?;
    assert_eq!(launches.len(), 1, "{launches:?}");
    let prompt = &launches[0];
    assert!(prompt.contains("## Failed job logs"), "{prompt}");
    assert!(prompt.contains("### test"), "{prompt}");
    assert!(prompt.contains("    assertion `left == right` failed"), "{prompt}");
    assert!(prompt.contains("##[error]Process completed with exit code 1."), "{prompt}");
    assert!(!prompt.contains("### lint"), "{prompt}");
    assert!(!prompt.contains('\u{1b}'), "{prompt}");
    assert!(!prompt.contains("2026-12-08T"), "{prompt}");
    assert!(!prompt.contains("Post job cleanup."), "{prompt}");
    let log_errors: Vec<_> = factory.log_messages()?.into_iter().filter(|m| m.contains("read CI job logs")).collect();
    assert!(log_errors.is_empty(), "{log_errors:?}");
    Ok(())
}

#[test]
fn failed_job_log_fetch_falls_back_to_run_url_and_logs_one_line() -> TestResult {
    // Setup
    let (factory, fingerprint) = Factory::fingerprinted_failing("ci-log-fail", 30, "egregore/issue-30")?;
    factory.add_worktree("issue-30", "egregore/issue-30", &fingerprint)?;

    // Execute
    let summary = factory.pass(&factory.ledger()?, 2)?;

    // Assert
    assert_eq!(summary.repaired_prs, vec![30], "{:?}", factory.log_messages()?);
    let launches = factory.launches()?;
    assert_eq!(launches.len(), 1, "{launches:?}");
    let prompt = &launches[0];
    assert!(prompt.contains(RUN_URL), "{prompt}");
    assert!(!prompt.contains("Failed job logs"), "{prompt}");
    assert!(!prompt.contains("{{failed_job_logs}}"), "{prompt}");
    let log_errors: Vec<_> =
        factory.log_messages()?.into_iter().filter(|m| m.starts_with("read CI job logs failed for acme/app")).collect();
    assert_eq!(log_errors.len(), 1, "{log_errors:?}");
    Ok(())
}
