//! The daemon merges a pull request that passed review triage on a head built on the tip of `main`, brings `main`
//! into one that fell behind and tells its agent once the new head shows, and hands a conflicting pull request to its
//! agent, on GitHub and on GitLab. Pull request #7 is factory work: the ledger holds its fingerprint, its body carries the
//! marker, its worktree's git directory carries the fingerprint, and its agent carries the fingerprint label.

mod support;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{CiConfig, ProjectConfig};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::world::FINGERPRINT_LABEL;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{CodeForge, IssueId, IssueTracker, LedgerStore, RepoId, WorktreeManager};
use egregore_factory_workflows::daemon::{DaemonDeps, ProjectHandle, run_pass};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages, written_field,
};

const NOW: u64 = 1_796_385_600;
const TIP: &str = "tip-main";
const HEAD: &str = "sha-head";
const UPDATED_HEAD: &str = "sha-updated";
const BRANCH: &str = "egregore/issue-7";
const FAILED_MAIN_RUN: &str = "https://ci.example/main/9";

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// What holds of pull request #7 and `main` on the fake forge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fact {
    BuiltOnTip,
    TriagePassed,
    Conflicting,
    UnresolvedThread,
    MainCiFailed,
    HeadMovesBeforeMerge,
    HeadCiFailed,
    Draft,
    /// The passing `Review triage` status came from the agent identity rather than GitHub Actions.
    TriageByAgent,
}

struct PullRequest {
    head: String,
    body: String,
    facts: BTreeSet<Fact>,
}

impl PullRequest {
    fn has(&self, fact: Fact) -> bool {
        self.facts.contains(&fact)
    }
}

type Shared = Arc<Mutex<PullRequest>>;

fn lock(pr: &Shared) -> MutexGuard<'_, PullRequest> {
    pr.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Stands in for the forge's asynchronous update of the branch, whose new head waits on review triage.
fn land_branch_update(pr: &Shared) {
    let mut pr = lock(pr);
    pr.head = UPDATED_HEAD.to_owned();
    pr.facts.insert(Fact::BuiltOnTip);
    pr.facts.remove(&Fact::TriagePassed);
}

/// A checkout of `acme/app` that merges by squash, with #7's branch in a managed worktree carrying #7's fingerprint.
struct Factory {
    repo: TempRepo,
    worktree: PathBuf,
    fingerprint: Fingerprint,
    swarm: egregore_swarm_core::InMemorySwarmState,
    mirrors: egregore_factory_workflows::daemon::InMemoryMirrorStore,
}

impl Factory {
    fn new(prefix: &str, forge_kind: &str) -> TestResult<Self> {
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let repo = TempRepo::new(prefix)?;
        support::write_standard_classifiers(&repo, ClassifierSet::IssuesOnly)?;
        repo.write(
            ".agents/egregore.toml",
            &format!(
                "default_branch = \"main\"\nverify_cmd = [\"cargo\", \"test\"]\n\n[forge]\nkind = \"{forge_kind}\"\n\n\
                 [tracker]\nkind = \"{forge_kind}\"\n\n[review]\nauto_merge = \"squash\"\n"
            ),
        )?;
        repo.write("README.md", "ok\n")?;
        repo.init_git_with_base("main")?;
        repo.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        repo.git(&["push", "--quiet", "-u", "origin", "main"])?;
        write_fake_hc(&repo.path)?;
        let worktree = fs::canonicalize(&repo.path)?.join(".agents/worktrees/issue-7");
        repo.git(&["worktree", "add", "--quiet", "-b", BRANCH, &worktree.display().to_string()])?;

        let issue = if forge_kind == "gitlab" { IssueId::GitLab(7) } else { IssueId::GitHub(7) };
        let repo_id = RepoId::parse("acme/app")?;
        let fingerprint = Fingerprint::mint(&repo_id, &issue, "Fix #7");
        LocalWorktreeManager.write_fingerprint(&worktree, &fingerprint)?;
        let factory = Self {
            repo,
            worktree,
            fingerprint,
            swarm: egregore_swarm_core::InMemorySwarmState::new(),
            mirrors: egregore_factory_workflows::daemon::InMemoryMirrorStore::new(),
        };
        factory.ledger()?.record_fingerprint(&repo_id, &issue, &factory.fingerprint)?;
        factory.set_agent(None)?;
        Ok(factory)
    }

    /// Returns pull request #7 at `HEAD` with `facts`, its body ending with the fingerprint marker.
    fn pull_request(&self, facts: &[Fact]) -> Shared {
        let body = format!("Closes #7\n\n{}", self.fingerprint.marker());
        Arc::new(Mutex::new(PullRequest { head: HEAD.to_owned(), body, facts: facts.iter().copied().collect() }))
    }

    /// Puts an agent carrying #7's fingerprint with `status` in #7's worktree, or no agent at all.
    fn set_agent(&self, status: Option<&str>) -> TestResult {
        let labels =
            serde_json::json!({ "egregore.harness": "claude", (FINGERPRINT_LABEL): self.fingerprint.as_str() });
        let terminals: Vec<_> = status
            .into_iter()
            .map(|status| {
                serde_json::json!({ "address": "t7", "cwd": self.worktree, "status": status, "labels": labels })
            })
            .collect();
        fs::write(self.repo.path.join("terminals.json"), serde_json::json!({ "terminals": terminals }).to_string())?;
        Ok(())
    }

    fn pass<F: CodeForge + IssueTracker>(&self, forge: &F, ledger: &SqliteLedger) -> TestResult {
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n\
             [harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\
             default_model = \"claude-sonnet\"\ndefault_effort = \"high\"\n",
            self.repo.path.display()
        ))?;
        let projects = [ProjectHandle {
            repo: RepoId::parse("acme/app")?,
            path: self.repo.path.clone(),
            config: ProjectConfig {
                ci: CiConfig { max_repair_attempts: 1, ..CiConfig::default() },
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
        run_pass(&config, &projects, &deps, 14, NOW)?;
        Ok(())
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
    let shown = dir.display();
    let script = format!(
        r#"#!/usr/bin/env sh
set -eu
cmd=$1
shift
case "$cmd" in
  ls) cat '{shown}/terminals.json' ;;
  get) echo '{{"address":"t9","parent":null,"status":{{"state":"working","msg":"resolving"}},"labels":{{}}}}' ;;
  send) printf '%s\n' "$*" >> '{shown}/sends.log' ;;
  run) printf '%s\n' "$*" end-of-run >> '{shown}/runs.log' ;;
esac
"#
    );
    create_executable_script(dir, "fake_hc.sh", &script)
}

/// Returns the bodies of the `PUT` requests the forge took on `path`.
fn writes_to(server: &MockServer, path: &str) -> Vec<String> {
    server.requests().into_iter().filter(|r| r.method == "PUT" && r.path == path).map(|r| r.body).collect()
}

fn count(messages: &[String], wanted: &str) -> usize {
    messages.iter().filter(|m| *m == wanted).count()
}

const GITHUB_MERGE: &str = "/repos/acme/app/pulls/7/merge";
const GITHUB_UPDATE: &str = "/repos/acme/app/pulls/7/update-branch";

fn github(pr: &Shared) -> TestResult<(MockServer, GitHubAdapter)> {
    let served = Arc::clone(pr);
    let server = MockServer::github(move |req| {
        let pr = lock(&served);
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => (200, github_main_runs(&pr).to_string()),
            ("GET", "/repos/acme/app/branches/main") => {
                (200, serde_json::json!({ "name": "main", "commit": { "sha": TIP } }).to_string())
            }
            ("GET", p) if p == format!("/repos/acme/app/compare/{TIP}...{}", pr.head) => {
                (200, serde_json::json!({ "behind_by": if pr.has(Fact::BuiltOnTip) { 0 } else { 3 } }).to_string())
            }
            ("PUT", GITHUB_MERGE) if pr.has(Fact::HeadMovesBeforeMerge) => {
                (409, r#"{"message":"Head branch was modified"}"#.to_owned())
            }
            ("PUT", GITHUB_MERGE) => (200, r#"{"merged":true}"#.to_owned()),
            ("PUT", GITHUB_UPDATE) => (202, r#"{"message":"Updating pull request branch."}"#.to_owned()),
            ("GET", p) if p.contains("/pulls?head=") => {
                (200, serde_json::json!([{ "state": "open", "merged_at": null }]).to_string())
            }
            ("GET", p)
                if p.contains("/pulls?")
                    || p.contains("/issues?state=closed")
                    || p.contains("/comments?")
                    || p.contains("/reviews?") =>
            {
                (200, "[]".to_owned())
            }
            ("POST", "/graphql") if req.body.contains("pullRequests(") => {
                (200, github_open_pull_requests(&pr).to_string())
            }
            ("POST", "/graphql") => (200, r#"{"data":{"search":{"nodes":[]}}}"#.to_owned()),
            ("GET", p) if p.contains("/commits/") && p.contains("/statuses") => (200, "[]".to_owned()),
            _ => (404, "{}".to_owned()),
        }
    })?;
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("acme/app")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );
    Ok((server, forge))
}

fn github_main_runs(pr: &PullRequest) -> serde_json::Value {
    let (conclusion, url) = if pr.has(Fact::MainCiFailed) {
        ("failure", FAILED_MAIN_RUN)
    } else {
        ("success", "https://ci.example/main/8")
    };
    serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": url, "conclusion": conclusion, "created_at": "2026-12-04T00:00:00Z" }] })
}

fn github_open_pull_requests(pr: &PullRequest) -> serde_json::Value {
    let contexts = if pr.has(Fact::TriagePassed) {
        serde_json::json!([{
            "context": "Review triage",
            "state": "SUCCESS",
            "description": "Passed",
            "creator": { "__typename": "Bot", "login": if pr.has(Fact::TriageByAgent) { "egregore-servitor" } else { "github-actions" } }
        }])
    } else {
        serde_json::json!([])
    };
    serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": [{
        "number": 7,
        "title": "Fix #7",
        "body": pr.body,
        "headRefOid": pr.head,
        "headRefName": BRANCH,
        "baseRefName": "main",
        "isDraft": pr.has(Fact::Draft),
        "mergeable": if pr.has(Fact::Conflicting) { "CONFLICTING" } else { "MERGEABLE" },
        "reviewThreads": { "totalCount": 1, "nodes": [{ "isResolved": !pr.has(Fact::UnresolvedThread) }] },
        "labels": { "nodes": [] },
        "commits": { "nodes": [{ "commit": { "status": { "contexts": contexts }, "checkSuites": { "nodes": [{
            "status": "COMPLETED",
            "conclusion": if pr.has(Fact::HeadCiFailed) { "FAILURE" } else { "SUCCESS" },
            "createdAt": "2026-12-04T11:00:00Z",
            "updatedAt": "2026-12-04T11:00:00Z",
            "workflowRun": { "url": "https://ci.example/7", "workflow": { "name": "CI" } }
        }] } } }] }
    }] } } } })
}

#[test]
fn github_merges_a_passing_pull_request_built_on_the_tip_of_main_by_its_head_sha() -> TestResult {
    let factory = Factory::new("merge-gh", "github")?;
    let pr = factory.pull_request(&[Fact::BuiltOnTip, Fact::TriagePassed]);
    let (server, forge) = github(&pr)?;
    let ledger = factory.ledger()?;

    factory.pass(&forge, &ledger)?;

    let merges = writes_to(&server, GITHUB_MERGE);
    assert_eq!(merges.len(), 1, "{merges:?}");
    let body: serde_json::Value = serde_json::from_str(&merges[0])?;
    assert_eq!(body, serde_json::json!({ "sha": HEAD, "merge_method": "squash" }));
    assert_eq!(writes_to(&server, GITHUB_UPDATE), Vec::<String>::new());
    let merged = format!(
        "Merged acme/app pull request #7 at {HEAD} by squash because review triage passed on a head built on the tip \
         of main."
    );
    assert_eq!(count(&factory.log_messages()?, &merged), 1);

    factory.pass(&forge, &ledger)?;
    assert_eq!(writes_to(&server, GITHUB_MERGE).len(), 1, "a merged head is not merged again");
    Ok(())
}

#[test]
fn github_leaves_a_pull_request_whose_branch_moved_before_the_merge_for_the_next_pass() -> TestResult {
    let factory = Factory::new("merge-gh-moved", "github")?;
    let pr = factory.pull_request(&[Fact::BuiltOnTip, Fact::TriagePassed, Fact::HeadMovesBeforeMerge]);
    let (server, forge) = github(&pr)?;
    let ledger = factory.ledger()?;

    factory.pass(&forge, &ledger)?;

    let left = format!(
        "Left acme/app pull request #7 for the next pass because its branch moved past {HEAD} before the merge."
    );
    assert_eq!(count(&factory.log_messages()?, &left), 1);

    lock(&pr).facts.remove(&Fact::HeadMovesBeforeMerge);
    factory.pass(&forge, &ledger)?;
    assert_eq!(writes_to(&server, GITHUB_MERGE).len(), 2, "the refused merge is tried again");
    Ok(())
}

#[test]
fn github_merges_nothing_while_a_review_thread_is_unresolved_or_main_is_red() -> TestResult {
    let factory = Factory::new("merge-gh-held", "github")?;
    let pr = factory.pull_request(&[Fact::BuiltOnTip, Fact::TriagePassed, Fact::UnresolvedThread]);
    let (server, forge) = github(&pr)?;
    let ledger = factory.ledger()?;

    factory.pass(&forge, &ledger)?;
    assert_eq!(writes_to(&server, GITHUB_MERGE), Vec::<String>::new(), "an unresolved thread holds the merge");

    {
        let mut pr = lock(&pr);
        pr.facts.remove(&Fact::UnresolvedThread);
        pr.facts.insert(Fact::MainCiFailed);
    }
    factory.pass(&forge, &ledger)?;

    assert_eq!(writes_to(&server, GITHUB_MERGE), Vec::<String>::new(), "red CI on main holds the merge");
    let paused = format!(
        "Paused dispatch, merges, and branch updates in acme/app because its default branch CI failed in \
         {FAILED_MAIN_RUN}."
    );
    assert_eq!(count(&factory.log_messages()?, &paused), 1);
    Ok(())
}

#[test]
fn neither_forge_is_asked_to_merge_a_draft() -> TestResult {
    let draft = [Fact::BuiltOnTip, Fact::TriagePassed, Fact::Draft];
    let on_github = Factory::new("merge-gh-draft", "github")?;
    let (github_server, github_forge) = github(&on_github.pull_request(&draft))?;
    let on_gitlab = Factory::new("merge-gl-draft", "gitlab")?;
    let (gitlab_server, gitlab_forge) = gitlab(&on_gitlab.pull_request(&draft))?;

    on_github.pass(&github_forge, &on_github.ledger()?)?;
    on_gitlab.pass(&gitlab_forge, &on_gitlab.ledger()?)?;

    assert_eq!(writes_to(&github_server, GITHUB_MERGE), Vec::<String>::new(), "GitHub draft");
    assert_eq!(writes_to(&gitlab_server, GITLAB_MERGE), Vec::<String>::new(), "GitLab draft");
    Ok(())
}

#[test]
fn github_does_not_merge_a_pull_request_that_passed_review_triage_while_its_head_ci_failed() -> TestResult {
    let factory = Factory::new("merge-gh-red-head", "github")?;
    let pr = factory.pull_request(&[Fact::BuiltOnTip, Fact::TriagePassed, Fact::HeadCiFailed]);
    let (server, forge) = github(&pr)?;

    factory.pass(&forge, &factory.ledger()?)?;

    assert_eq!(writes_to(&server, GITHUB_MERGE), Vec::<String>::new(), "a bypass must not merge red CI");

    lock(&pr).facts.remove(&Fact::HeadCiFailed);
    factory.pass(&forge, &factory.ledger()?)?;

    assert_eq!(writes_to(&server, GITHUB_MERGE).len(), 1, "the same head merges once its CI passes");
    Ok(())
}

#[test]
fn github_ignores_a_passing_review_triage_status_the_agent_identity_posted() -> TestResult {
    let factory = Factory::new("merge-gh-forged", "github")?;
    let pr = factory.pull_request(&[Fact::BuiltOnTip, Fact::TriagePassed, Fact::TriageByAgent]);
    let (server, forge) = github(&pr)?;

    factory.pass(&forge, &factory.ledger()?)?;

    assert_eq!(writes_to(&server, GITHUB_MERGE), Vec::<String>::new(), "only GitHub Actions passes review triage");

    lock(&pr).facts.remove(&Fact::TriageByAgent);
    factory.pass(&forge, &factory.ledger()?)?;

    assert_eq!(writes_to(&server, GITHUB_MERGE).len(), 1, "the same head merges once Actions passes it");
    Ok(())
}

#[test]
fn github_brings_main_into_a_pull_request_behind_it_and_tells_its_agent_once_the_new_head_shows() -> TestResult {
    let factory = Factory::new("update-gh", "github")?;
    factory.set_agent(Some("idle"))?;
    let pr = factory.pull_request(&[Fact::TriagePassed]);
    let (server, forge) = github(&pr)?;
    let ledger = factory.ledger()?;

    factory.pass(&forge, &ledger)?;

    let expected_heads: Vec<_> = server
        .requests()
        .iter()
        .filter(|r| r.method == "PUT" && r.path == GITHUB_UPDATE)
        .map(|r| written_field(r, "/expected_head_sha"))
        .collect();
    assert_eq!(expected_heads, vec![Some(HEAD.to_owned())]);
    assert_eq!(writes_to(&server, GITHUB_MERGE), Vec::<String>::new());
    assert_eq!(factory.sends()?, Vec::<String>::new(), "the new head has not shown yet");
    let brought = format!(
        "Brought main at {TIP} into acme/app pull request #7 at {HEAD} because the pull request fell behind it. It \
         merges once CI and review triage pass on its new head."
    );
    assert_eq!(count(&factory.log_messages()?, &brought), 1);

    land_branch_update(&pr);
    factory.pass(&forge, &ledger)?;

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t7 "), "{}", sends[0]);
    for fact in [HEAD, UPDATED_HEAD, "pull request #7", "git pull --no-rebase"] {
        assert!(sends[0].contains(fact), "{fact} missing from {}", sends[0]);
    }
    let told = format!(
        "Told terminal t7 that main came into acme/app pull request #7, moving its head from {HEAD} to {UPDATED_HEAD}."
    );
    assert_eq!(count(&factory.log_messages()?, &told), 1);

    drop(ledger);
    factory.pass(&forge, &factory.ledger()?)?;
    assert_eq!(factory.sends()?.len(), 1, "the notice holds across a restart");
    assert_eq!(writes_to(&server, GITHUB_UPDATE).len(), 1);
    Ok(())
}

#[test]
fn github_hands_a_conflicting_pull_request_to_its_idle_agent_until_its_attempts_run_out() -> TestResult {
    let factory = Factory::new("conflict-gh", "github")?;
    factory.set_agent(Some("idle"))?;
    let pr = factory.pull_request(&[Fact::TriagePassed, Fact::Conflicting]);
    let (server, forge) = github(&pr)?;

    factory.pass(&forge, &factory.ledger()?)?;

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].starts_with("t7 "), "{}", sends[0]);
    for fact in ["pull request #7", "conflicts with `main`", TIP, "Do not rebase or force-push"] {
        assert!(sends[0].contains(fact), "{fact} missing from {}", sends[0]);
    }
    assert_eq!(factory.launches()?, Vec::<String>::new());
    assert_eq!(writes_to(&server, GITHUB_UPDATE), Vec::<String>::new(), "a conflict cannot be updated");
    let told = format!("Told terminal t7 that acme/app pull request #7 conflicts with main at {TIP} (attempt 1).");
    assert_eq!(count(&factory.log_messages()?, &told), 1);

    factory.pass(&forge, &factory.ledger()?)?;
    assert_eq!(factory.sends()?.len(), 1, "[ci] max_repair_attempts = 1 stops a second hand-over");
    Ok(())
}

#[test]
fn github_launches_a_conflict_repair_agent_in_the_existing_checkout_when_none_runs() -> TestResult {
    let factory = Factory::new("conflict-gh-launch", "github")?;
    let pr = factory.pull_request(&[Fact::TriagePassed, Fact::Conflicting]);
    let (_server, forge) = github(&pr)?;

    factory.pass(&forge, &factory.ledger()?)?;

    assert_eq!(factory.sends()?, Vec::<String>::new());
    let launches = factory.launches()?;
    assert_eq!(launches.len(), 1, "{launches:?}");
    for fact in [
        format!("--cwd {}", factory.worktree.display()),
        format!("conflicts with `main` at `{TIP}`"),
        "Do not rebase or force-push".to_owned(),
        "<!-- egregore:agent issue-7 -->".to_owned(),
    ] {
        assert!(launches[0].contains(&fact), "{fact} missing from {}", launches[0]);
    }
    assert!(!factory.repo.path.join(".agents/worktrees/pr-7").exists());
    Ok(())
}

const GITLAB_MERGE: &str = "/projects/acme%2Fapp/merge_requests/7/merge";
const GITLAB_REBASE: &str = "/projects/acme%2Fapp/merge_requests/7/rebase";

fn gitlab(pr: &Shared) -> TestResult<(MockServer, GitLabAdapter)> {
    let served = Arc::clone(pr);
    let server = MockServer::start(move |req| {
        let pr = lock(&served);
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/projects/acme%2Fapp/merge_requests?state=opened&per_page=50&with_merge_status_recheck=true") => {
                (200, gitlab_open_merge_requests(&pr).to_string())
            }
            ("GET", "/projects/acme%2Fapp/repository/branches/main") => {
                (200, serde_json::json!({ "name": "main", "commit": { "id": TIP } }).to_string())
            }
            ("GET", p)
                if p == format!(
                    "/projects/acme%2Fapp/repository/merge_base?refs%5B%5D={}&refs%5B%5D={TIP}",
                    pr.head
                ) =>
            {
                (200, serde_json::json!({ "id": if pr.has(Fact::BuiltOnTip) { TIP } else { "older-main" } }).to_string())
            }
            ("GET", p) if p.contains("/statuses") && p.contains(&pr.head) && pr.has(Fact::TriagePassed) => (
                200,
                serde_json::json!([{
                    "id": 1,
                    "name": "Review triage",
                    "status": "success",
                    "description": "Passed",
                    "created_at": "2026-12-04T00:00:00Z"
                }])
                .to_string(),
            ),
            ("GET", p) if p.contains("/discussions?") => (
                200,
                serde_json::json!([{ "individual_note": false, "notes": [{
                    "id": 70,
                    "type": "DiffNote",
                    "body": "Rename this.",
                    "created_at": "2025-01-01T00:00:00Z",
                    "system": false,
                    "author": { "id": 3, "username": "reviewer" },
                    "position": null,
                    "resolvable": true,
                    "resolved": !pr.has(Fact::UnresolvedThread)
                }] }])
                .to_string(),
            ),
            ("PUT", GITLAB_MERGE) => (200, r#"{"state":"merged"}"#.to_owned()),
            ("PUT", GITLAB_REBASE) => (202, r#"{"rebase_in_progress":true}"#.to_owned()),
            ("GET", p) if p.contains("/pipelines?") => (
                200,
                serde_json::json!([{ "status": "success", "web_url": "https://gitlab.example/p/1", "created_at": "2026-12-04T00:00:00Z" }])
                    .to_string(),
            ),
            ("GET", p)
                if p.contains("/issues?")
                    || p.contains("/merge_requests?")
                    || p.contains("/statuses")
                    || p.contains("/notes?") =>
            {
                (200, "[]".to_owned())
            }
            _ => (404, "{}".to_owned()),
        }
    })?;
    let forge = GitLabAdapter::with_api_base(RepoId::parse("acme/app")?, &server.base_url, "gl-tok");
    Ok((server, forge))
}

fn gitlab_open_merge_requests(pr: &PullRequest) -> serde_json::Value {
    serde_json::json!([{
        "iid": 7,
        "title": "Fix #7",
        "description": pr.body,
        "sha": pr.head,
        "source_branch": BRANCH,
        "target_branch": "main",
        "labels": [],
        "has_conflicts": pr.has(Fact::Conflicting),
        "merge_status": if pr.has(Fact::Conflicting) { "cannot_be_merged" } else { "can_be_merged" },
        "detailed_merge_status": if pr.has(Fact::Draft) { "draft_status" } else { "mergeable" }
    }])
}

#[test]
fn gitlab_merges_a_passing_merge_request_built_on_the_tip_of_main_by_its_head_sha() -> TestResult {
    let factory = Factory::new("merge-gl", "gitlab")?;
    let pr = factory.pull_request(&[Fact::BuiltOnTip, Fact::TriagePassed]);
    let (server, forge) = gitlab(&pr)?;

    factory.pass(&forge, &factory.ledger()?)?;

    let merges = writes_to(&server, GITLAB_MERGE);
    assert_eq!(merges.len(), 1, "{merges:?}");
    let body: serde_json::Value = serde_json::from_str(&merges[0])?;
    assert_eq!(body, serde_json::json!({ "sha": HEAD, "squash": true }));
    Ok(())
}

#[test]
fn gitlab_rebases_a_merge_request_behind_main_and_tells_its_agent_once_the_new_head_shows() -> TestResult {
    let factory = Factory::new("update-gl", "gitlab")?;
    factory.set_agent(Some("idle"))?;
    let pr = factory.pull_request(&[Fact::TriagePassed]);
    let (server, forge) = gitlab(&pr)?;
    let ledger = factory.ledger()?;

    // Review triage passing on the old head also reaches the agent, so only the branch-update notices count here.
    let notices = || -> TestResult<Vec<String>> {
        Ok(factory.sends()?.into_iter().filter(|send| send.contains("egregore brought")).collect())
    };

    factory.pass(&forge, &ledger)?;
    assert_eq!(writes_to(&server, GITLAB_REBASE).len(), 1);
    assert_eq!(notices()?, Vec::<String>::new());

    land_branch_update(&pr);
    factory.pass(&forge, &ledger)?;
    factory.pass(&forge, &ledger)?;

    let sends = notices()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    for fact in [HEAD, UPDATED_HEAD, "pull request #7", "git pull --rebase"] {
        assert!(sends[0].contains(fact), "{fact} missing from {}", sends[0]);
    }
    assert_eq!(writes_to(&server, GITLAB_MERGE), Vec::<String>::new(), "the rebased head waits on review triage");
    Ok(())
}

#[test]
fn gitlab_hands_a_merge_request_with_conflicts_to_its_idle_agent() -> TestResult {
    let factory = Factory::new("conflict-gl", "gitlab")?;
    factory.set_agent(Some("idle"))?;
    let pr = factory.pull_request(&[Fact::Conflicting]);
    let (server, forge) = gitlab(&pr)?;

    factory.pass(&forge, &factory.ledger()?)?;

    let sends = factory.sends()?;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].contains("conflicts with `main`"), "{}", sends[0]);
    assert_eq!(writes_to(&server, GITLAB_REBASE), Vec::<String>::new());
    Ok(())
}
