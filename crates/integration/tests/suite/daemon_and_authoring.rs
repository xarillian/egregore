use crate::support;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crate::support::shipped_body_rules;
use crate::support::{
    ClassifierSet, FixedModel, MockServer, TempRepo, create_executable_script, daemon_log_in, is_local_time,
    lint_deps_without_model, linted_repo_with_change, logged_messages, no_fallback, stamped_lines,
    write_standard_classifiers,
};
use egregore_contracts::Slept;
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{LinearStates, ProjectConfig};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::hooks::BodyRules;
use egregore_factory_rules::model_attribution::ModelAttribution;
use egregore_factory_rules::ports::{
    AeonLaunchSpec, AgentLaunchSpec, ClassifierBackend, HarnessLauncher, IssueId, KeepAwake, LaunchOutcome, NamedTab,
    PullRequestDraft, RepoId, SleepInhibitor, TabNaming, TerminalActivity, TerminalInfo, WorktreeManager,
};
use egregore_factory_rules::templates::{PULL_REQUEST, TemplateScope};
use egregore_factory_workflows::authoring::{PullRequestMarks, create_pr};
use egregore_factory_workflows::daemon::{
    DaemonDeps, PassContext, ProjectHandle, WaitOptions, WakeReason, run_once, run_pass, update_sleep_inhibitor,
    wait_for_next_pass,
};
use egregore_factory_workflows::lint::LintDeps;
use egregore_harness_core::HarnessKind;
use egregore_swarm_runtime::git::LocalGit;
use egregore_swarm_runtime::sleep::SystemSleepInhibitor;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

#[test]
fn create_pr_gates_on_pre_pr_rules_before_calling_github() {
    let github_server =
        MockServer::github(|_req| (201, r#"{"number":9,"html_url":"https://github.com/x/y/pull/9"}"#.to_owned()))
            .expect("mock");
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );

    let checkout = TempRepo::new("create-pr").expect("checkout without lints");
    let config = ProjectConfig::load_or_default(&checkout.path).expect("manifest");
    let git = LocalGit::default();
    let lints = lint_deps_without_model(&git);

    let bad = create_pr(
        &forge,
        &checkout.path,
        &config,
        &PullRequestDraft {
            title: "Bad PR".into(),
            body: "No issue link and an em dash \u{2014} oops".into(),
            head_branch: "cleanup".into(),
            base_branch: "main".into(),
        },
        &lints,
        PullRequestMarks::default(),
        &shipped_body_rules(ModelAttribution::Refused),
    );
    assert!(bad.is_err());
    assert!(github_server.requests().is_empty());

    let fingerprint = Fingerprint::parse("fxbg-3f9a2c").expect("fingerprint");
    let ok = create_pr(&forge, &checkout.path, &config, &PullRequestDraft {
            title: "Good PR".into(),
            body: "Closes #9\n\n# Description\nAdd feature.\n\n## Divergences\nNone.\n\n# Testing\n## Suite\nRan.\n## Benchmarks\nNot applicable.\n\n# Reversion\nRevert merge commit.\n\n# Detail Log\n# Detail\nMore.\n# Changelog\n- A file.\n".into(),
            head_branch: "egregore/9-feature".into(),
            base_branch: "main".into(),
        },
        &lints,
        PullRequestMarks { fingerprint: Some(&fingerprint), archon: Some("herald"), ..PullRequestMarks::default() },
        &shipped_body_rules(ModelAttribution::Refused),
    )
    .expect("opens valid PR");
    assert_eq!(ok.pull_request.number, 9);
    assert_eq!(ok.notice, None);
    let requests = github_server.requests();
    assert_eq!(requests.len(), 1);
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).expect("json body");
    let body = sent["body"].as_str().expect("body");
    assert!(body.starts_with("Closes #9\n"), "{body}");
    let ending = "- A file.\n\nOpened by the archon `herald`.\n\n<!-- egregore:fingerprint fxbg-3f9a2c -->";
    assert!(body.ends_with(ending), "{body}");
    assert_eq!(Fingerprint::in_body(body), Some(fingerprint));
}

#[test]
fn create_pr_requires_the_headings_of_the_projects_template_and_no_others_before_it_calls_the_forge() {
    // Setup
    let github_server =
        MockServer::start(|_| (201, r#"{"number":9,"html_url":"https://github.com/acme/app/pull/9"}"#.to_owned()))
            .expect("mock");
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("acme/app").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let checkout = TempRepo::new("create-pr-template").expect("checkout");
    checkout.write(".github/PULL_REQUEST_TEMPLATE.md", "# Why\n\n# Rollout\n").expect("template");
    let config = ProjectConfig::load_or_default(&checkout.path).expect("manifest");
    let scope = TemplateScope {
        checkout: checkout.path.clone(),
        main_checkout: checkout.path.clone(),
        forge: config.forge.kind,
        machine_dir: None,
    };
    let rules =
        BodyRules { template: PULL_REQUEST.find(&scope).expect("template"), attribution: ModelAttribution::Refused };
    let git = LocalGit::default();
    let open = |body: &str| {
        let draft = PullRequestDraft {
            title: "Add a feature".into(),
            body: body.into(),
            head_branch: "egregore/9-feature".into(),
            base_branch: "main".into(),
        };
        create_pr(
            &forge,
            &checkout.path,
            &config,
            &draft,
            &lint_deps_without_model(&git),
            PullRequestMarks::default(),
            &rules,
        )
    };

    // Execute
    let refused = open("Closes #9\n\n# Why\nIt was slow.\n");
    let calls_when_refused = github_server.requests().len();
    let opened = open("Closes #9\n\n# Rollout\nAt once.\n\n# Why\nIt was slow.\n");

    // Assert
    let reason = refused.expect_err("no Rollout heading").to_string();
    assert!(reason.contains("`Rollout`") && reason.contains(".github/PULL_REQUEST_TEMPLATE.md"), "{reason}");
    assert_eq!(calls_when_refused, 0);
    assert_eq!(opened.expect("opens without a Reversion heading").pull_request.number, 9);
}

#[test]
fn create_pr_marks_the_body_only_while_model_attribution_is_allowed() {
    // Setup
    let github_server =
        MockServer::github(|_req| (201, r#"{"number":9,"html_url":"https://github.com/x/y/pull/9"}"#.to_owned()))
            .expect("mock");
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let checkout = TempRepo::new("create-pr-attribution").expect("checkout without lints");
    let git = LocalGit::default();
    let lints = lint_deps_without_model(&git);
    let config = ProjectConfig::load_or_default(&checkout.path).expect("manifest");
    let fingerprint = Fingerprint::parse("fxbg-3f9a2c").expect("fingerprint");
    let body = "Closes #9\n\n# Description\nAdd feature.\n\n## Divergences\nNone.\n\n# Testing\n## Suite\nRan.\n## Benchmarks\nNot applicable.\n\n# Reversion\nRevert.\n\n# Detail Log\n# Detail\nMore.\n# Changelog\n- A file.\n";
    let typed = format!("{body}\n<!-- egregore:model-attribution allowed -->\n");
    let open = |body: &str, attribution| {
        let draft = PullRequestDraft {
            title: "Good PR".into(),
            body: body.to_owned(),
            head_branch: "egregore/9-feature".into(),
            base_branch: "main".into(),
        };
        create_pr(
            &forge,
            &checkout.path,
            &config,
            &draft,
            &lints,
            PullRequestMarks { fingerprint: Some(&fingerprint), ..PullRequestMarks::default() },
            &shipped_body_rules(attribution),
        )
        .expect("opens")
    };

    // Execute
    open(body, ModelAttribution::Allowed);
    open(&typed, ModelAttribution::Refused);

    // Assert
    let sent: Vec<String> = github_server
        .requests()
        .iter()
        .map(|request| {
            let sent: serde_json::Value = serde_json::from_str(&request.body).expect("json body");
            sent["body"].as_str().expect("body").to_owned()
        })
        .collect();
    let [allowed, refused] = sent.as_slice() else { panic!("expected two pull requests, got {}", sent.len()) };
    let marked = "\n\n<!-- egregore:model-attribution allowed -->\n\n<!-- egregore:fingerprint fxbg-3f9a2c -->";
    assert!(allowed.ends_with(marked), "{allowed}");
    assert!(!refused.contains("model-attribution"), "{refused}");
    assert!(refused.ends_with("\n\n<!-- egregore:fingerprint fxbg-3f9a2c -->"), "{refused}");
}

#[test]
fn create_pr_with_self_review_off_opens_the_pull_request_as_given_without_a_notice() {
    // Setup
    let github_server =
        MockServer::github(|_req| (201, r#"{"number":9,"html_url":"https://github.com/x/y/pull/9"}"#.to_owned()))
            .expect("mock");
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let checkout = TempRepo::new("create-pr-self-review-off").expect("checkout without lints");
    let git = LocalGit::default();
    let config = ProjectConfig::parse("[review]\nself = false\n").expect("manifest");
    let body = "Closes #9\n\n# Description\nAdd feature.\n\n## Divergences\nNone.\n\n# Testing\n## Suite\nRan.\n## Benchmarks\nNot applicable.\n\n# Reversion\nRevert.\n\n# Detail Log\n# Detail\nMore.\n# Changelog\n- A file.\n";
    let draft = PullRequestDraft {
        title: "Good PR".into(),
        body: body.to_owned(),
        head_branch: "egregore/9-feature".into(),
        base_branch: "main".into(),
    };

    // Execute
    let lints = lint_deps_without_model(&git);
    let opened = create_pr(
        &forge,
        &checkout.path,
        &config,
        &draft,
        &lints,
        PullRequestMarks::default(),
        &shipped_body_rules(ModelAttribution::Refused),
    );

    // Assert
    assert_eq!(opened.expect("opens").notice, None);
    let requests = github_server.requests();
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).expect("json body");
    assert_eq!(sent["body"], body);
}

#[test]
fn every_supported_harness_has_default_self_review_steps() {
    // Setup
    let passes = ProjectConfig::parse("").expect("empty manifest").review.passes;

    // Execute
    let without_steps: Vec<&str> =
        HarnessKind::ALL.map(HarnessKind::as_str).into_iter().filter(|name| passes.of(name).is_empty()).collect();

    // Assert
    assert!(without_steps.is_empty(), "{without_steps:?}");
}

#[test]
fn create_pr_opens_a_pull_request_whose_lint_fails_returning_the_advisory() {
    let github_server =
        MockServer::github(|_req| (201, r#"{"number":9,"html_url":"https://github.com/x/y/pull/9"}"#.to_owned()))
            .expect("mock");
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let checkout = linted_repo_with_change("create-pr-lint").expect("linted checkout");
    let config = ProjectConfig::load_or_default(&checkout.path).expect("manifest");
    let model = FixedModel::answering("comments", "restates", 0.9, "clean");
    let connect =
        |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> { Ok(Some(Box::new(model.clone()))) };

    let opened = create_pr(&forge, &checkout.path, &config, &PullRequestDraft {
            title: "Good PR".into(),
            body: "Closes #9\n\n# Description\nAdd feature.\n\n## Divergences\nNone.\n\n# Testing\n## Suite\nRan.\n## Benchmarks\nNot applicable.\n\n# Reversion\nRevert merge commit.\n\n# Detail Log\n# Detail\nMore.\n# Changelog\n- A file.\n".into(),
            head_branch: "egregore/9-feature".into(),
            base_branch: "main".into(),
        },
        &LintDeps { git: &LocalGit::default(), connect: &connect, fallback: &no_fallback },
        PullRequestMarks::default(),
        &shipped_body_rules(ModelAttribution::Refused),
    )
    .expect("lints never refuse");

    assert_eq!(opened.pull_request.number, 9);
    let notice = opened.notice.expect("failing lint notice");
    assert!(notice.starts_with("Lints failed. Lints are advisory here"), "{notice}");
    assert!(notice.contains("[FAIL] comments             restates; passing choices 0.10, needs 0.80"), "{notice}");
    assert_eq!(github_server.requests().len(), 1);
}

#[test]
fn daemon_pass_cleans_merged_worktrees_skips_red_branch_and_sends_back_unready_issue_fails_over_on_rate_limit_and_logs_each_action()
 {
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
    printf '%s\n' "$@" end-of-run >> "$(dirname "$0")/hc_runs"
    if printf '%s\n' "$*" | grep -q 'egregore.harness=claude'; then
      echo "429 rate limit exceeded" >&2
      exit 1
    fi
    exit 0
    ;;
  get)
    echo '{"address":"t42","parent":null,"status":{"state":"working","msg":"active"},"labels":{}}'
    ;;
  kill|rm)
    exit 0
    ;;
esac
"#;
    create_executable_script(&work_green.path, "fake_hc.sh", hc_script).expect("write fake_hc");

    let github_server = MockServer::github(|req| {
        if let Some(reply) = support::github_status_reply(req) {
            return reply;
        }
        match (req.method.as_str(), req.path.as_str()) {
        // Default branch CI checks
        ("GET", "/repos/xarillian/green/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://github.example/runs/1", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", "/repos/xarillian/red/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://github.com/xarillian/red/actions/runs/7", "conclusion": "failure", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        // PR states for cleanup
        ("GET", p) if p.contains("/repos/xarillian/green/pulls") && p.contains("issue-1") => (
            200,
            serde_json::json!([{ "number": 1, "state": "closed", "merged_at": "2026-12-04T01:00:00Z", "merge_commit_sha": "merge-1", "base": { "ref": "main" } }]).to_string(),
        ),
        ("GET", p) if p.contains("/repos/xarillian/green/pulls") && p.contains("issue-2") => (
            200,
            serde_json::json!([{ "number": 2, "state": "closed", "merged_at": null, "merge_commit_sha": null, "base": { "ref": "main" } }]).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?state=open") => (200, "[]".to_owned()),
        // Open issues and open PRs on green/red repos (#10 is blocked, #11 is ready to build, #12 still has an open question)
        ("POST", "/graphql") if req.body.contains("UPDATED_AT") => (200, support::NO_UPDATED_ISSUES.to_owned()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            serde_json::json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } } }).to_string(),
        ),
        ("POST", "/graphql") if req.body.contains("repo:xarillian/red ") => (
            200,
            serde_json::json!({ "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } }).to_string(),
        ),
        ("POST", "/graphql") if req.body.contains("issue(number:") => (200, green_issue_read(req)),
        ("POST", "/graphql") => (
            200,
            serde_json::json!({
                "data": {
                    "search": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [
                            {
                                "number": 10,
                                "title": "Blocked p0",
                                "createdAt": "2026-12-01T00:00:00Z",
                                "issueType": { "name": "Feature" },
                                "status": { "name": "Todo" },
                                "labels": { "nodes": [{ "name": "p0" }] },
                                "blockedBy": { "nodes": [{ "number": 99, "state": "OPEN" }] }
                            },
                            {
                                "number": 11,
                                "title": "Eligible p1",
                                "createdAt": "2026-12-02T00:00:00Z",
                                "issueType": { "name": "Feature" },
                                "status": { "name": "Todo" },
                                "labels": { "nodes": [{ "name": "p1" }] },
                                "blockedBy": { "nodes": [] }
                            },
                            {
                                "number": 12,
                                "title": "Open question p0",
                                "createdAt": "2026-12-01T00:00:00Z",
                                "issueType": { "name": "Feature" },
                                "status": { "name": "Todo" },
                                "labels": { "nodes": [{ "name": "p0" }] },
                                "blockedBy": { "nodes": [] }
                            }
                        ]
                    }
                }
            })
            .to_string(),
        ),
        ("POST", "/repos/xarillian/green/issues/12/labels") => (200, "[]".to_owned()),
        ("GET", "/repos/xarillian/green/issues/12/comments?per_page=100&page=1") => (200, "[]".to_owned()),
        ("POST", "/repos/xarillian/green/issues/12/comments") => (201, "{}".to_owned()),
        ("GET", p) if p.contains("/issues?state=closed") => (200, "[]".to_owned()),
        _ => (404, "{}".to_owned()),
        }
    })
    .expect("github mock");

    let daemon_cfg = DaemonConfig::parse(&format!(
        r#"
default_cooldown_minutes = 30

[projects."xarillian/green"]
path = "{}"

[projects."xarillian/red"]
path = "{}"

[harnesses.claude]
daytime_slots = 1
nighttime_slots = 2
default_model = "claude-sonnet"
default_effort = "high"

[harnesses.antigravity]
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

    let launcher = support::fake_hc_launcher(&hc_bin);
    let ledger = SqliteLedger::open(&work_green.path.join("ledger.db")).expect("ledger");
    let log = daemon_log_in(&work_green.path).expect("daemon log");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &wt_mgr,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };

    let mut clock = [1_700_000_000, 1_700_000_004].into_iter();
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["cat".to_owned()]);
    let summary = run_once(
        &daemon_cfg,
        &projects,
        &deps,
        &mut inhibitor,
        || clock.next().unwrap_or(1_700_000_004),
        &PassContext::default(),
    )
    .expect("run pass");
    drop(inhibitor);

    assert_eq!(summary.cleaned_worktrees, vec![clean_wt.clone()]);
    assert!(!clean_wt.exists());
    assert!(dirty_wt.exists());
    assert_eq!(summary.paused_repos, vec![red_id]);
    assert_eq!(summary.rate_limited_harnesses, vec!["claude"]);
    assert_eq!(summary.launched.len(), 1);
    assert_eq!(summary.active_runs, 1);
    assert_eq!(summary.launched[0].issue.issue_id, IssueId::GitHub(11));
    assert_eq!(summary.launched[0].entry.harness, "antigravity");

    // The rate-limited claude terminal may still hold `lgbp`, so the antigravity retry takes the next name.
    let runs = std::fs::read_to_string(work_green.path.join("hc_runs")).expect("hc runs");
    let launches: Vec<&str> = runs.split("end-of-run\n").filter(|run| !run.is_empty()).collect();
    assert_eq!(launches.len(), 2, "{runs}");
    assert!(launches[0].contains("--name\nlgbp\n"), "{runs}");
    assert!(launches[1].contains("--name\nlgbp-2\n"), "{runs}");
    assert!(launches[1].contains("--label\negregore.title=#11: Eligible p1\n"), "{runs}");
    let environment = work_green.path.join("xdg-state/egregore/environments/xarillian__green/implementation");
    assert!(launches[0].contains(&format!("--plugin-dir\n{}/", environment.join("claude").display())), "{runs}");
    assert!(
        launches[1].contains(&format!("agy\n--gemini_dir\n{}/", environment.join("antigravity").display())),
        "{runs}"
    );

    // Without an aeon, each launch carries the self-review steps of its own harness.
    assert!(daemon_cfg.aeon.is_none());
    let in_words = ["- Remove duplicated and unneeded code from the change.", "- Review the change for bugs."];
    assert!(launches[0].contains("- `/code-review medium`"), "{runs}");
    assert!(!in_words.iter().any(|step| launches[0].contains(step)), "{runs}");
    assert!(in_words.iter().all(|step| launches[1].contains(step)), "{runs}");
    assert!(!launches[1].contains("/code-review"), "{runs}");

    // Cooldown persisted in daemon runtime state for claude
    use egregore_contracts::SwarmRuntimeState;
    assert!(test_swarm.is_harness_in_cooldown("claude", 1_700_000_100).expect("cooldown"));

    let log_file = std::fs::read_to_string(work_green.path.join("state/egregore/daemon.log")).expect("log file");
    assert!(stamped_lines(&log_file).iter().all(|(stamp, _)| is_local_time(stamp)), "{log_file}");
    let baseline_only = "implementation agents in xarillian/green get only the baseline: neither the machine config \
                         nor .agents/egregore.toml has [agents.implementation]. Set no_context = true in either to \
                         silence this.";
    let messages = logged_messages(&work_green.path).expect("log");
    let (rate_limit, messages): (Vec<String>, Vec<String>) =
        messages.into_iter().partition(|message| message.starts_with("claude rate limit: until "));
    assert_eq!(rate_limit.len(), 1, "{log_file}");
    assert!(rate_limit[0].ends_with(" (429 rate limit exceeded)"), "{log_file}");
    assert_eq!(
        messages,
        [
            "egregore/issue-1 worktree: removed (merged) [green]",
            "#12 issue triage: sent back (has 1 entry under Open) [green]",
            "#11 issue triage: ready [green]",
            "dispatch state: paused (default branch CI failed in \
             https://github.com/xarillian/red/actions/runs/7) [red]",
            baseline_only,
            baseline_only,
            "#11/lgbp-2 implement: working (antigravity gemini-4-neon high) [green]",
            "#11 stage: In progress [green]",
            "#10 wait: blocked by #99 [green]",
            "#12 wait: it is not ready for the queue at stage under-specified [green]",
        ]
    );

    let requests = github_server.requests();
    assert_eq!(
        support::github_status_moves(&requests),
        [(12, "Backlog".to_owned()), (11, "In progress".to_owned())],
        "triage sends #12 back to Backlog and dispatch claims #11"
    );
    let labelled: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/repos/xarillian/green/issues/12/labels")
        .map(|r| r.body.as_str())
        .collect();
    assert_eq!(labelled.len(), 1, "{labelled:?}");
    assert!(labelled[0].contains("egregore:under-specified"), "{labelled:?}");
}

/// Answers issue triage's and the launch's read of green issue 11, which is ready to build, or 12, which still has an
/// open question.
fn green_issue_read(req: &support::RecordedRequest) -> String {
    let body: serde_json::Value = serde_json::from_str(&req.body).unwrap_or(serde_json::Value::Null);
    let (number, title, description) = match body["variables"]["number"].as_u64() {
        Some(12) => (12, "Open question p0", "Add the flag.\n\n## Open\n\n- Which flag?"),
        _ => (11, "Eligible p1", "Add the flag."),
    };
    serde_json::json!({ "data": { "repository": { "issue": {
        "number": number,
        "title": title,
        "body": description,
        "status": { "name": "Todo" },
        "labels": { "nodes": [] },
        "blockedBy": { "nodes": [] },
        "comments": { "nodes": [] }
    } } } })
    .to_string()
}

/// What one daemon pass over a Linear project did: the issues it launched, the calls Linear saw, and the daemon log.
struct LinearPass {
    launched: Vec<(IssueId, RepoId)>,
    linear_requests: Vec<support::RecordedRequest>,
    messages: Vec<String>,
}

impl LinearPass {
    fn requests_naming(&self, needle: &str) -> Vec<&str> {
        self.linear_requests.iter().map(|r| r.body.as_str()).filter(|body| body.contains(needle)).collect()
    }
}

const LINEAR_VIEWER_ID: &str = "user-viewer";
const LINEAR_MAINTAINER: &str =
    "[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\nmaintainer = \"austin@example.com\"\n";

/// One issue sitting in `Agent Queue` on the fake team, moved there from `Todo` by `moved_by` (an `actor` or
/// `botActor`).
struct ReadyIssue {
    number: u32,
    assignee: Option<&'static str>,
    moved_by: serde_json::Value,
}

impl ReadyIssue {
    fn identifier(&self) -> String {
        format!("OPS-{}", self.number)
    }

    fn history(&self) -> serde_json::Value {
        serde_json::json!({ "nodes": [{
            "createdAt": "2026-12-03T00:00:00Z",
            "fromState": { "name": "Todo" },
            "toState": { "name": "Agent Queue" },
            "actor": self.moved_by.get("actor"),
            "botActor": self.moved_by.get("botActor")
        }] })
    }

    /// Answers the team listing the way Linear does, leaving the issue out when the filter's assignee clauses exclude it.
    fn listing(&self, req: &support::RecordedRequest) -> serde_json::Value {
        let body: serde_json::Value = serde_json::from_str(&req.body).unwrap_or(serde_json::Value::Null);
        let listed = passes_assignee_filter(&body["variables"]["filter"], self.assignee);
        let nodes: Vec<serde_json::Value> = listed
            .then(|| {
                serde_json::json!({
                    "identifier": self.identifier(),
                    "title": "Ready work",
                    "priority": 2,
                    "createdAt": "2026-12-02T00:00:00Z",
                    "branchName": format!("ops-{}-ready-work", self.number),
                    "state": { "name": "Agent Queue" },
                    "labels": { "nodes": [] },
                    "inverseRelations": { "nodes": [] },
                    "history": self.history()
                })
            })
            .into_iter()
            .collect();
        serde_json::json!({ "issues": { "nodes": nodes } })
    }

    fn fetched(&self) -> serde_json::Value {
        serde_json::json!({ "issue": {
            "id": format!("uuid-ops-{}", self.number),
            "identifier": self.identifier(),
            "title": "Ready work",
            "description": "Bounded work.",
            "state": { "name": "Agent Queue" },
            "assignee": self.assignee.map(|id| serde_json::json!({ "id": id })),
            "labels": { "nodes": [] },
            "comments": { "nodes": [] },
            "inverseRelations": { "nodes": [] },
            "history": self.history(),
            "team": { "id": "team-ops", "key": "OPS", "states": { "nodes": [
                { "id": "st-todo", "name": "Todo", "type": "unstarted" },
                { "id": "st-agent-queue", "name": "Agent Queue", "type": "unstarted" },
                { "id": "st-in-progress", "name": "In Progress", "type": "started" }
            ] } }
        } })
    }
}

/// Applies an `IssueFilter`'s `and`, `or`, `state` and `assignee` clauses to an issue sitting in `Agent Queue`.
fn passes_assignee_filter(filter: &serde_json::Value, assignee: Option<&str>) -> bool {
    let Some(clauses) = filter.as_object() else {
        return true;
    };
    clauses.iter().all(|(key, clause)| {
        let each = || clause.as_array().into_iter().flatten();
        match key.as_str() {
            "and" => each().all(|part| passes_assignee_filter(part, assignee)),
            "or" => each().any(|part| passes_assignee_filter(part, assignee)),
            "state" => {
                clause["name"]["in"].as_array().is_some_and(|names| names.contains(&serde_json::json!("Agent Queue")))
            }
            "assignee" => matches_assignee(clause, assignee),
            _ => true,
        }
    })
}

fn matches_assignee(clause: &serde_json::Value, assignee: Option<&str>) -> bool {
    if clause["null"] == serde_json::json!(true) {
        return assignee.is_none();
    }
    clause["isMe"]["eq"] == serde_json::json!(true) && assignee == Some(LINEAR_VIEWER_ID)
}

/// Runs one daemon pass over a Linear team holding only `issue`, under a manifest whose `[tracker]` table is `tracker`.
fn linear_pass(
    name: &str,
    tracker: &str,
    issue: ReadyIssue,
) -> std::result::Result<LinearPass, Box<dyn std::error::Error>> {
    let origin_bare = TempRepo::new(&format!("{name}-origin"))?;
    origin_bare.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new(name)?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.write(".agents/egregore.toml", &format!("default_branch = \"main\"\n\n{tracker}"))?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &origin_bare.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        "#!/usr/bin/env sh\ncase \"$1\" in\n  ls) echo '{\"terminals\":[{\"address\":\"t3\",\"name\":\"rdywk\",\"cwd\":\"/tmp/elsewhere\",\"state\":\"live\"}]}' ;;\n  get) echo '{\"address\":\"t5q\",\"parent\":null,\"status\":{\"state\":\"working\",\"msg\":\"active\"},\"labels\":{}}' ;;\nesac\n",
    )?;

    let github_server = MockServer::github(|req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/billing/actions/runs?branch=main&per_page=100") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://github.example/runs/3", "conclusion": "success", "created_at": "2026-12-04T00:00:00Z" }] }).to_string(),
        ),
        ("GET", p) if p.contains("/pulls?state=open") => (200, "[]".to_owned()),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            serde_json::json!({ "data": { "repository": { "pullRequests": { "pageInfo": { "hasNextPage": false }, "nodes": [] } } } }).to_string(),
        ),
        _ => (404, "{}".to_owned()),
    }
    })?;
    let linear_server = MockServer::start(move |req| {
        let data = if req.body.contains("issueUpdate") {
            serde_json::json!({ "issueUpdate": { "success": true } })
        } else if req.body.contains("commentCreate") {
            serde_json::json!({ "commentCreate": { "success": true } })
        } else if req.body.contains("issues(first") {
            issue.listing(req)
        } else if req.body.contains("viewer {") {
            serde_json::json!({ "viewer": { "id": LINEAR_VIEWER_ID } })
        } else {
            issue.fetched()
        };
        (200, serde_json::json!({ "data": data }).to_string())
    })?;

    let daemon_cfg = DaemonConfig::parse(&format!(
        "[projects.\"acme/billing\"]\npath = \"{}\"\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"claude-sonnet\"\ndefault_effort = \"high\"\n",
        work.path.display()
    ))?;
    let repo = RepoId::parse("acme/billing")?;
    let forge = GitHubAdapter::with_urls(
        repo.clone(),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let config = ProjectConfig::load_from_repo(&work.path)?;
    let tracker = LinearAdapter::with_graphql_url(
        LinearAuth::ApiKey("lin_key".to_owned()),
        &linear_server.base_url,
        LinearStates::default(),
    )
    .with_tracker(&config.tracker)
    .with_queue(config.queue_filter());
    let projects = [ProjectHandle { repo, path: work.path.clone(), config, tracker: &tracker, forge: &forge }];
    let launcher = support::fake_hc_launcher(&work.path.join("fake_hc.sh"));
    let ledger = SqliteLedger::open_in_memory()?;
    let log = daemon_log_in(&work.path)?;
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };

    let summary = run_pass(&daemon_cfg, &projects, &deps, 14, 1_700_000_000, &PassContext::default())?;

    Ok(LinearPass {
        launched: summary.launched.iter().map(|plan| (plan.issue.issue_id.clone(), plan.issue.repo.clone())).collect(),
        linear_requests: linear_server.requests(),
        messages: logged_messages(&work.path)?,
    })
}

#[test]
fn daemon_pass_launches_a_linear_issue_the_maintainer_moved_to_ready_and_claims_it() {
    let maintainer = serde_json::json!({ "actor": { "name": "Austin", "email": "austin@example.com" } });
    let issue = ReadyIssue { number: 7, assignee: None, moved_by: maintainer };

    let pass = linear_pass("daemon-linear", LINEAR_MAINTAINER, issue).expect("linear pass");

    let repo = RepoId::parse("acme/billing").expect("repo");
    assert_eq!(pass.launched, vec![(IssueId::Linear("OPS-7".to_owned()), repo)]);
    let listed = pass.requests_naming("issues(first");
    assert!(listed.iter().any(|body| body.contains("Agent Queue")), "lists the ready state: {listed:?}");
    let claim = pass.requests_naming("issueUpdate");
    assert_eq!(claim.len(), 1, "{claim:?}");
    assert!(claim[0].contains("st-in-progress"), "claims into the claimed state: {}", claim[0]);
    assert!(pass.requests_naming("commentCreate").is_empty());
    assert!(
        pass.messages.iter().any(|m| m.starts_with("OPS-7/rdywk-2 implement: working")),
        "a live terminal already holds rdywk: {:?}",
        pass.messages
    );
    assert!(pass.messages.iter().any(|m| m == "OPS-7 stage: In Progress [billing]"), "{:?}", pass.messages);
}

#[test]
fn daemon_pass_reverts_a_linear_issue_the_agent_moved_to_ready_and_launches_nothing() {
    let agent = serde_json::json!({ "botActor": { "name": "egregore-servitor", "type": "oauthClient" } });
    let issue = ReadyIssue { number: 7, assignee: None, moved_by: agent };

    let pass = linear_pass("daemon-linear-agent", LINEAR_MAINTAINER, issue).expect("linear pass");

    assert!(pass.launched.is_empty(), "{:?}", pass.launched);
    let updates = pass.requests_naming("issueUpdate");
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert!(updates[0].contains("st-todo"), "moves back to the previous state: {}", updates[0]);
    let comments = pass.requests_naming("commentCreate");
    assert!(comments.iter().any(|body| body.contains("egregore-servitor[bot]")), "{comments:?}");
    assert!(
        pass.messages
            .iter()
            .any(|m| m == "OPS-7 stage: under-specified (egregore-servitor[bot] is not the maintainer) [billing]"),
        "{:?}",
        pass.messages
    );
}

fn viewer_only() -> String {
    format!("{LINEAR_MAINTAINER}\n[queue]\nassignee = [\"@daemon\"]\n")
}

fn colleague() -> serde_json::Value {
    serde_json::json!({ "actor": { "name": "Colleague", "email": "colleague@example.com" } })
}

#[test]
fn daemon_pass_leaves_alone_an_unassigned_issue_a_colleague_moved_to_ready_under_the_viewer_filter() {
    let issue = ReadyIssue { number: 8, assignee: None, moved_by: colleague() };

    let pass = linear_pass("linear-viewer-unassigned", &viewer_only(), issue).expect("linear pass");

    // The published tables take every issue of the team, and that listing alone includes archived ones.
    let mut listings = pass.requests_naming("issues(first");
    listings.retain(|body| !body.contains("includeArchived"));
    assert!(!listings.is_empty(), "the pass lists the team");
    let filters: Vec<serde_json::Value> = listings
        .iter()
        .map(|body| {
            serde_json::from_str::<serde_json::Value>(body)
                .map_or(serde_json::Value::Null, |v| v["variables"]["filter"].clone())
        })
        .collect();
    assert!(
        filters
            .iter()
            .all(|f| f["or"][1]["and"][1]["or"] == serde_json::json!([{ "assignee": { "isMe": { "eq": true } } }])),
        "{filters:?}"
    );
    assert!(pass.launched.is_empty(), "{:?}", pass.launched);
    assert!(pass.requests_naming("issueUpdate").is_empty(), "no claim or revert");
    assert!(pass.requests_naming("commentCreate").is_empty(), "no revert comment");
    assert!(pass.requests_naming("OPS-8").is_empty() && pass.requests_naming("uuid-ops-8").is_empty(), "never fetched");
    assert!(!pass.messages.iter().any(|m| m.contains("OPS-8")), "{:?}", pass.messages);
}

#[test]
fn daemon_pass_claims_the_viewers_issue_the_maintainer_moved_to_ready_under_the_viewer_filter() {
    let maintainer = serde_json::json!({ "actor": { "name": "Austin", "email": "austin@example.com" } });
    let issue = ReadyIssue { number: 9, assignee: Some(LINEAR_VIEWER_ID), moved_by: maintainer };

    let pass = linear_pass("linear-viewer-own", &viewer_only(), issue).expect("linear pass");

    let repo = RepoId::parse("acme/billing").expect("repo");
    assert_eq!(pass.launched, vec![(IssueId::Linear("OPS-9".to_owned()), repo)]);
    let updates = pass.requests_naming("issueUpdate");
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert!(updates[0].contains("st-in-progress"), "claims into the claimed state: {}", updates[0]);
    assert!(pass.requests_naming("commentCreate").is_empty());
}

#[test]
fn daemon_pass_reverts_the_viewers_issue_a_colleague_moved_to_ready_under_the_viewer_filter() {
    let issue = ReadyIssue { number: 9, assignee: Some(LINEAR_VIEWER_ID), moved_by: colleague() };

    let pass = linear_pass("linear-viewer-reverted", &viewer_only(), issue).expect("linear pass");

    assert!(pass.launched.is_empty(), "{:?}", pass.launched);
    let updates = pass.requests_naming("issueUpdate");
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert!(updates[0].contains("st-todo"), "moves back to the previous state: {}", updates[0]);
    assert_eq!(pass.requests_naming("commentCreate").len(), 1);
    assert!(
        pass.messages.iter().any(|m| m == "OPS-9 stage: under-specified (Colleague is not the maintainer) [billing]"),
        "{:?}",
        pass.messages
    );
}

#[test]
fn daemon_pass_logs_the_failed_call_that_stops_it() {
    let work = TempRepo::new("daemon-failure").expect("work repo");
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly).expect("classifiers");
    work.init_git_with_base("main").expect("init base");
    create_executable_script(&work.path, "fake_hc.sh", "#!/usr/bin/env sh\necho '{\"terminals\":[]}'\n")
        .expect("fake hc");
    let github_server = MockServer::github(|_req| (500, r#"{"message":"Server Error"}"#.to_owned())).expect("mock");
    let daemon_cfg =
        DaemonConfig::parse(&format!("[projects.\"xarillian/green\"]\npath = \"{}\"\n", work.path.display()))
            .expect("daemon cfg");
    let repo = RepoId::parse("xarillian/green").expect("repo");
    let forge = GitHubAdapter::with_urls(
        repo.clone(),
        &github_server.base_url,
        format!("{}/graphql", github_server.base_url),
        "tok",
    );
    let projects = [ProjectHandle {
        repo,
        path: work.path.clone(),
        config: ProjectConfig::load_from_repo(&work.path).expect("cfg"),
        tracker: &forge,
        forge: &forge,
    }];
    let launcher = support::fake_hc_launcher(&work.path.join("fake_hc.sh"));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&work.path).expect("daemon log");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: support::spec_store::empty_specs(),
        board: support::spec_store::empty_specs(),
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };

    let error = run_pass(&daemon_cfg, &projects, &deps, 14, 1_700_000_000, &PassContext::default())
        .expect_err("the forge fails");

    let messages = logged_messages(&work.path).expect("daemon log");
    assert_eq!(
        messages.last().map(String::as_str),
        Some(format!("read default branch CI fault: {error} [green]").as_str()),
        "{messages:?}"
    );
}

#[test]
fn sleep_inhibitor_tracks_active_runs_and_releases_child_process() {
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["cat".to_owned()]);
    assert!(!inhibitor.is_active());

    // Zero active runs leaves sleep uninhibited.
    update_sleep_inhibitor(&mut inhibitor, KeepAwake::Computer, 0).expect("release when idle");
    assert!(!inhibitor.is_active());

    // Active run spawns inhibitor process and holds it across subsequent ticks.
    update_sleep_inhibitor(&mut inhibitor, KeepAwake::Computer, 2).expect("acquire on active runs");
    assert!(inhibitor.is_active());
    update_sleep_inhibitor(&mut inhibitor, KeepAwake::Computer, 1).expect("keep holding while still busy");
    assert!(inhibitor.is_active());

    // Zero active runs terminates and reaps the inhibitor subprocess.
    update_sleep_inhibitor(&mut inhibitor, KeepAwake::Computer, 0).expect("release once finished");
    assert!(!inhibitor.is_active());

    // Drop also releases an active inhibitor without panicking.
    update_sleep_inhibitor(&mut inhibitor, KeepAwake::Computer, 1).expect("re-acquire");
    assert!(inhibitor.is_active());
    drop(inhibitor);
}

#[test]
fn keep_awake_off_starts_no_inhibitor_while_a_run_is_active() {
    // Setup
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["/no/such/inhibitor".to_owned()]);

    // Execute
    let updated = update_sleep_inhibitor(&mut inhibitor, KeepAwake::Off, 1);

    // Assert
    assert!(updated.is_ok(), "{updated:?}");
    assert!(!inhibitor.is_active());
}

struct MockWaitLauncher {
    sequence: Vec<Vec<TerminalInfo>>,
    /// Zero-based call to `list_terminals` that fails with EAGAIN instead of reading the sequence.
    fail_on_call: Option<usize>,
    calls: AtomicUsize,
}

impl MockWaitLauncher {
    fn new(sequence: Vec<Vec<TerminalInfo>>) -> Self {
        Self { sequence, fail_on_call: None, calls: AtomicUsize::new(0) }
    }
}

impl HarnessLauncher for MockWaitLauncher {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        let idx = self.calls.fetch_add(1, Ordering::Relaxed);
        if self.fail_on_call == Some(idx) {
            return Err(Error::Io(std::io::Error::from_raw_os_error(11)));
        }
        Ok(self.sequence.get(idx).or_else(|| self.sequence.last()).cloned().unwrap_or_default())
    }

    fn launch(&self, _spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        Ok(LaunchOutcome::Launched { terminal_address: "unused".into(), tab: TabNaming::Named })
    }

    fn launch_aeon(&self, _spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        Ok(LaunchOutcome::Launched { terminal_address: "unused".into(), tab: TabNaming::Named })
    }

    fn send(&self, _address: &str, _text: &str) -> Result<()> {
        Ok(())
    }

    fn kill_and_remove(&self, _address: &str) -> Result<()> {
        Ok(())
    }

    fn finished_at(&self, _: &str) -> Result<Option<u64>> {
        Ok(None)
    }

    fn last_message(&self, _: &egregore_contracts::AgentSession) -> Result<Option<String>> {
        Ok(None)
    }

    fn name_pending_tabs(&self, _terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        Ok(Vec::new())
    }
}

fn active_terminal() -> TerminalInfo {
    let mut labels = BTreeMap::new();
    labels.insert("egregore.harness".into(), "claude".into());
    TerminalInfo {
        address: "t1".into(),
        name: None,
        cwd: PathBuf::from("/tmp/wt"),
        status_state: "working".into(),
        labels,
        activity: TerminalActivity::default(),
    }
}

#[test]
fn daemon_config_defaults_poll_interval_and_rejects_zero() {
    // Setup
    let defaults = "";

    // Execute
    let parsed = DaemonConfig::parse(defaults).expect("cfg");
    let zero = DaemonConfig::parse("poll_interval_secs = 0");

    // Assert
    assert_eq!(parsed.poll_interval_secs, 300);
    assert!(zero.is_err());
}

#[test]
fn wait_for_next_pass_wakes_on_slot_freed_and_releases_inhibitor() {
    // Setup
    let daemon_cfg = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 2\n").expect("cfg");
    let swarm = egregore_swarm_core::InMemorySwarmState::new();
    let launcher = MockWaitLauncher::new(vec![vec![active_terminal()], Vec::new()]);
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["cat".to_owned()]);
    inhibitor.acquire(KeepAwake::Computer, "active").expect("acquire");
    let mut sleeps = Vec::new();
    let mut failures: Vec<&str> = Vec::new();

    // Execute
    let wake = wait_for_next_pass(
        &daemon_cfg,
        &launcher,
        &swarm,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 1,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || 1_000,
            sleep_fn: |d| {
                sleeps.push(d);
                Slept::Through
            },
            on_step_failure: |call, _err: &Error| failures.push(call),
        },
    );

    // Assert
    assert_eq!(wake, WakeReason::SlotFreed);
    assert_eq!(sleeps, vec![Duration::from_secs(30), Duration::from_secs(30)]);
    assert!(!inhibitor.is_active());
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn wait_for_next_pass_wakes_on_cooldown_expiry() {
    // Setup
    use egregore_contracts::SwarmRuntimeState;
    let daemon_cfg = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 2\n").expect("cfg");
    let swarm = egregore_swarm_core::InMemorySwarmState::new();
    swarm.set_harness_cooldown("claude", 1_045).expect("set cooldown");
    let launcher = MockWaitLauncher::new(vec![Vec::new()]);
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["cat".to_owned()]);
    let now_secs = AtomicU64::new(1_000);
    let mut sleeps = Vec::new();
    let mut failures: Vec<&str> = Vec::new();

    // Execute
    let wake = wait_for_next_pass(
        &daemon_cfg,
        &launcher,
        &swarm,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 0,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || now_secs.load(Ordering::Relaxed),
            sleep_fn: |d: Duration| {
                sleeps.push(d);
                now_secs.fetch_add(d.as_secs(), Ordering::Relaxed);
                Slept::Through
            },
            on_step_failure: |call, _err: &Error| failures.push(call),
        },
    );

    // Assert
    assert_eq!(wake, WakeReason::CooldownExpired);
    assert_eq!(sleeps, vec![Duration::from_secs(30), Duration::from_secs(30)]);
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn wait_for_next_pass_sleeps_full_interval_when_idle() {
    // Setup
    let daemon_cfg = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 2\n").expect("cfg");
    let swarm = egregore_swarm_core::InMemorySwarmState::new();
    let launcher = MockWaitLauncher::new(vec![Vec::new()]);
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["cat".to_owned()]);
    let mut sleeps = Vec::new();
    let mut failures: Vec<&str> = Vec::new();

    // Execute
    let wake = wait_for_next_pass(
        &daemon_cfg,
        &launcher,
        &swarm,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 0,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || 2_000,
            sleep_fn: |d| {
                sleeps.push(d);
                Slept::Through
            },
            on_step_failure: |call, _err: &Error| failures.push(call),
        },
    );

    // Assert
    assert_eq!(wake, WakeReason::IntervalElapsed);
    assert_eq!(sleeps, vec![Duration::from_secs(300)]);
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn a_pause_during_the_wait_ends_it_before_another_poll() {
    // Setup
    let daemon_cfg = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 2\n").expect("cfg");
    let swarm = egregore_swarm_core::InMemorySwarmState::new();
    let launcher = MockWaitLauncher::new(vec![Vec::new()]);
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["cat".to_owned()]);
    let mut sleeps = Vec::new();
    let mut failures: Vec<&str> = Vec::new();

    // Execute
    let wake = wait_for_next_pass(
        &daemon_cfg,
        &launcher,
        &swarm,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 1,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || 2_000,
            sleep_fn: |d| {
                sleeps.push(d);
                Slept::Interrupted
            },
            on_step_failure: |call, _err: &Error| failures.push(call),
        },
    );

    // Assert
    assert_eq!(wake, WakeReason::Interrupted);
    assert_eq!(sleeps, vec![Duration::from_secs(30)], "the wait slept one step and stopped");
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn wait_for_next_pass_goes_on_after_a_failed_step_and_wakes_on_slot_freed() {
    // Setup
    let daemon_cfg = DaemonConfig::parse("").expect("cfg");
    let swarm = egregore_swarm_core::InMemorySwarmState::new();
    let launcher = MockWaitLauncher { fail_on_call: Some(0), ..MockWaitLauncher::new(vec![Vec::new()]) };
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["cat".to_owned()]);
    inhibitor.acquire(KeepAwake::Computer, "active").expect("acquire");
    let mut sleeps = Vec::new();
    let mut failures: Vec<(&str, String)> = Vec::new();

    // Execute
    let wake = wait_for_next_pass(
        &daemon_cfg,
        &launcher,
        &swarm,
        &mut inhibitor,
        WaitOptions {
            initial_active_runs: 1,
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || 1_000,
            sleep_fn: |d| {
                sleeps.push(d);
                Slept::Through
            },
            on_step_failure: |call, err: &Error| failures.push((call, err.to_string())),
        },
    );

    // Assert
    assert_eq!(wake, WakeReason::SlotFreed);
    assert_eq!(sleeps, vec![Duration::from_secs(30), Duration::from_secs(30)]);
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].0, "wait for next pass: list terminals");
    assert!(failures[0].1.contains("os error 11"), "{failures:?}");
    assert!(!inhibitor.is_active());
}
