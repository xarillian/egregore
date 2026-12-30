//! The daemon gives an idle agent a slot on its harness before it messages it, holds the message while the harness is
//! full, and hands slots to pull request work before spec handovers and the queue.

use crate::support;
use std::fs;
use std::path::{Path, PathBuf};

use crate::support::TestResult;
use crate::support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages, recorded,
};
use egregore_contracts::SwarmRuntimeState;
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind, issue_subject};
use egregore_factory_rules::daemon::world::FINGERPRINT_LABEL;
use egregore_factory_rules::fingerprint::{Fingerprint, with_marker};
use egregore_factory_rules::ports::{DaemonPollingState, HeldMessage, IssueId, LedgerStore, RepoId, WorktreeManager};
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, PassSummary, ProjectHandle, run_pass};
use egregore_factory_workflows::status::collect_status;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

const NOW: u64 = 1_796_385_600;
const FAILED_AT: &str = "2026-12-04T11:40:00Z";
const HEAD_SHA: &str = "sha-red-ci";
const RUN_URL: &str = "https://github.com/acme/app/actions/runs/47";
const REPAIR_BRANCH: &str = "egregore/issue-22";

/// acme/app with pull request #22 red past the repair delay and fingerprinted as factory work for issue #22, a fake
/// forge listing `issues`, and a fake `hc` whose terminals a test sets.
struct Factory {
    repo: TempRepo,
    main_checkout: PathBuf,
    github: MockServer,
    swarm: egregore_swarm_core::InMemorySwarmState,
    mirrors: egregore_factory_workflows::daemon::InMemoryMirrorStore,
}

impl Factory {
    fn new(prefix: &str, issues: serde_json::Value, manifest: &str) -> TestResult<Self> {
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;

        let repo = TempRepo::new(prefix)?;
        support::write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
        repo.write(".agents/egregore.toml", manifest)?;
        repo.write("README.md", "ok\n")?;
        repo.init_git_with_base("main")?;
        repo.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        repo.git(&["push", "--quiet", "-u", "origin", "main"])?;
        let main_checkout = fs::canonicalize(&repo.path)?;
        write_fake_hc(&repo.path)?;

        let repair = minted(22)?;
        let github = github_with_red_pull_request(issues, with_marker("Closes #22", &repair))?;
        let factory = Self {
            repo,
            main_checkout,
            github,
            swarm: egregore_swarm_core::InMemorySwarmState::new(),
            mirrors: egregore_factory_workflows::daemon::InMemoryMirrorStore::new(),
        };
        factory.record_fingerprint(22)?;
        factory.set_terminals(&[])?;
        Ok(factory)
    }

    /// Records in the ledger the fingerprint egregore minted when it claimed issue `number`.
    fn record_fingerprint(&self, number: u64) -> TestResult {
        let ledger = SqliteLedger::open(&self.repo.path.join("egregore.db"))?;
        ledger.record_fingerprint(&RepoId::parse("acme/app")?, &IssueId::GitHub(number), &minted(number)?)?;
        Ok(())
    }

    /// Adds a worktree for issue `number` whose git directory carries its fingerprint, as egregore leaves one it created.
    fn add_worktree(&self, number: u64) -> TestResult<PathBuf> {
        let wt = self.main_checkout.join(".agents/worktrees").join(format!("issue-{number}"));
        let branch = format!("egregore/issue-{number}");
        self.repo.git(&["worktree", "add", "--quiet", "-b", &branch, &wt.display().to_string()])?;
        LocalWorktreeManager.write_fingerprint(&wt, &minted(number)?)?;
        Ok(wt)
    }

    fn set_terminals(&self, terminals: &[serde_json::Value]) -> TestResult {
        fs::write(self.repo.path.join("terminals.json"), serde_json::json!({ "terminals": terminals }).to_string())?;
        Ok(())
    }

    fn pass(&self, ledger: &SqliteLedger) -> TestResult<PassSummary> {
        let specs = support::spec_store::MemorySpecStore::new();
        self.pass_with_specs(ledger, &specs)
    }

    fn pass_with_specs(
        &self,
        ledger: &SqliteLedger,
        specs: &support::spec_store::MemorySpecStore,
    ) -> TestResult<PassSummary> {
        let harness = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\
                       default_model = \"claude-sonnet\"\ndefault_effort = \"high\"\n";
        self.with_specs(ledger, specs, harness, |config, projects, deps| {
            run_pass(config, projects, deps, 14, NOW, &PassContext::default())
        })
    }

    /// Runs `act` against acme/app with the machine config's harness and role pool tables set to `slots`.
    fn with<T>(
        &self,
        ledger: &SqliteLedger,
        slots: &str,
        act: impl FnOnce(&DaemonConfig, &[ProjectHandle<'_>], &DaemonDeps<'_>) -> egregore_factory_rules::error::Result<T>,
    ) -> TestResult<T> {
        let specs = support::spec_store::MemorySpecStore::new();
        self.with_specs(ledger, &specs, slots, act)
    }

    fn with_specs<T>(
        &self,
        ledger: &SqliteLedger,
        specs: &support::spec_store::MemorySpecStore,
        slots: &str,
        act: impl FnOnce(&DaemonConfig, &[ProjectHandle<'_>], &DaemonDeps<'_>) -> egregore_factory_rules::error::Result<T>,
    ) -> TestResult<T> {
        let config = DaemonConfig::parse(&format!(
            "\n\
             [projects.\"acme/app\"]\npath = \"{}\"\n\n{slots}",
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
        let launcher = support::fake_hc_launcher(&self.repo.path.join("fake_hc.sh"));
        let log = daemon_log_in(&self.repo.path)?;
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger,
            runtime_state: &self.swarm,
            mirrors: &self.mirrors,
            specs,
            board: specs,
            log: &log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        Ok(act(&config, &projects, &deps)?)
    }

    fn sends(&self) -> TestResult<Vec<String>> {
        Ok(recorded(&self.repo.path.join("sends.log"), "\n")?)
    }

    fn launches(&self) -> TestResult<Vec<String>> {
        Ok(recorded(&self.repo.path.join("runs.log"), "\n")?)
    }

    fn log_messages(&self) -> TestResult<Vec<String>> {
        Ok(logged_messages(&self.repo.path)?)
    }
}

/// Returns the fingerprint egregore mints for issue `number` of acme/app.
fn minted(number: u64) -> TestResult<Fingerprint> {
    Ok(Fingerprint::mint(&RepoId::parse("acme/app")?, &IssueId::GitHub(number), &format!("Fix #{number}")))
}

/// An agent terminal the daemon launched on `claude/model` for issue `issue` of acme/app.
fn agent_on(
    address: &str,
    cwd: &Path,
    status: &str,
    stage: &str,
    issue: u64,
    model: &str,
) -> TestResult<serde_json::Value> {
    let mut terminal = agent(address, cwd, status, stage, issue)?;
    terminal["labels"]["egregore.model"] = serde_json::json!(model);
    Ok(terminal)
}

/// An agent terminal the daemon launched on `claude` for issue `issue` of acme/app, carrying its fingerprint.
fn agent(address: &str, cwd: &Path, status: &str, stage: &str, issue: u64) -> TestResult<serde_json::Value> {
    Ok(serde_json::json!({
        "address": address,
        "cwd": cwd,
        "status": status,
        "labels": {
            "egregore.harness": "claude",
            "egregore.repo": "acme/app",
            "egregore.stage": stage,
            "egregore.issue": format!("#{issue}"),
            (FINGERPRINT_LABEL): minted(issue)?.as_str(),
        }
    }))
}

fn issue_node(number: u64, title: &str, status: &str) -> serde_json::Value {
    serde_json::json!({
        "number": number,
        "title": title,
        "createdAt": "2026-12-01T00:00:00Z",
        "issueType": null,
        "status": { "name": status },
        "labels": { "nodes": [] },
        "blockedBy": { "nodes": [] }
    })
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
  get) echo '{{"address":"t0","parent":null,"status":null,"labels":{{}}}}' ;;
  send) printf '%s\n' "$*" >> '{shown}/sends.log' ;;
  run) printf '%s\n' "$*" >> '{shown}/runs.log' ; exit 1 ;;
esac
"#
    );
    create_executable_script(dir, "fake_hc.sh", &script)
}

fn github_with_red_pull_request(issues: serde_json::Value, body: String) -> std::io::Result<MockServer> {
    MockServer::github(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?head=") => {
            (200, serde_json::json!([{ "number": 7, "state": "open", "merged_at": null, "base": { "ref": "main" } }]).to_string())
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
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [{
                                "number": 22,
                                "title": "Fix #22",
                                "body": body,
                                "headRefOid": HEAD_SHA,
                                "isCrossRepository": false,
                                "headRefName": REPAIR_BRANCH,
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
        ("POST", "/graphql") => {
            (200, serde_json::json!({ "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": issues } } }).to_string())
        }
        ("GET", p) if p.contains("/commits/") && p.contains("/statuses") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    }
    })
}

#[test]
fn a_ci_repair_for_an_idle_agent_waits_for_a_slot_across_passes_and_costs_no_attempt_while_held() -> TestResult {
    let factory = Factory::new("slots-held", serde_json::json!([]), "default_branch = \"main\"\n")?;
    let repairing = factory.add_worktree(22)?;
    let elsewhere = factory.add_worktree(9)?;
    let ledger = SqliteLedger::open(&factory.repo.path.join("egregore.db"))?;

    factory.set_terminals(&[
        agent("t22", &repairing, "idle", "implement", 22)?,
        agent("t9", &elsewhere, "working", "implement", 9)?,
    ])?;
    let first = factory.pass(&ledger)?;

    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(factory.launches()?, Vec::<String>::new());
    let held = HeldMessage {
        terminal: "t22".to_owned(),
        about: "CI repair for pull request #22".to_owned(),
        reason: "no free claude slot (1 of 1 held)".to_owned(),
    };
    assert_eq!(first.held_messages, [(RepoId::parse("acme/app")?, held.clone())]);
    assert!(
        factory
            .log_messages()?
            .iter()
            .any(|m| m == "CI repair for pull request #22 wait: no free claude slot (1 of 1 held) [app]"),
        "{:?}",
        factory.log_messages()?
    );
    assert_eq!(ledger.ci_repair_attempts(&RepoId::parse("acme/app")?, 22, HEAD_SHA)?, 0);
    assert_eq!(factory.swarm.held_messages(&RepoId::parse("acme/app")?)?, [(held, NOW)]);

    factory.set_terminals(&[
        agent("t22", &repairing, "idle", "implement", 22)?,
        agent("t9", &elsewhere, "done", "implement", 9)?,
    ])?;
    let second = factory.pass(&ledger)?;

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t22 CI workflow `CI` failed on acme/app pull request #22"), "{}", sends[0]);
    assert_eq!(second.repaired_prs, [22]);
    assert_eq!(ledger.ci_repair_attempts(&RepoId::parse("acme/app")?, 22, HEAD_SHA)?, 1);
    assert_eq!(factory.swarm.held_messages(&RepoId::parse("acme/app")?)?, []);
    Ok(())
}

#[test]
fn with_one_slot_the_ci_repair_goes_out_and_the_spec_handover_and_the_ready_issue_wait() -> TestResult {
    let issues =
        serde_json::json!([issue_node(6, "Specced work", "In progress"), issue_node(8, "Ready work", "Todo"),]);
    let factory = Factory::new("slots-order", issues, "default_branch = \"main\"\n\n[spec]\nenabled = true\n")?;
    let repairing = factory.add_worktree(22)?;
    let specced = factory.add_worktree(6)?;
    factory.record_fingerprint(6)?;
    let ledger = SqliteLedger::open(&factory.repo.path.join("egregore.db"))?;
    let (repo, issue) = (RepoId::parse("acme/app")?, IssueId::GitHub(6));
    let claim =
        EffectKey { kind: EffectKind::Claim, subject: issue_subject(&repo, &issue), event: "episode 0".to_owned() };
    ledger.record_effect(&claim, NOW - 3_600)?;
    let specs = support::spec_store::MemorySpecStore::new();
    use egregore_factory_rules::ports::SpecStore as _;
    let spec = specs.save_spec(&egregore_factory_rules::ports::NewStoredSpec {
        repo,
        issue,
        episode: 0,
        commit_sha: "abc".to_owned(),
        author_id: "servitor".to_owned(),
        body: "1. Do it.\n".to_owned(),
        created_at: NOW - 3_600,
    })?;
    let approval = egregore_factory_rules::ports::SpecRuling {
        verdict: egregore_factory_rules::ports::SpecVerdict::Approved,
        by: "aeon".to_owned(),
        reason: String::new(),
        at: NOW - 60,
    };
    specs.rule_on_spec(&spec, &approval)?;
    factory.set_terminals(&[
        agent("t22", &repairing, "idle", "implement", 22)?,
        agent("t6", &specced, "done", "spec", 6)?,
    ])?;

    let summary = factory.pass_with_specs(&ledger, &specs)?;

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t22 "), "{}", sends[0]);
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert!(summary.launched.is_empty(), "{:?}", summary.launched);
    let messages = factory.log_messages()?;
    assert!(
        messages
            .iter()
            .any(|m| m == "#8 wait: no free spec slot: claude/claude-sonnet (no free claude slot (1 of 1 held)) [app]"),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m
            == "#6 wait: no free implementation slot: claude/claude-sonnet (no free claude slot (1 of \
                1 held)) [app]"),
        "{messages:?}"
    );
    Ok(())
}

const ROLE_POOLS: &str = r#"
[harnesses.claude]
daytime_slots = 3
nighttime_slots = 3
default_model = "claude-sonnet"
default_effort = "high"

[[role_slots]]
role = "spec"
harness = "claude"
model = "fable"
daytime_slots = 1
nighttime_slots = 1

[[role_slots]]
role = "implementation"
harness = "claude"
daytime_slots = 1
nighttime_slots = 1
"#;

#[test]
fn work_waits_for_a_full_implementation_pool_on_a_harness_with_free_slots_and_status_shows_each_pool() -> TestResult {
    let issues = serde_json::json!([issue_node(8, "Ready work", "Todo")]);
    let factory = Factory::new("slots-roles", issues, "default_branch = \"main\"\n")?;
    factory.add_worktree(22)?;
    let implementing = factory.add_worktree(9)?;
    let speccing = factory.add_worktree(6)?;
    let ledger = SqliteLedger::open(&factory.repo.path.join("egregore.db"))?;
    factory.set_terminals(&[
        agent_on("t9", &implementing, "working", "implement", 9, "claude-sonnet")?,
        agent_on("t6", &speccing, "working", "spec", 6, "fable")?,
    ])?;

    let summary = factory.with(&ledger, ROLE_POOLS, |config, projects, deps| {
        run_pass(config, projects, deps, 14, NOW, &PassContext::default())
    })?;
    let status =
        factory.with(&ledger, ROLE_POOLS, |config, projects, deps| collect_status(config, projects, deps, 14, NOW))?;

    assert!(summary.launched.is_empty(), "{:?}", summary.launched);
    assert_eq!(factory.launches()?, Vec::<String>::new());
    let full = "no free implementation slot: claude/claude-sonnet (1 of 1 held)";
    let messages = factory.log_messages()?;
    assert!(messages.contains(&format!("#8 wait: {full} [app]")), "{messages:?}");
    assert!(messages.contains(&format!("#22 wait: {full} [app]")), "{messages:?}");
    let lines = status.lines();
    let role_block: Vec<&str> =
        lines.iter().skip_while(|line| *line != "Role slots").take(3).map(String::as_str).collect();
    assert_eq!(
        role_block,
        [
            "Role slots",
            "  spec: claude/fable 1 of 1 held (t6)",
            "  implementation: claude/claude-sonnet 1 of 1 held (t9)"
        ]
    );
    Ok(())
}

#[test]
fn a_daemon_paused_before_its_pass_acts_sends_no_ci_repair_it_planned() -> TestResult {
    // Setup
    let factory = Factory::new("slots-paused", serde_json::json!([]), "default_branch = \"main\"\n")?;
    let repairing = factory.add_worktree(22)?;
    let ledger = SqliteLedger::open(&factory.repo.path.join("egregore.db"))?;
    factory.set_terminals(&[agent("t22", &repairing, "idle", "implement", 22)?])?;
    ledger.set_daemon_polling_state(DaemonPollingState::Paused, NOW)?;

    // Execute
    let summary = factory.pass(&ledger)?;

    // Assert
    assert_eq!(factory.sends()?, Vec::<String>::new());
    assert_eq!(summary.repaired_prs, Vec::<u64>::new());
    assert_eq!(ledger.ci_repair_attempts(&RepoId::parse("acme/app")?, 22, HEAD_SHA)?, 0);
    Ok(())
}
