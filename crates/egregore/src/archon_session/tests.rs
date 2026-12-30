use std::fs;
use std::path::PathBuf;

use egregore_contracts::ContextLimit;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{ArchonWorktree, RepoId};
use egregore_factory_rules::roles::ArchonModelCandidate;
use egregore_factory_rules::share::CpuShare;
use egregore_harness_env::environment::Machine;
use egregore_swarm_runtime::agent_slice::{Shares, build_jobs, install_bash_env};
use egregore_swarm_runtime::sandbox::{ArchonFolder, SandboxHost};
use egregore_test_support::git::TempRepo;

use super::{LaunchSite, SessionLaunch, wake_text};

fn sandbox_host(dir: &TempRepo) -> SandboxHost {
    let dir = &dir.path;
    SandboxHost {
        home: dir.join("home"),
        bwrap: Some(PathBuf::from("/usr/bin/bwrap")),
        systemd_run: None,
        slice_shares: Shares::default(),
        runtime_dir: Some(dir.join("run")),
        state_dir: dir.join("state"),
        memory_dir: dir.join("memory"),
        broker_socket: dir.join("run/broker/broker.sock"),
        read_only: Vec::new(),
        writable: Vec::new(),
        locked: Vec::new(),
        masked: Vec::new(),
    }
}

fn machine_env(dir: &TempRepo) -> Machine {
    Machine::new(&dir.path.join("home"), &dir.path.join("state"))
}

#[test]
fn archons_start_in_scopes_with_their_own_shares_only_on_a_host_that_can_limit() {
    // Setup
    let dir = TempRepo::new("archon-scope").expect("dir");
    let cfg = DaemonConfig::parse(
        "cpu_share = 1.0\n[harnesses.pi]\ndaytime_slots = 1\nnighttime_slots = 1\n[archons.boxed]\n\
         cpu_share = 0.05\nmemory_share = 0.25\n[archons.free]\n",
    )
    .expect("cfg");
    let limited = SandboxHost {
        bwrap: Some(PathBuf::from("/usr/bin/bwrap")),
        systemd_run: Some(PathBuf::from("/usr/bin/systemd-run")),
        ..sandbox_host(&dir)
    };
    let unlimited = SandboxHost { systemd_run: None, ..limited.clone() };
    let candidate = ArchonModelCandidate {
        harness: "pi".to_owned(),
        model: "local-qwen".to_owned(),
        effort: String::new(),
        mode: None,
        context_limit: ContextLimit::Default,
    };
    let machine_env = machine_env(&dir);
    let command = |name: &str, host: &SandboxHost| {
        let archon = cfg.archons.iter().find(|archon| archon.name == name).expect("archon");
        let site = LaunchSite { config: &cfg, config_path: None, host, machine_env: &machine_env, worktrees: &[] };
        SessionLaunch::new(site, archon, &candidate).and_then(|launch| launch.command(None, None)).expect("command")
    };

    // Execute
    let [boxed, free] = ["boxed", "free"].map(|name| command(name, &limited));
    let without = ["boxed", "free"].map(|name| command(name, &unlimited));

    // Assert
    let slice = "--slice egregore-agents.slice --unit egregore-archon.";
    let scope = |command: &[String]| command.split(|arg| arg == "--").next().expect("a scope").join(" ");
    let (boxed_scope, free_scope) = (scope(&boxed), scope(&free));
    assert!(boxed_scope.contains(&format!("{slice}boxed.")), "{boxed_scope}");
    assert!(boxed_scope.contains("--property MemoryMax=25.00% --property MemoryHigh=100%"), "{boxed_scope}");
    assert!(free_scope.contains(&format!("{slice}free.")), "{free_scope}");
    assert!(!free_scope.contains("Memory") && !free_scope.contains("CPU"), "{free_scope}");
    assert!(without.iter().all(|command| command[0] == "/usr/bin/bwrap"), "{without:?}");
    let sets = |command: &[String], name: &str, value: &str| command.windows(3).any(|w| w == ["--setenv", name, value]);
    let bash_env = install_bash_env(&dir.path.join("state")).expect("script").display().to_string();
    assert!(sets(&boxed, "BASH_ENV", &bash_env) && sets(&boxed, "EGREGORE_ARCHON", "boxed"), "{boxed:?}");
    assert!(boxed.contains(&"--session-dir".to_owned()), "{boxed:?}");
    let jobs = |share| build_jobs(CpuShare::new(share).expect("a share")).expect("jobs").to_string();
    assert!(sets(&boxed, "CARGO_BUILD_JOBS", &jobs(0.05)), "{boxed:?}");
    assert!(sets(&free, "CARGO_BUILD_JOBS", &jobs(1.0)), "{free:?}");
    assert!(!without.iter().flatten().any(|arg| arg == "CARGO_BUILD_JOBS"), "{without:?}");
    let context = |command: &[String]| {
        let file = command.iter().find(|arg| arg.ends_with("context.md")).expect("a context file");
        fs::read_to_string(file).expect("context")
    };
    let boxed_context = context(&boxed);
    assert!(boxed_context.contains("# From Egregore's limits\n\nThe agents"), "{boxed_context}");
    assert!(boxed_context.contains("- Your own scope, within the shared limit: at most "), "{boxed_context}");
    assert!(
        boxed_context.contains("- Wakes by other agents: 20 per day (in the system time zone)."),
        "{boxed_context}"
    );
    let free_context = context(&free);
    assert!(free_context.contains("share one limit") && !free_context.contains("own scope"), "{free_context}");
    let without_context = context(&without[0]);
    assert!(without_context.contains("# From Egregore's limits\n\nYour limits as an archon"), "{without_context}");
    assert!(!without_context.contains("share one limit"), "{without_context}");
    assert!(!without_context.contains("own scope"), "{without_context}");
}

#[test]
fn a_changed_prompt_model_or_worktree_changes_the_hash_of_the_launch_and_a_wake_does_not() {
    // Setup
    let dir = TempRepo::new("archon-launch").expect("dir");
    dir.write("README.md", "app").and_then(|()| dir.init_git_with_base("main")).expect("a checkout");
    let (host, machine_env) = (sandbox_host(&dir), machine_env(&dir));
    let (prompt, checkout) = (dir.path.join("docs.md"), dir.path.join("worktree"));
    fs::create_dir_all(&checkout).expect("worktree");
    let config = DaemonConfig::parse(&format!(
        "[projects.\"acme/app\"]\npath = \"{}\"\n[archons.docs]\nprompt_file = \"{}\"\nimplement_in = [\"acme/app\"]\n",
        dir.path.display(),
        prompt.display()
    ))
    .expect("config");
    let worktree = ArchonWorktree {
        archon: "docs".to_owned(),
        repo: RepoId::parse("acme/app").expect("repo"),
        branch: "docs/tidy".to_owned(),
        path: checkout,
        fingerprint: Fingerprint::parse("fxcch-1a2b3c").expect("fingerprint"),
    };
    let hash = |model: &str, said: &str, worktrees: &[ArchonWorktree]| {
        fs::write(&prompt, said).expect("prompt");
        let candidate = ArchonModelCandidate {
            harness: "claude".to_owned(),
            model: model.to_owned(),
            effort: String::new(),
            mode: None,
            context_limit: ContextLimit::Default,
        };
        let site = LaunchSite { config: &config, config_path: None, host: &host, machine_env: &machine_env, worktrees };
        let launch = SessionLaunch::new(site, &config.archons[0], &candidate).expect("launch");
        drop(launch.command(Some("a wake"), Some("s1")).expect("command"));
        launch.hash
    };

    // Execute
    let first = hash("opus", "Tidy.", &[]);
    let same = hash("opus", "Tidy.", &[]);
    let others = [hash("opus", "Write.", &[]), hash("sonnet", "Tidy.", &[]), hash("opus", "Tidy.", &[worktree])];

    // Assert
    assert_eq!(first, same);
    assert!(others.iter().all(|other| *other != first), "{first} {others:?}");
}

#[test]
fn a_wake_that_is_too_long_for_a_command_line_is_read_from_a_file() {
    // Setup
    let dir = TempRepo::new("archon-wake").expect("dir");
    let folder = ArchonFolder::new(&dir.path, "herald");
    fs::create_dir_all(folder.workspace()).expect("workspace");
    let long = "a long errand ".repeat(10_000);

    // Execute
    let typed = [wake_text(&folder, "an errand"), wake_text(&folder, &long)].map(|text| text.expect("text"));

    // Assert
    let path = typed[1].split_whitespace().find(|word| word.starts_with('/')).expect("a path");
    assert_eq!(typed[0], "an errand");
    assert_eq!(fs::read_to_string(path.trim_end_matches(',')).expect("the wake"), long);
}
