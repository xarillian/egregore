//! Builds the bubblewrap command of the one sandbox that every configured archon runs in.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::hash::{BuildHasher as _, RandomState};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::fingerprint::fnv1a_64;
use egregore_contracts::xdg::{BOARD_SOCKET_ENV, MANIFEST_DEFAULTS_ENV, SWARM_SOCKET_ENV};
use egregore_swarm_core::NetworkPolicy;
use serde_json::{Map, Value, json};

use super::{
    Args, HOME_GIT_CONFIG, HOME_PROGRAMS, SandboxHost, guarded_paths, locked_paths, manifest_defaults_file,
    prepare_checkout_git, reject_symlink,
};

/// Harness authentication and extension paths mounted read-only into isolated persistent-agent homes.
const HARNESS_AUTH_READ_ONLY: [&str; 9] = [
    ".claude/.credentials.json",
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
const BASE_ENV_ALLOWLIST: [&str; 8] =
    ["HOME", "PATH", "LANG", "XDG_STATE_HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"];

/// What Herdr's terminals understand. The daemon's own `TERM` describes the terminal that the daemon runs in.
const TERMINAL_TYPE: &str = "xterm-256color";

/// The file in a home directory where Claude Code records the folders that its user trusts and the notices they accepted.
const CLAUDE_STATE: &str = ".claude.json";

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

    /// Records in the archon's own home what Claude Code asks before it takes a wake: that it may work in the archon's
    /// workspace, and the notices that the operator accepted, which `operator_home` holds. Nothing else of the operator's
    /// record reaches the archon.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the operator's record cannot be read, or the archon's cannot be written.
    pub fn record_claude_answers(&self, operator_home: &Path) -> Result<()> {
        let path = self.home().join(CLAUDE_STATE);
        let mut state = own_json(&path)?;
        let state = object_in(&mut state);
        state["hasCompletedOnboarding"] = json!(true);
        for notice in accepted_notices(&operator_home.join(CLAUDE_STATE))? {
            state[notice] = json!(true);
        }
        let projects = object_in(&mut state["projects"]);
        object_in(&mut projects[self.workspace().display().to_string()])["hasTrustDialogAccepted"] = json!(true);
        replace_file(&path, &state.to_string())
    }

    /// Writes `text`, a wake that is too long for a command line, where the archon can read it, and returns the path.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the file cannot be written.
    pub fn write_long_wake(&self, text: &str) -> Result<PathBuf> {
        let path = self.workspace().join("wake.md");
        replace_file(&path, text)?;
        Ok(path)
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

/// Returns the names under which Claude Code recorded in `path` that its user saw or accepted a notice. An absent file and
/// one that is not JSON hold none.
fn accepted_notices(path: &Path) -> Result<Vec<String>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    let recorded: Map<String, Value> = serde_json::from_str(&text).unwrap_or_else(|_not_json| Map::new());
    let is_notice = |name: &str| name.starts_with("hasSeen") || name.contains("Accepted");
    Ok(recorded
        .into_iter()
        .filter(|(name, value)| *value == json!(true) && is_notice(name))
        .map(|(name, _)| name)
        .collect())
}

/// Reads the JSON at `path` in an archon's home, or an empty object when the file is absent or not JSON. The archon can
/// write its home, so a symbolic link there counts as absent: it could name any file of the operator.
fn own_json(path: &Path) -> Result<Value> {
    if !fs::symlink_metadata(path).is_ok_and(|found| found.is_file()) {
        return Ok(json!({}));
    }
    Ok(serde_json::from_str(&fs::read_to_string(path)?).unwrap_or_else(|_not_json| json!({})))
}

/// Returns the object in `value`, which an empty one replaces when it holds anything else.
fn object_in(value: &mut Value) -> &mut Value {
    if !value.is_object() {
        *value = json!({});
    }
    value
}

/// Puts a file with `text` at `path`. It replaces a symbolic link there and does not follow it. Uses a unique sibling
/// temp name so a directory planted by the archon or a concurrent write cannot block replacement.
fn replace_file(path: &Path, text: &str) -> Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".new.{}.{:x}", std::process::id(), RandomState::new().hash_one(path)));
    let new = path.with_file_name(name);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&new)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .and_then(|()| fs::rename(&new, path));
    if written.is_err() {
        drop(fs::remove_file(&new));
    }
    Ok(written?)
}

/// What the sandbox of one archon gives it beside its own folder.
#[derive(Debug, Clone)]
pub struct ArchonRoom<'a> {
    pub agent_name: &'a str,
    pub network: NetworkPolicy,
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

/// Returns a hash of `sandbox`, the command of an archon's sandbox, and `harness`, the command in it. It leaves out the
/// values of the variables that the sandbox takes from the daemon's own environment, so a daemon that was started from
/// another shell gives the same hash.
#[must_use]
pub fn launch_hash(sandbox: &[String], harness: &[String]) -> String {
    let mut hashed = String::new();
    let mut words = sandbox.iter();
    while let Some(word) = words.next() {
        hashed.push_str(word);
        hashed.push('\0');
        if word == "--setenv"
            && let Some(key) = words.next()
        {
            hashed.push_str(key);
            hashed.push('\0');
            if BASE_ENV_ALLOWLIST.contains(&key.as_str()) {
                let _inherited: Option<&String> = words.next();
            }
        }
    }
    for word in harness {
        hashed.push_str(word);
        hashed.push('\0');
    }
    format!("{:016x}", fnv1a_64(hashed.as_bytes()))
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
    // Leave out `--new-session`. It takes the harness off the terminal, so a resize of the terminal never reaches it.
    args.flags(&["--die-with-parent", "--unshare-pid", "--unshare-ipc", "--unshare-uts", "--cap-drop", "ALL"]);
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
    // `bin` holds the `gh` and `glab` that ask the daemon for a token.
    for shared in ["environments", "pi", "bin"] {
        args.mount("--ro-bind-try", &host.state_dir.join(shared));
    }
    // Mount each directory by itself. In a writable parent, the archon could put a link in the place of its home, and
    // the next launch would follow it.
    for dir in [folder.workspace(), folder.sessions()] {
        args.mount("--bind", &dir);
    }

    for relative in HOME_PROGRAMS.into_iter().chain(HOME_GIT_CONFIG) {
        args.home_mount("--ro-bind-try", &host.home, relative);
    }
    for relative in HARNESS_AUTH_READ_ONLY {
        args.home_mount("--ro-bind-try", &host.home, relative);
    }
    // Mount memory.db's parent directory writable so SQLite WAL writes succeed.
    fs::create_dir_all(&host.memory_dir)?;
    args.mount("--bind-try", &host.memory_dir);

    args.socket_directories([Some(host.broker_socket.as_path()), room.board_socket, room.swarm_socket]);
    for path in &host.read_only {
        args.mount("--ro-bind-try", path);
    }
    for path in room.read_only_paths {
        args.mount("--ro-bind-try", path);
    }
    mount_checkouts(&mut args, host, room.checkouts, room.worktrees)?;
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

/// Mounts each of `checkouts` read-only, its `.git` writable over it, `.git/worktrees` read-only with only this
/// archon's worktree admin directories writable, and the machine's `[sandbox] read_only` paths read-only over that.
fn mount_checkouts(args: &mut Args, host: &SandboxHost, checkouts: &[PathBuf], worktrees: &[PathBuf]) -> Result<()> {
    let worktree_refs: Vec<&Path> = worktrees.iter().map(PathBuf::as_path).collect();
    for checkout in checkouts {
        let locked = locked_paths(checkout, &host.locked)?;
        let git_locks = prepare_checkout_git(checkout, &worktree_refs)?;
        args.mount("--ro-bind", checkout);
        args.mount("--bind", &checkout.join(".git"));
        args.mount_checkout_git_locks(&git_locks, &locked);
    }
    Ok(())
}

/// Mounts `worktree` writable, and its guarded paths and its pointer to its git directory read-only over it.
fn mount_worktree(args: &mut Args, worktree: &Path) -> Result<()> {
    let guarded = guarded_paths(worktree)?;
    let dot_git = worktree.join(".git");
    reject_symlink(&dot_git)?;
    args.mount("--bind", worktree);
    args.guard(worktree, &guarded);
    args.mount("--ro-bind", &dot_git);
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
    merged.insert("TERM".to_owned(), TERMINAL_TYPE.to_owned());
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
    use serde_json::{Value, json};

    use super::{ArchonFolder, ArchonRoom, launch_hash};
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
    fn the_hash_of_a_launch_changes_with_its_words_and_not_with_a_variable_of_the_daemons_shell() {
        // Setup
        let hash = |key: &str, value: &str, model: &str| {
            let sandbox = ["bwrap", "--setenv", key, value].map(str::to_owned);
            launch_hash(&sandbox, &["claude", "--model", model].map(str::to_owned))
        };

        // Execute
        let [first, other_shell] = ["C.UTF-8", "en_CA.UTF-8"].map(|lang| hash("LANG", lang, "opus"));
        let other_model = hash("LANG", "C.UTF-8", "sonnet");
        let [one_archon, other_archon] = ["herald", "scribe"].map(|name| hash("EGREGORE_ARCHON", name, "opus"));

        // Assert
        assert_eq!(first, other_shell);
        assert_ne!(first, other_model);
        assert_ne!(one_archon, other_archon);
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
        assert!(!args.iter().any(|a| a == "--new-session"), "the harness must stay on its terminal");
        assert!(args.windows(3).any(|w| w == ["--setenv", "TERM", "xterm-256color"]));
        assert!(!args.iter().any(|a| a.ends_with("/.claude.json")), "the operator's trusted folders stay out");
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
        assert!(local_bin_ro < memory_rw, "memory_dir must be mounted writable after the programs");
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
    fn trusting_the_workspace_keeps_what_the_harness_recorded_and_leaves_a_linked_file_alone() {
        // Setup
        let dir = scratch("trust");
        let [recorded, linked] = ["herald", "smith"].map(|name| ArchonFolder::new(&dir, name));
        for folder in [&recorded, &linked] {
            folder.create().expect("create");
        }
        fs::write(recorded.home().join(".claude.json"), r#"{"numStartups":3,"projects":{"/other":{}}}"#)
            .expect("state");
        let operators = dir.join("operators.json");
        fs::write(&operators, r#"{"secret":"kept"}"#).expect("operator's file");
        std::os::unix::fs::symlink(&operators, linked.home().join(".claude.json")).expect("link");

        // Execute
        for folder in [&recorded, &linked] {
            folder.record_claude_answers(&dir).expect("record");
        }

        // Assert
        let state = |folder: &ArchonFolder| -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(folder.home().join(".claude.json")).expect("read")).expect("JSON")
        };
        let trusted = |folder: &ArchonFolder| {
            state(folder)["projects"][folder.workspace().to_str().expect("path")]["hasTrustDialogAccepted"].clone()
        };
        assert_eq!((trusted(&recorded), trusted(&linked)), (true.into(), true.into()));
        assert_eq!(
            (state(&recorded)["numStartups"].clone(), state(&linked)["secret"].clone()),
            (3.into(), serde_json::Value::Null)
        );
        assert_eq!(fs::read_to_string(&operators).expect("read"), r#"{"secret":"kept"}"#);

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn an_archon_gets_the_notices_that_the_operator_accepted_and_nothing_else_of_their_claude_record() {
        // Setup
        let dir = scratch("notices");
        let folder = ArchonFolder::new(&dir, "herald");
        folder.create().expect("create");
        let record = r#"{"codeModeCaveatsAcceptedV1":true,"hasSeenAutoModeEntryWarning":true,"bypassAccepted":false,
            "autoUpdates":true,"oauthAccount":{"hasSeen":true},"projects":{"/repo":{"hasTrustDialogAccepted":true}}}"#;
        fs::write(dir.join(".claude.json"), record).expect("operator's record");

        // Execute
        folder.record_claude_answers(&dir).expect("record");

        // Assert
        let recorded = fs::read_to_string(folder.home().join(".claude.json")).expect("read");
        let workspace = folder.workspace().display().to_string();
        let expected = json!({
            "hasCompletedOnboarding": true,
            "codeModeCaveatsAcceptedV1": true,
            "hasSeenAutoModeEntryWarning": true,
            "projects": { workspace: { "hasTrustDialogAccepted": true } },
        });
        assert_eq!(serde_json::from_str::<Value>(&recorded).expect("JSON"), expected);

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn an_archon_does_not_start_without_bubblewrap() {
        // Setup
        let dir = scratch("no-bwrap");
        let sandbox = Sandbox::new(SandboxHost { bwrap: None, ..test_host(&dir) });
        let room = ArchonRoom {
            agent_name: "herald",
            network: NetworkPolicy::Host,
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
