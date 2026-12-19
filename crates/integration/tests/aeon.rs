mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egregore_domain::aeon::{AEON_ROLE_LABEL, AEON_ROLE_VALUE, AEON_TERMINAL_NAME};
use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::daemon::world::{FINGERPRINT_LABEL, HARNESS_LABEL};
use egregore_domain::fingerprint::Fingerprint;
use egregore_domain::notify::HerdrNotifyAction;
use egregore_domain::ports::{
    DaemonLog, DecisionFilter, DecisionNotification, DecisionReplyReader, DeliveryStatus, IssueId, LedgerStore,
    Notifier, RepoId, SleepInhibitor, WorktreeManager as _,
};
use egregore_engine::daemon::{
    DaemonDeps, PassContext, ProjectHandle, count_active_runs, run_once_with_context, run_pass_with_context,
};
use egregore_engine::decisions::{AskRequest, ask_decision_and_notify};
use egregore_engine::spec::SpecDesk;
use egregore_forge::github::GitHubAdapter;
use egregore_harnesses::environment::Machine;
use egregore_ledger::SqliteLedger;
use egregore_runtime::herdr::HerdrAdapter;
use egregore_runtime::notify::discord::DiscordNotifier;
use egregore_runtime::notify::herdr::HerdrNotifier;
use egregore_runtime::sleep::SystemSleepInhibitor;
use egregore_runtime::worktree::LocalWorktreeManager;
use support::{
    ClassifierSet, MockServer, TempRepo, create_executable_script, daemon_log_in, logged_messages,
    write_standard_classifiers,
};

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
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, r#"{"data":{"repository":{"pullRequests":{"nodes":[]}}}}"#.to_owned())
        }
        ("POST", "/graphql") => (200, r#"{"data":{"search":{"nodes":[]}}}"#.to_owned()),
        ("GET", p) if p.contains("/pulls") || p.contains("/issues?state=closed") || p.contains("/comments") => {
            (200, "[]".to_owned())
        }
        _ => (404, "{}".to_owned()),
    })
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
    let launcher = HerdrAdapter::with_bin(
        work.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(10),
    )
    .with_machine(Machine::new(&work.path.join("home"), &work.path.join("xdg-state")));
    let ledger = SqliteLedger::open_in_memory()?;
    let log = daemon_log_in(&work.path)?;
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let daemon_cfg = DaemonConfig::parse(&format!("{daemon_preamble}\n[projects.\"acme/app\"]\npath = \"{dir}\"\n"))?;
    let ctx = PassContext { daemon_cwd: Some(&work.path), ..PassContext::default() };

    run_pass_with_context(&daemon_cfg, &projects, &deps, 14, 1_000, &ctx)?;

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
fn the_aeon_launches_in_the_environment_its_projects_manifest_names() {
    // Setup
    let manifest = "[agents.aeon]\ncontext_files = [\"notes.md\"]\n";

    // Execute
    let (work, runs, messages) = launch_aeon_with_agents("aeon-environment", manifest).expect("aeon pass");
    // Assert
    let root = work.path.join("xdg-state/egregore/environments/acme__app/aeon/antigravity");
    let prefix = format!("env ANTIGRAVITY_CONFIG_REL_DIR={}/", root.display());
    let digest = runs
        .split_once(&prefix)
        .and_then(|(_, rest)| rest.split_once(" AGY_CLI_AUTO_COMPACT_OVERRIDE=400000 agy "))
        .map(|(digest, _)| digest);
    let environment = root.join(digest.expect("agy starts in an environment under the role's directory"));
    assert!(runs.contains(&format!("--add-dir {}", environment.join("context").display())), "{runs}");
    assert_eq!(
        fs::read_link(environment.join("AGENTS.md")).expect("AGENTS.md symlink"),
        Path::new("context/AGENTS.md")
    );
    let instructions = fs::read_to_string(environment.join("context/AGENTS.md")).expect("context/AGENTS.md");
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

    assert!(runs.contains("ANTIGRAVITY_CONFIG_REL_DIR="), "{runs}");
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

    assert!(runs.contains("ANTIGRAVITY_CONFIG_REL_DIR="), "{runs}");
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
             run) printf '%s\\n' \"$*\" >> '{dir}/runs.log'\n       cat > '{dir}/terminals.json' <<'JSON'\n{{\"terminals\":[{{\"address\":\"t-aeon\",\"name\":\"egregore-aeon\",\"cwd\":\"{daemon_cwd}\",\"status\":\"working\",\"labels\":{{\"egregore.role\":\"aeon\"}}}}]}}\nJSON\n       ;;\n  \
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

    let launcher = HerdrAdapter::with_bin(
        work.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(10),
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&work.path).expect("log");
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };

    // 1. Without [aeon], nothing launches.
    let no_aeon =
        DaemonConfig::parse(&format!("[projects.\"acme/app\"]\npath = \"{}\"\n", work.path.display())).expect("cfg");
    let ctx = PassContext { daemon_cwd: Some(&daemon_dir), ..PassContext::default() };
    run_pass_with_context(&no_aeon, &projects, &deps, 14, 1_000, &ctx).expect("pass without aeon");
    assert!(!runs_log.exists(), "no aeon launched without [aeon]");

    // 2. With [aeon], pass 1 launches egregore-aeon with default antigravity/gemini-pro-orchestrator-neon,
    //    without egregore.harness, and holds 0 active runs / sleep block.
    let with_aeon =
        DaemonConfig::parse(&format!("[aeon]\n[projects.\"acme/app\"]\npath = \"{}\"\n", work.path.display()))
            .expect("cfg");
    let mut inhibitor = SystemSleepInhibitor::with_command(vec!["cat".to_owned()]);
    let summary1 =
        run_once_with_context(&with_aeon, &projects, &deps, &mut inhibitor, || 1_000, || None, &ctx).expect("pass 1");
    assert_eq!(summary1.active_runs, 0, "aeon holds no harness slot");
    assert!(!inhibitor.is_active(), "aeon holds no sleep block");

    let runs_content = fs::read_to_string(&runs_log).expect("runs log");
    assert_eq!(runs_content.matches("--name egregore-aeon").count(), 1, "{runs_content}");
    assert!(runs_content.contains("--name egregore-aeon"), "{runs_content}");
    assert!(runs_content.contains(&format!("--cwd {}", daemon_dir.display())), "{runs_content}");
    assert!(runs_content.contains("egregore.role=aeon"), "{runs_content}");
    assert!(!runs_content.contains(HARNESS_LABEL), "{runs_content}");
    assert!(runs_content.contains("gemini-pro-orchestrator-neon"), "{runs_content}");

    // 3. Pass 2 sees the live aeon terminal and leaves it alone (no second launch).
    let summary2 = run_pass_with_context(&with_aeon, &projects, &deps, 14, 1_060, &ctx).expect("pass 2");
    assert_eq!(summary2.active_runs, 0);
    assert_eq!(fs::read_to_string(&runs_log).expect("runs").matches("--name egregore-aeon").count(), 1);

    let live_aeon = egregore_domain::ports::TerminalInfo {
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
    let launcher = HerdrAdapter::with_bin(
        temp.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(10),
    )
    .with_machine(Machine::new(&temp.path.join("home"), &temp.path.join("xdg-state")));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let ctx = PassContext { daemon_cwd: Some(&temp.path), ..PassContext::default() };

    run_pass_with_context(&cfg, &[], &deps, 14, 10_000, &ctx).expect("pass with fallback");

    assert!(
        ledger.is_model_in_cooldown("antigravity", "gemini-pro-orchestrator-neon", 10_050).expect("cooling"),
        "rate-limited first model should be in cooldown"
    );
    assert!(!ledger.is_model_in_cooldown("claude", "fable", 10_050).expect("fable ok"));
    let runs = fs::read_to_string(&runs_log).expect("runs");
    assert!(runs.contains("gemini-pro-orchestrator-neon"), "{runs}");
    assert!(runs.contains("--model fable"), "{runs}");
    let msgs = logged_messages(&temp.path).expect("log");
    assert!(
        msgs.iter().any(|m| m.contains("Rate-limited aeon model antigravity/gemini-pro-orchestrator-neon")),
        "{msgs:?}"
    );
    assert!(msgs.iter().any(|m| m.contains("Launched aeon in terminal t-d2 with claude, model fable")), "{msgs:?}");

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
    let pre_launcher = HerdrAdapter::with_bin(
        pre_cooled_dir.join("pre_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(10),
    );
    let pre_ledger = SqliteLedger::open_in_memory().expect("pre ledger");
    pre_ledger.set_model_cooldown("antigravity", "gemini-pro-orchestrator-neon", 50_000, "quota").expect("pre cool");
    let pre_deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &pre_launcher,
        ledger: &pre_ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    run_pass_with_context(&cfg, &[], &pre_deps, 14, 10_000, &ctx).expect("pre-cooled pass");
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
    );
    let slow_ledger = SqliteLedger::open_in_memory().expect("slow ledger");
    let slow_deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &slow_launcher,
        ledger: &slow_ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let claude_cfg = DaemonConfig::parse(CLAUDE_AEON).expect("claude cfg");
    let err = run_pass_with_context(&claude_cfg, &[], &slow_deps, 14, 20_000, &ctx).expect_err("timeout fails pass");
    assert!(err.to_string().contains("did not start"), "{err}");
    assert!(!slow_ledger.is_model_in_cooldown("claude", "fable", 20_010).expect("not cooled on timeout"));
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
    let launcher = HerdrAdapter::with_bin(
        temp.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(10),
    )
    .with_machine(Machine::new(&temp.path.join("home"), &temp.path.join("xdg-state")));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let ctx = PassContext { daemon_cwd: Some(&temp.path), ..PassContext::default() };

    run_pass_with_context(&cfg, &[], &deps, 14, 10_000, &ctx).expect("daytime pass");

    let runs = fs::read_to_string(&runs_log).expect("runs");
    assert_eq!(runs.matches("--name egregore-aeon").count(), 1, "{runs}");
    assert!(runs.contains("--model qwen"), "the daytime entry on pi runs the aeon: {runs}");
    assert!(!runs.contains("fable"), "the claude entry has no daytime slot: {runs}");
    assert!(!runs.contains(HARNESS_LABEL), "the aeon still holds no harness slot: {runs}");
}

#[test]
fn spec_handover_waits_for_approve_or_revise_and_times_out_with_log() {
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
             {{\"address\":\"t-aeon\",\"name\":\"egregore-aeon\",\"cwd\":\"{daemon_cwd}\",\"status\":\"working\",\"labels\":{{\"egregore.role\":\"aeon\"}}}},\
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
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, r#"{"data":{"repository":{"pullRequests":{"nodes":[]}}}}"#.to_owned())
        }
        ("POST", "/graphql") => (
            200,
            serde_json::json!({
                "data": { "search": { "nodes": [{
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
    let launcher = HerdrAdapter::with_bin(
        work.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(10),
    );
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&work.path).expect("log");
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let ctx = PassContext { daemon_cwd: Some(&daemon_dir), ..PassContext::default() };

    let worktree =
        LocalWorktreeManager.open_or_reuse(&work.path, "main", "issue-5", "egregore/issue-5").expect("worktree");
    LocalWorktreeManager.write_fingerprint(&worktree, &fingerprint).expect("fingerprint");
    ledger
        .record_effect(
            &egregore_domain::daemon::effect::Intent::claim_issue(repo.clone(), issue_id.clone(), 0).key.expect("key"),
            900,
        )
        .expect("claim");
    ledger.record_fingerprint(&repo, &issue_id, &fingerprint).expect("fingerprint");
    let desk = SpecDesk {
        tracker: &adapter,
        ledger: &ledger,
        log: &log,
        spec_dir: &projects[0].config.spec.dir,
        worktree: &worktree,
    };
    desk.submit(&repo, &issue_id, "Initial spec for AC1.", "deadbeef", 1_700_000_000).expect("submit");

    // Pass 1: requests spec review from aeon and waits (no implementing agent launched).
    run_pass_with_context(&cfg, &projects, &deps, 14, 1_000, &ctx).expect("pass 1");
    assert!(!runs_log.exists(), "should wait for spec review");
    let sends = fs::read_to_string(&sends_log).expect("sends");
    assert!(sends.contains("t-aeon Spec submitted for acme/app #5"), "{sends}");

    // Revise the spec before handover.
    let res = desk.review_revise(&repo, &issue_id, "Revised spec covering AC1 thoroughly.", 1_100).expect("revise");
    assert!(res.check.missing_criteria.is_empty());

    // Pass 2: now hands over with revised spec in the prompt AND p0 -> /code-review xhigh + aeon report line!
    run_pass_with_context(&cfg, &projects, &deps, 14, 1_200, &ctx).expect("pass 2");
    let runs = fs::read_to_string(&runs_log).expect("runs");
    assert!(runs.contains("Revised spec covering AC1 thoroughly."), "{runs}");
    assert!(runs.contains("/code-review xhigh"), "{runs}");
    assert!(runs.contains("hc send egregore-aeon"), "{runs}");
    assert!(runs.contains(&format!("--label {FINGERPRINT_LABEL}={fingerprint}")), "{runs}");
    assert_eq!(server.requests().iter().filter(|r| r.method == "PATCH").count(), 0, "no issue body writes");

    // Also verify timeout path (episode 1 not reviewed after spec_review_minutes -> hands over with log line).
    let ledger_timeout = SqliteLedger::open_in_memory().expect("ledger");
    let log_timeout = daemon_log_in(&work.path).expect("log");
    let deps_timeout = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger_timeout,
        log: &log_timeout,
        decision_model: &|_| Ok(None),
    };
    ledger_timeout
        .record_effect(
            &egregore_domain::daemon::effect::Intent::claim_issue(repo.clone(), issue_id.clone(), 0).key.expect("key"),
            900,
        )
        .expect("claim");
    ledger_timeout.record_fingerprint(&repo, &issue_id, &fingerprint).expect("fingerprint");
    let desk_timeout = SpecDesk {
        tracker: &adapter,
        ledger: &ledger_timeout,
        log: &log_timeout,
        spec_dir: &projects[0].config.spec.dir,
        worktree: &worktree,
    };
    desk_timeout.submit(&repo, &issue_id, "Timeout spec for AC1.", "deadbeef", 1_700_000_000).expect("submit timeout");
    run_pass_with_context(&cfg, &projects, &deps_timeout, 14, 1_000, &ctx).expect("timeout pass 1 requests review");
    run_pass_with_context(&cfg, &projects, &deps_timeout, 14, 1_900, &ctx).expect("timeout pass 2 hands over");
    let timeout_msgs = logged_messages(&work.path).expect("log");
    assert!(
        timeout_msgs
            .iter()
            .any(|m| m
                .contains("Handed over acme/app#5 without aeon spec review (spec review timed out after 15 minutes).")),
        "{timeout_msgs:?}"
    );
}

#[test]
fn discord_and_herdr_notifiers_and_readonly_reply_polling_work_end_to_end() {
    let discord_requests = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let req_log = Arc::clone(&discord_requests);
    let server = MockServer::github(move |req| {
        req_log.lock().expect("lock").push((req.method.clone(), req.path.clone()));
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/users/@me/channels") => (200, r#"{"id":"dm-99"}"#.to_owned()),
            ("POST", "/channels/dm-99/messages") => (200, r#"{"id":"1000"}"#.to_owned()),
            ("GET", p) if p.starts_with("/channels/dm-99/messages") => (
                200,
                serde_json::json!([
                    {
                        "id": "1001",
                        "content": "ignore stranger",
                        "author": { "id": "999999" }
                    },
                    {
                        "id": "1002",
                        "content": "Use SQLite",
                        "author": { "id": "149367034700890113" },
                        "message_reference": { "message_id": "1000" }
                    }
                ])
                .to_string(),
            ),
            ("GET", p) if p.contains("/actions/runs") => green_ci(),
            ("DELETE", p) if p.contains("awaiting-decision") => (204, String::new()),
            ("POST", p) if p.ends_with("/labels") => (200, "[]".to_owned()),
            ("POST", "/graphql") if req.body.contains("pullRequests(") => {
                (200, r#"{"data":{"repository":{"pullRequests":{"nodes":[]}}}}"#.to_owned())
            }
            ("POST", "/graphql") => (200, r#"{"data":{"search":{"nodes":[]}}}"#.to_owned()),
            ("GET", p)
                if p.contains("/pulls?state=closed")
                    || p.contains("/issues?state=closed")
                    || p.contains("/comments") =>
            {
                (200, "[]".to_owned())
            }
            _ => (404, "{}".to_owned()),
        }
    })
    .expect("mock");

    let (_bare, work) = setup_repo("aeon-notify").expect("repo");
    let app_log = work.path.join("herdr_app.log");
    let sends_log = work.path.join("sends.log");
    let dir = work.path.display();
    create_executable_script(
        &work.path,
        "fake_hc.sh",
        &format!(
            "#!/usr/bin/env sh\nset -eu\ncmd=$1\nshift\ncase \"$cmd\" in\n  ls) echo '{{\"terminals\":[{{\"address\":\"t-dem\",\"name\":\"egregore-aeon\",\"cwd\":\"{dir}\",\"status\":\"working\",\"labels\":{{\"egregore.role\":\"aeon\"}}}}]}}' ;;\n  \
             get) echo '{{\"address\":\"t-dem\"}}' ;;\n  \
             send) printf '%s\\n' \"$*\" >> '{dir}/sends.log' ;;\n  *) exit 0 ;;\nesac\n"
        ),
    )
    .expect("fake hc");
    create_executable_script(
        &work.path,
        "fake_app.sh",
        &format!("#!/usr/bin/env sh\nprintf '%s\\n' \"$*\" >> '{dir}/herdr_app.log'\n"),
    )
    .expect("fake herdr-app");

    let repo = RepoId::parse("acme/app").expect("repo");
    let adapter =
        GitHubAdapter::with_urls(repo.clone(), &server.base_url, format!("{}/graphql", server.base_url), "tok");
    let project_cfg = ProjectConfig::load_from_repo(&work.path).expect("cfg");
    let projects = [ProjectHandle {
        repo: repo.clone(),
        path: work.path.clone(),
        config: project_cfg,
        tracker: &adapter,
        forge: &adapter,
    }];
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&work.path).expect("log");
    let launcher = HerdrAdapter::with_bin(
        work.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(1),
        Duration::from_millis(10),
    );
    let discord = DiscordNotifier::with_api_base(&server.base_url, "bot-tok", "149367034700890113");
    let herdr = HerdrNotifier::with_bins(
        HerdrNotifyAction::Focus,
        work.path.join("fake_hc.sh").display().to_string(),
        work.path.join("fake_app.sh").display().to_string(),
        AEON_TERMINAL_NAME,
    );

    let opts = vec!["Use SQLite".to_owned(), "Use JSON".to_owned()];
    let notifiers: [&dyn Notifier; 2] = [&discord, &herdr];
    let ask_out = ask_decision_and_notify(
        &ledger,
        Some(&launcher),
        &notifiers,
        Some(&log),
        &AskRequest {
            repo: &repo,
            issue: &IssueId::GitHub(12),
            terminal: Some("t-worker"),
            question: "Which store?",
            why: "The schema blocks the next step.",
            options: &opts,
            recommendation: "Use SQLite",
            context: "",
            files: &[],
            links: &egregore_domain::ports::DecisionLinks::default(),
            now_epoch_secs: 100,
        },
    )
    .expect("ask");
    assert!(ask_out.notified_aeon);
    assert!(ask_out.notification_errors.is_empty());
    assert!(fs::read_to_string(&app_log).expect("app log").contains("do agent.focus --terminal t-dem"));

    // ask_decision_and_notify succeeds with no launcher and no notifiers.
    let quiet_ask = ask_decision_and_notify(
        &ledger,
        None,
        &[],
        None,
        &AskRequest {
            repo: &repo,
            issue: &IssueId::GitHub(13),
            terminal: Some("t-worker-2"),
            question: "Which cache?",
            why: "The schema blocks the next step.",
            options: &opts,
            recommendation: "Use SQLite",
            context: "",
            files: &[],
            links: &egregore_domain::ports::DecisionLinks::default(),
            now_epoch_secs: 105,
        },
    )
    .expect("quiet ask");
    assert!(!quiet_ask.notified_aeon);
    assert!(quiet_ask.notification_errors.is_empty());

    let reqs_before_poll = discord_requests.lock().expect("lock").len();
    let cfg = DaemonConfig::parse("").expect("cfg");
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let reader: &dyn DecisionReplyReader = &discord;
    let ctx = PassContext { daemon_cwd: Some(&work.path), reply_reader: Some(reader), ..PassContext::default() };
    run_pass_with_context(&cfg, &projects, &deps, 14, 200, &ctx).expect("poll pass");

    // Polling only performed GET requests to Discord (strictly read-only).
    let poll_reqs: Vec<(String, String)> = discord_requests.lock().expect("lock")[reqs_before_poll..].to_vec();
    assert!(poll_reqs.iter().any(|(m, p)| m == "GET" && p.starts_with("/channels/dm-99/messages")), "{poll_reqs:?}");
    assert!(
        !poll_reqs.iter().any(|(m, p)| m == "POST" && (p.starts_with("/channels") || p.starts_with("/users"))),
        "Discord poll must be read-only: {poll_reqs:?}"
    );

    let stored = ledger.get_decision(ask_out.id).expect("get").expect("present");
    let ans = stored.answer.expect("answered via Discord reply");
    assert_eq!(ans.text, "Use SQLite");
    assert_eq!(ans.delivery, DeliveryStatus::Delivered);
    assert_eq!(ledger.notification_cursor("discord", "dm-99").expect("cursor").as_deref(), Some("1002"));
    assert_eq!(ledger.list_decisions(DecisionFilter::PendingOnly).expect("pending").len(), 1);

    let sends = fs::read_to_string(&sends_log).expect("sends");
    assert!(sends.contains("t-worker Decision #1 for acme/app #12 answered."), "{sends}");
    assert!(sends.contains("t-dem Decision #1 (acme/app #12) answered via discord: Use SQLite"), "{sends}");

    // Verify HerdrNotifier::Peek and NotificationReceipt coverage on a minimal payload.
    let peek = HerdrNotifier::with_bins(
        HerdrNotifyAction::Peek,
        work.path.join("fake_hc.sh").display().to_string(),
        work.path.join("fake_app.sh").display().to_string(),
        AEON_TERMINAL_NAME,
    );
    peek.notify(&DecisionNotification {
        decision_id: 99,
        repo,
        issue: IssueId::GitHub(1),
        question: "Q?".to_owned(),
        why: String::new(),
        options: opts,
        recommendation: "Use SQLite".to_owned(),
        context: String::new(),
        files: Vec::new(),
    })
    .expect("peek");
    assert!(fs::read_to_string(&app_log).expect("app log").contains("do terminal.peek --terminal t-dem"));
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
        "{{\"terminals\":[{{\"address\":\"t-aeon\",\"name\":\"egregore-aeon\",\"cwd\":\"{dir}\",\"status\":\"idle\",\"labels\":{{\"egregore.role\":\"aeon\"}}}}]}}"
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
    Ok(HerdrAdapter::with_bin(
        temp.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(10),
    ))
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
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let cfg = DaemonConfig::parse(&CLAUDE_AEON.replace("[aeon]\n", "[aeon]\nwatch_minutes = 15\n")).expect("cfg");
    let ctx = PassContext { daemon_cwd: Some(&temp.path), ..PassContext::default() };
    let pass = |now| run_pass_with_context(&cfg, &[], &deps, 14, now, &ctx).expect("pass");

    pass(1_000);
    assert_eq!(watch_prompts_sent(&temp), 0, "launching the aeon sends no watch prompt");

    pass(1_899);
    assert_eq!(watch_prompts_sent(&temp), 0, "no watch is due before one interval has passed");

    pass(1_900);
    assert_eq!(watch_prompts_sent(&temp), 1, "the first watch falls due one interval after launch");
    let first = last_watch_prompt(&temp).expect("a watch prompt");
    assert!(first.contains(&format!("since your last watch at {}", log.local_time(1_000))), "{first}");
    assert!(first.contains(&log.path().expect("log path").display().to_string()), "{first}");
    let msgs = logged_messages(&temp.path).expect("log");
    assert!(msgs.iter().any(|m| m.contains("Sent aeon terminal t-aeon watch prompt 1.")), "{msgs:?}");

    pass(1_960);
    assert_eq!(watch_prompts_sent(&temp), 1, "a watch is sent once");

    pass(4_600);
    assert_eq!(watch_prompts_sent(&temp), 2, "missed watches collapse into one prompt");
    let second = last_watch_prompt(&temp).expect("a watch prompt");
    assert!(second.contains(&format!("since your last watch at {}", log.local_time(1_900))), "{second}");
    let msgs = logged_messages(&temp.path).expect("log");
    assert!(msgs.iter().any(|m| m.contains("Sent aeon terminal t-aeon watch prompt 4.")), "{msgs:?}");
}

#[test]
fn a_aeon_first_seen_live_counts_as_launched_then() {
    let temp = TempRepo::new("aeon-watch-seen").expect("temp");
    let launcher = watch_hc(&temp, &AeonAtStart::Live).expect("fake hc");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let cfg = DaemonConfig::parse("[aeon]\nwatch_minutes = 15\n").expect("cfg");
    let ctx = PassContext { daemon_cwd: Some(&temp.path), ..PassContext::default() };

    run_pass_with_context(&cfg, &[], &deps, 14, 50_000, &ctx).expect("first sight");
    assert_eq!(watch_prompts_sent(&temp), 0, "first sight only records the launch");

    run_pass_with_context(&cfg, &[], &deps, 14, 50_900, &ctx).expect("one interval later");
    assert_eq!(watch_prompts_sent(&temp), 1);
    let msgs = logged_messages(&temp.path).expect("log");
    assert!(msgs.iter().any(|m| m.contains("Sent aeon terminal t-aeon watch prompt 1.")), "{msgs:?}");
}

#[test]
fn without_an_aeon_table_no_watch_prompt_is_sent() {
    let temp = TempRepo::new("aeon-watch-off").expect("temp");
    let launcher = watch_hc(&temp, &AeonAtStart::Live).expect("fake hc");
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let cfg = DaemonConfig::parse("").expect("cfg");
    let ctx = PassContext { daemon_cwd: Some(&temp.path), ..PassContext::default() };

    run_pass_with_context(&cfg, &[], &deps, 14, 1_000, &ctx).expect("pass 1");
    run_pass_with_context(&cfg, &[], &deps, 14, 10_000, &ctx).expect("pass 2");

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
             run) shift; printf '%s\\n' \"$*\" >> '{dir}/runs.log' ;;\n  \
             send) shift; printf '%s\\n' \"$*\" >> '{dir}/sends.log' ;;\nesac\n"
        ),
    )
    .expect("fake hc");
    let launcher = HerdrAdapter::with_bin(
        temp.path.join("fake_hc.sh").display().to_string(),
        Duration::from_secs(2),
        Duration::from_millis(10),
    )
    .with_machine(Machine::new(&temp.path.join("home"), &temp.path.join("xdg-state")));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let log = daemon_log_in(&temp.path).expect("log");
    let deps = DaemonDeps {
        worktrees: &LocalWorktreeManager,
        launcher: &launcher,
        ledger: &ledger,
        log: &log,
        decision_model: &|_| Ok(None),
    };
    let cfg = DaemonConfig::parse("[aeon]\nwatch_minutes = 15\n").expect("cfg");
    let ctx = PassContext { daemon_cwd: Some(&temp.path), ..PassContext::default() };

    // Execute
    run_pass_with_context(&cfg, &[], &deps, 14, 50_000, &ctx).expect("pass 1");

    // Assert
    assert!(!temp.path.join("runs.log").exists(), "must not spawn a duplicate egregore-aeon");
}
