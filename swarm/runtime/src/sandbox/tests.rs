use std::fs;
use std::path::{Path, PathBuf};

use egregore_config::sandbox::SandboxConfig;

use super::{AgentRoom, Sandbox, SandboxHost};

fn scratch(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("egregore-sandbox-{label}-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(path, text).expect("write");
}

fn host(home: &Path) -> SandboxHost {
    SandboxHost {
        bwrap: Some(PathBuf::from("/usr/bin/bwrap")),
        home: home.to_path_buf(),
        runtime_dir: Some(PathBuf::from("/run/user/1000")),
        state_dir: home.join(".local/state/egregore"),
        broker_socket: PathBuf::from("/run/user/1000/egregore/broker.sock"),
        read_only: vec![home.join("dotfiles/AGENTS.md")],
        writable: Vec::new(),
        locked: SandboxConfig::default().read_only,
        masked: vec![home.join(".local/bin/herdr-core")],
    }
}

/// Returns where `flag source target` starts in `args`, with `target` the same as `source` unless given.
fn mount(args: &[String], flag: &str, path: &Path) -> Option<usize> {
    let path = path.display().to_string();
    args.windows(3).position(|w| w[0] == flag && w[1] == path && w[2] == path)
}

#[test]
fn guardrails_stay_read_only_over_the_worktree_until_a_grant_opens_one() {
    // Setup
    let dir = scratch("policy");
    let (checkout, home) = (dir.join("repo"), dir.join("home"));
    let worktree = checkout.join(".agents/worktrees/issue-86");
    write(&worktree.join(".agents/guardrails"), "# comment\n.agents/egregore.toml\n.github/workflows/\n**/AGENTS.md\n");
    write(&worktree.join(".agents/egregore.toml"), "");
    write(&worktree.join("Cargo.toml"), "");
    write(&worktree.join("crates/a/AGENTS.md"), "");
    let admin = checkout.join(".git/worktrees/issue-86");
    write(&worktree.join(".git"), &format!("gitdir: {}\n", admin.display()));
    write(&admin.join("commondir"), "../..\n");
    write(&checkout.join(".git/config"), "");
    write(&worktree.join("target/AGENTS.md"), "");
    let sandbox = Sandbox::new(host(&home), |agent| {
        Ok(if agent == "ldthmrgp" { vec!["Cargo.toml".to_owned(), "new/lib.rs".to_owned()] } else { Vec::new() })
    });
    let room = AgentRoom { worktree: &worktree, checkout: &checkout, cargo_target: None, board_socket: None };

    // Execute
    let args = sandbox.wrap("ldthmrgp", &room).expect("args");

    // Assert
    let at = |flag, path: &Path| mount(&args, flag, path);
    let worktree_rw = at("--bind", &worktree).expect("worktree writable");
    let config_ro = at("--ro-bind", &worktree.join(".agents/egregore.toml")).expect("config read-only");
    let grant_rw = at("--bind", &worktree.join("Cargo.toml")).expect("grant writable");
    assert!(at("--ro-bind", &checkout).expect("checkout") < worktree_rw);
    assert!(worktree_rw < config_ro && config_ro < grant_rw);
    assert!(at("--ro-bind", &worktree.join(".github/workflows")).is_some());
    assert!(worktree.join(".github/workflows").is_dir(), "a listed directory exists before launch");
    assert!(at("--ro-bind", &worktree.join("crates/a/AGENTS.md")).is_some());
    assert!(at("--ro-bind", &worktree.join("target/AGENTS.md")).is_none(), "build output is not walked");
    assert!(at("--bind", &worktree.join("new/lib.rs")).is_some() && worktree.join("new/lib.rs").is_file());
    let git_rw = at("--bind", &checkout.join(".git")).expect("git writable");
    let locks = [".git/config", ".git/hooks", ".git/worktrees/issue-86/commondir", ".agents/worktrees/issue-86/.git"]
        .map(|path| at("--ro-bind", &checkout.join(path)).expect(path));
    assert!(checkout.join(".git/hooks").is_dir(), "a listed directory exists before launch");
    assert!(git_rw < worktree_rw && locks.iter().all(|lock| *lock > grant_rw), "{args:?}");
    assert!(at("--ro-bind-try", &home.join(".agents")).is_some());
    assert!(at("--ro-bind-try", &home.join("dotfiles/AGENTS.md")).is_some());
    assert!(!args.iter().any(|arg| arg.ends_with(".sock") && !arg.ends_with("broker.sock")), "{args:?}");
    assert!(args.windows(2).any(|w| w[0] == "--unsetenv" && w[1] == "HC_TERMINAL_ID"));
    let hc = home.join(".local/bin/herdr-core").display().to_string();
    let hc_mask = args.windows(3).position(|w| w == ["--ro-bind", "/dev/null", hc.as_str()]).expect("hc masked");
    assert!(at("--ro-bind-try", &home.join(".local/bin")).is_some_and(|bin| bin < hc_mask));
    assert_eq!(
        (args.first().map(String::as_str), args.last().map(String::as_str)),
        (Some("/usr/bin/bwrap"), Some("--"))
    );
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_grant_outside_the_worktree_is_refused() {
    // Setup
    let dir = scratch("escape");
    let worktree = dir.join("wt");
    fs::create_dir_all(&worktree).expect("worktree");
    let sandbox = Sandbox::new(host(&dir), |_| Ok(vec!["../outside".to_owned()]));
    let room = AgentRoom { worktree: &worktree, checkout: &dir, cargo_target: None, board_socket: None };

    // Execute
    let refused = sandbox.wrap("ldthmrgp", &room);

    // Assert
    assert!(refused.is_err());
    assert!(!dir.join("outside").exists());
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn without_bubblewrap_a_servitor_does_not_start_at_all() {
    // Setup
    let dir = scratch("no-bwrap");
    let sandbox = Sandbox::new(SandboxHost { bwrap: None, ..host(&dir) }, |_| Ok(Vec::new()));
    let room = AgentRoom { worktree: &dir, checkout: &dir, cargo_target: None, board_socket: None };

    // Execute
    let refused = sandbox.wrap("ldthmrgp", &room);

    // Assert
    assert!(refused.is_err_and(|err| err.to_string().contains("install bubblewrap")));
    drop(fs::remove_dir_all(&dir));
}
