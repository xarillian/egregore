use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use egregore_config::DaemonConfig;
use egregore_config::sandbox::SandboxConfig;
use egregore_config::share::CpuShare;

use super::{AgentRoom, ReviewerRoom, Sandbox, SandboxHost, paths_after, with_linked_files};
use crate::agent_slice::Shares;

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
        systemd_run: None,
        slice_shares: Shares::default(),
        home: home.to_path_buf(),
        runtime_dir: Some(PathBuf::from("/run/user/1000")),
        state_dir: home.join(".local/state/egregore"),
        memory_dir: home.join(".local/state/oneironautics"),
        broker_socket: PathBuf::from("/run/user/1000/egregore/broker/broker.sock"),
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
fn a_reloaded_config_gives_the_host_its_shares_for_all_agents_and_its_read_only_paths() {
    // Setup
    let config = DaemonConfig::parse("cpu_share = 0.25\n[sandbox]\nread_only = [\"secrets/\"]\n").expect("config");

    // Execute
    let reloaded = host(Path::new("/home/me")).with_machine_config(&config);

    // Assert
    let cpu = CpuShare::new(0.25).expect("a share");
    assert_eq!(reloaded.slice_shares, Shares { cpu: Some(cpu), memory: Some(config.memory_share) });
    assert_eq!(reloaded.locked, ["secrets/"]);
}

#[test]
fn guardrails_and_git_locks_stay_read_only_over_the_writable_worktree() {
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
    let sandbox = Sandbox::new(host(&home));
    let room = AgentRoom { worktree: &worktree, checkout: &checkout, shared_target: None, board_socket: None };

    // Execute
    let args = sandbox.wrap(&room).expect("args");

    // Assert
    let at = |flag, path: &Path| mount(&args, flag, path);
    let worktree_rw = at("--bind", &worktree).expect("worktree writable");
    let config_ro = at("--ro-bind", &worktree.join(".agents/egregore.toml")).expect("config read-only");
    assert!(at("--ro-bind", &checkout).expect("checkout") < worktree_rw);
    assert!(worktree_rw < config_ro);
    let parents = [".agents", ".github", "crates", "crates/a"].map(|dir| at("--bind", &worktree.join(dir)).expect(dir));
    assert!(parents.is_sorted(), "outermost first: {args:?}");
    assert!(parents.iter().all(|parent| worktree_rw < *parent && *parent < config_ro), "{args:?}");
    assert!(at("--bind", &worktree.join("Cargo.toml")).is_none(), "an unguarded file needs no mount of its own");
    assert!(at("--ro-bind", &worktree.join(".github/workflows")).is_some());
    assert!(worktree.join(".github/workflows").is_dir(), "a listed directory exists before launch");
    assert!(at("--ro-bind", &worktree.join("crates/a/AGENTS.md")).is_some());
    assert!(at("--ro-bind", &worktree.join("target/AGENTS.md")).is_none(), "build output is not walked");
    let git_rw = at("--bind", &checkout.join(".git")).expect("git writable");
    let locks = [".git/config", ".git/hooks", ".git/worktrees/issue-86/commondir", ".agents/worktrees/issue-86/.git"]
        .map(|path| at("--ro-bind", &checkout.join(path)).expect(path));
    assert!(checkout.join(".git/hooks").is_dir(), "a listed directory exists before launch");
    assert!(git_rw < worktree_rw && locks.iter().all(|lock| *lock > config_ro), "{args:?}");
    assert!(at("--ro-bind-try", &home.join(".local/bin")).is_some());
    assert!(at("--ro-bind-try", &home.join("dotfiles/AGENTS.md")).is_some());
    assert!(at("--ro-bind-try", Path::new("/run/user/1000/egregore/broker")).is_some());
    assert!(!args.iter().any(|arg| arg.ends_with(".sock") || arg.ends_with("/egregore/agents")), "{args:?}");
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
fn without_bubblewrap_a_servitor_does_not_start_at_all() {
    // Setup
    let dir = scratch("no-bwrap");
    let sandbox = Sandbox::new(SandboxHost { bwrap: None, ..host(&dir) });
    let room = AgentRoom { worktree: &dir, checkout: &dir, shared_target: None, board_socket: None };

    // Execute
    let refused = sandbox.wrap(&room);

    // Assert
    assert!(refused.is_err_and(|err| err.to_string().contains("Install bubblewrap")));
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_symlinked_directory_above_a_guardrail_gets_no_writable_mount_of_its_own() {
    // Setup
    let dir = scratch("linked-parent");
    let worktree = dir.join("repo/wt");
    write(&dir.join("home/nested/config.toml"), "");
    write(&worktree.join(".agents/guardrails"), "linked/nested/config.toml\n");
    symlink(dir.join("home"), worktree.join("linked")).expect("link");
    let sandbox = Sandbox::new(host(&dir.join("home")));
    let checkout = dir.join("repo");
    let room = AgentRoom { worktree: &worktree, checkout: &checkout, shared_target: None, board_socket: None };

    // Execute
    let args = sandbox.wrap(&room).expect("args");

    // Assert
    for below in ["linked", "linked/nested"] {
        assert_eq!(mount(&args, "--bind", &worktree.join(below)), None, "{below}");
    }
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn the_mounts_after_a_merge_count_the_files_it_adds_and_drop_the_ones_it_removes() {
    // Setup
    let dir = scratch("paths-after");
    write(&dir.join("hook.sh"), "");
    write(&dir.join("ci/kept.yml"), "");
    let patterns = ["hook.sh", "new.toml", "ci/"];

    // Execute
    let mounted = paths_after(&dir, &patterns, &["new.toml", "plain.txt"], &["hook.sh"]).expect("paths");

    // Assert
    assert_eq!(mounted, [dir.join("ci"), dir.join("new.toml")]);
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn resolve_memory_dir_prefers_db_parent_then_xdg_state_then_home_default() {
    // Setup
    use std::ffi::OsString;
    let home = Path::new("/home/tester");

    // Execute
    let from_db = super::resolve_memory_dir_from(
        Some(OsString::from("/custom/mem/memory.db")),
        Some(OsString::from("/xdg/state")),
        home,
    );
    let from_bare_db =
        super::resolve_memory_dir_from(Some(OsString::from("memory.db")), Some(OsString::from("/xdg/state")), home);
    let from_empty_xdg = super::resolve_memory_dir_from(Some(OsString::new()), Some(OsString::new()), home);
    let live = super::resolve_memory_dir(home);

    // Assert
    assert_eq!(from_db, PathBuf::from("/custom/mem"));
    assert_eq!(from_bare_db, PathBuf::from("/xdg/state/oneironautics"));
    assert_eq!(from_empty_xdg, PathBuf::from("/home/tester/.local/state/oneironautics"));
    assert!(!live.as_os_str().is_empty());
}

#[test]
fn a_servitor_reads_the_handed_over_defaults_from_the_mounted_environments() {
    // Setup
    let dir = scratch("defaults");
    let sandbox = Sandbox::new(host(&dir));
    let room = AgentRoom { worktree: &dir, checkout: &dir, shared_target: None, board_socket: None };

    // Execute
    let args = sandbox.wrap(&room).expect("args");

    // Assert
    let environments = sandbox.host().state_dir.join("environments");
    let handed_over = environments.join("manifest_defaults.toml").display().to_string();
    assert!(args.windows(3).any(|w| w == ["--setenv", "EGREGORE_MANIFEST_DEFAULTS", handed_over.as_str()]));
    assert!(mount(&args, "--ro-bind-try", &environments).is_some());
}

#[test]
fn the_machines_templates_and_the_files_they_link_to_are_mounted_read_only_without_the_directory_of_secrets() {
    // Setup
    let dir = scratch("templates");
    let config = dir.join("home/.config/egregore");
    let linked = dir.join("dotfiles/snag.md");
    write(&config.join("secrets.env"), "GH_TOKEN=x");
    write(&config.join("templates/pull-request.md"), "# Why");
    write(&linked, "{{summary}}");
    symlink(&linked, config.join("templates/snag.md")).expect("link");
    let first_hop = dir.join("dotfiles/signature.md");
    symlink(&linked, &first_hop).expect("link to a link");
    symlink(&first_hop, config.join("templates/comment-signature.md")).expect("link");
    let read_only = with_linked_files(config.join("templates"));
    let sandbox = Sandbox::new(SandboxHost { read_only, ..host(&dir.join("home")) });
    let room = AgentRoom { worktree: &dir, checkout: &dir, shared_target: None, board_socket: None };

    // Execute
    let args = sandbox.wrap(&room).expect("args");

    // Assert
    assert!(mount(&args, "--ro-bind-try", &config.join("templates")).is_some(), "{args:?}");
    assert!(mount(&args, "--ro-bind-try", &linked).is_some(), "{args:?}");
    assert!(mount(&args, "--ro-bind-try", &first_hop).is_some(), "{args:?}");
    let secrets = [config.clone(), config.join("secrets.env")].map(|path| path.display().to_string());
    assert!(!args.iter().any(|arg| secrets.contains(arg)), "{args:?}");
    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_reviewers_room_has_no_credential_and_no_checkout() {
    // Setup
    let home = Path::new("/home/me");
    let copy = home.join(".local/state/egregore/reviews/app-7-1");
    let board = Path::new("/run/user/1000/egregore/agents/issue-7-review-1/board.sock");
    let sandbox = Sandbox::new(SandboxHost { writable: vec![home.join("repo")], ..host(home) });

    // Execute
    let args = sandbox.wrap_reviewer(&ReviewerRoom { copy: &copy, board_socket: Some(board) }).expect("args");

    // Assert
    let mounted = |flag: &str| {
        let mounts = args.windows(3).filter(|w| w[0] == flag);
        mounts.map(|w| w[2].strip_prefix("/home/me/").unwrap_or(&w[2]).to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(mounted("--bind"), Vec::<String>::new());
    assert_eq!(
        mounted("--bind-try"),
        [
            ".local/state/oneironautics",
            ".claude",
            ".claude.json",
            ".cache/claude",
            ".pi",
            ".gemini",
            ".config/antigravity",
            ".cache/antigravity",
        ]
    );
    let read_only = [mounted("--ro-bind"), mounted("--ro-bind-try")].concat();
    for withheld in ["broker", ".config/egregore/gh", ".gitconfig", ".config/git", ".ssh", ".cargo/registry", "repo"] {
        assert!(!read_only.iter().any(|path| path.contains(withheld)), "{withheld}: {read_only:?}");
    }
    assert!(read_only.contains(&"/run/user/1000/egregore/agents/issue-7-review-1".to_owned()), "{read_only:?}");
    assert!(mount(&args, "--ro-bind", &copy).is_some());
}

#[test]
fn every_writable_directory_of_a_reviewer_that_is_in_memory_has_a_size_limit() {
    // Setup
    let home = Path::new("/home/me");
    let sandbox = Sandbox::new(host(home));

    // Execute
    let args = sandbox.wrap_reviewer(&ReviewerRoom { copy: &home.join("copy"), board_socket: None }).expect("args");

    // Assert
    let in_memory = |at: &usize| args[*at] == "--tmpfs";
    let limited = |at: usize| args[at - 2] == "--size" && args[at - 1] == "268435456";
    let directories: Vec<usize> = (2..args.len()).filter(in_memory).collect();
    assert_eq!(directories.len(), 4, "{args:?}");
    assert!(directories.into_iter().all(limited), "{args:?}");
}

#[test]
fn worktrees_directory_stays_read_only_with_only_the_servitors_admin_dir_writable_and_locked() {
    // Setup
    let dir = scratch("worktrees-isolation");
    let (checkout, home) = (dir.join("repo"), dir.join("home"));
    let worktree = checkout.join(".agents/worktrees/issue-86");
    let sibling_worktree = checkout.join(".agents/worktrees/issue-85");
    let own_admin = checkout.join(".git/worktrees/issue-86");
    let sibling_admin = checkout.join(".git/worktrees/issue-85");
    write(&checkout.join(".git/config"), "");
    write(&checkout.join(".git/info/exclude"), "");
    write(&own_admin.join("commondir"), "../..\n");
    write(&own_admin.join("gitdir"), &format!("{}\n", worktree.join(".git").display()));
    write(&sibling_admin.join("commondir"), "../..\n");
    write(&sibling_admin.join("gitdir"), &format!("{}\n", sibling_worktree.join(".git").display()));
    write(&worktree.join(".git"), &format!("gitdir: {}\n", own_admin.display()));
    write(&sibling_worktree.join(".git"), &format!("gitdir: {}\n", sibling_admin.display()));
    write(&worktree.join("deep/locked.toml"), "");
    let mut sandbox_host = host(&home);
    sandbox_host.locked.push(".git/info/exclude".to_owned());
    sandbox_host.locked.push(".agents/worktrees/issue-86/deep/locked.toml".to_owned());
    let sandbox = Sandbox::new(sandbox_host);
    let room = AgentRoom { worktree: &worktree, checkout: &checkout, shared_target: None, board_socket: None };

    // Execute
    let args = sandbox.wrap(&room).expect("args");

    // Assert
    let at = |flag, path: &Path| mount(&args, flag, path);
    let worktrees_ro = at("--ro-bind", &checkout.join(".git/worktrees")).expect(".git/worktrees read-only");
    let own_admin_rw = at("--bind", &own_admin).expect("own admin writable");
    assert!(worktrees_ro < own_admin_rw, "{args:?}");
    assert!(at("--bind", &sibling_admin).is_none(), "sibling admin must stay read-only");
    for file in ["commondir", "gitdir", "config.worktree"] {
        let locked = at("--ro-bind", &own_admin.join(file)).expect(file);
        assert!(own_admin_rw < locked, "{file}: {args:?}");
    }
    assert!(own_admin.join("config.worktree").is_file());
    assert!(checkout.join(".git/config.worktree").is_file());
    assert!(at("--ro-bind", &checkout.join(".git/config.worktree")).is_some());
    let info_pin = at("--bind", &checkout.join(".git/info")).expect(".git/info pinned");
    let exclude_ro = at("--ro-bind", &checkout.join(".git/info/exclude")).expect("exclude read-only");
    assert!(info_pin < exclude_ro, "{args:?}");
    let deep_pin = at("--bind", &worktree.join("deep")).expect("deep pinned");
    let deep_ro = at("--ro-bind", &worktree.join("deep/locked.toml")).expect("locked.toml read-only");
    assert!(deep_pin < deep_ro, "{args:?}");
    assert!(at("--bind", &checkout.join(".agents")).is_none(), "read-only checkout parent must not become writable");
    assert!(
        at("--bind", &checkout.join(".agents/worktrees")).is_none(),
        "read-only checkout worktrees parent must not become writable"
    );

    // Even when host.locked is empty, worktree/.git and worktree admin locks stay read-only.
    let minimal = Sandbox::new(SandboxHost { locked: Vec::new(), ..host(&home) });
    let minimal_args = minimal.wrap(&room).expect("minimal args");
    assert!(mount(&minimal_args, "--ro-bind", &worktree.join(".git")).is_some());
    assert!(mount(&minimal_args, "--ro-bind", &own_admin.join("commondir")).is_some());
    assert!(mount(&minimal_args, "--ro-bind", &own_admin.join("config.worktree")).is_some());

    drop(fs::remove_dir_all(&dir));
}

#[test]
fn a_symlinked_worktree_git_pointer_or_admin_config_stops_the_launch() {
    // Setup
    let dir = scratch("symlink-git-lock");
    let (checkout, home) = (dir.join("repo"), dir.join("home"));
    let worktree = checkout.join(".agents/worktrees/issue-86");
    let own_admin = checkout.join(".git/worktrees/issue-86");
    let target = dir.join("outside.txt");
    write(&target, "secret");
    write(&checkout.join(".git/config"), "");
    write(&own_admin.join("commondir"), "../..\n");
    write(&worktree.join(".git"), &format!("gitdir: {}\n", own_admin.display()));
    symlink(&target, own_admin.join("config.worktree")).expect("symlink config.worktree");
    let sandbox = Sandbox::new(host(&home));
    let room = AgentRoom { worktree: &worktree, checkout: &checkout, shared_target: None, board_socket: None };

    // Execute
    let admin_err = sandbox.wrap(&room).expect_err("symlinked config.worktree must fail").to_string();
    fs::remove_file(own_admin.join("config.worktree")).expect("remove link");
    fs::remove_file(worktree.join(".git")).expect("remove .git");
    symlink(&target, worktree.join(".git")).expect("symlink .git");
    let pointer_err = sandbox.wrap(&room).expect_err("symlinked worktree/.git must fail").to_string();

    // Assert
    assert!(admin_err.contains("symbolic link"), "{admin_err}");
    assert!(pointer_err.contains("symbolic link"), "{pointer_err}");
    drop(fs::remove_dir_all(&dir));
}
