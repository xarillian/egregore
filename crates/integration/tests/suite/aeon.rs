use crate::support;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::support::spec_store::MemorySpecStore;
use crate::support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages,
    write_standard_classifiers,
};
use egregore_contracts::SwarmRuntimeState;
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::aeon::{AEON_ROLE_LABEL, AEON_ROLE_VALUE, AEON_TERMINAL_NAME, is_aeon_terminal};
use egregore_factory_rules::config::{ProjectConfig, SpecApproval};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::world::{FINGERPRINT_LABEL, HARNESS_LABEL};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::environment::AgentEnvironment;
use egregore_factory_rules::error::Error;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AnswerFrom, AskedQuestion, IssueId, LedgerStore, OpenRequest, RepoId, RequestKind, SleepInhibitor,
    WorktreeManager as _,
};
use egregore_factory_workflows::aeon::{factory_aeon_section, factory_aeon_watch_prompt};
use egregore_factory_workflows::daemon::{
    DaemonDeps, PassContext, ProjectHandle, count_active_runs, run_once, run_pass,
};
use egregore_factory_workflows::spec::SpecDesk;
use egregore_swarm_daemon::{
    AeonEvent, AeonLaunchPolicy, AeonServices, AeonSite, ensure_aeon_running, prompt_aeon_watch,
    render_aeon_standing_prompt,
};
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::sleep::SystemSleepInhibitor;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
use egregore_swarm_store::SwarmStore;

fn setup_repo(prefix: &str) -> std::io::Result<(TempRepo, TempRepo)> {
    let bare = TempRepo::new(&format!("{prefix}-bare"))?;
    bare.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
    let work = TempRepo::new(prefix)?;
    write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
    work.write("README.md", "ok\n")?;
    work.init_git_with_base("main")?;
    work.git(&["remote", "add", "origin", &bare.path.display().to_string()])?;
    work.git(&["push", "--quiet", "-u", "origin", "main"])?;
    Ok((bare, work))
}

fn green_ci() -> (u16, String) {
    (
        200,
        serde_json::json!({
            "workflow_runs": [{
                "name": "CI",
                "html_url": "https://github.example/runs/1",
                "conclusion": "success",
                "created_at": "2026-12-04T00:00:00Z"
            }]
        })
        .to_string(),
    )
}

fn minimal_github_server() -> std::io::Result<MockServer> {
    MockServer::github(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", p) if p.contains("/actions/runs") => green_ci(),
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            r#"{"data":{"repository":{"pullRequests":{"pageInfo":{"hasNextPage":false},"nodes":[]}}}}"#.to_owned(),
        ),
        ("POST", "/graphql") => {
            (200, r#"{"data":{"search":{"pageInfo":{"hasNextPage":false},"nodes":[]}}}"#.to_owned())
        }
        ("GET", p) if p.contains("/pulls") || p.contains("/issues?state=closed") || p.contains("/comments") => {
            (200, "[]".to_owned())
        }
        _ => (404, "{}".to_owned()),
    })
}

fn supervise_aeon_for_test(
    cfg: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    swarm_store: &SwarmStore,
    daemon_cwd: &Path,
    hour: u8,
    now: u64,
) -> egregore_factory_rules::error::Result<()> {
    let Some(aeon_cfg) = &cfg.aeon else {
        return Ok(());
    };
    let terminals = deps.launcher.list_terminals()?;
    let resolved = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let roots: Vec<std::path::PathBuf> = projects.iter().map(|p| resolved(&p.path)).collect();
    let env = AgentEnvironment::for_aeon(
        &resolved(daemon_cwd),
        &cfg.agents,
        projects.iter().zip(&roots).map(|(p, r)| (&p.repo, r.as_path(), &p.config.agents)),
    );
    let sections = [factory_aeon_section(cfg, aeon_cfg)];
    let services = AeonServices { store: swarm_store, runtime_state: deps.runtime_state, launcher: deps.launcher };
    let mut record = |event: &AeonEvent<'_>| match event {
        AeonEvent::RoleWithoutContext { repo, role } => {
            deps.log.record(&DaemonEvent::RoleWithoutContext { repo: *repo, role })
        }
        AeonEvent::Launched { address, harness, model, effort } => {
            deps.log.record(&DaemonEvent::AeonLaunched { address, harness, model, effort })
        }
        AeonEvent::TabNamingPending { reason } => deps.log.record(&DaemonEvent::CallFailed {
            repo: None,
            call: "name aeon Herdr tab",
            error: &Error::Config((*reason).to_owned()),
        }),
        AeonEvent::ModelRateLimited { harness, model, cooldown_ends_at, reason } => deps
            .log
            .record(&DaemonEvent::AeonModelRateLimited { harness, model, cooldown_ends_at: *cooldown_ends_at, reason }),
        AeonEvent::Unavailable { reason } => deps.log.record(&DaemonEvent::AeonUnavailable { reason }),
        AeonEvent::LaunchFailed { error } => {
            deps.log.record(&DaemonEvent::CallFailed { repo: None, call: "launch aeon", error })
        }
        AeonEvent::WatchPrompted { .. } => Ok(()),
        AeonEvent::WatchSendFailed { error } => {
            deps.log.record(&DaemonEvent::CallFailed { repo: None, call: "send aeon watch prompt", error })
        }
    };
    let launched = ensure_aeon_running(
        cfg,
        &services,
        &terminals,
        AeonSite { cwd: daemon_cwd, environment: &env, sections: &sections, cli_help: "" },
        (hour, now),
        AeonLaunchPolicy::Strict,
        &mut record,
    )?;
    if launched.is_none() {
        let aeon = terminals.iter().find(|terminal| is_aeon_terminal(terminal));
        let polling = deps.ledger.daemon_polling_state()?;
        let _sent = prompt_aeon_watch(cfg, &services, aeon, polling, now, factory_aeon_watch_prompt(), &mut record)?;
    }
    Ok(())
}

/// Runs one pass that launches the aeon from inside a project whose manifest ends in `agents`, using
/// `daemon_preamble` before `[projects."acme/app"]` and reporting terminal state `hc_state` from `hc get`, and returns
/// the project checkout, the `hc run` argv it logged, and the daemon log's messages.
fn launch_aeon_with_config(
    prefix: &str,
    agents: &str,
    daemon_preamble: &str,
    hc_state: &str,
) -> Result<(TempRepo, String, Vec<String>), Box<dyn std::error::Error>> {
    let (_bare, work) = setup_repo(prefix)?;
    let manifest = fs::read_to_string(work.path.join(".agents/egregore.toml"))?;
    work.write(".agents/egregore.toml", &format!("{manifest}\n{agents}"))?;
    work.write("notes.md", "NOTEMARK\n")?;
    fs::write(work.path.join("terminals.json"), r#"{"terminals":[]}"#)?;
    let dir = work.path.display();
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        &format!(
            "#!/usr/bin/env sh\ncase \"$1\" in\n  ls) cat '{dir}/terminals.json' ;;\n  \
             get) echo '{{\"address\":\"t-aeon\",\"parent\":null,\"status\":{{\"state\":\"{hc_state}\"}},\"labels\":{{}}}}' ;;\n  \
             run) shift; printf '%s\\n' \"$*\" >> '{dir}/runs.log' ;;\nesac\n"
        ),
    )?;
    let server = minimal_github_server()?;
    let repo = RepoId::parse("acme/app")?;
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let config = ProjectConfig::load_from_repo(&work.path)?;
    let projects = [ProjectHandle { repo, path: work.path.clone(), config, tracker: &adapter, forge: &adapter }];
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
    let daemon_cfg = DaemonConfig::parse(&format!("{daemon_preamble}\n[projects.\"acme/app\"]\npath = \"{dir}\"\n"))?;
    let ctx = PassContext { daemon_cwd: Some(&work.path), ..PassContext::default() };
    let swarm_store = SwarmStore::open_in_memory()?;

    supervise_aeon_for_test(&daemon_cfg, &projects, &deps, &swarm_store, &work.path, 14, 1_000)?;
    run_pass(&daemon_cfg, &projects, &deps, 14, 1_000, &ctx)?;

    let runs = fs::read_to_string(work.path.join("runs.log"))?;
    let messages = logged_messages(&work.path)?;
    Ok((work, runs, messages))
}

fn launch_aeon_with_agents(
    prefix: &str,
    agents: &str,
) -> Result<(TempRepo, String, Vec<String>), Box<dyn std::error::Error>> {
    launch_aeon_with_config(prefix, agents, "[aeon]", "working")
}

/// An aeon on Claude's fable alone.
const CLAUDE_AEON: &str = "[aeon]\n\n[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\n[[role_slots]]\nrole = \"aeon\"\nharness = \"claude\"\nmodel = \"fable\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

#[test]
fn the_aeon_launches_with_the_context_limit_of_its_role_slots_entry() {
    // Setup
    let config = format!("{CLAUDE_AEON}context_limit = 240000\n");

    // Execute
    let (_work, runs, _messages) =
        launch_aeon_with_config("aeon-context-limit", "", &config, "working").expect("aeon pass");

    // Assert
    assert!(runs.contains("--autocompact 240000"), "{runs}");
}

#[test]
fn the_aeon_launches_in_the_environment_its_projects_manifest_names() {
    // Setup
    let manifest = "[agents.aeon]\ncontext_files = [\"notes.md\"]\n";

    // Execute
    let (work, runs, messages) = launch_aeon_with_agents("aeon-environment", manifest).expect("aeon pass");
    // Assert
    let root = work.path.join("xdg-state/egregore/environments/acme__app/aeon/antigravity");
    let prefix = format!("env AGY_CLI_AUTO_COMPACT_OVERRIDE=400000 agy --gemini_dir {}/", root.display());
    let digest =
        runs.split_once(&prefix).and_then(|(_, rest)| rest.split_once(" --no-server ")).map(|(digest, _)| digest);
    let environment = root.join(digest.expect("agy starts in an environment under the role's directory"));
    assert!(!runs.contains("--add-dir"), "{runs}");
    let instructions = fs::read_to_string(environment.join("AGENTS.md")).expect("AGENTS.md");
    assert!(instructions.contains("NOTEMARK"), "{instructions}");
    assert!(instructions.contains("# From Egregore"), "{instructions}");
    assert!(instructions.contains("# Egregore Aeon"), "{instructions}");
    assert!(instructions.contains("- `acme/app`"), "{instructions}");
    assert!(!runs.contains("--prompt-interactive"), "{runs}");
    assert!(!runs.contains("# Egregore Aeon"), "{runs}");
    assert!(environment.join("config/skills/mending/SKILL.md").is_file());
    assert!(!messages.iter().any(|message| message.contains("only the baseline")), "{messages:?}");
}

#[test]
fn pi_aeon_loads_its_prompt_through_the_appended_system_prompt() {
    // Setup
    let daemon_preamble = "[aeon]\neffort = \"high\"\n\n\
         [harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"qwen\"\n\n\
         [[role_slots]]\nrole = \"aeon\"\nharness = \"pi\"\ndaytime_slots = 1\nnighttime_slots = 1\n";

    // Execute
    let (_work, runs, _messages) =
        launch_aeon_with_config("aeon-pi-system-prompt", "[agents.aeon]\nno_context = true\n", daemon_preamble, "idle")
            .expect("pi aeon pass");

    // Assert
    let context_path = runs
        .split_once("--append-system-prompt ")
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .map(Path::new)
        .expect("--append-system-prompt path in runs.log");
    let context = fs::read_to_string(context_path).expect("pi context.md");
    assert!(context.contains("# From Egregore"), "{context}");
    assert!(context.contains("# Egregore Aeon"), "{context}");
    assert!(context.contains("- `acme/app`"), "{context}");
    assert!(!runs.contains("# Egregore Aeon"), "{runs}");
    assert!(runs.trim_end().ends_with("--thinking high"), "expected no positional prompt after flags: {runs}");
}

#[test]
fn a_aeon_with_no_agents_table_launches_with_the_baseline_and_a_warning() {
    let (_work, runs, messages) = launch_aeon_with_agents("aeon-baseline", "").expect("aeon pass");

    assert!(runs.contains("agy --gemini_dir "), "{runs}");
    assert!(
        messages.iter().any(|message| message
            == "aeon agents in acme/app get only the baseline: neither the machine config nor \
                .agents/egregore.toml has [agents.aeon]. Set no_context = true in either to silence this."),
        "{messages:?}"
    );
}

#[test]
fn no_context_silences_the_baseline_warning() {
    let (_work, runs, messages) =
        launch_aeon_with_agents("aeon-no-context", "[agents.aeon]\nno_context = true\n").expect("aeon pass");

    assert!(runs.contains("agy --gemini_dir "), "{runs}");
    assert!(!messages.iter().any(|message| message.contains("only the baseline")), "{messages:?}");
}

#[test]
fn pass_launches_aeon_without_slot_or_sleep_block_and_leaves_live_one_alone() {
    let (_bare, work) = setup_repo("aeon-launch").expect("repo");
    let daemon_dir = work.path.parent().expect("parent").join("daemon-cwd");
    fs::create_dir_all(&daemon_dir).expect("daemon dir");

    let state_file = work.path.join("terminals.json");
    fs::write(&state_file, r#"{"terminals":[]}"#).expect("empty terminals");
    let runs_log = work.path.join("runs.log");
    let dir = work.path.display();
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        &format!(
            "#!/usr/bin/env sh\nset -eu\ncmd=$1\nshift\ncase \"$cmd\" in\n  ls) cat '{dir}/terminals.json' ;;\n  \
             get) echo '{{\"address\":\"t-aeon\",\"parent\":null,\"status\":{{\"state\":\"working\",\"msg\":\"ready\"}},\"labels\":{{\"egregore.role\":\"aeon\"}}}}' ;;\n  \
             run) printf '%s\\n' \"$*\" >> '{dir}/runs.log'\n       cat > '{dir}/terminals.json' <<'JSON'\n{{\"terminals\":[{{\"address\":\"t-aeon\",\"name\":\"aeon\",\"cwd\":\"{daemon_cwd}\",\"status\":\"working\",\"labels\":{{\"egregore.role\":\"aeon\"}}}}]}}\nJSON\n       ;;\n  \
             kill|rm|send) exit 0 ;;\nesac\n",
            daemon_cwd = daemon_dir.display()
        ),
    )
    .expect("fake hc");

    let server = minimal_github_server().expect("mock server");
    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let project_cfg = ProjectConfig::load_from_repo(&work.path).expect("project cfg");
    let projects =
        [ProjectHandle { repo, path: work.path.clone(), config: project_cfg, tracker: &adapter, forge: &adapter }];

    let launcher = support::fake_hc_launcher(&work.path.join("fake_hc.sh"));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&work.path).expect("log");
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

    // 1. Without [aeon], nothing launches.
    let no_aeon =
        DaemonConfig::parse(&format!("[projects.\"acme/app\"]\npath = \"{}\"\n", work.path.display())).expect("cfg");
    let ctx = PassContext { daemon_cwd: Some(&daemon_dir), ..PassContext::default() };
    let swarm_store = SwarmStore::open_in_memory().expect("swarm store");
    supervise_aeon_for_test(&no_aeon, &projects, &deps, &swarm_store, &daemon_dir, 14, 1_000)
        .expect("supervise without aeon");
    run_pass(&no_aeon, &projects, &deps, 14, 1_000, &ctx).expect("pass without aeon");
    assert!(!runs_log.exists(), "no aeon launched without [aeon]");

    // 2. With [aeon], pass 1 launches aeon with default antigravity/gemini-pro-orchestrator-neon,
    //    without egregore.harness, and holds 0 active runs / sleep block.
    let with_aeon =
        DaemonConfig::parse(&format!("[aeon]\n[projects.\"acme/app\"]\npath = \"{}\"\n", work.path.display()))
            .expect("cfg");
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["cat".to_owned()]);
    supervise_aeon_for_test(&with_aeon, &projects, &deps, &swarm_store, &daemon_dir, 14, 1_000).expect("supervise 1");
    let summary1 = run_once(&with_aeon, &projects, &deps, &mut inhibitor, || 1_000, &ctx).expect("pass 1");
    assert_eq!(summary1.active_runs, 0, "aeon holds no harness slot");
    assert!(!inhibitor.is_active(), "aeon holds no sleep block");

    let runs_content = fs::read_to_string(&runs_log).expect("runs log");
    assert_eq!(runs_content.matches("--name aeon").count(), 1, "{runs_content}");
    assert!(runs_content.contains("--name aeon"), "{runs_content}");
    assert!(runs_content.contains(&format!("--cwd {}", daemon_dir.display())), "{runs_content}");
    assert!(runs_content.contains("egregore.role=aeon"), "{runs_content}");
    assert!(runs_content.contains("--label egregore.aeon-harness="), "{runs_content}");
    assert!(!runs_content.contains(HARNESS_LABEL), "{runs_content}");
    assert!(runs_content.contains("gemini-pro-orchestrator-neon"), "{runs_content}");

    // 3. Pass 2 sees the live aeon terminal and leaves it alone (no second launch).
    supervise_aeon_for_test(&with_aeon, &projects, &deps, &swarm_store, &daemon_dir, 14, 1_060).expect("supervise 2");
    let summary2 = run_pass(&with_aeon, &projects, &deps, 14, 1_060, &ctx).expect("pass 2");
    assert_eq!(summary2.active_runs, 0);
    assert_eq!(fs::read_to_string(&runs_log).expect("runs").matches("--name aeon").count(), 1);

    let live_aeon = egregore_factory_rules::ports::TerminalInfo {
        address: "t-aeon".to_owned(),
        name: Some(AEON_TERMINAL_NAME.to_owned()),
        cwd: daemon_dir,
        status_state: "working".to_owned(),
        labels: BTreeMap::from([(AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned())]),
        activity: Default::default(),
    };
    assert_eq!(count_active_runs(&[live_aeon]), 0);
}

#[test]
fn aeon_launch_cools_down_rate_limited_model_and_falls_back_but_does_not_cool_timeout() {
    let temp = TempRepo::new("aeon-fallback").expect("temp");
    let count_file = temp.path.join("attempt.txt");
    fs::write(&count_file, "0").expect("counter");
    let runs_log = temp.path.join("runs.log");
    let dir = temp.path.display();
    create_executable_script(
        &temp.path,
        "fake_hc.sh",
        &format!(
            "#!/usr/bin/env sh\nset -eu\ncmd=$1\nshift\ncase \"$cmd\" in\n  ls) echo '{{\"terminals\":[]}}' ;;\n  \
             run) n=$(cat '{dir}/attempt.txt')\n       n=$((n + 1))\n       printf '%s' \"$n\" > '{dir}/attempt.txt'\n       \
             printf '%s\\n' \"$*\" >> '{dir}/runs.log'\n       exit 0 ;;\n  \
             get) n=$(cat '{dir}/attempt.txt')\n       if [ \"$n\" = \"1\" ]; then\n         \
               echo '{{\"address\":\"t-d1\",\"parent\":null,\"status\":{{\"state\":\"error\",\"msg\":\"hit your limit / usage allowance\"}},\"labels\":{{}}}}'\n       \
             else\n         \
               echo '{{\"address\":\"t-d2\",\"parent\":null,\"status\":{{\"state\":\"working\",\"msg\":\"ok\"}},\"labels\":{{\"egregore.role\":\"aeon\"}}}}'\n       \
             fi ;;\n  kill|rm) exit 0 ;;\nesac\n"
        ),
    )
    .expect("fake hc");

    let cfg = DaemonConfig::parse("[aeon]\n").expect("default chain");
    let launcher = support::fake_hc_launcher(&temp.path.join("fake_hc.sh"));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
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
    let swarm_store = SwarmStore::open_in_memory().expect("swarm store");

    supervise_aeon_for_test(&cfg, &[], &deps, &swarm_store, &temp.path, 14, 10_000).expect("pass with fallback");

    assert!(
        test_swarm.is_model_in_cooldown("antigravity", "gemini-pro-orchestrator-neon", 10_050).expect("cooling"),
        "rate-limited first model should be in cooldown"
    );
    assert!(!test_swarm.is_model_in_cooldown("claude", "fable", 10_050).expect("fable ok"));
    let runs = fs::read_to_string(&runs_log).expect("runs");
    assert!(runs.contains("gemini-pro-orchestrator-neon"), "{runs}");
    assert!(runs.contains("--model fable"), "{runs}");
    let msgs = logged_messages(&temp.path).expect("log");
    assert!(
        msgs.iter().any(|m| m.starts_with("aeon antigravity/gemini-pro-orchestrator-neon rate limit: until ")),
        "{msgs:?}"
    );
    assert!(msgs.iter().any(|m| m == "aeon state: launched (claude fable)"), "{msgs:?}");

    // When candidate 1 is already in cooldown, aeon skips it and launches candidate 2 directly.
    let pre_cooled_runs = temp.path.join("pre_cooled_runs.log");
    let pre_cooled_dir = temp.path.join("pre_cooled");
    fs::create_dir_all(&pre_cooled_dir).expect("pre cooled dir");
    create_executable_script(
        &pre_cooled_dir,
        "pre_hc.sh",
        &format!(
            "#!/usr/bin/env sh\nset -eu\ncmd=$1\nshift\ncase \"$cmd\" in\n  ls) echo '{{\"terminals\":[]}}' ;;\n  run) printf '%s\\n' \"$*\" >> '{}' ;;\n  get) echo '{{\"address\":\"t-pre\",\"parent\":null,\"status\":{{\"state\":\"working\",\"msg\":\"ok\"}},\"labels\":{{\"egregore.role\":\"aeon\"}}}}' ;;\n  kill|rm) exit 0 ;;\nesac\n",
            pre_cooled_runs.display()
        ),
    )
    .expect("pre hc");
    let pre_launcher = support::fake_hc_launcher(&pre_cooled_dir.join("pre_hc.sh"));
    let pre_ledger = SqliteLedger::open_in_memory().expect("pre ledger");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    test_swarm.set_model_cooldown("antigravity", "gemini-pro-orchestrator-neon", 50_000).expect("pre cool");
    let pre_deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &pre_launcher,
        ledger: &pre_ledger,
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
    let pre_store = SwarmStore::open_in_memory().expect("pre store");
    supervise_aeon_for_test(&cfg, &[], &pre_deps, &pre_store, &temp.path, 14, 10_000).expect("pre-cooled pass");
    let pre_runs = fs::read_to_string(&pre_cooled_runs).expect("pre runs");
    assert!(!pre_runs.contains("gemini-pro-orchestrator-neon"), "{pre_runs}");
    assert!(pre_runs.contains("--model fable"), "{pre_runs}");

    // Non-rate-limit start timeout returns Err and does NOT cool down the model.
    let slow_dir = temp.path.join("slow");
    fs::create_dir_all(&slow_dir).expect("slow dir");
    create_executable_script(
        &slow_dir,
        "slow_hc.sh",
        "#!/usr/bin/env sh\nset -eu\ncmd=$1\nshift\ncase \"$cmd\" in\n  ls) echo '{\"terminals\":[]}' ;;\n  run|kill|rm) exit 0 ;;\n  get) echo '{\"address\":\"t-slow\",\"parent\":null,\"status\":null,\"labels\":{}}' ;;\nesac\n",
    )
    .expect("slow hc");
    let slow_launcher = HerdrAdapter::with_bin(
        slow_dir.join("slow_hc.sh").display().to_string(),
        Duration::from_millis(60),
        Duration::from_millis(15),
    )
    .with_command_builder(Arc::new(support::TestHarnessBuilder::under(&slow_dir)));
    let slow_ledger = SqliteLedger::open_in_memory().expect("slow ledger");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let slow_deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &slow_launcher,
        ledger: &slow_ledger,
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
    let claude_cfg = DaemonConfig::parse(CLAUDE_AEON).expect("claude cfg");
    let slow_store = SwarmStore::open_in_memory().expect("slow store");
    let err = supervise_aeon_for_test(&claude_cfg, &[], &slow_deps, &slow_store, &temp.path, 14, 20_000)
        .expect_err("timeout fails pass");
    assert!(err.to_string().contains("did not start"), "{err}");
    assert!(!test_swarm.is_model_in_cooldown("claude", "fable", 20_010).expect("not cooled on timeout"));
}

#[test]
fn a_aeon_role_entry_open_at_the_hour_picks_the_aeons_harness_and_model() {
    let temp = TempRepo::new("aeon-role").expect("temp");
    let runs_log = temp.path.join("runs.log");
    create_executable_script(
        &temp.path,
        "fake_hc.sh",
        &format!(
            "#!/usr/bin/env sh\nset -eu\ncmd=$1\nshift\ncase \"$cmd\" in\n  ls) echo '{{\"terminals\":[]}}' ;;\n  run) printf '%s\\n' \"$*\" >> '{}' ;;\n  get) echo '{{\"address\":\"t-d\",\"parent\":null,\"status\":{{\"state\":\"working\",\"msg\":\"ok\"}},\"labels\":{{\"egregore.role\":\"aeon\"}}}}' ;;\n  kill|rm) exit 0 ;;\nesac\n",
            runs_log.display()
        ),
    )
    .expect("fake hc");
    let cfg = DaemonConfig::parse(
        "[aeon]\neffort = \"high\"\n\n\
         [harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\n\
         [harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"qwen\"\n\n\
         [[role_slots]]\nrole = \"aeon\"\nharness = \"claude\"\nmodel = \"fable\"\ndaytime_slots = 0\nnighttime_slots = 1\n\n\
         [[role_slots]]\nrole = \"aeon\"\nharness = \"pi\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
    )
    .expect("cfg");
    let launcher = support::fake_hc_launcher(&temp.path.join("fake_hc.sh"));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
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
    let swarm_store = SwarmStore::open_in_memory().expect("swarm store");

    supervise_aeon_for_test(&cfg, &[], &deps, &swarm_store, &temp.path, 14, 10_000).expect("daytime pass");

    let runs = fs::read_to_string(&runs_log).expect("runs");
    assert_eq!(runs.matches("--name aeon").count(), 1, "{runs}");
    assert!(runs.contains("--model qwen"), "the daytime entry on pi runs the aeon: {runs}");
    assert!(!runs.contains("fable"), "the claude entry has no daytime slot: {runs}");
    assert!(!runs.contains(HARNESS_LABEL), "the aeon still holds no harness slot: {runs}");
}

#[test]
fn a_spec_goes_back_when_denied_and_on_to_an_implementing_agent_when_revised() {
    let (_bare, work) = setup_repo("aeon-spec-gate").expect("repo");
    let daemon_dir = work.path.parent().expect("parent").join("daemon-cwd");
    fs::create_dir_all(&daemon_dir).expect("daemon dir");
    work.git(&["branch", "-M", "main"]).ok();

    let repo = RepoId::parse("acme/app").expect("repo");
    let issue_id = IssueId::GitHub(5);
    // The spec agent's launch minted the issue's fingerprint; the implementing agent takes it over.
    let fingerprint = Fingerprint::mint(&repo, &issue_id, "Spec gated");
    let sends_log = work.path.join("sends.log");
    let runs_log = work.path.join("runs.log");
    let dir = work.path.display();
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        &format!(
            "#!/usr/bin/env sh\nset -eu\ncmd=$1\nshift\ncase \"$cmd\" in\n  ls) echo '{{\"terminals\":[\
             {{\"address\":\"t-aeon\",\"name\":\"aeon\",\"cwd\":\"{daemon_cwd}\",\"status\":\"working\",\"labels\":{{\"egregore.role\":\"aeon\"}}}},\
             {{\"address\":\"t-spec\",\"name\":\"spec-5\",\"cwd\":\"{dir}\",\"status\":\"done\",\"labels\":{{\"egregore.repo\":\"acme/app\",\"egregore.harness\":\"claude\",\"egregore.issue\":\"#5\",\"egregore.stage\":\"spec\",\"{FINGERPRINT_LABEL}\":\"{fingerprint}\"}}}}\
             ]}}' ;;\n  \
             get) echo '{{\"address\":\"t-impl\",\"parent\":null,\"status\":{{\"state\":\"working\",\"msg\":\"go\"}},\"labels\":{{}}}}' ;;\n  \
             send) printf '%s\\n' \"$*\" >> '{dir}/sends.log' ;;\n  \
             run) printf '%s\\n' \"$*\" >> '{dir}/runs.log' ;;\n  \
             kill|rm) exit 0 ;;\nesac\n",
            daemon_cwd = daemon_dir.display()
        ),
    )
    .expect("fake hc");

    let issue_body = Arc::new(Mutex::new("Add flag.\n\n## Acceptance Criteria\nAC1. Work cleanly.\n".to_owned()));
    let body_ref = Arc::clone(&issue_body);
    let server = MockServer::github(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", p) if p.contains("/actions/runs") => green_ci(),
        ("POST", "/graphql") if req.body.contains("issue(number:") => {
            let current = body_ref.lock().expect("lock").clone();
            (
                200,
                serde_json::json!({
                    "data": { "repository": { "issue": {
                        "number": 5, "title": "Spec gated", "body": current,
                        "status": { "name": "In progress" },
                        "labels": { "nodes": [{ "name": "p0" }] },
                        "blockedBy": { "nodes": [] }, "comments": { "nodes": [] }
                    } } }
                })
                .to_string(),
            )
        }
        ("GET", "/repos/acme/app/issues/5") => {
            let current = body_ref.lock().expect("lock").clone();
            (200, serde_json::json!({ "number": 5, "title": "Spec gated", "body": current }).to_string())
        }
        ("PATCH", "/repos/acme/app/issues/5") => {
            let parsed: serde_json::Value = serde_json::from_str(&req.body).unwrap_or(serde_json::Value::Null);
            if let Some(b) = parsed.get("body").and_then(serde_json::Value::as_str) {
                *body_ref.lock().expect("lock") = b.to_owned();
            }
            (200, "{}".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => (
            200,
            r#"{"data":{"repository":{"pullRequests":{"pageInfo":{"hasNextPage":false},"nodes":[]}}}}"#.to_owned(),
        ),
        ("POST", "/graphql") => (
            200,
            serde_json::json!({
                "data": { "search": { "pageInfo": { "hasNextPage": false }, "nodes": [{
                    "number": 5, "title": "Spec gated", "createdAt": "2026-12-01T00:00:00Z",
                    "issueType": { "name": "Feature" },
                    "status": { "name": "In progress" },
                    "labels": { "nodes": [{ "name": "p0" }] },
                    "blockedBy": { "nodes": [] }
                }] } }
            })
            .to_string(),
        ),
        ("GET", p) if p.contains("/pulls") || p.contains("/issues?state=closed") || p.contains("/comments") => {
            (200, "[]".to_owned())
        }
        _ => (404, "{}".to_owned()),
    })
    .expect("mock server");

    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let mut project_cfg = ProjectConfig::load_from_repo(&work.path).expect("cfg");
    project_cfg.spec.enabled = true;
    let projects = [ProjectHandle {
        repo: repo.clone(),
        path: work.path.clone(),
        config: project_cfg,
        tracker: &adapter,
        forge: &adapter,
    }];

    let cfg = DaemonConfig::parse(&format!(
        "[aeon]\n\n\
         [harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\n\n\
         [projects.\"acme/app\"]\npath = \"{}\"\n",
        work.path.display()
    ))
    .expect("cfg");
    let launcher = support::fake_hc_launcher(&work.path.join("fake_hc.sh"));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let specs = MemorySpecStore::new();
    let log = daemon_log_in(&work.path).expect("log");
    let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
    let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &test_swarm,
        mirrors: &test_mirrors,
        specs: &specs,
        board: &specs,
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let ctx = PassContext { daemon_cwd: Some(&daemon_dir), ..PassContext::default() };

    let worktree =
        LocalWorktreeManager.open_or_reuse(&work.path, "main", "issue-5", "egregore/issue-5").expect("worktree");
    LocalWorktreeManager.write_fingerprint(&worktree, &fingerprint).expect("fingerprint");
    ledger
        .record_effect(
            &egregore_factory_rules::daemon::effect::Intent::claim_issue(repo.clone(), issue_id.clone(), 0)
                .key
                .expect("key"),
            900,
        )
        .expect("claim");
    ledger.record_fingerprint(&repo, &issue_id, &fingerprint).expect("fingerprint");
    let desk = SpecDesk { tracker: &adapter, ledger: &ledger, specs: &specs, log: &log, approval: SpecApproval::Aeon };
    desk.submit(&repo, &issue_id, "Initial spec for AC1.", "deadbeef", 1_700_000_000).expect("submit");

    let sends = || fs::read_to_string(&sends_log).expect("sends");
    const A_DAY: u64 = 24 * 60 * 60;

    // The aeon is asked once, and the spec waits a day for its verdict.
    run_pass(&cfg, &projects, &deps, 14, 1_000, &ctx).expect("review requested");
    run_pass(&cfg, &projects, &deps, 14, 1_000 + A_DAY, &ctx).expect("a day later");
    assert!(!runs_log.exists(), "no implementing agent starts without a verdict");
    assert_eq!(sends().matches("t-aeon Spec submitted for acme/app #5").count(), 1, "{}", sends());

    // A denial goes back to the agent that wrote the spec, once.
    desk.review_deny(&repo, &issue_id, "AC1 has no test.", "aeon", 1_100 + A_DAY).expect("deny");
    run_pass(&cfg, &projects, &deps, 14, 1_200 + A_DAY, &ctx).expect("denial sent");
    run_pass(&cfg, &projects, &deps, 14, 1_300 + A_DAY, &ctx).expect("denial already sent");
    assert_eq!(sends().matches("t-spec The spec you submitted for acme/app #5 was denied by aeon.").count(), 1);
    assert!(sends().contains("AC1 has no test."), "{}", sends());
    assert!(!runs_log.exists(), "a denied spec starts no implementing agent");

    // The new revision waits for a verdict of its own.
    desk.submit(&repo, &issue_id, "Second spec for AC1.", "deadbeef", 1_400 + A_DAY).expect("submit again");
    run_pass(&cfg, &projects, &deps, 14, 1_500 + A_DAY, &ctx).expect("second review requested");
    assert_eq!(sends().matches("t-aeon Spec submitted for acme/app #5").count(), 2, "{}", sends());

    // The aeon's own revision is approved, so an implementing agent starts on it.
    let revised = "Revised spec covering AC1 thoroughly.";
    let res = desk.review_revise(&repo, &issue_id, revised, "aeon", 1_600 + A_DAY).expect("revise");
    assert!(res.check.missing_criteria.is_empty());
    run_pass(&cfg, &projects, &deps, 14, 1_700 + A_DAY, &ctx).expect("hand-over");
    let runs = fs::read_to_string(&runs_log).expect("runs");
    assert!(runs.contains(revised), "{runs}");
    assert!(runs.contains("/code-review xhigh"), "{runs}");
    assert!(runs.contains(&format!("--label {FINGERPRINT_LABEL}={fingerprint}")), "{runs}");
    assert_eq!(server.requests().iter().filter(|r| r.method == "PATCH").count(), 0, "no issue body writes");
}

/// Whether the fake `hc` shows the aeon live before any pass launches it.
enum AeonAtStart {
    Absent,
    Live,
}

/// Starts a fake `hc` whose `run` makes `t-aeon` live and whose `send` appends to `sends.log`.
fn watch_hc(temp: &TempRepo, at_start: &AeonAtStart) -> std::io::Result<HerdrAdapter> {
    let dir = temp.path.display();
    let live = format!(
        "{{\"terminals\":[{{\"address\":\"t-aeon\",\"name\":\"aeon\",\"cwd\":\"{dir}\",\"status\":\"idle\",\"labels\":{{\"egregore.role\":\"aeon\"}}}}]}}"
    );
    let initial = match at_start {
        AeonAtStart::Absent => r#"{"terminals":[]}"#.to_owned(),
        AeonAtStart::Live => live.clone(),
    };
    fs::write(temp.path.join("terminals.json"), initial)?;
    create_executable_script(
        &temp.path,
        "fake_hc.sh",
        &format!(
            "#!/usr/bin/env sh\nset -eu\ncmd=$1\nshift\ncase \"$cmd\" in\n  ls) cat '{dir}/terminals.json' ;;\n  \
             get) echo '{{\"address\":\"t-aeon\",\"parent\":null,\"status\":{{\"state\":\"idle\",\"msg\":\"ready\"}},\"labels\":{{\"egregore.role\":\"aeon\"}}}}' ;;\n  \
             run) printf '%s' '{live}' > '{dir}/terminals.json' ;;\n  \
             send) printf '%s\\n' \"$*\" >> '{dir}/sends.log' ;;\n  \
             kill|rm) exit 0 ;;\nesac\n"
        ),
    )?;
    Ok(support::fake_hc_launcher(&temp.path.join("fake_hc.sh")))
}

fn watch_prompts_sent(temp: &TempRepo) -> usize {
    fs::read_to_string(temp.path.join("sends.log")).map_or(0, |sends| sends.matches("t-aeon Watch pass").count())
}

fn last_watch_prompt(temp: &TempRepo) -> Option<String> {
    let sends = fs::read_to_string(temp.path.join("sends.log")).ok()?;
    sends.lines().rfind(|line| line.contains("Watch pass")).map(str::to_owned)
}

#[test]
fn the_daemon_prompts_a_launched_aeon_to_watch_once_per_interval() {
    let temp = TempRepo::new("aeon-watch").expect("temp");
    let launcher = watch_hc(&temp, &AeonAtStart::Absent).expect("fake hc");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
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
    let cfg = DaemonConfig::parse(&CLAUDE_AEON.replace("[aeon]\n", "[aeon]\nwatch_minutes = 15\n")).expect("cfg");
    let swarm_store = SwarmStore::open_in_memory().expect("swarm store");
    let pass = |now| supervise_aeon_for_test(&cfg, &[], &deps, &swarm_store, &temp.path, 14, now).expect("pass");

    pass(1_000);
    assert_eq!(watch_prompts_sent(&temp), 0, "launching the aeon sends no watch prompt");

    pass(1_899);
    assert_eq!(watch_prompts_sent(&temp), 0, "no watch is due before one interval has passed");

    pass(1_900);
    assert_eq!(watch_prompts_sent(&temp), 1, "the first watch falls due one interval after launch");
    let first = last_watch_prompt(&temp).expect("a watch prompt");
    assert!(first.contains("`egregore state --new`"), "{first}");

    pass(1_960);
    assert_eq!(watch_prompts_sent(&temp), 1, "a watch is sent once");

    pass(4_600);
    assert_eq!(watch_prompts_sent(&temp), 2, "missed watches collapse into one prompt");
}

#[test]
fn a_aeon_first_seen_live_counts_as_launched_then() {
    let temp = TempRepo::new("aeon-watch-seen").expect("temp");
    let launcher = watch_hc(&temp, &AeonAtStart::Live).expect("fake hc");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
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
    let cfg = DaemonConfig::parse("[aeon]\nwatch_minutes = 15\n").expect("cfg");
    let swarm_store = SwarmStore::open_in_memory().expect("swarm store");

    supervise_aeon_for_test(&cfg, &[], &deps, &swarm_store, &temp.path, 14, 50_000).expect("first sight");
    assert_eq!(watch_prompts_sent(&temp), 0, "first sight only records the launch");

    supervise_aeon_for_test(&cfg, &[], &deps, &swarm_store, &temp.path, 14, 50_900).expect("one interval later");
    assert_eq!(watch_prompts_sent(&temp), 1);
}

#[test]
fn a_question_reaches_each_aeon_once_and_the_board_never() {
    // Setup
    let temp = TempRepo::new("aeon-question").expect("temp");
    let launcher = watch_hc(&temp, &AeonAtStart::Live).expect("fake hc");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
    let swarm = egregore_swarm_core::InMemorySwarmState::new();
    let mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
    let store = MemorySpecStore::new();
    let question = OpenRequest {
        id: "q-3".to_owned(),
        agent: "42-ldthmrgp".to_owned(),
        asked_at: 1_000,
        kind: RequestKind::Question(AskedQuestion {
            repo: "acme/app".to_owned(),
            issue: "#42".to_owned(),
            question: "Which pull requests count as external?".to_owned(),
            why: "The criterion does not say.".to_owned(),
            with: AnswerFrom::Aeon,
        }),
    };
    store.set_open_requests(vec![question]).expect("question");
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        runtime_state: &swarm,
        mirrors: &mirrors,
        specs: &store,
        board: &store,
        log: &log,
        decision_model: &|_| Ok(None),
        review: None,
        archons: None,
        machine_templates: None,
    };
    let cfg = DaemonConfig::parse("[aeon]\nwatch_minutes = 600\n").expect("cfg");
    let ctx = PassContext { daemon_cwd: Some(&temp.path), ..PassContext::default() };

    // Execute
    for now in [1_000, 1_060, 9_000] {
        run_pass(&cfg, &[], &deps, 14, now, &ctx).expect("pass");
    }
    let sent = fs::read_to_string(temp.path.join("sends.log")).expect("sends");
    let restarted =
        fs::read_to_string(temp.path.join("terminals.json")).expect("terminals").replace("t-aeon", "t-next");
    fs::write(temp.path.join("terminals.json"), restarted).expect("another aeon");
    run_pass(&cfg, &[], &deps, 14, 9_060, &ctx).expect("pass");

    // Assert
    assert_eq!(sent.matches("Question q-3 from 42-ldthmrgp on acme/app #42").count(), 1, "{sent}");
    let sent = fs::read_to_string(temp.path.join("sends.log")).expect("sends");
    assert_eq!(sent.matches("Question q-3").count(), 2, "an aeon that starts later hears it too: {sent}");
    let messages = logged_messages(&temp.path).expect("log");
    let told = "q-3 told: aeon (a question from 42-ldthmrgp)";
    assert!(messages.iter().any(|message| message == told), "{messages:?}");
}

#[test]
fn without_an_aeon_table_no_watch_prompt_is_sent() {
    let temp = TempRepo::new("aeon-watch-off").expect("temp");
    let launcher = watch_hc(&temp, &AeonAtStart::Live).expect("fake hc");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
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
    let cfg = DaemonConfig::parse("").expect("cfg");
    let swarm_store = SwarmStore::open_in_memory().expect("swarm store");

    supervise_aeon_for_test(&cfg, &[], &deps, &swarm_store, &temp.path, 14, 1_000).expect("pass 1");
    supervise_aeon_for_test(&cfg, &[], &deps, &swarm_store, &temp.path, 14, 10_000).expect("pass 2");

    assert_eq!(watch_prompts_sent(&temp), 0);
}

#[test]
fn pre_existing_legacy_demiurge_terminal_is_recognized_without_launching_a_duplicate_aeon() {
    // Setup
    let temp = TempRepo::new("aeon-legacy-transition").expect("temp");
    let dir = temp.path.display();
    fs::write(
        temp.path.join("terminals.json"),
        r#"{"terminals":[{"address":"t-legacy","name":"egregore-demiurge","cwd":"/tmp","state":"live","status":"idle","labels":{"egregore.role":"demiurge"}}]}"#,
    )
    .expect("terminals");
    create_executable_script(
        &temp.path,
        "fake_hc.sh",
        &format!(
            "#!/usr/bin/env sh\ncase \"$1\" in\n  ls) cat '{dir}/terminals.json' ;;\n  \
             get) echo '{{\"address\":\"t-legacy\",\"status\":{{\"state\":\"idle\"}},\"labels\":{{}}}}' ;;\n  \
             run) shift; printf '%s\\n' \"$*\" >> '{dir}/runs.log' ;;\n  \
             send) shift; printf '%s\\n' \"$*\" >> '{dir}/sends.log' ;;\nesac\n"
        ),
    )
    .expect("fake hc");
    let launcher = support::fake_hc_launcher(&temp.path.join("fake_hc.sh"));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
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
    let cfg = DaemonConfig::parse("[aeon]\nwatch_minutes = 15\n").expect("cfg");
    let swarm_store = SwarmStore::open_in_memory().expect("swarm store");

    // Execute
    supervise_aeon_for_test(&cfg, &[], &deps, &swarm_store, &temp.path, 14, 50_000).expect("pass 1");

    // Assert
    assert!(!temp.path.join("runs.log").exists(), "must not spawn a duplicate aeon");
}

#[test]
fn the_aeon_starts_with_the_operators_instructions_at_the_end_of_its_prompt() {
    // Setup
    let aeon = "[aeon]\ninstructions = \"Answer in one sentence.\"";

    // Execute
    let (work, runs, _messages) =
        launch_aeon_with_config("aeon-instructions", "", aeon, "working").expect("the aeon starts");

    // Assert
    let root = work.path.join("xdg-state/egregore/environments/acme__app/aeon/antigravity");
    let environment = runs.split_once(&format!("{}/", root.display())).and_then(|(_, rest)| rest.split_once(' '));
    let environment = root.join(environment.expect("agy starts in an environment under the role's directory").0);
    let prompt = fs::read_to_string(environment.join("AGENTS.md")).expect("AGENTS.md");
    let instructions = prompt.find("Answer in one sentence.").expect("the prompt has the instructions");
    let duties = prompt.find("### 5. Shape issues").expect("the prompt has the duties");
    assert!(duties < instructions, "{prompt}");
}

#[test]
fn composed_aeon_standing_prompt_combines_swarm_base_factory_section_and_cli_help() {
    // Setup
    let cfg = DaemonConfig::parse("[projects.\"acme/app\"]\npath = \"/tmp/app\"\n\n[aeon]\nwatch_minutes = 15\n")
        .expect("cfg");
    let aeon = cfg.aeon.as_ref().expect("aeon");

    // Execute
    let prompt = render_aeon_standing_prompt(
        &[factory_aeon_section(&cfg, aeon)],
        "Egregore CLI help text\n\nUsage: egregore <COMMAND>",
        "",
    );

    // Assert
    let comm = prompt.find("## Communication and verification").expect("comm");
    let d1 = prompt.find("### 1. Answer the operator").expect("duty 1");
    let d2 = prompt.find("### 2. Review servitor reports and departures").expect("duty 2");
    let d3 = prompt.find("### 3. Gate the work").expect("duty 3");
    let d4 = prompt.find("### 4. Watch the factory").expect("duty 4");
    let d5 = prompt.find("### 5. Shape issues").expect("duty 5");
    assert!(comm < d1 && d1 < d2 && d2 < d3 && d3 < d4 && d4 < d5);
    for expected in [
        "You have truesight.",
        "Never report how many board items are waiting.",
        "Answer each one on its thread with `egregore divine reply <thread> <text>`, not in this session",
        "**No self-restart or self-removal.**",
        "**No unapproved external messages.**",
        "**No approving pull requests, and no sending them back.**",
        "**No merging or pushing to factory branches.**",
        "**No editing servitor worktrees.**",
        "Egregore CLI help text",
    ] {
        assert!(prompt.contains(expected), "missing {expected:?} in:\n{prompt}");
    }
    assert!(!prompt.contains("{{"), "{prompt}");
}
