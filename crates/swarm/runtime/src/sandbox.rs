//! Runs a servitor inside bubblewrap, so the approval process is enforced by the kernel rather than asked of the agent.
//!
//! Inside the sandbox an agent can write its worktree, the shared cargo target, its harness's own state, and the cargo
//! caches. The paths `.agents/guardrails` lists stay read-only. A change the operator
//! approves reaches them through [`apply_approved`], which the daemon runs outside the sandbox. Of the
//! daemon's sockets only the credential broker and the agent's own board socket are mounted, so the agent cannot reach
//! `divining.sock`, `egregore.db`, or Herdr, whose `hc exec` would run commands outside the sandbox.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::iter;
use std::path::{Path, PathBuf};

use egregore_config::DaemonConfig;
use egregore_config::templates::machine_templates_dir;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::guardrails::{covers, listed_patterns};
use egregore_contracts::xdg::MANIFEST_DEFAULTS_ENV;

use crate::agent_slice::{self, AGENTS_SLICE, Agent, BASH_ENV, CARGO_BUILD_JOBS, Limits, Shares, install_bash_env};
use crate::xdg_path;

mod approved;
pub(crate) mod mounts;
mod persistent;
mod reviewer;

pub use approved::{Applied, ApprovedChange, FileMode, NewContent, apply_approved};
pub(crate) use approved::{Held, read_beneath};
pub use persistent::{ArchonFolder, ArchonRoom, launch_hash};
pub use reviewer::ReviewerRoom;

/// The variables Herdr sets in each terminal it starts.
const HERDR_ENV: [&str; 3] = ["HC_TERMINAL_ID", "HC_TERMINAL_SOCKET", "HC_SCOPE"];
/// Directories a guardrail walk never descends into: git's own data and build output.
const UNWALKED: [&str; 3] = [".git", "target", "node_modules"];
/// Top-level directories that are symlinks into `/usr` on merged-usr systems and real directories elsewhere.
const SYSTEM_ROOTS: [&str; 4] = ["/bin", "/sbin", "/lib", "/lib64"];
/// Paths under the home directory that hold the programs of a harness and its tools, which an agent only reads.
const HOME_PROGRAMS: [&str; 4] = [".local/bin", ".local/share/claude", ".cargo/bin", ".rustup"];
/// Paths under the home directory that git and SSH read.
const HOME_GIT_CONFIG: [&str; 4] = [".config/git", ".ssh/known_hosts", ".ssh/config", ".gitconfig"];
/// Paths under the home directory that a harness writes: sessions, sign-in, and caches.
const HARNESS_STATE: [&str; 7] =
    [".claude", ".claude.json", ".cache/claude", ".pi", ".gemini", ".config/antigravity", ".cache/antigravity"];
/// Paths under the home directory that a servitor's tools write: its `gh` config and the cargo caches.
const SERVITOR_TOOL_STATE: [&str; 3] = [".config/egregore/gh", ".cargo/registry", ".cargo/git"];

/// Harness configuration directories whose symlinks point at files the sandbox must also see, such as an `AGENTS.md`
/// kept in a dotfiles repository.
const LINKED_CONFIG: [&str; 4] = [".claude", ".pi/agent", ".gemini", ".config/antigravity"];

/// What the host offers every sandbox: the `bwrap` binary, the home directory, egregore's runtime and state
/// directories, the sockets an agent may use, and any other paths to mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxHost {
    /// `bwrap` on `PATH`, absent when bubblewrap is not installed.
    pub bwrap: Option<PathBuf>,
    /// The `systemd-run` that starts each agent in its scope in [`AGENTS_SLICE`], or `None` when agents run without
    /// CPU and memory limits. [`agent_slice::probe`] finds it.
    pub systemd_run: Option<PathBuf>,
    /// The shares of the machine that all agents have together. They apply only when `systemd_run` is set.
    pub slice_shares: Shares,
    pub home: PathBuf,
    /// `$XDG_RUNTIME_DIR`, hidden behind an empty directory when set.
    pub runtime_dir: Option<PathBuf>,
    /// `$XDG_STATE_HOME/egregore`, which holds the agent environments the daemon writes before launch.
    pub state_dir: PathBuf,
    /// Directory containing `memory.db`, mounted writable in every sandbox so SQLite WAL writes succeed.
    pub memory_dir: PathBuf,
    /// The credential socket, in a directory that holds nothing else.
    pub broker_socket: PathBuf,
    /// Extra paths mounted read-only, such as the targets of symlinks in a harness's config.
    pub read_only: Vec<PathBuf>,
    /// Extra paths mounted writable.
    pub writable: Vec<PathBuf>,
    /// Paths relative to each main checkout, in `[sandbox] read_only` syntax, mounted read-only over every writable path.
    pub locked: Vec<String>,
    /// Files hidden behind `/dev/null`, such as `hc`, which inside the sandbox would start a Herdr of its own that the
    /// operator never sees.
    pub masked: Vec<PathBuf>,
}

impl SandboxHost {
    /// Reads this machine's paths from `HOME` and the XDG variables, and finds `bwrap` on `PATH`. The host limits no
    /// agent until [`Self::systemd_run`] is set.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `HOME` is not set.
    pub fn for_machine() -> Result<Self> {
        let home = env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| Error::Config("HOME is not set for the servitor sandbox".to_owned()))?;
        let state_dir = xdg_path("XDG_STATE_HOME", &[".local", "state"], "", "agent environments")?;
        let memory_dir = resolve_memory_dir(&home);
        Ok(Self {
            bwrap: on_path("bwrap"),
            systemd_run: None,
            slice_shares: Shares::default(),
            runtime_dir: env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from),
            state_dir: state_dir.components().collect(),
            memory_dir,
            broker_socket: crate::secrets::broker::socket_path()?,
            read_only: [linked_targets(&home), with_linked_files(machine_templates_dir()?)].concat(),
            writable: Vec::new(),
            locked: Vec::new(),
            // Mask the file itself, since bubblewrap cannot mount over a symlink such as `~/.local/bin/hc`.
            masked: on_path("hc").and_then(|hc| fs::canonicalize(hc).ok()).into_iter().collect(),
            home,
        })
    }

    /// Returns this host with the shares that `config` gives all agents and its `[sandbox] read_only` paths, which a
    /// config reload may have changed.
    #[must_use]
    pub fn with_machine_config(&self, config: &DaemonConfig) -> Self {
        let locked = config.sandbox.read_only.clone();
        Self { slice_shares: Shares::of_machine(config), locked, ..self.clone() }
    }

    /// Limits the slice that agents run in to `shares` and has this host start them there. Returns why agents run
    /// without limits, or `None` when they have them or this machine has none to give.
    pub fn limit_agents(&mut self, shares: Shares) -> Option<String> {
        match agent_slice::probe(AGENTS_SLICE) {
            Limits::Available(systemd_run) => match agent_slice::limit_unit(AGENTS_SLICE, shares) {
                Ok(()) => {
                    self.systemd_run = Some(systemd_run);
                    self.slice_shares = shares;
                    None
                }
                Err(err) => Some(err.to_string()),
            },
            Limits::Unavailable(reason) => Some(reason),
            Limits::Unsupported => None,
        }
    }

    /// Returns what starts `agent` in a scope of its own limited to `shares`, and installs the file its commands read.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`agent_slice::scope_prefix`], [`agent_slice::build_jobs`], and [`install_bash_env`].
    pub fn agent_scope(&self, agent: Agent<'_>, shares: Shares) -> Result<AgentScope> {
        let command = self.systemd_run.as_deref().map_or_else(
            || Ok(Vec::new()),
            |systemd_run| agent_slice::scope_prefix(systemd_run, AGENTS_SLICE, agent, shares),
        )?;
        let bash_env = install_bash_env(&self.state_dir)?.display().to_string();
        let mut env = BTreeMap::from([(BASH_ENV.to_owned(), bash_env)]);
        if let Some(share) = self.systemd_run.as_ref().and(shares.within(self.slice_shares).cpu) {
            env.insert(CARGO_BUILD_JOBS.to_owned(), agent_slice::build_jobs(share)?.to_string());
        }
        Ok(AgentScope { command, env })
    }
}

/// What a host adds to an agent's launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentScope {
    /// The command, up to `--`, that starts the agent in its scope, or nothing on a host that cannot limit agents. It
    /// goes before `bwrap`, which hides the session bus that `systemd-run` needs.
    pub command: Vec<String>,
    /// The variables the agent's environment gets: [`agent_slice::BASH_ENV`], and on a host that limits agents
    /// [`agent_slice::CARGO_BUILD_JOBS`] from the CPU limit of its scope.
    pub env: BTreeMap<String, String>,
}

/// Returns where the daemon writes the machine config's `[defaults]` below `state_dir`, in the directory every sandbox
/// mounts read-only. A directory mount shows each later rewrite.
#[must_use]
pub fn manifest_defaults_file(state_dir: &Path) -> PathBuf {
    state_dir.join("environments").join("manifest_defaults.toml")
}

/// Returns the parent directory of `memory.db` (`$ONEIRONAUTICS_DB` parent when set, else
/// `$XDG_STATE_HOME/oneironautics`, else `$HOME/.local/state/oneironautics`).
fn resolve_memory_dir(home: &Path) -> PathBuf {
    resolve_memory_dir_from(env::var_os("ONEIRONAUTICS_DB"), env::var_os("XDG_STATE_HOME"), home)
}

fn resolve_memory_dir_from(
    oneironautics_db: Option<std::ffi::OsString>,
    xdg_state_home: Option<std::ffi::OsString>,
    home: &Path,
) -> PathBuf {
    if let Some(db) = oneironautics_db.filter(|v| !v.is_empty())
        && let Some(parent) = PathBuf::from(db).parent()
        && !parent.as_os_str().is_empty()
    {
        return parent.to_path_buf();
    }
    xdg_state_home
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"))
        .join("oneironautics")
}

/// Returns where `program` is on `PATH`.
#[must_use]
pub fn on_path(program: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?).map(|dir| dir.join(program)).find(|path| path.is_file())
}

/// Returns the targets of the symlinks in the harness configuration under `home`, two levels deep, that lie outside
/// it.
fn linked_targets(home: &Path) -> Vec<PathBuf> {
    let mut targets: Vec<PathBuf> = LINKED_CONFIG
        .iter()
        .map(|dir| home.join(dir))
        .flat_map(|dir| {
            let children = entries(&dir).into_iter().flat_map(|child| [entries(&child), vec![child]].concat());
            children
                .filter(|path| path.is_symlink())
                .filter_map(|link| fs::canonicalize(link).ok())
                .filter(|target| !target.starts_with(&dir))
                .collect::<Vec<_>>()
        })
        .collect();
    targets.sort();
    targets.dedup();
    targets
}

/// Returns `dir` and the paths that the symlinks in it name. The directory above holds `secrets.env`, so it is never mounted.
fn with_linked_files(dir: PathBuf) -> Vec<PathBuf> {
    // Read through a link to the directory itself, which `entries` skips.
    let files = fs::canonicalize(&dir).map_or_else(|_| Vec::new(), |real| entries(&real));
    // Mount the path that a link names, not the end of a chain of links, because the link in `dir` names the former.
    let targets = files.into_iter().filter_map(|link| Some(link.parent()?.join(fs::read_link(&link).ok()?)));
    iter::once(dir).chain(targets).collect()
}

/// Returns the paths in `dir`, or none when it is not a readable directory or is itself a link.
fn entries(dir: &Path) -> Vec<PathBuf> {
    if dir.is_symlink() {
        return Vec::new();
    }
    fs::read_dir(dir)
        .map_or_else(|_| Vec::new(), |entries| entries.filter_map(|entry| entry.ok().map(|e| e.path())).collect())
}

/// Runs servitors in bubblewrap on one host.
#[derive(Debug, Clone)]
pub struct Sandbox {
    host: SandboxHost,
}

impl Sandbox {
    /// Runs servitors on `host`.
    #[must_use]
    pub const fn new(host: SandboxHost) -> Self {
        Self { host }
    }

    /// Returns the host the sandbox runs servitors on.
    #[must_use]
    pub const fn host(&self) -> &SandboxHost {
        &self.host
    }

    /// Returns the command, from `bwrap` to `--`, that runs an agent in `room`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if bubblewrap is not installed, and an error if the checkout or the guardrails cannot be
    /// read.
    pub fn wrap(&self, room: &AgentRoom<'_>) -> Result<Vec<String>> {
        let bwrap = self.bwrap()?;
        let locked = locked_paths(room.checkout, &self.host.locked)?;
        let paths = RoomPaths {
            guarded: guarded_paths(room.worktree)?,
            git_locks: prepare_checkout_git(room.checkout, &[room.worktree])?,
            worktree_git_file: worktree_git_pointer(room.worktree)?,
            locked,
        };
        let mut command = vec![bwrap.display().to_string()];
        command.extend(bwrap_args(&self.host, room, &paths));
        Ok(command)
    }

    /// Returns the command, from `bwrap` to `--`, that runs a reviewer in `room`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if bubblewrap is not installed.
    pub fn wrap_reviewer(&self, room: &ReviewerRoom<'_>) -> Result<Vec<String>> {
        let mut command = vec![self.bwrap()?.display().to_string()];
        command.extend(reviewer::bwrap_args(&self.host, room));
        Ok(command)
    }

    fn bwrap(&self) -> Result<&Path> {
        self.host.bwrap.as_deref().ok_or_else(|| {
            Error::Config("servitors run in bubblewrap, and `bwrap` is not on PATH. Install bubblewrap".to_owned())
        })
    }

    /// Returns the command, from `bwrap` to `--`, that runs an archon in `room`, and creates the archon's folder.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if bubblewrap is not installed, and an error if the archon's folder cannot be created
    /// or a checkout or its guardrails cannot be read.
    pub fn wrap_archon(&self, room: &ArchonRoom<'_>) -> Result<Vec<String>> {
        persistent::build_archon_command(&self.host, room)
    }
}

/// The places one agent works in.
#[derive(Debug, Clone, Copy)]
pub struct AgentRoom<'a> {
    pub worktree: &'a Path,
    /// The main checkout whose `.git` the worktree shares.
    pub checkout: &'a Path,
    pub shared_target: Option<&'a Path>,
    /// The agent's own socket, in a directory that holds only this agent's sockets.
    pub board_socket: Option<&'a Path>,
}

/// The paths inside one agent's room that get their own mounts.
struct RoomPaths {
    guarded: Vec<PathBuf>,
    /// The machine's `[sandbox] read_only` paths in this checkout.
    locked: Vec<PathBuf>,
    /// Read-only isolation mounts for `checkout/.git/worktrees`, `config.worktree`, and this room's admin directory.
    git_locks: CheckoutGitLocks,
    /// `worktree/.git` when it is a regular gitdir pointer file.
    worktree_git_file: Option<PathBuf>,
}

/// The git worktree mounts and lock files prepared for one checkout's `.git` directory.
#[derive(Default)]
pub(super) struct CheckoutGitLocks {
    git_dir: Option<PathBuf>,
    worktrees_dir: Option<PathBuf>,
    main_worktree_config: Option<PathBuf>,
    own_admins: Vec<WorktreeAdminLocks>,
}

/// One worktree's admin directory inside `checkout/.git/worktrees` and the files in it that stay read-only.
struct WorktreeAdminLocks {
    dir: PathBuf,
    locked: Vec<PathBuf>,
}

/// Prepares read-only isolation for `checkout/.git/worktrees` and `checkout/.git/config.worktree`, plus the admin
/// directories owned by `worktrees` beneath `checkout/.git/worktrees`.
pub(super) fn prepare_checkout_git(checkout: &Path, worktrees: &[&Path]) -> Result<CheckoutGitLocks> {
    let git_dir = checkout.join(".git");
    let Ok(meta) = fs::symlink_metadata(&git_dir) else {
        return Ok(CheckoutGitLocks::default());
    };
    if !meta.is_dir() {
        return Ok(CheckoutGitLocks::default());
    }
    let worktrees_dir = git_dir.join("worktrees");
    ensure_real_dir(&worktrees_dir)?;
    let main_worktree_config = git_dir.join("config.worktree");
    ensure_real_file(&main_worktree_config)?;

    let canonical_worktrees = fs::canonicalize(&worktrees_dir)?;
    let mut admin_dirs = BTreeSet::new();
    for worktree in worktrees {
        if let Some(admin_dir) = worktree_admin_dir(&worktrees_dir, &canonical_worktrees, worktree)? {
            admin_dirs.insert(admin_dir);
        }
    }

    let mut own_admins = Vec::with_capacity(admin_dirs.len());
    for dir in admin_dirs {
        let config_worktree = dir.join("config.worktree");
        ensure_real_file(&config_worktree)?;
        let mut locked = vec![config_worktree];
        for name in ["commondir", "gitdir"] {
            let file = dir.join(name);
            reject_symlink(&file)?;
            if file.exists() {
                locked.push(file);
            }
        }
        locked.sort();
        locked.dedup();
        own_admins.push(WorktreeAdminLocks { dir, locked });
    }

    Ok(CheckoutGitLocks {
        git_dir: Some(git_dir),
        worktrees_dir: Some(worktrees_dir),
        main_worktree_config: Some(main_worktree_config),
        own_admins,
    })
}

/// Returns `worktree/.git` when it is a regular file, refusing a symbolic link.
pub(super) fn worktree_git_pointer(worktree: &Path) -> Result<Option<PathBuf>> {
    let dot_git = worktree.join(".git");
    let meta = match fs::symlink_metadata(&dot_git) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if meta.file_type().is_symlink() {
        reject_symlink(&dot_git)?;
    }
    Ok(meta.is_file().then_some(dot_git))
}

/// Refuses to mount `path` when it is a symbolic link.
pub(super) fn reject_symlink(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        let display = path.display();
        return Err(Error::Config(format!("{display} is a symbolic link, so the sandbox cannot mount it. Remove it")));
    }
    Ok(())
}

/// Ensures `dir` exists as a real directory, refusing a symbolic link or non-directory.
fn ensure_real_dir(dir: &Path) -> Result<()> {
    reject_symlink(dir)?;
    if fs::symlink_metadata(dir).is_ok_and(|meta| !meta.is_dir()) {
        let display = dir.display();
        return Err(Error::Config(format!("{display} is not a directory, so the sandbox cannot mount it")));
    }
    fs::create_dir_all(dir)?;
    Ok(())
}

/// Ensures `file` exists as a regular file without truncating an existing file or following a symbolic link.
fn ensure_real_file(file: &Path) -> Result<()> {
    match fs::symlink_metadata(file) {
        Ok(meta) if meta.file_type().is_symlink() => return reject_symlink(file),
        Ok(meta) if meta.is_file() => return Ok(()),
        Ok(_) => {
            let display = file.display();
            return Err(Error::Config(format!("{display} is not a regular file, so the sandbox cannot mount it")));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    let flags = rustix::fs::OFlags::WRONLY
        | rustix::fs::OFlags::CREATE
        | rustix::fs::OFlags::EXCL
        | rustix::fs::OFlags::NOFOLLOW
        | rustix::fs::OFlags::CLOEXEC;
    let mode = rustix::fs::Mode::from_raw_mode(0o644);
    match rustix::fs::open(file, flags, mode) {
        Ok(fd) => {
            drop(fd);
            Ok(())
        }
        Err(rustix::io::Errno::EXIST) => {
            reject_symlink(file)?;
            if fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file()) {
                Ok(())
            } else {
                let display = file.display();
                Err(Error::Config(format!("{display} is not a regular file, so the sandbox cannot mount it")))
            }
        }
        Err(errno) => Err(std::io::Error::from(errno).into()),
    }
}

/// Returns the admin directory inside `worktrees_dir` that `worktree/.git` names, or `None` when `worktree/.git` is
/// absent, is a directory, or points outside `worktrees_dir`.
fn worktree_admin_dir(worktrees_dir: &Path, canonical_worktrees: &Path, worktree: &Path) -> Result<Option<PathBuf>> {
    let Some(dot_git) = worktree_git_pointer(worktree)? else {
        return Ok(None);
    };
    let content = fs::read_to_string(&dot_git)?;
    let Some(target) = content.lines().next().and_then(|line| line.strip_prefix("gitdir:")).map(str::trim) else {
        return Ok(None);
    };
    if target.is_empty() {
        return Ok(None);
    }
    let raw = Path::new(target);
    let candidate = if raw.is_absolute() { raw.to_path_buf() } else { worktree.join(raw) };
    let Ok(canonical_admin) = fs::canonicalize(&candidate) else {
        return Ok(None);
    };
    if canonical_admin.parent() != Some(canonical_worktrees) {
        return Ok(None);
    }
    let Some(name) = canonical_admin.file_name() else {
        return Ok(None);
    };
    let admin_in_checkout = worktrees_dir.join(name);
    reject_symlink(&admin_in_checkout)?;
    if !fs::symlink_metadata(&admin_in_checkout).is_ok_and(|found| found.is_dir()) {
        return Ok(None);
    }
    Ok(Some(admin_in_checkout))
}

/// Returns whether `dir` is itself in `targets` or lies beneath an entry in `targets`.
fn covered_by(dir: &Path, targets: &[PathBuf]) -> bool {
    targets.iter().any(|target| dir.starts_with(target))
}

/// Returns the paths under `checkout` that `patterns` name. A listed directory without a wildcard that does not exist
/// yet is created, so a servitor cannot create it either.
fn locked_paths(checkout: &Path, patterns: &[String]) -> Result<Vec<PathBuf>> {
    let mut locked = Vec::new();
    for pattern in patterns {
        if let Some(dir) = pattern.strip_suffix('/').filter(|dir| !dir.contains('*')) {
            fs::create_dir_all(checkout.join(dir))?;
        }
        let mut found = vec![checkout.to_path_buf()];
        for part in pattern.split('/').filter(|part| !part.is_empty()) {
            found = found.iter().flat_map(|dir| named_in(dir, part)).collect();
        }
        locked.extend(found.into_iter().filter(|path| path.exists()));
    }
    locked.sort();
    locked.dedup();
    Ok(locked)
}

/// Returns the entries of `dir` that the path component `part` names, which may hold `*` wildcards.
fn named_in(dir: &Path, part: &str) -> Vec<PathBuf> {
    if !part.contains('*') {
        return vec![dir.join(part)];
    }
    entries(dir).into_iter().filter(|path| path.file_name().is_some_and(|name| covers(part, Path::new(name)))).collect()
}

/// Where a checkout lists the paths a servitor may not write.
pub(crate) const GUARDRAILS: &str = ".agents/guardrails";

/// Returns the paths under `worktree` that `.agents/guardrails` covers. A listed directory that does not exist yet is
/// created, so the agent cannot create it either.
fn guarded_paths(worktree: &Path) -> Result<Vec<PathBuf>> {
    let listed = match fs::read_to_string(worktree.join(GUARDRAILS)) {
        Ok(listed) => listed,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    let patterns = listed_patterns(&listed);
    for dir in patterns.iter().filter(|pattern| !pattern.contains('*')).filter_map(|pattern| pattern.strip_suffix('/'))
    {
        fs::create_dir_all(worktree.join(dir))?;
    }
    paths_named(worktree, &patterns)
}

/// Returns the paths under `worktree` that guardrail `patterns` cover: each listed directory, each listed file that
/// exists, and each entry a wildcard matches.
fn paths_named(worktree: &Path, patterns: &[&str]) -> Result<Vec<PathBuf>> {
    let mut guarded = Vec::new();
    let mut walked = Vec::new();
    for pattern in patterns {
        if pattern.contains('*') {
            walked.push(*pattern);
        } else if let Some(dir) = pattern.strip_suffix('/') {
            guarded.push(worktree.join(dir));
        } else if worktree.join(pattern).exists() {
            guarded.push(worktree.join(pattern));
        }
    }
    if !walked.is_empty() {
        walk(worktree, Path::new(""), &walked, &mut guarded)?;
    }
    guarded.sort();
    guarded.dedup();
    Ok(guarded)
}

/// Returns the directories between `worktree` and each guarded path, outermost first. Each gets a mount of its own, so
/// an agent cannot move one aside and build a new one without the guard. A symlink ends a path's list, since bubblewrap
/// would mount whatever it points to as writable.
fn parents_of(worktree: &Path, guarded: &[PathBuf]) -> Vec<PathBuf> {
    let mut parents = BTreeSet::new();
    for relative in guarded.iter().filter_map(|path| path.strip_prefix(worktree).ok()) {
        let mut dir = worktree.to_path_buf();
        for part in relative.parent().into_iter().flat_map(Path::components) {
            dir.push(part);
            if !fs::symlink_metadata(&dir).is_ok_and(|found| found.is_dir()) {
                break;
            }
            parents.insert(dir.clone());
        }
    }
    parents.into_iter().collect()
}

/// Returns whether a sandbox mounts `path`, relative to a worktree, read-only: a pattern covers it or a directory
/// above it, which is then mounted whole.
pub(crate) fn mounted_by(patterns: &[&str], path: &Path) -> bool {
    let mut covered = path.ancestors().filter(|part| !part.as_os_str().is_empty());
    covered.any(|part| patterns.iter().any(|pattern| covers(pattern, part)))
}

/// Returns the paths a sandbox launched on `worktree` with `patterns` would mount read-only once the files in `added`
/// are written and those in `removed` are deleted.
pub(crate) fn paths_after(
    worktree: &Path,
    patterns: &[&str],
    added: &[&str],
    removed: &[&str],
) -> Result<Vec<PathBuf>> {
    let mut mounted = paths_named(worktree, patterns)?;
    mounted.retain(|path| !removed.iter().any(|gone| *path == worktree.join(gone)));
    mounted.extend(added.iter().filter(|file| mounted_by(patterns, Path::new(file))).map(|file| worktree.join(file)));
    mounted.sort();
    mounted.dedup();
    Ok(mounted)
}

/// Adds to `found` every entry under `root/relative` that one of `patterns` covers, without descending into a covered
/// directory.
fn walk(root: &Path, relative: &Path, patterns: &[&str], found: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(root.join(relative))? {
        let entry = entry?;
        let name = entry.file_name();
        let path = relative.join(&name);
        let is_dir = entry.file_type()?.is_dir();
        if patterns.iter().any(|pattern| covers(pattern, &path)) {
            found.push(root.join(&path));
        } else if is_dir && !UNWALKED.iter().any(|skip| name == *skip) {
            walk(root, &path, patterns, found)?;
        }
    }
    Ok(())
}

/// Returns the `bwrap` argv for one agent. Later mounts cover earlier ones, so the order is the policy: the checkout
/// read-only, the worktree writable over it, the directories above each guardrail mounted onto themselves, the
/// guardrails read-only over that, and the machine's read-only paths last.
fn bwrap_args(host: &SandboxHost, room: &AgentRoom<'_>, paths: &RoomPaths) -> Vec<String> {
    let mut args = Args::default();
    args.isolated_system();
    args.flags(&["--tmpfs", "/tmp"]);
    args.at("--tmpfs", &host.home);
    if let Some(runtime_dir) = &host.runtime_dir {
        args.at("--tmpfs", runtime_dir);
    }
    args.mount("--ro-bind", room.checkout);
    // Git writes objects, refs, and each worktree's HEAD and index here.
    let checkout_git = room.checkout.join(".git");
    args.mount("--bind", &checkout_git);
    args.mount("--bind", room.worktree);
    if let Some(target) = room.shared_target {
        args.mount("--bind-try", target);
    }
    let worktree_locked: Vec<PathBuf> = paths
        .locked
        .iter()
        .filter(|path| path.starts_with(room.worktree) && *path != room.worktree && !path.starts_with(&checkout_git))
        .cloned()
        .collect();
    args.guard_with_extra_parents(room.worktree, &paths.guarded, &worktree_locked);
    // Re-pin `checkout/.git` when `worktree` covers `checkout` directly so `.git` cannot be renamed aside.
    if room.worktree == room.checkout && paths.git_locks.git_dir.is_some() {
        args.mount("--bind", &checkout_git);
    }
    args.mount_checkout_git_locks(&paths.git_locks, &paths.locked);
    if let Some(dot_git) = &paths.worktree_git_file
        && !paths.locked.contains(dot_git)
    {
        args.mount("--ro-bind", dot_git);
    }
    for relative in HOME_PROGRAMS.into_iter().chain(HOME_GIT_CONFIG) {
        args.home_mount("--ro-bind-try", &host.home, relative);
    }
    args.mount("--bind-try", &host.memory_dir);
    for relative in HARNESS_STATE.into_iter().chain(SERVITOR_TOOL_STATE) {
        args.home_mount("--bind-try", &host.home, relative);
    }
    args.agent_environment(host);
    args.socket_directories([Some(host.broker_socket.as_path()), room.board_socket]);
    for path in &host.read_only {
        args.mount("--ro-bind-try", path);
    }
    for path in &host.writable {
        args.mount("--bind-try", path);
    }
    args.without_herdr(host);
    args.at("--chdir", room.worktree);
    args.flags(&["--"]);
    args.0
}

#[derive(Default)]
pub(super) struct Args(pub(super) Vec<String>);

impl Args {
    /// Mounts the directories above each path of `guarded` in `worktree` onto themselves, so none can be moved aside, and
    /// the paths read-only over them.
    fn guard(&mut self, worktree: &Path, guarded: &[PathBuf]) {
        self.guard_with_extra_parents(worktree, guarded, &[]);
    }

    /// Mounts the directories above `guarded` and `extra_ro` in `worktree` onto themselves before mounting `guarded`
    /// read-only over them, so no later parent mount hides an earlier read-only mount.
    fn guard_with_extra_parents(&mut self, worktree: &Path, guarded: &[PathBuf], extra_ro: &[PathBuf]) {
        let all_ro: Vec<PathBuf> = guarded.iter().chain(extra_ro.iter()).cloned().collect();
        for dir in parents_of(worktree, &all_ro) {
            if !covered_by(&dir, &all_ro) {
                self.mount("--bind", &dir);
            }
        }
        for path in guarded {
            self.mount("--ro-bind", path);
        }
    }

    /// Mounts read-only locks for one checkout's `.git` directory and `locked` paths. Pins intermediate parent
    /// directories beneath writable roots (`checkout/.git` outside `.git/worktrees`, and each own worktree admin
    /// directory) so none can be renamed aside.
    pub(super) fn mount_checkout_git_locks(&mut self, git_locks: &CheckoutGitLocks, locked: &[PathBuf]) {
        let mut mounted_ro = BTreeSet::new();
        if let Some(git_dir) = &git_locks.git_dir {
            let worktrees_dir = git_locks.worktrees_dir.as_deref();
            let in_git: Vec<PathBuf> = locked
                .iter()
                .filter(|path| {
                    path.starts_with(git_dir)
                        && *path != git_dir
                        && worktrees_dir.is_none_or(|wt| !path.starts_with(wt))
                })
                .cloned()
                .collect();
            for dir in parents_of(git_dir, &in_git) {
                if !covered_by(&dir, &in_git) {
                    self.mount("--bind", &dir);
                }
            }
        }
        if let Some(worktrees_dir) = &git_locks.worktrees_dir {
            self.mount("--ro-bind", worktrees_dir);
            mounted_ro.insert(worktrees_dir.clone());
        }
        if let Some(config_worktree) = &git_locks.main_worktree_config {
            self.mount("--ro-bind", config_worktree);
            mounted_ro.insert(config_worktree.clone());
        }
        for admin in &git_locks.own_admins {
            self.mount("--bind", &admin.dir);
            let in_admin: Vec<PathBuf> = locked
                .iter()
                .filter(|path| path.starts_with(&admin.dir) && *path != &admin.dir)
                .chain(admin.locked.iter())
                .cloned()
                .collect();
            for dir in parents_of(&admin.dir, &in_admin) {
                if !covered_by(&dir, &in_admin) {
                    self.mount("--bind", &dir);
                }
            }
            for file in &admin.locked {
                self.mount("--ro-bind", file);
                mounted_ro.insert(file.clone());
            }
        }
        for path in locked {
            let under_ro_worktrees = git_locks.worktrees_dir.as_deref().is_some_and(|wt| path.starts_with(wt))
                && !git_locks.own_admins.iter().any(|admin| path.starts_with(&admin.dir));
            if !mounted_ro.contains(path) && !under_ro_worktrees {
                self.mount("--ro-bind", path);
                mounted_ro.insert(path.clone());
            }
        }
    }

    pub(super) fn flags(&mut self, flags: &[&str]) {
        self.0.extend(flags.iter().map(|flag| (*flag).to_owned()));
    }

    pub(super) fn at(&mut self, flag: &str, path: &Path) {
        self.0.extend([flag.to_owned(), path.display().to_string()]);
    }

    pub(super) fn mount(&mut self, flag: &str, path: &Path) {
        self.mount_at(flag, path, path);
    }

    pub(super) fn mount_at(&mut self, flag: &str, source: &Path, target: &Path) {
        self.0.extend([flag.to_owned(), source.display().to_string(), target.display().to_string()]);
    }

    /// Mounts the directory of each socket read-only, once per directory.
    ///
    /// A mount of the socket file itself would keep showing the old file after a restarted daemon binds a new one.
    pub(super) fn socket_directories<'a>(&mut self, sockets: impl IntoIterator<Item = Option<&'a Path>>) {
        let directories: BTreeSet<&Path> = sockets.into_iter().flatten().filter_map(Path::parent).collect();
        for directory in directories {
            self.mount("--ro-bind-try", directory);
        }
    }

    /// Mounts `home/relative`, following a symlink to its target, since a dotfile is often a link into a repository
    /// the sandbox does not otherwise see.
    pub(super) fn home_mount(&mut self, flag: &str, home: &Path, relative: &str) {
        let path = home.join(relative);
        let source = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        self.mount_at(flag, &source, &path);
    }

    /// Gives the sandbox its own processes and devices, and the host's programs and `/etc` read-only.
    fn isolated_system(&mut self) {
        self.flags(&["--die-with-parent", "--unshare-pid", "--unshare-ipc", "--unshare-uts", "--cap-drop", "ALL"]);
        self.system();
        self.mount("--ro-bind", Path::new("/etc"));
        self.mount("--ro-bind-try", Path::new("/run/systemd/resolve"));
        self.flags(&["--proc", "/proc", "--dev", "/dev"]);
    }

    /// Mounts what the daemon wrote for the agents of `host`: their environments, pi's files, and the machine's defaults
    /// for a manifest.
    fn agent_environment(&mut self, host: &SandboxHost) {
        self.mount("--ro-bind-try", &host.state_dir.join("environments"));
        self.mount("--ro-bind-try", &host.state_dir.join("pi"));
        let defaults = manifest_defaults_file(&host.state_dir).display().to_string();
        self.flags(&["--setenv", MANIFEST_DEFAULTS_ENV, &defaults]);
    }

    /// Hides Herdr. Without this, `hc` and the hooks that describe it would treat the agent as a Herdr terminal.
    fn without_herdr(&mut self, host: &SandboxHost) {
        for herdr in HERDR_ENV {
            self.flags(&["--unsetenv", herdr]);
        }
        for path in &host.masked {
            self.mount_at("--ro-bind", Path::new("/dev/null"), path);
        }
    }

    /// Mounts `/usr` and recreates the top-level directories that link into it.
    pub(super) fn system(&mut self) {
        self.mount("--ro-bind", Path::new("/usr"));
        for root in SYSTEM_ROOTS.map(Path::new) {
            match fs::read_link(root) {
                Ok(target) => self.mount_at("--symlink", &target, root),
                Err(_) => self.mount("--ro-bind-try", root),
            }
        }
    }
}

#[cfg(test)]
mod tests;
