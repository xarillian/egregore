//! The daemon messages the implementing agent when its pull request's CI goes red, and falls back to launching in
//! an existing checkout before creating a new `pr-<number>` worktree.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::herdr::HerdrAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::ports::{LedgerStore, RepoId};
use egregore_engine::daemon::{DaemonDeps, PassSummary, ProjectHandle, run_pass};
use support::{ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages};

const NOW: u64 = 1_796_385_600;
const FAILED_AT: &str = "2026-12-04T11:40:00Z";
const HEAD_SHA: &str = "sha-red-ci";
const RUN_URL: &str = "https://github.com/acme/app/actions/runs/47";

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Factory {
    repo: TempRepo,
    main_checkout: PathBuf,
    github: MockServer,
}

impl Factory {
    fn new(prefix: &str, pr_number: u64, head_ref: &str) -> TestResult<Self> {
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;

        let repo = TempRepo::new(prefix)?;
        support::write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
        repo.write("README.md", "ok\n")?;
        repo.init_git_with_base("main")?;
        repo.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        repo.git(&["push", "--quiet", "-u", "origin", "main"])?;
        let main_checkout = fs::canonicalize(&repo.path)?;
        write_fake_hc(&repo.path)?;

        let github = github_with_failed_pr(pr_number, head_ref.to_owned())?;
        let factory = Self { repo, main_checkout, github };
        factory.set_terminals(&[])?;
        Ok(factory)
    }

    fn set_terminals(&self, terminals: &[(&str, &Path, &str)]) -> TestResult {
        let list: Vec<_> = terminals
            .iter()
            .map(|(address, cwd, status)| serde_json::json!({ "address": address, "cwd": cwd, "status": status }))
            .collect();
        fs::write(self.repo.path.join("terminals.json"), serde_json::json!({ "terminals": list }).to_string())?;
        Ok(())
    }

    fn add_worktree(&self, slug: &str, branch: &str) -> TestResult<PathBuf> {
        let wt = self.main_checkout.join(".agents/worktrees").join(slug);
        self.repo.git(&["worktree", "add", "--quiet", "-b", branch, &wt.display().to_string()])?;
        Ok(wt)
    }

    fn pass(&self, ledger: &SqliteLedger, max_attempts: u32) -> TestResult<PassSummary> {
        let config = DaemonConfig::parse(&format!(
            "ci_repair_delay_minutes = 10\nmax_ci_repair_attempts = {max_attempts}\n\n\
             [[projects]]\nrepo = \"acme/app\"\npath = \"{}\"\n\n\
             [[harnesses]]\nname = \"claude\"\ndaytime_slots = 2\nnighttime_slots = 2\n\
             default_model = \"claude-sonnet\"\ndefault_effort = \"high\"\n",
            self.repo.path.display()
        ))?;
        let repo_id = RepoId::parse("acme/app")?;
        let forge = GitHubAdapter::with_urls(
            repo_id.clone(),
            &self.github.base_url,
            format!("{}/graphql", self.github.base_url),
            "tok",
        );
        let projects = [ProjectHandle {
            repo: repo_id,
            path: self.repo.path.clone(),
            config: ProjectConfig::load_from_repo(&self.repo.path)?,
            tracker: &forge,
            forge: &forge,
        }];
        let launcher = HerdrAdapter::with_bin(
            self.repo.path.join("fake_hc.sh").display().to_string(),
            Duration::from_secs(2),
            Duration::from_millis(20),
        );
        let log = daemon_log_in(&self.repo.path)?;
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger,
            log: &log,
            decision_model: &|_| Ok(None),
        };
        Ok(run_pass(&config, &projects, &deps, 14, NOW)?)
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

fn github_with_failed_pr(pr_number: u64, head_ref: String) -> std::io::Result<MockServer> {
    MockServer::github(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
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
                                                    "workflowRun": { "url": RUN_URL, "workflow": { "name": "CI" } }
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

#[test]
fn red_pr_messages_done_agent_in_worktree_once_and_respects_attempt_cap_across_restart() -> TestResult {
    let factory = Factory::new("ci-msg-wt", 22, "egregore/issue-22")?;
    let wt = factory.add_worktree("issue-22", "egregore/issue-22")?;
    factory.set_terminals(&[("t22", &wt, "done")])?;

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

    // Re-running with the reopened ledger hits max_ci_repair_attempts=1 and sends no second message.
    let second = factory.pass(&reopened, 1)?;
    assert!(second.repaired_prs.is_empty());
    assert_eq!(factory.sends()?.len(), 1);
    assert_eq!(factory.launches()?, Vec::<String>::new());
    Ok(())
}

#[test]
fn red_pr_messages_hand_started_idle_agent_in_main_checkout_subdirectory() -> TestResult {
    let factory = Factory::new("ci-msg-main", 25, "hand/ci-fix")?;
    factory.repo.git(&["checkout", "--quiet", "-b", "hand/ci-fix"])?;
    let subdir = factory.main_checkout.join(".agents");
    factory.set_terminals(&[("t-hand", &subdir, "idle")])?;

    let summary = factory.pass(&factory.ledger()?, 2)?;
    assert_eq!(summary.repaired_prs, vec![25]);
    assert_eq!(factory.launches()?, Vec::<String>::new());

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t-hand "), "{}", sends[0]);
    assert!(sends[0].contains("pull request #25"), "{}", sends[0]);
    Ok(())
}

#[test]
fn busy_agent_holds_repair_until_a_later_pass_when_it_becomes_idle() -> TestResult {
    let factory = Factory::new("ci-busy-wait", 28, "hand/busy-fix")?;
    factory.repo.git(&["checkout", "--quiet", "-b", "hand/busy-fix"])?;
    let ledger = factory.ledger()?;

    factory.set_terminals(&[("t-busy", &factory.main_checkout, "working")])?;
    let first = factory.pass(&ledger, 2)?;
    assert!(first.repaired_prs.is_empty());
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert_eq!(ledger.ci_repair_attempts("acme/app", 28, HEAD_SHA)?, 0);

    factory.set_terminals(&[("t-busy", &factory.main_checkout, "idle")])?;
    let second = factory.pass(&ledger, 2)?;
    assert_eq!(second.repaired_prs, vec![28]);
    assert_eq!(factory.sends()?.len(), 1);
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert_eq!(ledger.ci_repair_attempts("acme/app", 28, HEAD_SHA)?, 1);
    Ok(())
}

#[test]
fn launch_fallback_reuses_existing_worktree_or_main_checkout_instead_of_creating_pr_worktree() -> TestResult {
    // Case A: branch checked out in `.agents/worktrees/issue-30` with an `error` terminal -> launches there.
    let wt_factory = Factory::new("ci-fallback-wt", 30, "egregore/issue-30")?;
    let wt = wt_factory.add_worktree("issue-30", "egregore/issue-30")?;
    wt_factory.set_terminals(&[("t-err", &wt, "error")])?;

    let wt_summary = wt_factory.pass(&wt_factory.ledger()?, 2)?;
    assert_eq!(wt_summary.repaired_prs, vec![30]);
    assert_eq!(wt_factory.sends()?, Vec::<String>::new());
    let wt_launches = wt_factory.launches()?;
    assert_eq!(wt_launches.len(), 1, "{wt_launches:?}");
    assert!(wt_launches[0].contains(&format!("--cwd {}", wt.display())), "{}", wt_launches[0]);
    assert!(wt_launches[0].contains("--name (PR #30) Fix #30 "), "repair heading: {}", wt_launches[0]);
    assert!(wt_launches[0].contains("<!-- egregore:agent issue-30 -->"), "{}", wt_launches[0]);
    assert!(!wt_factory.main_checkout.join(".agents/worktrees/pr-30").exists());

    // Case B: branch checked out in the main checkout with no live agent -> launches in the main checkout.
    let main_factory = Factory::new("ci-fallback-main", 31, "hand/main-fallback")?;
    main_factory.repo.git(&["checkout", "--quiet", "-b", "hand/main-fallback"])?;

    let main_summary = main_factory.pass(&main_factory.ledger()?, 2)?;
    assert_eq!(main_summary.repaired_prs, vec![31]);
    assert_eq!(main_factory.sends()?, Vec::<String>::new());
    let main_launches = main_factory.launches()?;
    assert_eq!(main_launches.len(), 1, "{main_launches:?}");
    assert!(
        main_launches[0].contains(&format!("--cwd {}", main_factory.main_checkout.display())),
        "{}",
        main_launches[0]
    );
    assert!(
        main_launches[0].contains("<!-- egregore:agent pr-31 -->"),
        "a branch naming no issue: {}",
        main_launches[0]
    );
    assert!(!main_factory.main_checkout.join(".agents/worktrees/pr-31").exists());
    Ok(())
}
