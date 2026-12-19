//! A dispatched issue's fingerprint is minted once, stored in the ledger, and carried by the agent's terminal label
//! and its worktree; a later launch reuses the stored fingerprint even after the issue's title changes.

mod support;

use std::fs;
use std::path::Path;
use std::time::Duration;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{ProjectConfig, TrackerKind};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::reconciler::DEFAULT_RECONCILERS;
use egregore_factory_rules::daemon::world::FINGERPRINT_LABEL;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{IssueId, LedgerStore, RepoId, WorktreeManager};
use egregore_factory_workflows::daemon::{DaemonDeps, PassSummary, ProjectHandle, ReadPolicy, run_pass_with};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use support::pickup_fakes::{self, FakeIssue};
use support::{
    ClassifierSet, MockServer, RecordedRequest, TempRepo, create_executable_script, daemon_log_in, github_status_reply,
    write_standard_classifiers,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const ISSUE: u64 = 54;

/// acme/app with ready issue #54 on a GitHub fake, a fake `hc` that records launches, and a ledger on disk.
struct Factory {
    work: TempRepo,
    _origin: TempRepo,
    server: MockServer,
}

impl Factory {
    fn new(prefix: &str) -> TestResult<Self> {
        let server = pickup_fakes::github_serving(vec![FakeIssue::passing(ISSUE)], rest_of_github)?;
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let work = TempRepo::new(prefix)?;
        write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
        work.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[pickup]\nunfiltered = true\n")?;
        work.init_git_with_base("main")?;
        work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        work.git(&["push", "--quiet", "-u", "origin", "main"])?;
        let dir = work.path.display();
        create_executable_script(
            &work.path,
            "fake_hc.sh",
            &format!(
                r#"#!/usr/bin/env sh
set -eu
case "$1" in
  ls) echo '{{"terminals":[]}}' ;;
  get) echo '{{"address":"t54","parent":null,"status":{{"state":"working","msg":"active"}},"labels":{{}}}}' ;;
  run) printf '%s\n' "$*" >> '{dir}/runs.log' ;;
esac
"#
            ),
        )?;
        Ok(Self { work, _origin: origin, server })
    }

    fn ledger(&self) -> TestResult<SqliteLedger> {
        Ok(SqliteLedger::open(&self.work.path.join("egregore.db"))?)
    }

    fn pass(&self) -> TestResult<PassSummary> {
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n[harnesses.claude]\n\
             daytime_slots = 2\nnighttime_slots = 2\ndefault_model = \"sonnet\"\ndefault_effort = \"high\"\n",
            self.work.path.display()
        ))?;
        let repo = RepoId::parse("acme/app")?;
        let manifest = ProjectConfig::load_from_repo(&self.work.path)?;
        let base = &self.server.base_url;
        let github = GitHubAdapter::with_urls(repo.clone(), base, format!("{base}/graphql"), "tok")
            .with_pickup(manifest.pickup_filter(), manifest.tracker.effective_maintainer(&repo));
        let projects =
            [ProjectHandle { repo, path: self.work.path.clone(), config: manifest, tracker: &github, forge: &github }];
        let launcher = HerdrAdapter::with_bin(
            self.work.path.join("fake_hc.sh").display().to_string(),
            Duration::from_secs(2),
            Duration::from_millis(20),
        )
        .with_command_builder(support::default_harness_builder());
        let ledger = self.ledger()?;
        let log = daemon_log_in(&self.work.path)?;
        let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
        let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger: &ledger,
            runtime_state: &test_swarm,
            mirrors: &test_mirrors,
            specs: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
        };
        Ok(run_pass_with(&config, &projects, &deps, &DEFAULT_RECONCILERS, ReadPolicy::Strict, 14, 1_796_602_200)?)
    }

    fn launches(&self) -> TestResult<String> {
        Ok(fs::read_to_string(self.work.path.join("runs.log"))?)
    }

    /// Returns the fingerprints the checkouts of acme/app carry, the main checkout's included.
    fn checkout_fingerprints(&self) -> TestResult<Vec<Option<Fingerprint>>> {
        let checkouts = LocalWorktreeManager.list_checkouts(&self.work.path)?;
        Ok(checkouts.into_iter().map(|checkout| checkout.fingerprint).collect())
    }
}

fn repo() -> TestResult<RepoId> {
    Ok(RepoId::parse("acme/app")?)
}

/// Answers the GitHub reads a pass makes besides issue searches: issue #54 reads as clear work.
fn rest_of_github(req: &RecordedRequest) -> (u16, String) {
    if let Some(reply) = github_status_reply(req) {
        return reply;
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-06T00:00:00Z" }] })
                .to_string(),
        ),
        ("GET", p) if p.contains("/pulls?") || p.contains("/issues?state=closed") || p.ends_with("/comments?per_page=100") => {
            (200, "[]".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("issue(number:") => {
            let issue = serde_json::json!({
                "number": ISSUE,
                "title": format!("Issue {ISSUE}"),
                "body": "# Description\n\nAdd the flag.\n",
                "createdAt": "2026-12-02T00:00:00Z",
                "status": { "name": "Todo" },
                "labels": { "nodes": [] },
                "blockedBy": { "nodes": [] },
                "comments": { "nodes": [] }
            });
            (200, serde_json::json!({ "data": { "repository": { "issue": issue } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": [] } } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    }
}

fn labelled(launches: &str, fingerprint: &Fingerprint) -> bool {
    launches.contains(&format!("--label {FINGERPRINT_LABEL}={fingerprint}"))
}

#[test]
fn a_dispatched_issue_carries_one_fingerprint_in_the_ledger_the_agent_label_and_the_worktree() -> TestResult {
    let factory = Factory::new("fp-dispatch")?;

    let summary = factory.pass()?;

    let [plan] = &summary.launched[..] else {
        return Err(format!("expected one launch, got {:?}", summary.launched).into());
    };
    let minted = Fingerprint::mint(&repo()?, &IssueId::GitHub(ISSUE), &plan.issue.title);
    assert_eq!(plan.fingerprint, minted);
    assert_eq!(
        factory.ledger()?.fingerprints(&repo()?, TrackerKind::GitHub)?,
        [(IssueId::GitHub(ISSUE), minted.clone())]
    );
    assert!(labelled(&factory.launches()?, &minted), "{}", factory.launches()?);
    assert_eq!(factory.checkout_fingerprints()?, [None, Some(minted)], "the main checkout carries none");
    Ok(())
}

#[test]
fn a_fingerprint_minted_under_an_earlier_title_survives_a_restart_and_is_reused() -> TestResult {
    let factory = Factory::new("fp-restart")?;
    let earlier = Fingerprint::mint(&repo()?, &IssueId::GitHub(ISSUE), "Before the rename");
    factory.ledger()?.record_fingerprint(&repo()?, &IssueId::GitHub(ISSUE), &earlier)?;

    let summary = factory.pass()?;

    let [plan] = &summary.launched[..] else {
        return Err(format!("expected one launch, got {:?}", summary.launched).into());
    };
    assert_ne!(Fingerprint::mint(&repo()?, &IssueId::GitHub(ISSUE), &plan.issue.title), earlier);
    assert_eq!(plan.fingerprint, earlier);
    assert_eq!(
        factory.ledger()?.fingerprints(&repo()?, TrackerKind::GitHub)?,
        [(IssueId::GitHub(ISSUE), earlier.clone())]
    );
    assert!(labelled(&factory.launches()?, &earlier), "{}", factory.launches()?);
    assert_eq!(factory.checkout_fingerprints()?, [None, Some(earlier)]);
    Ok(())
}

#[test]
fn the_fingerprint_file_lives_in_the_worktree_git_directory() -> TestResult {
    let factory = Factory::new("fp-gitdir")?;

    factory.pass()?;

    let worktree = factory.work.path.join(".agents/worktrees");
    let entries: Vec<_> = fs::read_dir(&worktree)?.collect::<Result<_, _>>()?;
    let [entry] = &entries[..] else {
        return Err(format!("expected one worktree in {}", worktree.display()).into());
    };
    let git_file = fs::read_to_string(entry.path().join(".git"))?;
    let git_dir = Path::new(git_file.trim().trim_start_matches("gitdir: "));
    assert!(git_dir.join("egregore-fingerprint").is_file(), "{}", git_dir.display());
    assert_eq!(
        LocalWorktreeManager.read_fingerprint(&entry.path())?.map(|fp| fp.to_string()),
        Some(fs::read_to_string(git_dir.join("egregore-fingerprint"))?.trim().to_owned())
    );
    Ok(())
}

#[test]
fn a_worktree_left_without_a_fingerprint_takes_the_issues_and_its_agent_launches() -> TestResult {
    let factory = Factory::new("fp-adopt")?;
    let existing = LocalWorktreeManager.open_or_reuse(
        &factory.work.path,
        "main",
        "issue-54",
        &format!("egregore/issue-{ISSUE}"),
    )?;

    let summary = factory.pass()?;

    let [plan] = &summary.launched[..] else {
        return Err(format!("expected one launch, got {:?}", summary.launched).into());
    };
    assert_eq!(LocalWorktreeManager.read_fingerprint(&existing)?, Some(plan.fingerprint.clone()));
    assert!(labelled(&factory.launches()?, &plan.fingerprint), "{}", factory.launches()?);
    Ok(())
}

#[test]
fn a_worktree_carrying_another_fingerprint_than_the_ledger_holds_starts_no_agent() -> TestResult {
    let factory = Factory::new("fp-refuse")?;
    let stored = Fingerprint::parse("stored-aaaaaa").ok_or("fingerprint")?;
    factory.ledger()?.record_fingerprint(&repo()?, &IssueId::GitHub(ISSUE), &stored)?;
    let existing = LocalWorktreeManager.open_or_reuse(
        &factory.work.path,
        "main",
        "issue-54",
        &format!("egregore/issue-{ISSUE}"),
    )?;
    let other = Fingerprint::parse("thr-bbbbbb").ok_or("fingerprint")?;
    LocalWorktreeManager.write_fingerprint(&existing, &other)?;

    let summary = factory.pass()?;

    assert!(summary.launched.is_empty(), "{:?}", summary.launched);
    assert!(!factory.work.path.join("runs.log").exists());
    assert_eq!(LocalWorktreeManager.read_fingerprint(&existing)?, Some(other));
    Ok(())
}

#[test]
fn after_the_ledger_loses_a_fingerprint_dispatch_takes_the_one_its_worktree_carries() -> TestResult {
    let factory = Factory::new("fp-ledger-lost")?;
    let existing = LocalWorktreeManager.open_or_reuse(
        &factory.work.path,
        "main",
        "issue-54",
        &format!("egregore/issue-{ISSUE}"),
    )?;
    let carried = Fingerprint::parse("before-dddddd").ok_or("fingerprint")?;
    LocalWorktreeManager.write_fingerprint(&existing, &carried)?;

    let summary = factory.pass()?;

    let launched: Vec<&Fingerprint> = summary.launched.iter().map(|plan| &plan.fingerprint).collect();
    assert_eq!(launched, [&carried]);
    assert_eq!(
        factory.ledger()?.fingerprints(&repo()?, TrackerKind::GitHub)?,
        [(IssueId::GitHub(ISSUE), carried.clone())]
    );
    assert!(labelled(&factory.launches()?, &carried), "{}", factory.launches()?);
    Ok(())
}
