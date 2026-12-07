mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use egregore_adapters::git::LocalGit;
use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::herdr::HerdrAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::linear::{LinearAdapter, LinearAuth};
use egregore_adapters::sleep::SystemSleepInhibitor;
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::{LinearStates, ProjectConfig};
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::error::Result;
use egregore_domain::ports::{
    AgentLaunchSpec, ClassifierBackend, HarnessLauncher, IssueId, LaunchOutcome, LedgerStore, PullRequestDraft, RepoId,
    SleepInhibitor, TerminalInfo, WorktreeManager,
};
use egregore_engine::authoring::create_pr;
use egregore_engine::daemon::{
    DaemonDeps, ProjectHandle, WaitOptions, WakeReason, run_pass, sync_sleep_inhibition, wait_for_next_pass,
};
use egregore_engine::lint::LintDeps;
use support::{
    ClassifierSet, FixedModel, MockServer, TempRepo, create_executable_script, lint_deps_without_model,
    linted_repo_with_change, no_fallback, write_standard_classifiers,
};

#[test]
fn create_pr_gates_on_pre_pr_rules_before_calling_github() {
    let github_server =
        MockServer::start(|_req| (201, r#"{"number":9,"html_url":"https://github.com/x/y/pull/9"}"#.to_owned()))
            .expect("mock");
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );

    let checkout = TempRepo::new("create-pr").expect("checkout without lints");
    let git = LocalGit::default();
    let lints = lint_deps_without_model(&git);

    let bad = create_pr(
        &forge,
        &checkout.path,
        &PullRequestDraft {
            title: "Bad PR".into(),
            body: "No issue link and an em dash \u{2014} oops".into(),
            head_branch: "cleanup".into(),
            base_branch: "main".into(),
        },
        &lints,
    );
    assert!(bad.is_err());
    assert!(github_server.requests().is_empty());

    let ok = create_pr(
        &forge,
        &checkout.path,
        &PullRequestDraft {
            title: "Good PR".into(),
            body: "Closes #9\n\n# Description\nAdd feature.\n\n## Differences from the issue\nNone.\n\n# Reversion\nRevert merge commit.\n".into(),
            head_branch: "egregore/9-feature".into(),
            base_branch: "main".into(),
        },
        &lints,
    )
    .expect("opens valid PR");
    assert_eq!(ok.pull_request.number, 9);
    assert_eq!(ok.notice, None);
    assert_eq!(github_server.requests().len(), 1);
}

#[test]
fn create_pr_opens_a_pull_request_whose_lint_fails_returning_the_advisory() {
    let github_server =
        MockServer::start(|_req| (201, r#"{"number":9,"html_url":"https://github.com/x/y/pull/9"}"#.to_owned()))
            .expect("mock");
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let checkout = linted_repo_with_change("create-pr-lint").expect("linted checkout");
    let model = FixedModel::answering("comments", "restates", 0.9, "clean");
    let connect =
        |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> { Ok(Some(Box::new(model.clone()))) };

    let opened = create_pr(
        &forge,
        &checkout.path,
        &PullRequestDraft {
            title: "Good PR".into(),
            body: "Closes #9\n\n# Description\nAdd feature.\n\n## Differences from the issue\nNone.\n\n# Reversion\nRevert merge commit.\n".into(),
            head_branch: "egregore/9-feature".into(),
            base_branch: "main".into(),
        },
        &LintDeps { git: &LocalGit::default(), connect: &connect, fallback: &no_fallback },
    )
    .expect("lints never refuse");

    assert_eq!(opened.pull_request.number, 9);
    let notice = opened.notice.expect("failing lint notice");
    assert!(notice.starts_with("Lints failed. Lints are advisory here"), "{notice}");
    assert!(notice.contains("[FAIL] comments             restates; passing choices 0.10, needs 0.80"), "{notice}");
    assert_eq!(github_server.requests().len(), 1);
}

#[test]
fn daemon_pass_cleans_merged_worktrees_skips_red_branch_and_fails_over_on_rate_limit() {
    let origin_bare = TempRepo::new("daemon-origin").expect("bare");
    origin_bare.git(&["init", "--bare", "--quiet", "--initial-branch=main"]).expect("bare init");

    let work_green = TempRepo::new("daemon-green").expect("green repo");
    write_standard_classifiers(&work_green, ClassifierSet::IssuesOnly).expect("classifiers");
    work_green.write("README.md", "green\n").expect("readme");
    work_green.init_git_with_base("main").expect("init base");
    work_green.git(&["remote", "add", "origin", &origin_bare.path.display().to_string()]).expect("add origin");
    work_green.git(&["push", "--quiet", "-u", "origin", "main"]).expect("push main");

    // Pre-create one merged PR worktree (clean -> removed) and one closed PR worktree (dirty -> preserved).
    let wt_mgr = LocalWorktreeManager;
    let clean_wt = wt_mgr.open_or_reuse(&work_green.path, "main", "issue-1", "egregore/issue-1").expect("clean wt");
    let dirty_wt = wt_mgr.open_or_reuse(&work_green.path, "main", "issue-2", "egregore/issue-2").expect("dirty wt");
    std::fs::write(dirty_wt.join("uncommitted.txt"), "wip\n").expect("dirty file");

    let work_red = TempRepo::new("daemon-red").expect("red repo");
    write_standard_classifiers(&work_red, ClassifierSet::IssuesOnly).expect("classifiers");
    work_red.init_git_with_base("main").expect("init red");

    // Fake `hc` CLI: claude rate-limits, antigravity launches and reaches `working`.
    let hc_bin = work_green.path.join("fake_hc.sh");
    let hc_script = r#"#!/usr/bin/env sh
set -eu
cmd=$1
shift
case "$cmd" in
  ls)
    echo '{"terminals":[]}'
    ;;
  run)
    if printf '%s\n' "$*" | grep -q 'egregore.harness=claude'; then
      echo "429 rate limit exceeded" >&2
      exit 1
    fi
    exit 0
    ;;
  get)
    echo '{"parent":null,"status":{"state":"working","msg":"active"},"labels":{}}'
    ;;
  kill|rm)
    exit 0
    ;;
esac
"#;
    create_executable_script(&work_green.path, "fake_hc.sh", hc_script).expect("write fake_hc");

    let github_server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        // Default branch CI checks
        ("GET", "/repos/xarillian/green/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", "/repos/xarillian/red/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "conclusion": "failure", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        // PR states for cleanup
        ("GET", p) if p.contains("/repos/xarillian/green/pulls") && p.contains("issue-1") => (
            200,
            serde_json::json!([{ "state": "closed", "merged_at": "2026-12-04T01:00:00Z" }]).to_string(),
        ),
        ("GET", p) if p.contains("/repos/xarillian/green/pulls") && p.contains("issue-2") => (
            200,
            serde_json::json!([{ "state": "closed", "merged_at": null }]).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?state=open") => (200, "[]".to_owned()),
        // Ready issues on green repo: #10 is blocked, #11 is ready P1
        ("POST", "/graphql") => (
            200,
            serde_json::json!({
                "data": {
                    "repository": {
                        "issues": {
                            "nodes": [
                                {
                                    "number": 10,
                                    "title": "Blocked p0",
                                    "createdAt": "2026-12-01T00:00:00Z",
                                    "issueType": { "name": "Feature" },
                                    "labels": { "nodes": [{ "name": "p0" }] },
                                    "blockedBy": { "nodes": [{ "number": 99, "state": "OPEN" }] }
                                },
                                {
                                    "number": 11,
                                    "title": "Eligible p1",
                                    "createdAt": "2026-12-02T00:00:00Z",
                                    "issueType": { "name": "Feature" },
                                    "labels": { "nodes": [{ "name": "p1" }] },
                                    "blockedBy": { "nodes": [] }
                                }
                            ]
                        }
                    }
                }
            })
            .to_string(),
        ),
        ("DELETE", "/repos/xarillian/green/issues/11/labels/egregore%3Aimplementation") => (204, String::new()),
        ("POST", "/repos/xarillian/green/issues/11/labels") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");

    let daemon_cfg = DaemonConfig::parse(&format!(
        r#"
default_cooldown_minutes = 30

[[projects]]
repo = "xarillian/green"
path = "{}"

[[projects]]
repo = "xarillian/red"
path = "{}"

[[harnesses]]
name = "claude"
daytime_slots = 1
nighttime_slots = 2
default_model = "claude-sonnet"
default_effort = "high"

[[harnesses]]
name = "antigravity"
daytime_slots = 1
nighttime_slots = 2
default_model = "gemini-4-neon"
default_effort = "high"
"#,
        work_green.path.display(),
        work_red.path.display(),
    ))
    .expect("daemon cfg");

    let green_id = RepoId::parse("xarillian/green").expect("repo");
    let red_id = RepoId::parse("xarillian/red").expect("repo");
    let green_adapter = GitHubAdapter::with_urls(
        green_id.clone(),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let red_adapter = GitHubAdapter::with_urls(
        red_id.clone(),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );

    let projects = [
        ProjectHandle {
            repo: green_id.clone(),
            path: work_green.path.clone(),
            config: ProjectConfig::load_from_repo(&work_green.path).expect("cfg"),
            tracker: &green_adapter,
            forge: &green_adapter,
        },
        ProjectHandle {
            repo: red_id.clone(),
            path: work_red.path.clone(),
            config: ProjectConfig::load_from_repo(&work_red.path).expect("cfg"),
            tracker: &red_adapter,
            forge: &red_adapter,
        },
    ];

    let launcher =
        HerdrAdapter::with_bin(hc_bin.display().to_string(), Duration::from_secs(2), Duration::from_millis(20));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let deps = DaemonDeps { worktrees: &wt_mgr, launcher: &launcher, ledger: &ledger };

    let summary = run_pass(&daemon_cfg, &projects, &deps, 14, 1_700_000_000).expect("run pass");

    assert_eq!(summary.cleaned_worktrees, vec![clean_wt.clone()]);
    assert!(!clean_wt.exists());
    assert!(dirty_wt.exists());
    assert_eq!(summary.paused_repos, vec![red_id]);
    assert_eq!(summary.rate_limited_harnesses, vec!["claude"]);
    assert_eq!(summary.launched.len(), 1);
    assert_eq!(summary.active_runs, 1);
    assert_eq!(summary.launched[0].issue.issue_id, IssueId::GitHub(11));
    assert_eq!(summary.launched[0].harness, "antigravity");

    // Cooldown persisted in SQLite for claude
    use egregore_domain::ports::LedgerStore;
    assert!(ledger.is_harness_in_cooldown("claude", 1_700_000_100).expect("cooldown"));
}

#[test]
fn daemon_pass_launches_a_ready_linear_issue_and_claims_it() {
    let origin_bare = TempRepo::new("daemon-linear-origin").expect("bare");
    origin_bare.git(&["init", "--bare", "--quiet", "--initial-branch=main"]).expect("bare init");
    let work = TempRepo::new("daemon-linear").expect("work repo");
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly).expect("classifiers");
    work.write(
        ".agents/egregore.toml",
        "default_branch = \"main\"\n\n[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n",
    )
    .expect("manifest");
    work.init_git_with_base("main").expect("init base");
    work.git(&["remote", "add", "origin", &origin_bare.path.display().to_string()]).expect("add origin");
    work.git(&["push", "--quiet", "-u", "origin", "main"]).expect("push main");
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        "#!/usr/bin/env sh\ncase \"$1\" in\n  ls) echo '{\"terminals\":[]}' ;;\n  get) echo '{\"parent\":null,\"status\":{\"state\":\"working\",\"msg\":\"active\"},\"labels\":{}}' ;;\nesac\n",
    )
    .expect("fake hc");

    let github_server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/billing/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?state=open") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("github mock");
    let linear_server = MockServer::start(|req| {
        let data = if req.body.contains("issueUpdate") {
            serde_json::json!({ "issueUpdate": { "success": true } })
        } else if req.body.contains("issues(first") {
            serde_json::json!({ "issues": { "nodes": [{
                "identifier": "OPS-7",
                "title": "Ready work",
                "priority": 2,
                "createdAt": "2026-12-02T00:00:00Z",
                "branchName": "ops-7-ready-work",
                "labels": { "nodes": [] },
                "inverseRelations": { "nodes": [] }
            }] } })
        } else {
            serde_json::json!({ "issue": {
                "id": "uuid-ops-7",
                "identifier": "OPS-7",
                "title": "Ready work",
                "description": "Bounded work.",
                "state": { "name": "Agent Queue" },
                "labels": { "nodes": [] },
                "comments": { "nodes": [] },
                "inverseRelations": { "nodes": [] },
                "team": { "states": { "nodes": [
                    { "id": "st-agent-queue", "name": "Agent Queue" },
                    { "id": "st-in-progress", "name": "In Progress" }
                ] } }
            } })
        };
        (200, serde_json::json!({ "data": data }).to_string())
    })
    .expect("linear mock");

    let daemon_cfg = DaemonConfig::parse(&format!(
        "[[projects]]\nrepo = \"acme/billing\"\npath = \"{}\"\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"claude-sonnet\"\ndefault_effort = \"high\"\n",
        work.path.display()
    ))
    .expect("daemon cfg");
    let repo = RepoId::parse("acme/billing").expect("repo");
    let forge = GitHubAdapter::with_urls(
        repo.clone(),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let config = ProjectConfig::load_from_repo(&work.path).expect("cfg");
    let tracker = LinearAdapter::with_graphql_url(
        LinearAuth::ApiKey("lin_key".to_owned()),
        &linear_server.base_url,
        LinearStates::default(),
    )
    .with_team_key(config.tracker.team_key.clone());
    let projects =
        [ProjectHandle { repo: repo.clone(), path: work.path.clone(), config, tracker: &tracker, forge: &forge }];
    let launcher = HerdrAdapter::with_bin(
        work.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(20),
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let deps = DaemonDeps { worktrees: &LocalWorktreeManager, launcher: &launcher, ledger: &ledger };

    let summary = run_pass(&daemon_cfg, &projects, &deps, 14, 1_700_000_000).expect("run pass");

    let launched: Vec<_> =
        summary.launched.iter().map(|plan| (plan.issue.issue_id.clone(), plan.issue.repo.clone())).collect();
    assert_eq!(launched, vec![(IssueId::Linear("OPS-7".to_owned()), repo)]);
    let requests = linear_server.requests();
    let listed = requests.iter().find(|r| r.body.contains("issues(first")).expect("ready list query");
    assert!(listed.body.contains("Agent Queue"), "lists the ready state: {}", listed.body);
    let claim = requests.iter().find(|r| r.body.contains("issueUpdate")).expect("claim");
    assert!(claim.body.contains("st-in-progress"), "claims into the claimed state: {}", claim.body);
}

#[test]
fn sleep_inhibitor_tracks_active_runs_and_releases_child_process() {
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["cat".to_owned()]);
    assert!(!inhibitor.is_active());

    // Zero active runs leaves sleep uninhibited.
    sync_sleep_inhibition(&mut inhibitor, 0).expect("release when idle");
    assert!(!inhibitor.is_active());

    // Active run spawns inhibitor process and holds it across subsequent ticks.
    sync_sleep_inhibition(&mut inhibitor, 2).expect("acquire on active runs");
    assert!(inhibitor.is_active());
    sync_sleep_inhibition(&mut inhibitor, 1).expect("keep holding while still busy");
    assert!(inhibitor.is_active());

    // Zero active runs terminates and reaps the inhibitor subprocess.
    sync_sleep_inhibition(&mut inhibitor, 0).expect("release once finished");
    assert!(!inhibitor.is_active());

    // Drop also releases an active inhibitor without panicking.
    sync_sleep_inhibition(&mut inhibitor, 1).expect("re-acquire");
    assert!(inhibitor.is_active());
    drop(inhibitor);
}

struct MockWaitLauncher {
    sequence: Vec<Vec<TerminalInfo>>,
    calls: AtomicUsize,
}

impl HarnessLauncher for MockWaitLauncher {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        let idx = self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.sequence.get(idx).or_else(|| self.sequence.last()).cloned().unwrap_or_default())
    }

    fn launch(&self, _spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        Ok(LaunchOutcome::Launched { terminal_address: "unused".into() })
    }

    fn kill_and_remove(&self, _address: &str) -> Result<()> {
        Ok(())
    }
}

fn active_terminal() -> TerminalInfo {
    let mut labels = BTreeMap::new();
    labels.insert("egregore.harness".into(), "claude".into());
    TerminalInfo { address: "t1".into(), cwd: PathBuf::from("/tmp/wt"), status_state: "working".into(), labels }
}

#[test]
fn wait_for_next_pass_wakes_on_slot_freed_cooldown_expiry_and_idle_interval() {
    let daemon_cfg = DaemonConfig::parse(
        r#"
[[harnesses]]
name = "claude"
daytime_slots = 1
nighttime_slots = 2
"#,
    )
    .expect("cfg with default poll_interval_secs and optional model/effort");
    assert_eq!(daemon_cfg.poll_interval_secs, 300);
    assert!(DaemonConfig::parse("poll_interval_secs = 0").is_err());

    let ledger = SqliteLedger::open_in_memory().expect("ledger");

    // 1. Active run finishes on second poll step -> wakes early via SlotFreed and releases inhibitor.
    let slot_launcher =
        MockWaitLauncher { sequence: vec![vec![active_terminal()], Vec::new()], calls: AtomicUsize::new(0) };
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["cat".to_owned()]);
    inhibitor.acquire("active").expect("acquire");
    let mut sleeps = Vec::new();
    let wake = wait_for_next_pass(
        &daemon_cfg,
        &slot_launcher,
        &ledger,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 1,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || 1_000,
            sleep_fn: |d| sleeps.push(d),
        },
    )
    .expect("slot freed wake");
    assert_eq!(wake, WakeReason::SlotFreed);
    assert_eq!(sleeps, vec![Duration::from_secs(30), Duration::from_secs(30)]);
    assert!(!inhibitor.is_active());

    // 2. Active cooldown expires at t=1_050 -> wakes early via CooldownExpired.
    ledger.set_harness_cooldown("claude", 1_045, "429").expect("set cooldown");
    let empty_launcher = MockWaitLauncher { sequence: vec![Vec::new()], calls: AtomicUsize::new(0) };
    let now_secs = AtomicU64::new(1_000);
    let mut cooldown_sleeps = Vec::new();
    let wake = wait_for_next_pass(
        &daemon_cfg,
        &empty_launcher,
        &ledger,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 0,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || now_secs.load(Ordering::Relaxed),
            sleep_fn: |d: Duration| {
                cooldown_sleeps.push(d);
                now_secs.fetch_add(d.as_secs(), Ordering::Relaxed);
            },
        },
    )
    .expect("cooldown wake");
    assert_eq!(wake, WakeReason::CooldownExpired);
    assert_eq!(cooldown_sleeps, vec![Duration::from_secs(30), Duration::from_secs(30)]);

    // 3. Idle with no cooldowns -> sleeps full interval once and wakes with IntervalElapsed.
    let mut idle_sleeps = Vec::new();
    let wake = wait_for_next_pass(
        &daemon_cfg,
        &empty_launcher,
        &ledger,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 0,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || 2_000,
            sleep_fn: |d| idle_sleeps.push(d),
        },
    )
    .expect("idle wake");
    assert_eq!(wake, WakeReason::IntervalElapsed);
    assert_eq!(idle_sleeps, vec![Duration::from_secs(300)]);
}
