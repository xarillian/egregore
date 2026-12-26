//! Hardened bubblewrap and cgroup v2 command builders for persistent agent sandbox profiles
//! (`AgentWorkspace`, `ReadOnly`, and `Unsandboxed`).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::xdg::{BOARD_SOCKET_ENV, SWARM_SOCKET_ENV};
use egregore_swarm_core::{NetworkPolicy, SandboxProfile};

use super::{Args, HOME_READ_ONLY, SandboxHost};

/// Harness authentication and extension paths mounted read-only into isolated persistent-agent homes.
const HARNESS_AUTH_READ_ONLY: [&str; 10] = [
    ".claude/.credentials.json",
    ".claude.json",
    ".pi/agent/auth.json",
    ".pi/agent/models.json",
    ".pi/agent/settings.json",
    ".pi/agent/extensions",
    ".pi/agent/packages",
    ".gemini/oauth_creds.json",
    ".gemini/google_accounts.json",
    ".config/antigravity",
];

/// Host environment variables forwarded into a `--clearenv` sandbox when set.
const BASE_ENV_ALLOWLIST: [&str; 9] = [
    "HOME",
    "PATH",
    "LANG",
    "TERM",
    "XDG_STATE_HOME",
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
];

/// Optional cgroup v2 limits applied through `systemd-run --user --scope`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceLimits {
    pub memory_max: Option<String>,
    pub tasks_max: Option<u32>,
    pub cpu_quota: Option<String>,
}

impl ResourceLimits {
    /// Returns whether no resource limit is set.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.memory_max.is_none() && self.tasks_max.is_none() && self.cpu_quota.is_none()
    }
}

/// Runtime room configuration for launching one persistent agent.
#[derive(Debug, Clone)]
pub struct ArchonRoom<'a> {
    pub agent_name: &'a str,
    pub profile: SandboxProfile,
    pub network: NetworkPolicy,
    pub cwd: &'a Path,
    /// Optional read-only source directory exposed via `--overlay-src` + `--tmp-overlay` in `ReadOnly` mode.
    pub overlay_source: Option<&'a Path>,
    /// Additional host files or directories (such as repository checkouts) mounted read-only inside the sandbox.
    pub read_only_paths: &'a [PathBuf],
    pub board_socket: Option<&'a Path>,
    pub swarm_socket: Option<&'a Path>,
    /// Explicit environment variables passed through `--setenv` after `--clearenv`.
    pub env_allowlist: BTreeMap<String, String>,
    pub limits: ResourceLimits,
}

/// Builds the full sandbox wrapper prefix (optional `systemd-run`, then `bwrap ... --`).
pub(super) fn build_archon_command(host: &SandboxHost, room: &ArchonRoom<'_>) -> Result<Vec<String>> {
    let mut command = systemd_prefix(host, &room.limits);
    match room.profile {
        SandboxProfile::Unsandboxed => Ok(command),
        SandboxProfile::Worktree => Err(Error::Config(
            "persistent agent sandbox builder does not wrap `worktree` profiles; use `Sandbox::wrap`".to_owned(),
        )),
        SandboxProfile::Workspace | SandboxProfile::ReadOnly => {
            let bwrap = host.bwrap.as_ref().ok_or_else(|| {
                Error::Config(
                    "sandboxed persistent agents run in bubblewrap, and `bwrap` is not on PATH. Install bubblewrap"
                        .to_owned(),
                )
            })?;
            command.push(bwrap.display().to_string());
            command.extend(bwrap_archon_args(host, room)?);
            Ok(command)
        }
    }
}

fn systemd_prefix(host: &SandboxHost, limits: &ResourceLimits) -> Vec<String> {
    if limits.is_empty() {
        return Vec::new();
    }
    let Some(systemd_run) = &host.systemd_run else {
        return Vec::new();
    };
    let mut prefix = vec![systemd_run.display().to_string(), "--user".to_owned(), "--scope".to_owned()];
    if let Some(mem) = &limits.memory_max {
        prefix.extend(["-p".to_owned(), format!("MemoryMax={mem}")]);
    }
    if let Some(tasks) = limits.tasks_max {
        prefix.extend(["-p".to_owned(), format!("TasksMax={tasks}")]);
    }
    if let Some(cpu) = &limits.cpu_quota {
        prefix.extend(["-p".to_owned(), format!("CPUQuota={cpu}")]);
    }
    prefix.push("--".to_owned());
    prefix
}

fn bwrap_archon_args(host: &SandboxHost, room: &ArchonRoom<'_>) -> Result<Vec<String>> {
    let mut args = Args::default();
    args.flags(&[
        "--new-session",
        "--die-with-parent",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--cap-drop",
        "ALL",
    ]);
    if room.network == NetworkPolicy::None {
        args.flags(&["--unshare-net"]);
    }
    args.flags(&["--clearenv"]);
    apply_env_allowlist(&mut args, host, room);

    args.system();
    args.mount("--ro-bind", Path::new("/etc"));
    args.mount("--ro-bind-try", Path::new("/run/systemd/resolve"));
    args.flags(&["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
    if let Some(runtime_dir) = &host.runtime_dir {
        args.at("--tmpfs", runtime_dir);
    }

    match room.profile {
        SandboxProfile::Workspace => {
            let agent_root = host.state_dir.join("archons").join(room.agent_name);
            let agent_home = agent_root.join("home");
            let workspace = agent_root.join("workspace");
            fs::create_dir_all(&agent_home)?;
            fs::create_dir_all(&workspace)?;
            args.mount_at("--bind", &agent_home, &host.home);
            args.mount("--ro-bind-try", &host.state_dir.join("environments"));
            args.mount("--ro-bind-try", &host.state_dir.join("pi"));
            args.mount("--bind", &agent_root);
        }
        SandboxProfile::ReadOnly => {
            args.at("--tmpfs", &host.home);
            args.mount("--ro-bind-try", &host.state_dir.join("environments"));
            args.mount("--ro-bind-try", &host.state_dir.join("pi"));
            if let Some(source) = room.overlay_source {
                args.at("--overlay-src", source);
                args.at("--tmp-overlay", room.cwd);
            } else if room.cwd != Path::new("/tmp") && room.cwd != host.home {
                // Mount `cwd` read-only even when it lies beneath `$HOME` or `/tmp`, because `--tmpfs`
                // above replaces both roots with empty directories and `--chdir` would otherwise fail.
                args.mount("--ro-bind-try", room.cwd);
            }
        }
        SandboxProfile::Worktree | SandboxProfile::Unsandboxed => {}
    }

    for relative in HOME_READ_ONLY {
        args.home_mount("--ro-bind-try", &host.home, relative);
    }
    for relative in HARNESS_AUTH_READ_ONLY {
        args.home_mount("--ro-bind-try", &host.home, relative);
    }
    // Mount memory.db's parent directory writable so SQLite WAL writes succeed.
    fs::create_dir_all(&host.memory_dir)?;
    args.mount("--bind-try", &host.memory_dir);

    args.mount("--ro-bind-try", &host.broker_socket);
    if let Some(socket) = room.board_socket {
        args.mount("--ro-bind-try", socket);
    }
    if let Some(socket) = room.swarm_socket {
        args.mount("--ro-bind-try", socket);
    }
    for path in &host.read_only {
        args.mount("--ro-bind-try", path);
    }
    for path in room.read_only_paths {
        args.mount("--ro-bind-try", path);
    }
    for path in &host.masked {
        args.mount_at("--ro-bind", Path::new("/dev/null"), path);
    }
    args.at("--chdir", room.cwd);
    args.flags(&["--"]);
    Ok(args.0)
}

fn apply_env_allowlist(args: &mut Args, host: &SandboxHost, room: &ArchonRoom<'_>) {
    let mut merged = BTreeMap::new();
    for key in BASE_ENV_ALLOWLIST {
        if let Ok(value) = env::var(key)
            && !value.is_empty()
        {
            merged.insert(key.to_owned(), value);
        }
    }
    merged.insert("HOME".to_owned(), host.home.display().to_string());
    if let Some(runtime_dir) = &host.runtime_dir {
        merged.insert("XDG_RUNTIME_DIR".to_owned(), runtime_dir.display().to_string());
    }
    if let Some(socket) = room.board_socket {
        merged.insert(BOARD_SOCKET_ENV.to_owned(), socket.display().to_string());
    }
    if let Some(socket) = room.swarm_socket {
        merged.insert(SWARM_SOCKET_ENV.to_owned(), socket.display().to_string());
    }
    for (key, value) in &room.env_allowlist {
        merged.insert(key.clone(), value.clone());
    }
    for (key, value) in merged {
        args.0.extend(["--setenv".to_owned(), key, value]);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    use egregore_swarm_core::{NetworkPolicy, SandboxProfile};

    use super::{ArchonRoom, ResourceLimits};
    use crate::sandbox::{Sandbox, SandboxHost};

    fn scratch(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-persistent-sandbox-{label}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn test_host(root: &Path) -> SandboxHost {
        let home = root.join("home");
        SandboxHost {
            bwrap: Some(PathBuf::from("/usr/bin/bwrap")),
            systemd_run: Some(PathBuf::from("/usr/sbin/systemd-run")),
            memory_dir: home.join(".local/state/oneironautics"),
            runtime_dir: Some(PathBuf::from("/run/user/1000")),
            state_dir: home.join(".local/state/egregore"),
            broker_socket: PathBuf::from("/run/user/1000/egregore/broker.sock"),
            read_only: vec![home.join("dotfiles/AGENTS.md")],
            writable: Vec::new(),
            locked: Vec::new(),
            masked: vec![home.join(".local/bin/herdr-core")],
            home,
        }
    }

    #[test]
    fn workspace_isolates_home_mounts_memory_writable_and_clears_env() {
        // Setup
        let dir = scratch("workspace");
        let host = test_host(&dir);
        let sandbox = Sandbox::new(host.clone());
        let workspace = host.state_dir.join("archons/herald/workspace");
        let board = PathBuf::from("/run/user/1000/egregore/agents/herald.sock");
        let swarm = PathBuf::from("/run/user/1000/egregore/agents/herald.swarm.sock");
        let repo_mount = dir.join("repo-checkout");
        let room = ArchonRoom {
            agent_name: "herald",
            profile: SandboxProfile::Workspace,
            network: NetworkPolicy::None,
            cwd: &workspace,
            overlay_source: None,
            read_only_paths: std::slice::from_ref(&repo_mount),
            board_socket: Some(&board),
            swarm_socket: Some(&swarm),
            env_allowlist: BTreeMap::from([("CUSTOM_FLAG".to_owned(), "1".to_owned())]),
            limits: ResourceLimits {
                memory_max: Some("2G".to_owned()),
                tasks_max: Some(128),
                cpu_quota: Some("100%".to_owned()),
            },
        };

        // Execute
        let args = sandbox.wrap_archon(&room).expect("wrap");

        // Assert
        assert_eq!(
            &args[..10],
            [
                "/usr/sbin/systemd-run",
                "--user",
                "--scope",
                "-p",
                "MemoryMax=2G",
                "-p",
                "TasksMax=128",
                "-p",
                "CPUQuota=100%",
                "--",
            ]
        );
        assert_eq!(args[10], "/usr/bin/bwrap");
        assert!(args.iter().any(|a| a == "--new-session"));
        assert!(args.iter().any(|a| a == "--unshare-net"));
        assert!(args.iter().any(|a| a == "--clearenv"));
        assert!(args.windows(3).any(|w| w == ["--setenv", "CUSTOM_FLAG", "1"]));
        assert!(args.windows(3).any(|w| w == ["--setenv", "EGREGORE_BOARD_SOCKET", board.to_str().expect("board")]));
        assert!(args.windows(3).any(|w| w == ["--setenv", "EGREGORE_SWARM_SOCKET", swarm.to_str().expect("swarm")]));
        let agent_home = host.state_dir.join("archons/herald/home");
        assert!(agent_home.is_dir());
        assert!(workspace.is_dir());
        assert!(
            args.windows(3).any(|w| w == ["--bind", agent_home.to_str().expect("ah"), host.home.to_str().expect("h")])
        );
        let local_bin_ro = args
            .windows(3)
            .position(|w| w[0] == "--ro-bind-try" && w[1] == host.home.join(".local/bin").display().to_string())
            .expect(".local/bin RO");
        let memory_rw = args
            .windows(3)
            .position(|w| w[0] == "--bind-try" && w[1] == host.memory_dir.display().to_string())
            .expect("memory_dir RW");
        assert!(local_bin_ro < memory_rw, "memory_dir must be mounted writable after HOME_READ_ONLY");
        assert!(
            !args.iter().any(|a| a.ends_with("/.agents")),
            "~/.agents should not be mounted into persistent sandboxes"
        );
        assert!(
            !args
                .windows(3)
                .any(|w| w
                    == ["--ro-bind-try", host.state_dir.to_str().expect("s"), host.state_dir.to_str().expect("s")]),
            "whole state_dir must not be mounted RO (would expose sibling agent homes)"
        );
        assert!(args.windows(3).any(|w| {
            let env_dir = host.state_dir.join("environments");
            let s = env_dir.to_str().expect("env");
            w == ["--ro-bind-try", s, s]
        }));
        assert!(args.windows(3).any(|w| {
            let models = host.home.join(".pi/agent/models.json");
            let s = models.to_str().expect("models");
            w == ["--ro-bind-try", s, s]
        }));
        assert!(args.windows(3).any(|w| {
            let settings = host.home.join(".pi/agent/settings.json");
            let s = settings.to_str().expect("settings");
            w == ["--ro-bind-try", s, s]
        }));
        assert!(
            args.windows(3).any(|w| w == ["--ro-bind-try", board.to_str().expect("b"), board.to_str().expect("b")])
        );
        assert!(
            args.windows(3).any(|w| w == ["--ro-bind-try", swarm.to_str().expect("s"), swarm.to_str().expect("s")])
        );
        assert!(args.windows(3).any(|w| {
            let s = repo_mount.to_str().expect("repo");
            w == ["--ro-bind-try", s, s]
        }));
        assert_eq!(args.last().map(String::as_str), Some("--"));

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn readonly_profile_uses_tmpfs_home_optional_overlay_and_host_network_when_requested() {
        // Setup
        let dir = scratch("readonly");
        let host = test_host(&dir);
        let sandbox = Sandbox::new(host);
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).expect("repo");
        let room = ArchonRoom {
            agent_name: "gardener",
            profile: SandboxProfile::ReadOnly,
            network: NetworkPolicy::Host,
            cwd: &repo,
            overlay_source: Some(&repo),
            read_only_paths: &[],
            board_socket: None,
            swarm_socket: None,
            env_allowlist: BTreeMap::new(),
            limits: ResourceLimits::default(),
        };

        // Execute
        let args = sandbox.wrap_archon(&room).expect("wrap");

        // Assert
        assert_eq!(args[0], "/usr/bin/bwrap");
        assert!(!args.iter().any(|a| a == "--unshare-net"));
        assert!(args.windows(2).any(|w| w == ["--overlay-src", repo.to_str().expect("repo")]));
        assert!(args.windows(2).any(|w| w == ["--tmp-overlay", repo.to_str().expect("repo")]));
        assert!(!args.iter().any(|a| a == "EGREGORE_SWARM_SOCKET"));

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn unsandboxed_profile_returns_empty_wrapper_and_worktree_is_rejected() {
        // Setup
        let dir = scratch("unsandboxed");
        let sandbox = Sandbox::new(test_host(&dir));
        let unsandboxed = ArchonRoom {
            agent_name: "aeon",
            profile: SandboxProfile::Unsandboxed,
            network: NetworkPolicy::Host,
            cwd: &dir,
            overlay_source: None,
            read_only_paths: &[],
            board_socket: None,
            swarm_socket: None,
            env_allowlist: BTreeMap::new(),
            limits: ResourceLimits::default(),
        };
        let worktree = ArchonRoom { profile: SandboxProfile::Worktree, ..unsandboxed.clone() };

        // Execute
        let unsandboxed_args = sandbox.wrap_archon(&unsandboxed).expect("unsandboxed");
        let worktree_err = sandbox.wrap_archon(&worktree);

        // Assert
        assert!(unsandboxed_args.is_empty());
        assert!(worktree_err.is_err());
        assert!(ResourceLimits::default().is_empty());
        assert!(!ResourceLimits { memory_max: Some("1G".to_owned()), ..ResourceLimits::default() }.is_empty());
        assert!(!ResourceLimits { tasks_max: Some(32), ..ResourceLimits::default() }.is_empty());
        assert!(!ResourceLimits { cpu_quota: Some("50%".to_owned()), ..ResourceLimits::default() }.is_empty());

        let ro_no_overlay = ArchonRoom {
            profile: SandboxProfile::ReadOnly,
            cwd: Path::new("/srv/egregore-readonly-test"),
            overlay_source: None,
            ..unsandboxed.clone()
        };
        let ro_tmp = ArchonRoom { profile: SandboxProfile::ReadOnly, cwd: Path::new("/tmp"), ..unsandboxed.clone() };
        let host_home = test_host(&dir).home;
        let ro_home = ArchonRoom { profile: SandboxProfile::ReadOnly, cwd: &host_home, ..unsandboxed };
        let ro_args = sandbox.wrap_archon(&ro_no_overlay).expect("ro");
        let ro_tmp_args = sandbox.wrap_archon(&ro_tmp).expect("ro tmp");
        let ro_home_args = sandbox.wrap_archon(&ro_home).expect("ro home");
        assert!(
            ro_args
                .windows(3)
                .any(|w| w == ["--ro-bind-try", "/srv/egregore-readonly-test", "/srv/egregore-readonly-test"])
        );
        assert!(
            !ro_tmp_args.windows(3).any(|w| w == ["--ro-bind-try", "/tmp", "/tmp"]),
            "/tmp is already a fresh tmpfs and must not be host-mounted"
        );
        let home_str = host_home.display().to_string();
        assert!(
            !ro_home_args.windows(3).any(|w| w == ["--ro-bind-try", &home_str, &home_str]),
            "$HOME is already a fresh tmpfs and must not be host-mounted"
        );

        drop(fs::remove_dir_all(&dir));
    }
}
