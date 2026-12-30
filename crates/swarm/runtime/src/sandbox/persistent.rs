//! Builds the bubblewrap command of the one sandbox that every configured archon runs in.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::xdg::{BOARD_SOCKET_ENV, MANIFEST_DEFAULTS_ENV, SWARM_SOCKET_ENV};
use egregore_swarm_core::NetworkPolicy;

use super::{Args, HOME_READ_ONLY, SandboxHost, guarded_paths, locked_paths, manifest_defaults_file};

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

/// Directories that `agy` keeps its sign-in, history, and projects in. An environment links to them, and `agy` does not
/// start when these links lead nowhere.
const ANTIGRAVITY_STATE: [&str; 2] = [".gemini/antigravity-cli", ".gemini/config/projects"];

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

/// The folder that holds everything one archon keeps between turns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonFolder(PathBuf);

impl ArchonFolder {
    /// Returns the folder of the archon called `name` in egregore's state directory `state_dir`.
    #[must_use]
    pub fn new(state_dir: &Path, name: &str) -> Self {
        Self(state_dir.join("archons").join(name))
    }

    /// Returns the home directory the archon sees instead of the operator's.
    #[must_use]
    pub fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    /// Returns the directory the archon starts in.
    #[must_use]
    pub fn workspace(&self) -> PathBuf {
        self.0.join("workspace")
    }

    /// Returns where the archon's harness keeps its sessions, when it takes a directory for them.
    #[must_use]
    pub fn sessions(&self) -> PathBuf {
        self.0.join("sessions")
    }

    /// Returns the directory that holds the archon's git worktrees.
    #[must_use]
    pub fn worktrees(&self) -> PathBuf {
        self.0.join("worktrees")
    }

    /// Creates each directory that is missing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when a directory cannot be created, and [`Error::Config`] when one is a symbolic link.
    pub fn create(&self) -> Result<()> {
        for dir in [self.home(), self.workspace(), self.sessions(), self.worktrees()] {
            // Bubblewrap follows a link outside the sandbox, so a planted one would mount whatever it points at.
            if dir.is_symlink() {
                let dir = dir.display();
                return Err(Error::Config(format!("{dir} is a symbolic link, so the archon cannot start. Remove it")));
            }
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}

/// Whether a sandbox reaches what egregore's agents share: the socket that hands out forge credentials, the `gh` and
/// `glab` that ask it, and the folder of `memory.db`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedAccess {
    Mounted,
    /// For an agent that reads untrusted files and must not act for the operator.
    Hidden,
}

/// What the sandbox of one archon gives it beside its own folder.
#[derive(Debug, Clone)]
pub struct ArchonRoom<'a> {
    pub agent_name: &'a str,
    pub network: NetworkPolicy,
    pub shared_access: SharedAccess,
    /// Additional host files or directories (such as repository checkouts) mounted read-only inside the sandbox.
    pub read_only_paths: &'a [PathBuf],
    /// The main checkout of each project the archon may change, mounted read-only around its writable `.git`.
    pub checkouts: &'a [PathBuf],
    /// The archon's git worktrees of those projects. A worktree that is not listed stays read-only.
    pub worktrees: &'a [PathBuf],
    pub board_socket: Option<&'a Path>,
    pub swarm_socket: Option<&'a Path>,
    /// Explicit environment variables passed through `--setenv` after `--clearenv`.
    pub env_allowlist: BTreeMap<String, String>,
}

/// Builds the full sandbox wrapper prefix (`bwrap ... --`).
pub(super) fn build_archon_command(host: &SandboxHost, room: &ArchonRoom<'_>) -> Result<Vec<String>> {
    let bwrap = host.bwrap.as_ref().ok_or_else(|| {
        Error::Config("archons run in bubblewrap, and `bwrap` is not on PATH. Install bubblewrap".to_owned())
    })?;
    let mut command = vec![bwrap.display().to_string()];
    command.extend(bwrap_archon_args(host, room)?);
    Ok(command)
}

fn bwrap_archon_args(host: &SandboxHost, room: &ArchonRoom<'_>) -> Result<Vec<String>> {
    let folder = ArchonFolder::new(&host.state_dir, room.agent_name);
    folder.create()?;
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

    args.mount_at("--bind", &folder.home(), &host.home);
    // Create these inside the sandbox. An archon can write its home, and a link planted there would send a `mkdir` on the
    // host elsewhere.
    for relative in ANTIGRAVITY_STATE {
        args.at("--dir", &host.home.join(relative));
    }
    for shared in ["environments", "pi"] {
        args.mount("--ro-bind-try", &host.state_dir.join(shared));
    }
    // Mount each directory by itself. In a writable parent, the archon could put a link in the place of its home, and
    // the next launch would follow it.
    for dir in [folder.workspace(), folder.sessions()] {
        args.mount("--bind", &dir);
    }

    for relative in HOME_READ_ONLY {
        args.home_mount("--ro-bind-try", &host.home, relative);
    }
    for relative in HARNESS_AUTH_READ_ONLY {
        args.home_mount("--ro-bind-try", &host.home, relative);
    }
    if room.shared_access == SharedAccess::Mounted {
        // `bin` holds the `gh` and `glab` that ask the daemon for a token.
        args.mount("--ro-bind-try", &host.state_dir.join("bin"));
        // Mount memory.db's parent directory writable so SQLite WAL writes succeed.
        fs::create_dir_all(&host.memory_dir)?;
        args.mount("--bind-try", &host.memory_dir);
        args.socket_directories([Some(host.broker_socket.as_path())]);
    }

    args.socket_directories([room.board_socket, room.swarm_socket]);
    for path in &host.read_only {
        args.mount("--ro-bind-try", path);
    }
    for path in room.read_only_paths {
        args.mount("--ro-bind-try", path);
    }
    mount_checkouts(&mut args, host, room.checkouts)?;
    // Keep a worktree made after this launch read-only, since nothing mounts its guarded files.
    args.mount("--ro-bind", &folder.worktrees());
    for worktree in room.worktrees {
        mount_worktree(&mut args, worktree)?;
    }
    for path in &host.masked {
        args.mount_at("--ro-bind", Path::new("/dev/null"), path);
    }
    args.at("--chdir", &folder.workspace());
    args.flags(&["--"]);
    Ok(args.0)
}

/// Mounts each of `checkouts` read-only, its `.git` writable over it, and the machine's `[sandbox] read_only` paths
/// read-only over that.
fn mount_checkouts(args: &mut Args, host: &SandboxHost, checkouts: &[PathBuf]) -> Result<()> {
    for checkout in checkouts {
        args.mount("--ro-bind", checkout);
        args.mount("--bind", &checkout.join(".git"));
        for path in locked_paths(checkout, &host.locked)? {
            args.mount("--ro-bind", &path);
        }
    }
    Ok(())
}

/// Mounts `worktree` writable, and its guarded paths and its pointer to its git directory read-only over it.
fn mount_worktree(args: &mut Args, worktree: &Path) -> Result<()> {
    let guarded = guarded_paths(worktree)?;
    args.mount("--bind", worktree);
    args.guard(worktree, &guarded);
    args.mount("--ro-bind", &worktree.join(".git"));
    Ok(())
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
    let defaults = manifest_defaults_file(&host.state_dir).display().to_string();
    merged.insert(MANIFEST_DEFAULTS_ENV.to_owned(), defaults);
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

    use egregore_swarm_core::NetworkPolicy;

    use super::{ArchonFolder, ArchonRoom, SharedAccess};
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
            slice_shares: crate::agent_slice::Shares::default(),
            memory_dir: home.join(".local/state/oneironautics"),
            runtime_dir: Some(PathBuf::from("/run/user/1000")),
            state_dir: home.join(".local/state/egregore"),
            broker_socket: PathBuf::from("/run/user/1000/egregore/broker/broker.sock"),
            read_only: vec![home.join("dotfiles/AGENTS.md")],
            writable: Vec::new(),
            locked: Vec::new(),
            masked: vec![home.join(".local/bin/herdr-core")],
            home,
        }
    }

    #[test]
    fn an_archon_has_its_own_home_a_writable_memory_directory_and_a_cleared_environment() {
        // Setup
        let dir = scratch("workspace");
        let host = test_host(&dir);
        let sandbox = Sandbox::new(host.clone());
        let workspace = host.state_dir.join("archons/herald/workspace");
        let board = PathBuf::from("/run/user/1000/egregore/agents/herald/board.sock");
        let swarm = PathBuf::from("/run/user/1000/egregore/agents/herald/swarm.sock");
        let repo_mount = dir.join("repo-checkout");
        let room = ArchonRoom {
            agent_name: "herald",
            network: NetworkPolicy::None,
            shared_access: SharedAccess::Mounted,
            read_only_paths: std::slice::from_ref(&repo_mount),
            checkouts: &[],
            worktrees: &[],
            board_socket: Some(&board),
            swarm_socket: Some(&swarm),
            env_allowlist: BTreeMap::from([("CUSTOM_FLAG".to_owned(), "1".to_owned())]),
        };

        // Execute
        let args = sandbox.wrap_archon(&room).expect("wrap");

        // Assert
        assert_eq!(args[0], "/usr/bin/bwrap");
        assert!(args.iter().any(|a| a == "--new-session"));
        assert!(args.iter().any(|a| a == "--unshare-net"));
        assert!(args.iter().any(|a| a == "--clearenv"));
        assert!(args.windows(3).any(|w| w == ["--setenv", "CUSTOM_FLAG", "1"]));
        assert!(args.windows(3).any(|w| w == ["--setenv", "EGREGORE_BOARD_SOCKET", board.to_str().expect("board")]));
        assert!(args.windows(3).any(|w| w == ["--setenv", "EGREGORE_SWARM_SOCKET", swarm.to_str().expect("swarm")]));
        let defaults = host.state_dir.join("environments/manifest_defaults.toml").display().to_string();
        assert!(args.windows(3).any(|w| w == ["--setenv", "EGREGORE_MANIFEST_DEFAULTS", defaults.as_str()]));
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
        let sockets = "/run/user/1000/egregore/agents/herald";
        assert_eq!(args.windows(3).filter(|w| *w == ["--ro-bind-try", sockets, sockets]).count(), 1);
        assert!(args.windows(3).any(|w| {
            let s = repo_mount.to_str().expect("repo");
            w == ["--ro-bind-try", s, s]
        }));
        assert_eq!(args.last().map(String::as_str), Some("--"));

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn later_mounts_leave_only_the_git_directory_and_the_known_worktrees_writable() {
        // Setup
        let dir = scratch("mount-order");
        let host = SandboxHost { locked: vec![".git/config".to_owned()], ..test_host(&dir) };
        let checkout = dir.join("app");
        let folder = ArchonFolder::new(&host.state_dir, "herald");
        let worktree = folder.worktrees().join("acme__app/fix");
        fs::create_dir_all(checkout.join(".git")).expect("git");
        fs::write(checkout.join(".git/config"), "").expect("config");
        fs::create_dir_all(worktree.join(".agents")).expect("worktree");
        fs::write(worktree.join(".agents/guardrails"), ".agents/guardrails\n").expect("guardrails");
        fs::write(worktree.join(".git"), "gitdir: elsewhere\n").expect("pointer");
        let sandbox = Sandbox::new(host.clone());
        let room = ArchonRoom {
            agent_name: "herald",
            network: NetworkPolicy::Host,
            shared_access: SharedAccess::Mounted,
            read_only_paths: std::slice::from_ref(&checkout),
            checkouts: std::slice::from_ref(&checkout),
            worktrees: std::slice::from_ref(&worktree),
            board_socket: None,
            swarm_socket: None,
            env_allowlist: BTreeMap::new(),
        };

        // Execute
        let args = sandbox.wrap_archon(&room).expect("wrap");

        // Assert
        let last = |flag: &str, path: &Path| {
            let path = path.display().to_string();
            args.windows(3).rposition(|w| w == [flag, path.as_str(), path.as_str()]).expect(&path)
        };
        let order = [
            last("--ro-bind-try", &checkout),
            last("--ro-bind", &checkout),
            last("--bind", &checkout.join(".git")),
            last("--ro-bind", &checkout.join(".git/config")),
            last("--ro-bind", &folder.worktrees()),
            last("--bind", &worktree),
            last("--bind", &worktree.join(".agents")),
            last("--ro-bind", &worktree.join(".agents/guardrails")),
            last("--ro-bind", &worktree.join(".git")),
        ];
        assert!(order.is_sorted(), "{order:?} in {args:?}");
        assert!(!args.iter().any(|arg| arg == "--unshare-net"));

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn an_archons_folder_holds_a_directory_for_each_thing_it_keeps() {
        // Setup
        let dir = scratch("folder");

        // Execute
        ArchonFolder::new(&dir, "herald").create().expect("create");

        // Assert
        let entries = fs::read_dir(dir.join("archons/herald")).expect("folder");
        let mut names: Vec<_> = entries.map(|entry| entry.expect("entry").file_name()).collect();
        names.sort();
        assert_eq!(names, ["home", "sessions", "workspace", "worktrees"]);

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn an_agent_without_shared_access_sees_neither_the_credential_socket_nor_the_memory_folder() {
        // Setup
        let dir = scratch("no-shared-access");
        let host = test_host(&dir);
        let sandbox = Sandbox::new(host.clone());
        let broker = PathBuf::from("/run/user/1000/egregore/broker");
        let shared = [host.state_dir.join("bin"), host.memory_dir.clone(), broker];
        let args_with = |shared_access| {
            let room = ArchonRoom {
                agent_name: "setup.agent",
                network: NetworkPolicy::Host,
                shared_access,
                read_only_paths: &[],
                checkouts: &[],
                worktrees: &[],
                board_socket: None,
                swarm_socket: None,
                env_allowlist: BTreeMap::new(),
            };
            sandbox.wrap_archon(&room).expect("wrap")
        };
        let is_mounted = |args: &[String], path: &PathBuf| args.contains(&path.display().to_string());

        // Execute
        let [mounted, hidden] = [SharedAccess::Mounted, SharedAccess::Hidden].map(args_with);

        // Assert
        for path in &shared {
            assert!(is_mounted(&mounted, path), "{}", path.display());
            assert!(!is_mounted(&hidden, path), "{}", path.display());
        }
    }

    #[test]
    fn an_archon_does_not_start_without_bubblewrap() {
        // Setup
        let dir = scratch("no-bwrap");
        let sandbox = Sandbox::new(SandboxHost { bwrap: None, ..test_host(&dir) });
        let room = ArchonRoom {
            agent_name: "herald",
            network: NetworkPolicy::Host,
            shared_access: SharedAccess::Mounted,
            read_only_paths: &[],
            checkouts: &[],
            worktrees: &[],
            board_socket: None,
            swarm_socket: None,
            env_allowlist: BTreeMap::new(),
        };

        // Execute
        let refused = sandbox.wrap_archon(&room).expect_err("no bwrap").to_string();

        // Assert
        assert!(refused.contains("Install bubblewrap"), "{refused}");

        drop(fs::remove_dir_all(&dir));
    }
}
