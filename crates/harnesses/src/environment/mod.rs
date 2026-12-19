//! Builds the directory each launched agent reads its skills, commands, context, and MCP servers from.
//!
//! Each harness starts with its own discovery turned off and pointed at that directory, so an agent receives its
//! role's baseline plus what its role's `[agents.<role>]` tables name, and nothing else the machine has installed. That
//! holds for MCP servers too: a role gets the servers of the user's own setup that `user_mcp_servers` names, signed in
//! as the user is, and the ones `mcp_servers` defines. Where the harness allows it, a role also loses the built-in tools
//! its prompts rule out.

mod antigravity;
mod baseline;
mod claude;
mod code_intelligence;
mod egregore_hooks;
mod pi;
mod tools;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use ring::digest;
use serde_json::{Map, Value};

use egregore_domain::environment::{
    AgentEnvironment, COMMANDS, CONTEXT_FILES, DeclaredPath, McpServer, PathKind, existing_manifest_path, role_skills,
};
use egregore_domain::error::{Error, Result};

use crate::xdg_path;
use baseline::baseline_skills;
use egregore_hooks::EgregoreHooks;

/// The words a harness launch gains from its environment.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct LaunchEnvironment {
    /// Words before the harness program, such as an `env` assignment.
    pub(crate) prefix: Vec<String>,
    /// Flags right after the harness program.
    pub(crate) flags: Vec<String>,
}

/// A harness Egregore can build an environment for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Harness {
    Claude,
    Antigravity,
    Pi,
}

impl Harness {
    const ALL: [Self; 3] = [Self::Claude, Self::Antigravity, Self::Pi];

    /// Returns the harness a pool entry names, or `None` for one Egregore cannot launch.
    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|harness| harness.as_str() == name)
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
            Self::Pi => "pi",
        }
    }
}

/// Where this machine's harnesses keep their own configuration, and where Egregore writes environments.
#[derive(Debug, Clone)]
pub struct Machine {
    pub(crate) home: PathBuf,
    pub(crate) environments: PathBuf,
    pub(crate) claude_dir: PathBuf,
    /// Claude Code's own config, which holds the user's MCP servers.
    pub(crate) claude_json: PathBuf,
    pub(crate) gemini_dir: PathBuf,
    pub(crate) pi_agent_dir: PathBuf,
    pub(crate) pi_heading_extension: PathBuf,
}

impl Machine {
    /// Returns a machine whose harnesses keep their configuration in their default places under `home`, with
    /// environments written under `state_home`, as `XDG_STATE_HOME` would place them.
    #[must_use]
    pub fn new(home: &Path, state_home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            environments: state_home.join("egregore/environments"),
            claude_dir: home.join(".claude"),
            claude_json: home.join(".claude.json"),
            gemini_dir: home.join(".gemini"),
            pi_agent_dir: home.join(".pi/agent"),
            pi_heading_extension: state_home.join("egregore/pi/heading.ts"),
        }
    }

    /// Reads the machine's directories from `HOME` and the variables each harness honours.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `HOME` is not set.
    pub fn from_env() -> Result<Self> {
        let home = env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| Error::Config("HOME is not set for agent environments".to_owned()))?;
        let set = |var: &str| env::var_os(var).filter(|dir| !dir.is_empty()).map(PathBuf::from);
        let mut machine = Self::new(&home, Path::new(""));
        machine.environments = xdg_path("XDG_STATE_HOME", &[".local", "state"], "environments", "agent environments")?;
        if let Some(dir) = set("CLAUDE_CONFIG_DIR") {
            machine.claude_json = dir.join(".claude.json");
            machine.claude_dir = dir;
        }
        // agy resolves a relative ANTIGRAVITY_CONFIG_REL_DIR against HOME, unlike the other two.
        machine.gemini_dir = set("ANTIGRAVITY_CONFIG_REL_DIR").map_or(machine.gemini_dir, |dir| home.join(dir));
        machine.pi_agent_dir = set("PI_CODING_AGENT_DIR").unwrap_or(machine.pi_agent_dir);
        machine.pi_heading_extension =
            xdg_path("XDG_STATE_HOME", &[".local", "state"], "pi/heading.ts", "the pi heading extension")?;
        Ok(machine)
    }
}

/// Writes the environment `environment` asks for on `harness` and returns how to launch the harness in it.
///
/// The directory is named by a digest of what it holds and never changes once written, so launches of a role share
/// it and a live agent never has its files replaced underneath it. A change to the manifest or to the user's settings
/// gives the next launch a new directory. When `extra_context` is non-blank, it is appended to the environment's
/// context file under `# From Egregore`.
///
/// # Errors
///
/// Returns [`Error::Config`] when the manifest names a path that is missing or of the wrong kind, and
/// [`Error::Io`] when the environment cannot be written.
pub(crate) fn prepare(
    environment: &AgentEnvironment,
    harness: Harness,
    machine: &Machine,
    extra_context: Option<&str>,
) -> Result<LaunchEnvironment> {
    let contents = Contents::read(environment, machine, extra_context)?;
    let hooks = EgregoreHooks::installed(environment.role)?;
    let root = environment_root(machine, environment, harness);
    let staging = root.join(format!(".staging-{}", unique_suffix()));
    fs::create_dir_all(&staging)?;
    let written = match harness {
        Harness::Claude => claude::write(&staging, &contents, machine, &hooks),
        Harness::Antigravity => antigravity::write(&staging, &contents, machine, &hooks),
        Harness::Pi => pi::write(&staging, &contents, machine, &hooks),
    };
    let plan = match written {
        Ok(plan) => plan,
        Err(err) => {
            remove_if_present(&staging)?;
            return Err(err);
        }
    };
    let dir = root.join(tree_digest(&staging)?);
    settle(&staging, &dir)?;
    Ok(plan.resolve(&dir))
}

/// A launch whose paths into the environment wait for the directory's final name.
#[derive(Debug, Default)]
struct LaunchPlan {
    prefix: Vec<Word>,
    flags: Vec<Word>,
}

impl LaunchPlan {
    fn resolve(self, dir: &Path) -> LaunchEnvironment {
        let resolve = |words: Vec<Word>| words.into_iter().map(|word| word.resolve(dir)).collect();
        LaunchEnvironment { prefix: resolve(self.prefix), flags: resolve(self.flags) }
    }
}

/// One word of a launch.
#[derive(Debug)]
enum Word {
    Plain(String),
    /// `before` followed by the environment directory, joined with `relative` when it names an entry.
    InDir {
        before: &'static str,
        relative: Option<String>,
    },
}

impl Word {
    fn plain(text: &str) -> Self {
        Self::Plain(text.to_owned())
    }

    /// Returns the path of `relative` inside the environment.
    fn entry(relative: impl Into<String>) -> Self {
        Self::InDir { before: "", relative: Some(relative.into()) }
    }

    /// Returns the environment directory itself, after `before`.
    const fn dir(before: &'static str) -> Self {
        Self::InDir { before, relative: None }
    }

    fn resolve(self, dir: &Path) -> String {
        match self {
            Self::Plain(text) => text,
            Self::InDir { before, relative: None } => format!("{before}{}", dir.display()),
            Self::InDir { before, relative: Some(relative) } => format!("{before}{}", dir.join(relative).display()),
        }
    }
}

/// One block of instructions in the agent's context, headed by where it came from.
#[derive(Debug, Clone)]
struct ContextSection {
    source: String,
    text: String,
}

/// What a launch receives beyond the embedded baseline, read from the machine and the manifest.
struct Contents<'a> {
    manifest: ManifestPaths<'a>,
    skills: Vec<PathBuf>,
    commands: Vec<PathBuf>,
    /// The repository's `AGENTS.md`.
    agents_md: Option<ContextSection>,
    /// The repository's `CLAUDE.md`.
    claude_md: Option<ContextSection>,
    context_files: Vec<ContextSection>,
    extra_context: Option<ContextSection>,
    environment: &'a AgentEnvironment,
}

impl<'a> Contents<'a> {
    fn read(environment: &'a AgentEnvironment, machine: &'a Machine, extra_context: Option<&str>) -> Result<Self> {
        let declared = &environment.declared;
        let manifest = ManifestPaths { environment, home: &machine.home };
        let skills = role_skills(declared, environment.role, environment.repo_root.as_deref(), &machine.home)?;
        let commands = manifest.existing_all(&declared.commands, COMMANDS, PathKind::File)?;
        let context_files = manifest
            .existing_all(&declared.context_files, CONTEXT_FILES, PathKind::File)?
            .into_iter()
            .zip(&declared.context_files)
            .map(|(path, raw)| Ok(ContextSection { source: raw.clone(), text: fs::read_to_string(path)? }))
            .collect::<Result<Vec<_>>>()?;
        let repo_file = |name: &str| -> Result<Option<ContextSection>> {
            let Some(path) = environment.repo_root.as_ref().map(|root| root.join(name)).filter(|path| path.is_file())
            else {
                return Ok(None);
            };
            Ok(Some(ContextSection { source: format!("the repository's {name}"), text: fs::read_to_string(path)? }))
        };
        let extra_context = extra_context
            .filter(|text| !text.trim().is_empty())
            .map(|text| ContextSection { source: "Egregore".to_owned(), text: text.to_owned() });
        Ok(Self {
            manifest,
            skills,
            commands,
            agents_md: repo_file("AGENTS.md")?,
            claude_md: repo_file("CLAUDE.md")?,
            context_files,
            extra_context,
            environment,
        })
    }

    /// Returns the Herdr instructions when the user's hooks do not already give them, then `repo_files`, then the
    /// manifest's context files, and then any extra context from Egregore.
    fn context(&self, user_hooks: &Value, program: &str, repo_files: &[&ContextSection]) -> String {
        let herdr = (!mentions_herdr(user_hooks))
            .then(|| ContextSection { source: "Herdr".to_owned(), text: baseline::herdr_instructions(program) });
        let sections =
            herdr.iter().chain(repo_files.iter().copied()).chain(&self.context_files).chain(&self.extra_context);
        sections
            .map(|section| format!("# From {}\n\n{}\n", section.source, section.text.trim_end()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Returns the repository's instruction files that are present, leaving out a `CLAUDE.md` that repeats
    /// `AGENTS.md`, as one linked to the other does.
    fn repo_files(&self) -> Vec<&ContextSection> {
        let repeats =
            |claude: &&ContextSection| self.agents_md.as_ref().is_some_and(|agents| agents.text == claude.text);
        self.agents_md.iter().chain(self.claude_md.iter().filter(|claude| !repeats(claude))).collect()
    }

    /// Returns the role's own MCP servers, in the JSON shape every harness shares.
    fn mcp_servers(&self, url_key: &str, http_type: Option<&str>) -> Map<String, Value> {
        let declared = &self.environment.declared.mcp_servers;
        declared.iter().map(|(name, server)| (name.clone(), mcp_server_json(server, url_key, http_type))).collect()
    }

    /// Returns the servers of the harness's own `config` file that the role names, with the role's own added over
    /// them by name, as the `mcpServers` object every harness reads. A role that names none gets none.
    fn mcp_config(&self, config: &Path, url_key: &str, http_type: Option<&str>) -> Result<Value> {
        let mut servers = self.named_user_servers(config)?;
        servers.extend(self.mcp_servers(url_key, http_type));
        Ok(serde_json::json!({ "mcpServers": servers }))
    }

    /// Returns each server `user_mcp_servers` names and `mcp_servers` does not define, copied unchanged from the
    /// `mcpServers` of `config`. The copy keeps its name, since the harness finds the user's stored sign-in for a server
    /// by it.
    fn named_user_servers(&self, config: &Path) -> Result<Map<String, Value>> {
        let declared = &self.environment.declared;
        let names: Vec<&String> =
            declared.user_mcp_servers.iter().filter(|name| !declared.mcp_servers.contains_key(*name)).collect();
        if names.is_empty() {
            return Ok(Map::new());
        }
        let available = match read_json_object(config)?.remove("mcpServers") {
            Some(Value::Object(servers)) => servers,
            Some(_) => {
                return Err(Error::Config(format!("{} holds `mcpServers` that is not an object", config.display())));
            }
            None => Map::new(),
        };
        let mut named = Map::new();
        for name in names {
            let Some(server) = available.get(name) else {
                return Err(Error::Config(format!(
                    "[agents.{}] user_mcp_servers names {name}, but {} has no such server in mcpServers",
                    self.environment.role,
                    config.display()
                )));
            };
            named.insert((*name).clone(), server.clone());
        }
        Ok(named)
    }

    /// Copies the role's baseline skills and then the manifest's into `target`, returning each skill's name.
    fn write_skills(&self, target: &Path) -> Result<Vec<String>> {
        fs::create_dir_all(target)?;
        let mut names = Vec::new();
        for skill in baseline_skills(self.environment.role) {
            for file in skill.files {
                let path = target.join(skill.name).join(file.path);
                write_file(&path, file.content)?;
                if file.executable {
                    make_executable(&path)?;
                }
            }
            names.push(skill.name.to_owned());
        }
        for source in &self.skills {
            let name = file_name(source)?;
            let destination = target.join(&name);
            // A manifest skill with a baseline name replaces the embedded copy.
            remove_if_present(&destination)?;
            copy_dir(source, &destination)?;
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Ok(names)
    }

    /// Copies the manifest's commands into `target`.
    fn write_commands(&self, target: &Path) -> Result<()> {
        fs::create_dir_all(target)?;
        for source in &self.commands {
            fs::copy(source, target.join(file_name(source)?))?;
        }
        Ok(())
    }
}

/// Resolves manifest paths against the agent's repository and the machine's home.
struct ManifestPaths<'a> {
    environment: &'a AgentEnvironment,
    home: &'a Path,
}

impl ManifestPaths<'_> {
    /// Resolves every path `raws` lists under `key`, failing on the first that is not a `kind`.
    fn existing_all(&self, raws: &[String], key: &'static str, kind: PathKind) -> Result<Vec<PathBuf>> {
        let environment = self.environment;
        raws.iter()
            .map(|raw| {
                let declared = DeclaredPath { key, raw, kind };
                existing_manifest_path(declared, environment.role, environment.repo_root.as_deref(), self.home)
            })
            .collect()
    }
}

/// Returns `$XDG_STATE_HOME/egregore/environments/<owner>__<repo>/<role>/<harness>`, which holds one directory per
/// distinct environment.
fn environment_root(machine: &Machine, environment: &AgentEnvironment, harness: Harness) -> PathBuf {
    let project =
        environment.repo.as_ref().map_or_else(|| "no-project".to_owned(), |repo| repo.to_string().replace('/', "__"));
    machine.environments.join(project).join(environment.role.as_str()).join(harness.as_str())
}

/// Moves `staging` to `dir`, or drops it when an identical environment is already there.
fn settle(staging: &Path, dir: &Path) -> Result<()> {
    if fs::symlink_metadata(dir).is_ok() {
        return remove_if_present(staging);
    }
    match fs::rename(staging, dir) {
        Ok(()) => Ok(()),
        // Another launch settled the same digest first.
        Err(_) if fs::symlink_metadata(dir).is_ok() => remove_if_present(staging),
        Err(err) => Err(err.into()),
    }
}

/// Returns a hex digest of every entry under `dir`: names, file contents, executable and owner-only bits, and link
/// targets. Owner-only counts so a directory written before a file became owner-only is not reused.
fn tree_digest(dir: &Path) -> Result<String> {
    let mut context = digest::Context::new(&digest::SHA256);
    feed_tree(&mut context, dir, Path::new(""))?;
    Ok(context.finish().as_ref().iter().take(8).map(|byte| format!("{byte:02x}")).collect())
}

fn feed_tree(context: &mut digest::Context, root: &Path, relative: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let mut names = fs::read_dir(root.join(relative))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort();
    for name in names {
        let entry = relative.join(name);
        let path = root.join(&entry);
        let meta = fs::symlink_metadata(&path)?;
        feed(context, entry.as_os_str().as_encoded_bytes())?;
        if meta.file_type().is_symlink() {
            feed(context, b"link")?;
            feed(context, fs::read_link(&path)?.as_os_str().as_encoded_bytes())?;
        } else if meta.is_dir() {
            feed(context, b"dir")?;
            feed_tree(context, root, &entry)?;
        } else {
            feed(context, file_kind(meta.permissions().mode()))?;
            feed(context, &fs::read(&path)?)?;
        }
    }
    Ok(())
}

fn file_kind(mode: u32) -> &'static [u8] {
    if mode & 0o111 != 0 {
        b"exec"
    } else if mode & 0o077 == 0 {
        b"owner-only"
    } else {
        b"file"
    }
}

/// Feeds `bytes` with its length first, so no two trees feed the same stream.
fn feed(context: &mut digest::Context, bytes: &[u8]) -> Result<()> {
    let length =
        u64::try_from(bytes.len()).map_err(|err| Error::Validation(format!("entry too large to digest: {err}")))?;
    context.update(&length.to_le_bytes());
    context.update(bytes);
    Ok(())
}

/// Returns a suffix no other build in this or another process is using.
fn unique_suffix() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(fs::remove_dir_all(path)?),
        Ok(_) => Ok(fs::remove_file(path)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// Copies `source` into `destination`, following symlinks so the copy holds no link back into a user directory.
fn copy_dir(source: &Path, destination: &Path) -> Result<()> {
    copy_dir_within(source, destination, MAX_COPY_DEPTH)
}

/// Deeper than any real skill, and shallow enough that a link looping back up stops long before the stack does.
const MAX_COPY_DEPTH: u8 = 32;

fn copy_dir_within(source: &Path, destination: &Path, depth_left: u8) -> Result<()> {
    let Some(depth_left) = depth_left.checked_sub(1) else {
        return Err(Error::Config(format!("{} nests too deeply to copy; does a link loop back up?", source.display())));
    };
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let path = entry?.path();
        let target = destination.join(file_name(&path)?);
        if fs::metadata(&path)?.is_dir() {
            copy_dir_within(&path, &target, depth_left)?;
        } else {
            fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

/// Links every entry of `source` except `context_bearing` into `destination`, so a harness keeps its sign-in,
/// history, and general settings while Egregore supplies the rest.
fn link_entries_except(source: &Path, destination: &Path, context_bearing: &[&str]) -> Result<()> {
    fs::create_dir_all(destination)?;
    let Ok(entries) = fs::read_dir(source) else {
        return Ok(());
    };
    for entry in entries {
        let path = entry?.path();
        let name = file_name(&path)?;
        if !context_bearing.contains(&name.as_str()) {
            std::os::unix::fs::symlink(&path, destination.join(name))?;
        }
    }
    Ok(())
}

fn file_name(path: &Path) -> Result<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| Error::Config(format!("{} names no file", path.display())))
}

fn write_file(path: &Path, content: &str) -> Result<()> {
    clear_for_writing(path)?;
    Ok(fs::write(path, content)?)
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    write_file(path, &json_text(path, value)?)
}

/// Writes `value` to `path` readable by its owner alone, for a file that holds the user's credentials.
fn write_owner_only_json(path: &Path, value: &Value) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let text = json_text(path, value)?;
    clear_for_writing(path)?;
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    Ok(file.write_all(text.as_bytes())?)
}

fn json_text(path: &Path, value: &Value) -> Result<String> {
    serde_json::to_string_pretty(value).map_err(|err| Error::Config(format!("cannot write {}: {err}", path.display())))
}

fn clear_for_writing(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // A link to the user's own file may sit at `path`; writing through it would overwrite their file.
    remove_if_present(path)
}

fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    Ok(fs::set_permissions(path, fs::Permissions::from_mode(0o755))?)
}

/// Reads the JSON object at `path`, or an empty one when the file is absent.
fn read_json_object(path: &Path) -> Result<Map<String, Value>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(err) => return Err(err.into()),
    };
    match serde_json::from_str(&text) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(Error::Config(format!("{} does not hold a JSON object", path.display()))),
        Err(err) => Err(Error::Config(format!("{} is not valid JSON: {err}", path.display()))),
    }
}

/// Merges `overlay` into `base`, descending into objects both hold, appending to arrays both hold so the user's hooks
/// and permission rules stay beside the role's, and replacing everything else.
fn merge_into(base: &mut Map<String, Value>, overlay: &Map<String, Value>) {
    for (key, value) in overlay {
        match (base.get_mut(key), value) {
            (Some(Value::Object(existing)), Value::Object(more)) => merge_into(existing, more),
            (Some(Value::Array(existing)), Value::Array(more)) => existing.extend(more.iter().cloned()),
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

/// Returns whether any hook command in `hooks` mentions Herdr, meaning the user's own hook gives its instructions.
fn mentions_herdr(hooks: &Value) -> bool {
    match hooks {
        Value::Object(object) => object.iter().any(|(key, value)| {
            (key == "command" && value.as_str().is_some_and(|command| command.to_lowercase().contains("herdr")))
                || mentions_herdr(value)
        }),
        Value::Array(items) => items.iter().any(mentions_herdr),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

/// Returns an MCP server in the stdio or HTTP shape every harness's JSON shares, naming the URL key `url_key`.
fn mcp_server_json(server: &McpServer, url_key: &str, http_type: Option<&str>) -> Value {
    match server {
        McpServer::Stdio { command, env } => {
            let (program, args) =
                command.split_first().map_or(("", &[][..]), |(program, args)| (program.as_str(), args));
            serde_json::json!({ "command": program, "args": args, "env": env })
        }
        McpServer::Http { url, headers } => {
            let mut entry = serde_json::json!({ url_key: url, "headers": headers });
            if let (Some(kind), Value::Object(object)) = (http_type, &mut entry) {
                object.insert("type".to_owned(), Value::String(kind.to_owned()));
            }
            entry
        }
    }
}

#[cfg(test)]
mod tests;
