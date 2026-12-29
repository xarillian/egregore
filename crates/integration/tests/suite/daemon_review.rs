//! Review triage in the daemon against a mock GitHub, with real git: a stored verdict, a posted status, and a merge for
//! a project that has no review workflow and no key in its repository.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{ForgeKind, ProjectConfig};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::Result as EgregoreResult;
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassificationResponse, ClassifierBackend, DaemonPollingState, GitInspector, LedgerStore,
    RepoId, RuleRunner as _,
};
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, ProjectHandle, ReviewTools, run_pass};
use egregore_swarm_runtime::git::{LocalGit, TimedRuleRunner};
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use serde_json::{Value, json};

use crate::support::{self, FixedModel, MockServer, RecordedRequest, TempRepo, create_executable_script};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const NOW: u64 = 1_796_385_600;
const BRANCH: &str = "egregore/issue-12";
const MANIFEST: &str = "default_branch = \"main\"\n\n[review]\nauto_merge = \"squash\"\n";
const DIFF_CLASSIFIER: &str =
    "instructions: Same intent?\ncriteria:\n  same: Yes.\n  different: No.\nmerges_on: [same]\n";

/// `acme/app` with a remote that serves pull request #7 as GitHub does, and a mock GitHub that shows the statuses posted
/// to it.
struct Project {
    origin: TempRepo,
    work: TempRepo,
    state: TempRepo,
    server: MockServer,
    head: String,
    swarm: egregore_swarm_core::InMemorySwarmState,
    mirrors: egregore_factory_workflows::daemon::InMemoryMirrorStore,
}

impl Project {
    /// Opens a project whose default branch holds `files`, and whose pull request #7 changes them to `changes`.
    fn new(prefix: &str, files: &[(&str, &str)], changes: &[(&str, &str)]) -> TestResult<Self> {
        let origin = TempRepo::new(&format!("{prefix}-origin"))?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let work = TempRepo::new(prefix)?;
        work.write(".agents/egregore.toml", MANIFEST)?;
        work.write(".agents/classifiers/review/diff.yml", DIFF_CLASSIFIER)?;
        for (path, content) in files {
            work.write(path, content)?;
        }
        let base = work.init_git_with_base("main")?;
        work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        work.git(&["push", "--quiet", "-u", "origin", "main"])?;
        for (path, content) in changes {
            work.write(path, content)?;
        }
        let head = work.commit_branch(BRANCH, "feat: change it")?;
        work.git(&["push", "--quiet", "origin", "HEAD:refs/pull/7/head"])?;
        work.git(&["checkout", "--quiet", "main"])?;
        create_executable_script(&work.path, "fake_hc.sh", "#!/bin/sh\necho '{\"terminals\":[]}'\n")?;
        let server = github(base, head.clone())?;
        let state = TempRepo::new(&format!("{prefix}-state"))?;
        let (swarm, mirrors) = Default::default();
        Ok(Self { origin, work, state, server, head, swarm, mirrors })
    }

    fn pass(&self, model: &(impl ClassifierBackend + Clone + 'static)) -> TestResult {
        let config = DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n",
            self.work.path.display()
        ))?;
        let repo = RepoId::parse("acme/app")?;
        let graphql = format!("{}/graphql", self.server.base_url);
        let forge = GitHubAdapter::with_urls(repo.clone(), &self.server.base_url, graphql, "tok");
        let projects = [ProjectHandle {
            repo,
            path: self.work.path.clone(),
            config: ProjectConfig::load_from_repo(&self.work.path)?,
            tracker: &forge,
            forge: &forge,
        }];
        let launcher = support::fake_hc_launcher(&self.work.path.join("fake_hc.sh"));
        let log = support::daemon_log_in(&self.state.path)?;
        let ledger = self.ledger()?;
        let judge = |_: &ProjectConfig| -> EgregoreResult<Option<Box<dyn ClassifierBackend>>> {
            Ok(Some(Box::new(model.clone())))
        };
        let git = |forge: ForgeKind| -> Box<dyn GitInspector> { Box::new(LocalGit::for_forge(forge)) };
        let clones = self.state.path.join("review-rules");
        let rules = TimedRuleRunner { time_limit: Duration::from_secs(30), output_dir: clones.clone() };
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger: &ledger,
            runtime_state: &self.swarm,
            mirrors: &self.mirrors,
            specs: support::spec_store::empty_specs(),
            board: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &judge,
            review: Some(ReviewTools { clones: &clones, git: &git, rules: &rules }),
        };
        run_pass(&config, &projects, &deps, 14, NOW, &PassContext::default())?;
        Ok(())
    }

    fn ledger(&self) -> TestResult<SqliteLedger> {
        Ok(SqliteLedger::open(&self.ledger_path())?)
    }

    fn ledger_path(&self) -> PathBuf {
        self.state.path.join("egregore.db")
    }

    /// Returns whether the verdict stored for #7's head passed it, and why.
    fn stored(&self) -> TestResult<Option<(bool, String)>> {
        let verdicts = self.ledger()?.review_verdicts(&RepoId::parse("acme/app")?)?;
        let stored = verdicts.get(&(7, self.head.clone())).map(|stored| stored.status().verdict);
        Ok(stored.map(|verdict| (verdict.passed(), verdict.description)))
    }

    /// Returns the body of each request with `method` whose path ends with `path`.
    fn sent(&self, method: &str, path: &str) -> TestResult<Vec<Value>> {
        let sent = self.server.requests().into_iter().filter(|req| req.method == method && req.path.ends_with(path));
        Ok(sent.map(|req| serde_json::from_str(&req.body)).collect::<Result<_, _>>()?)
    }
}

/// Serves pull request #7 at `head` on `base`, built on the tip with passing CI, and each status posted to it.
fn github(base: String, head: String) -> std::io::Result<MockServer> {
    let statuses: Arc<Mutex<Vec<Value>>> = Arc::default();
    MockServer::github(move |req: &RecordedRequest| {
        let mut statuses = statuses.lock().unwrap_or_else(PoisonError::into_inner);
        let ok = |body: Value| (200, body.to_string());
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/app/branches/main") => ok(json!({ "name": "main", "commit": { "sha": base } })),
            ("GET", "/repos/acme/app/pulls/7") => ok(json!({
                "node_id": "PR_7",
                "number": 7,
                "title": "Change it",
                "body": "Closes #12",
                "head": { "sha": head, "ref": BRANCH, "repo": { "id": 1 } },
                "base": { "sha": base, "ref": "main", "repo": { "id": 1 } },
                "user": { "login": "egregore-servitor[bot]" },
                "labels": []
            })),
            ("GET", p) if p.contains("/actions/runs") => ok(json!({ "workflow_runs": [] })),
            ("GET", p) if p.contains("/compare/") => ok(json!({ "behind_by": 0 })),
            ("PUT", "/repos/acme/app/pulls/7/merge") => ok(json!({ "merged": true })),
            ("POST", p) if p.contains("/statuses/") => {
                let Ok(posted) = serde_json::from_str(&req.body) else { return (400, "{}".to_owned()) };
                statuses.push(posted);
                (201, req.body.clone())
            }
            ("POST", "/graphql") if req.body.contains("pullRequests(") => ok(open_pull_requests(&head, &statuses)),
            ("POST", "/graphql") if req.body.contains("issue(number:") => {
                ok(json!({ "data": { "repository": { "issue": {
                    "number": 12,
                    "title": "Change it",
                    "body": "Change it.",
                    "labels": { "nodes": [] },
                    "blockedBy": { "nodes": [] },
                    "comments": { "nodes": [] }
                } } } }))
            }
            ("POST", "/graphql") => ok(json!({ "data": { "search": { "nodes": [] } } })),
            ("GET", _) => (200, "[]".to_owned()),
            _ => (404, "{}".to_owned()),
        }
    })
}

fn open_pull_requests(head: &str, statuses: &[Value]) -> Value {
    let contexts: Vec<Value> = statuses
        .iter()
        .map(|posted| {
            json!({
                "context": posted["context"],
                "state": posted["state"].as_str().unwrap_or_default().to_uppercase(),
                "description": posted["description"],
                "creator": { "__typename": "Bot", "login": "egregore-servitor" }
            })
        })
        .collect();
    json!({ "data": { "repository": { "pullRequests": { "nodes": [{
        "number": 7,
        "title": "Change it",
        "body": "Closes #12",
        "headRefOid": head,
        "headRefName": BRANCH,
        "baseRefName": "main",
        "isDraft": false,
        "mergeable": "MERGEABLE",
        "reviewThreads": { "totalCount": 0, "nodes": [] },
        "labels": { "nodes": [] },
        "commits": { "nodes": [{ "commit": { "status": { "contexts": contexts }, "checkSuites": { "nodes": [{
            "status": "COMPLETED",
            "conclusion": "SUCCESS",
            "createdAt": "2026-12-04T11:00:00Z",
            "updatedAt": "2026-12-04T11:00:00Z",
            "workflowRun": { "url": "https://ci.example/7", "workflow": { "name": "Tests" } }
        }] } } }] }
    }] } } } })
}

fn agreeing() -> FixedModel {
    FixedModel::answering("diff", "same", 0.97, "different")
}

#[test]
fn a_project_without_a_review_workflow_gets_its_status_from_the_daemon_and_merges_on_the_next_pass() -> TestResult {
    // Setup
    let project = Project::new("daemon-review", &[("lib.rs", "one\n")], &[("lib.rs", "two\n")])?;
    let model = agreeing();

    // Execute
    project.pass(&model)?;
    let merged_at_once = project.sent("PUT", "/pulls/7/merge")?;
    project.pass(&model)?;

    // Assert
    assert_eq!(merged_at_once, Vec::<Value>::new());
    let posted = json!({ "context": "Review triage", "state": "success", "description": "May merge on its own", "target_url": null });
    assert_eq!(project.sent("POST", &format!("/statuses/{}", project.head))?, [posted]);
    assert_eq!(project.sent("PUT", "/pulls/7/merge")?, [json!({ "sha": project.head, "merge_method": "squash" })]);
    assert_eq!(model.requests_seen().len(), 1);
    Ok(())
}

/// Opens a project whose pull request drops the guardrail over `rules.txt` and edits that file.
fn weakened_guardrail(prefix: &str) -> TestResult<Project> {
    Project::new(
        prefix,
        &[(".agents/guardrails", "rules.txt\nother.txt\n"), ("rules.txt", "strict\n")],
        &[(".agents/guardrails", "other.txt\n"), ("rules.txt", "lax\n")],
    )
}

const GUARDRAIL_HOLD: &str = "Requires maintainer review: changes guardrail files";

#[test]
fn a_pull_request_that_weakens_a_guardrail_is_held_by_the_default_branchs_copy() -> TestResult {
    // Setup
    let project = weakened_guardrail("daemon-review-guardrail")?;

    // Execute
    project.pass(&agreeing())?;

    // Assert
    assert_eq!(project.stored()?, Some((false, GUARDRAIL_HOLD.to_owned())));
    Ok(())
}

#[test]
fn the_rules_come_from_the_forges_default_branch_whatever_the_operators_checkout_holds() -> TestResult {
    // Setup
    let project = weakened_guardrail("daemon-review-checkout")?;
    project.work.git(&["checkout", "--quiet", BRANCH])?;
    project.work.git(&["update-ref", "refs/heads/main", &project.head])?;
    project.work.git(&["update-ref", "refs/remotes/origin/main", &project.head])?;

    // Execute
    project.pass(&agreeing())?;

    // Assert
    assert_eq!(project.stored()?, Some((false, GUARDRAIL_HOLD.to_owned())));
    Ok(())
}

/// A decision model that pauses the daemon while it judges, as the maintainer pressing `p` does.
#[derive(Clone)]
struct PausingModel {
    ledger: PathBuf,
}

impl ClassifierBackend for PausingModel {
    fn label(&self) -> &str {
        "pausing"
    }

    fn evaluate(&self, request: &ClassificationRequest) -> EgregoreResult<ClassificationResponse> {
        SqliteLedger::open(&self.ledger)?.set_daemon_polling_state(DaemonPollingState::Paused, NOW)?;
        agreeing().evaluate(request)
    }
}

#[test]
fn a_pause_while_the_daemon_judges_a_pull_request_stores_and_posts_nothing() -> TestResult {
    // Setup
    let project = Project::new("daemon-review-pause", &[("lib.rs", "one\n")], &[("lib.rs", "two\n")])?;

    // Execute
    project.pass(&PausingModel { ledger: project.ledger_path() })?;

    // Assert
    assert_eq!(project.stored()?, None);
    assert_eq!(project.sent("POST", &format!("/statuses/{}", project.head))?, Vec::<Value>::new());
    Ok(())
}

#[test]
fn a_kept_clone_follows_the_default_branch_and_drops_what_a_rule_command_left() -> TestResult {
    // Setup
    let project = Project::new("daemon-review-clone", &[("lib.rs", "one\n")], &[("lib.rs", "two\n")])?;
    let git = LocalGit::for_forge(ForgeKind::GitHub);
    let clone = project.state.path.join("clone");
    let check_out = |tip: &str| git.check_out_tip(&clone, &project.work.path, "main", tip);
    check_out(&project.origin.git(&["rev-parse", "main"])?)?;
    std::fs::write(clone.join("lib.rs"), "edited\n")?;
    std::fs::write(clone.join("left.txt"), "left\n")?;
    for lock in ["index.lock", "config.lock", "refs/remotes/origin/main.lock"] {
        std::fs::write(clone.join(".git").join(lock), "")?;
    }
    project.work.git(&["push", "--quiet", "origin", &format!("{BRANCH}:main")])?;

    // Execute
    check_out(&project.head)?;
    let unknown = check_out("0123456789012345678901234567890123456789");

    // Assert
    assert_eq!(std::fs::read_to_string(clone.join("lib.rs"))?, "two\n");
    assert!(!clone.join("left.txt").exists());
    assert!(unknown.is_err(), "a tip that origin does not hold is refused");
    Ok(())
}

#[test]
fn a_kept_clone_reaches_origin_with_the_checkouts_own_settings_and_takes_no_others() -> TestResult {
    // Setup
    let project = Project::new("daemon-review-transport", &[("lib.rs", "one\n")], &[("lib.rs", "two\n")])?;
    let git = LocalGit::for_forge(ForgeKind::GitLab);
    let clone = project.state.path.join("clone");
    let tip = project.origin.git(&["rev-parse", "main"])?;
    let settings = || std::fs::read_to_string(clone.join(".git/transport"));
    project.work.git(&["config", "--add", "credential.helper", ""])?;
    project.work.git(&["config", "--add", "credential.helper", "!echo password=local"])?;
    project.work.git(&["config", "core.sshCommand", "ssh -i deploy_key"])?;
    project.work.git(&["config", "core.fsmonitor", "./watch.sh"])?;

    // Execute
    git.check_out_tip(&clone, &project.work.path, "main", &tip)?;
    let copied = settings()?;
    let in_force = std::process::Command::new("git")
        .args(["config", "--local", "--includes", "core.sshCommand"])
        .current_dir(&clone)
        .output()?;
    project.work.git(&["config", "--unset", "core.sshCommand"])?;
    git.check_out_tip(&clone, &project.work.path, "main", &tip)?;
    let after_removal = settings()?;

    // Assert
    assert_eq!(String::from_utf8(in_force.stdout)?.trim(), "ssh -i deploy_key");
    assert_eq!(copied.matches("helper = ").count(), 2, "{copied}");
    assert!(copied.contains("password=local") && !copied.contains("watch.sh"), "{copied}");
    assert!(after_removal.contains("password=local") && !after_removal.contains("deploy_key"), "{after_removal}");
    Ok(())
}

#[test]
fn a_rule_command_past_its_time_limit_fails_and_leaves_no_process() -> TestResult {
    // Setup
    let dir = TempRepo::new("daemon-review-slow-rules")?;
    create_executable_script(&dir.path, "slow.sh", "#!/bin/sh\nsleep 300 &\necho $! > child.pid\nwait\n")?;
    let rules = TimedRuleRunner { time_limit: Duration::from_millis(500), output_dir: dir.path.join("output") };

    // Execute
    let judged = rules.run_review_rules(&dir.path, &["./slow.sh".to_owned()], "base", "head");

    // Assert
    let error = judged.err().ok_or("the slow command judged the change")?.to_string();
    assert!(error.contains("`./slow.sh` did not finish"), "{error}");
    let child = std::fs::read_to_string(dir.path.join("child.pid"))?;
    assert!(ends(child.trim()), "the command's child {child} still runs");
    Ok(())
}

/// Returns whether process `pid` ends within two seconds. A zombie nobody has reaped yet has ended.
fn ends(pid: &str) -> bool {
    let stat = Path::new("/proc").join(pid).join("stat");
    (0..40).any(|_| {
        let ended = std::fs::read_to_string(&stat).map_or(true, |stat| stat.contains(") Z "));
        if !ended {
            std::thread::sleep(Duration::from_millis(50));
        }
        ended
    })
}
