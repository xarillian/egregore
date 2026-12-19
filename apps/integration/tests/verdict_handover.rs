//! The daemon tells the agent carrying a pull request's fingerprint each time review triage changes its verdict there.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::world::FINGERPRINT_LABEL;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{IssueId, LedgerStore, RepoId};
use egregore_factory_workflows::daemon::{DaemonDeps, ProjectHandle, run_pass};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use support::{ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages};

const HEAD_SHA: &str = "sha-106";
const HEAD_BRANCH: &str = "egregore/issue-106";
const TRIAGE_RUN: &str = "https://github.com/acme/app/actions/runs/9";

/// Review triage status the fake forge reports on the pull request's head, shared with the mock server.
type TriageStatus = Arc<Mutex<serde_json::Value>>;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// A project with open pull request #106 for issue 106, its worktree, a fake forge, and a fake `hc` whose terminals a
/// test sets. The ledger holds issue 106's fingerprint and the pull request's body carries it.
struct Factory {
    repo: TempRepo,
    worktree: PathBuf,
    status: TriageStatus,
    github: MockServer,
    fingerprint: Fingerprint,
}

impl Factory {
    fn new(prefix: &str) -> TestResult<Self> {
        let repo_id = RepoId::parse("acme/app")?;
        let fingerprint = Fingerprint::mint(&repo_id, &IssueId::GitHub(106), "Fix 106");
        let repo = TempRepo::new(prefix)?;
        support::write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
        repo.init_git_with_base("main")?;
        let worktree = fs::canonicalize(&repo.path)?.join(".agents/worktrees/issue-106");
        repo.git(&["worktree", "add", "--quiet", "-b", HEAD_BRANCH, &worktree.display().to_string()])?;
        write_fake_hc(&repo.path)?;

        let status: TriageStatus = Arc::new(Mutex::new(serde_json::Value::Null));
        let github = github_with_pull_request_106(Arc::clone(&status), fingerprint.marker())?;
        let factory = Self { repo, worktree, status, github, fingerprint };
        factory.ledger()?.record_fingerprint(&repo_id, &IssueId::GitHub(106), &factory.fingerprint)?;
        factory.set_terminal(None)?;
        Ok(factory)
    }

    fn set_triage(&self, state: &str, description: &str) {
        let status = serde_json::json!({
            "context": "Review triage",
            "state": state,
            "description": description,
            "target_url": TRIAGE_RUN,
            "creator": { "login": "github-actions[bot]" },
            "created_at": "2026-12-04T00:00:00Z",
        });
        match self.status.lock() {
            Ok(mut guard) => *guard = status,
            Err(poisoned) => *poisoned.into_inner() = status,
        }
    }

    /// Puts one agent carrying the pull request's fingerprint in the worktree with `status`, or leaves no terminal there.
    fn set_terminal(&self, status: Option<&str>) -> TestResult {
        let labels = serde_json::json!({ (FINGERPRINT_LABEL): self.fingerprint.as_str() });
        let terminals: Vec<_> = status
            .map(|state| serde_json::json!({ "address": "t10p", "cwd": self.worktree, "status": state, "labels": labels }))
            .into_iter()
            .collect();
        self.list_terminals(&terminals)
    }

    /// Puts the daemon's agent for #106 in the worktree, idle, beside another daemon agent on `claude` in `status`.
    fn set_daemon_agents(&self, other_status: &str) -> TestResult {
        let labels = |issue: &str| serde_json::json!({ "egregore.harness": "claude", "egregore.repo": "acme/app", "egregore.stage": "implement", "egregore.issue": issue });
        let mut ours = labels("#106");
        ours[FINGERPRINT_LABEL] = self.fingerprint.as_str().into();
        self.list_terminals(&[
            serde_json::json!({ "address": "t10p", "cwd": self.worktree, "status": "idle", "labels": ours }),
            serde_json::json!({ "address": "t9", "cwd": "/elsewhere", "status": other_status, "labels": labels("#9") }),
        ])
    }

    fn list_terminals(&self, terminals: &[serde_json::Value]) -> TestResult {
        let listing = serde_json::json!({ "terminals": terminals }).to_string();
        fs::write(self.repo.path.join("terminals.json"), listing)?;
        Ok(())
    }

    fn pass(&self, ledger: &SqliteLedger) -> TestResult {
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n[harnesses.claude]\ndaytime_slots = \
             1\nnighttime_slots = 1\n",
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
        run_pass(&config, &projects, &deps, 14, 1_796_385_600)?;
        Ok(())
    }

    /// Opens the ledger file afresh, as a restarted daemon would.
    fn ledger(&self) -> TestResult<SqliteLedger> {
        Ok(SqliteLedger::open(&self.repo.path.join("egregore.db"))?)
    }

    fn sends(&self) -> TestResult<Vec<String>> {
        read_lines(&self.repo.path.join("sends.log"))
    }

    fn launches(&self) -> TestResult<Vec<String>> {
        read_lines(&self.repo.path.join("runs.log"))
    }

    fn log_messages(&self) -> TestResult<Vec<String>> {
        Ok(logged_messages(&self.repo.path)?)
    }
}

/// Reads the lines the fake `hc` logged, or none when it never logged any.
fn read_lines(path: &Path) -> TestResult<Vec<String>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(fs::read_to_string(path)?.lines().map(str::to_owned).collect())
}

/// Writes a fake `hc` that lists `terminals.json` and appends each `send` and `run` to a log beside it.
fn write_fake_hc(dir: &Path) -> std::io::Result<()> {
    let dir = dir.display();
    let script = format!(
        r#"#!/usr/bin/env sh
set -eu
cmd=$1
shift
case "$cmd" in
  ls) cat '{dir}/terminals.json' ;;
  get) echo '{{"address":"t10p","parent":null,"status":null,"labels":{{}}}}' ;;
  send) printf '%s\n' "$*" >> '{dir}/sends.log' ;;
  run) printf '%s\n' "$*" >> '{dir}/runs.log' ; exit 1 ;;
esac
"#
    );
    create_executable_script(Path::new(&dir.to_string()), "fake_hc.sh", &script)
}

fn github_with_pull_request_106(status: TriageStatus, body: String) -> std::io::Result<MockServer> {
    MockServer::github(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?head=") => (200, serde_json::json!([{ "state": "open", "merged_at": null }]).to_string()),
        ("GET", "/repos/acme/app/pulls?state=open&per_page=50") => (
            200,
            serde_json::json!([{ "number": 106, "head": { "sha": HEAD_SHA, "ref": HEAD_BRANCH } }]).to_string(),
        ),
        ("GET", "/repos/acme/app/actions/runs?head_sha=sha-106&per_page=20") => (200, r#"{"workflow_runs":[]}"#.to_owned()),
        ("GET", "/repos/acme/app/commits/sha-106/statuses?per_page=100") => {
            let current = match status.lock() {
                Ok(guard) => guard.clone(),
                Err(poisoned) => poisoned.into_inner().clone(),
            };
            let statuses: Vec<_> = Some(current).filter(|s| !s.is_null()).into_iter().collect();
            (200, serde_json::json!(statuses).to_string())
        }
        ("GET", p)
            if p.contains("/pulls?state=closed")
                || p.contains("/issues?state=closed")
                || p.contains("/issues/comments?since=")
                || p.contains("/pulls/comments?since=")
                || p.contains("/reviews?") =>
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
                                "number": 106,
                                "title": "Fix 106",
                                "body": body,
                                "headRefOid": HEAD_SHA,
                                "headRefName": HEAD_BRANCH,
                                "baseRefName": "main",
                                "labels": { "nodes": [] },
                                "commits": { "nodes": [] }
                            }]
                        }
                    }
                }
            })
            .to_string(),
        ),
        ("POST", "/graphql") => (200, serde_json::json!({ "data": { "search": { "nodes": [] } } }).to_string()),
        _ => (404, "{}".to_owned()),
    }
    })
}

#[test]
fn a_bypass_reaches_the_waiting_agent_once_and_a_later_hold_reaches_it_again() -> TestResult {
    let factory = Factory::new("verdict-bypass")?;
    factory.set_terminal(Some("done"))?;
    factory.set_triage("failure", "Classifier held diff");
    factory.pass(&factory.ledger()?)?;
    assert_eq!(factory.sends()?.len(), 1, "the first verdict on a head is news to the agent");

    factory.set_triage("success", "Bypassed by the maintainer");
    factory.pass(&factory.ledger()?)?;

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 2, "{sends:?}");
    assert_eq!(
        sends[1],
        format!(
            "t10p Review triage on acme/app pull request #106 at {HEAD_SHA} is now success: Bypassed by the \
             maintainer. Triage run: {TRIAGE_RUN} If the verdict is a classifier hold (such as `Requires maintainer \
             review: Classifier held diff`) or a size hold, wait on maintainer review and make no code changes unless \
             it names a failing lint or fixed-rule failure."
        )
    );
    let messages = factory.log_messages()?;
    assert!(
        messages.iter().any(|m| m
            == "Told terminal t10p that review triage on acme/app pull request #106 is now success: Bypassed by the \
                maintainer"),
        "{messages:?}"
    );

    factory.pass(&factory.ledger()?)?;
    assert_eq!(factory.sends()?.len(), 2, "a restarted daemon does not hand the same verdict over again");

    factory.set_triage("failure", "Classifier held diff");
    factory.pass(&factory.ledger()?)?;
    let sends = factory.sends()?;
    assert_eq!(sends.len(), 3, "{sends:?}");
    assert!(sends[2].contains("is now failure: Classifier held diff."), "{}", sends[2]);
    assert_eq!(factory.launches()?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_verdict_waits_for_a_busy_agent_skips_an_errored_one_and_launches_nobody_without_one() -> TestResult {
    let factory = Factory::new("verdict-wait")?;
    let ledger = factory.ledger()?;
    factory.set_triage("success", "Bypassed by the maintainer");

    for terminal in [Some("working"), Some("error"), None] {
        factory.set_terminal(terminal)?;
        factory.pass(&ledger)?;
    }
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?, Vec::<String>::new());

    factory.set_terminal(Some("idle"))?;
    factory.pass(&ledger)?;
    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t10p Review triage on acme/app pull request #106"), "{}", sends[0]);
    Ok(())
}

#[test]
fn a_hand_started_agent_in_the_pull_requests_checkout_hears_no_verdict() -> TestResult {
    let factory = Factory::new("verdict-hand-started")?;
    factory.set_triage("success", "Bypassed by the maintainer");
    factory.list_terminals(&[serde_json::json!({ "address": "t-hand", "cwd": factory.worktree, "status": "idle" })])?;

    factory.pass(&factory.ledger()?)?;

    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_changed_verdict_waits_while_another_agent_holds_the_only_slot_and_goes_out_once_it_frees() -> TestResult {
    let factory = Factory::new("verdict-slot")?;
    let ledger = factory.ledger()?;
    factory.set_triage("success", "Bypassed by the maintainer");

    factory.set_daemon_agents("working")?;
    factory.pass(&ledger)?;

    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(ledger.handed_over_verdict("acme/app", 106, HEAD_SHA)?, None);
    let messages = factory.log_messages()?;
    assert!(
        messages.iter().any(|m| m
            == "Held a message for terminal t10p on acme/app: review triage verdict success on pull request #106, \
                because no free claude slot (1 of 1 held)."),
        "{messages:?}"
    );

    factory.set_daemon_agents("done")?;
    factory.pass(&ledger)?;
    factory.pass(&ledger)?;

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t10p Review triage on acme/app pull request #106"), "{}", sends[0]);
    Ok(())
}
