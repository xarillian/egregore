//! Builds the directory each launched agent reads its skills, commands, context, and MCP servers from.
//!
//! Each harness starts with its own discovery turned off and pointed at that directory, so an agent receives the
//! baseline plus what its role's `[agents.<role>]` table names, and nothing else the machine has installed.

mod antigravity;
mod baseline;
mod claude;
mod pi;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Map, Value};

use egregore_domain::environment::{AgentEnvironment, McpServer, resolve_manifest_path};
use egregore_domain::error::{Error, Result};

use crate::xdg_path;
use baseline::BASELINE_SKILLS;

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
    pub(crate) gemini_dir: PathBuf,
    pub(crate) pi_agent_dir: PathBuf,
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
            gemini_dir: home.join(".gemini"),
            pi_agent_dir: home.join(".pi/agent"),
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
        let configured = |var: &str, fallback: &str| {
            env::var_os(var).filter(|dir| !dir.is_empty()).map_or_else(|| home.join(fallback), |dir| home.join(dir))
        };
        Ok(Self {
            environments: xdg_path("XDG_STATE_HOME", &[".local", "state"], "environments", "agent environments")?,
            claude_dir: configured("CLAUDE_CONFIG_DIR", ".claude"),
            gemini_dir: configured("ANTIGRAVITY_CONFIG_REL_DIR", ".gemini"),
            pi_agent_dir: configured("PI_CODING_AGENT_DIR", ".pi/agent"),
            home,
        })
    }
}

/// Writes the environment `environment` asks for on `harness` for the agent in `terminal`, replacing the previous
/// one of the same project, role, and harness, and returns how to launch the harness in it.
///
/// # Errors
///
/// Returns [`Error::Config`] when the manifest names a path that is missing or of the wrong kind, and
/// [`Error::Io`] when the environment cannot be written.
pub(crate) fn prepare(
    environment: &AgentEnvironment,
    harness: Harness,
    terminal: &str,
    machine: &Machine,
) -> Result<LaunchEnvironment> {
    let contents = Contents::read(environment, terminal, machine)?;
    let dir = environment_dir(machine, environment, harness);
    let staging = dir.with_extension(format!("staging-{}", unique_suffix()));
    remove_if_present(&staging)?;
    fs::create_dir_all(&staging)?;
    let site = Site { staging: &staging, dir: &dir };
    let launch = match harness {
        Harness::Claude => claude::write(&site, &contents, machine)?,
        Harness::Antigravity => antigravity::write(&site, &contents, machine)?,
        Harness::Pi => pi::write(&site, &contents, machine)?,
    };
    replace_dir(&staging, &dir)?;
    Ok(launch)
}

/// Where a harness writer puts files now, and where they will be once the launch reads them.
struct Site<'a> {
    staging: &'a Path,
    dir: &'a Path,
}

impl Site<'_> {
    /// Returns the launch-time path of `relative`, for argv and settings that point into the environment.
    fn final_path(&self, relative: &str) -> String {
        self.dir.join(relative).display().to_string()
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
    terminal: &'a str,
    home: &'a Path,
    skills: Vec<PathBuf>,
    commands: Vec<PathBuf>,
    /// The repository's `AGENTS.md`.
    agents_md: Option<ContextSection>,
    /// The repository's `CLAUDE.md`.
    claude_md: Option<ContextSection>,
    context_files: Vec<ContextSection>,
    mcp_servers: &'a BTreeMap<String, McpServer>,
    environment: &'a AgentEnvironment,
}

impl<'a> Contents<'a> {
    fn read(environment: &'a AgentEnvironment, terminal: &'a str, machine: &'a Machine) -> Result<Self> {
        let declared = &environment.declared;
        let manifest = ManifestPaths { environment, home: &machine.home };
        let skills = declared
            .skills
            .iter()
            .map(|raw| manifest.existing(raw, "skills", |path| path.join("SKILL.md").is_file(), "holds no SKILL.md"))
            .collect::<Result<Vec<_>>>()?;
        let commands = declared
            .commands
            .iter()
            .map(|raw| manifest.existing(raw, "commands", |path| path.is_file(), "is not a file"))
            .collect::<Result<Vec<_>>>()?;
        let context_files = declared
            .context_files
            .iter()
            .map(|raw| {
                let path = manifest.existing(raw, "context_files", |path| path.is_file(), "is not a file")?;
                Ok(ContextSection { source: raw.clone(), text: fs::read_to_string(path)? })
            })
            .collect::<Result<Vec<_>>>()?;
        let repo_file = |name: &str| -> Result<Option<ContextSection>> {
            let Some(path) = environment.repo_root.as_ref().map(|root| root.join(name)).filter(|path| path.is_file())
            else {
                return Ok(None);
            };
            Ok(Some(ContextSection { source: format!("the repository's {name}"), text: fs::read_to_string(path)? }))
        };
        Ok(Self {
            terminal,
            home: &machine.home,
            skills,
            commands,
            agents_md: repo_file("AGENTS.md")?,
            claude_md: repo_file("CLAUDE.md")?,
            context_files,
            mcp_servers: &declared.mcp_servers,
            environment,
        })
    }

    /// Returns the Herdr instructions when the user's hooks do not already give them, then `repo_files`, then the
    /// manifest's context files.
    fn context(&self, user_hooks: &Value, program: &str, repo_files: &[&ContextSection]) -> String {
        let herdr = (!mentions_herdr(user_hooks)).then(|| ContextSection {
            source: "Herdr".to_owned(),
            text: baseline::herdr_instructions(self.terminal, program),
        });
        let sections = herdr.iter().chain(repo_files.iter().copied()).chain(&self.context_files);
        sections
            .map(|section| format!("# From {}\n\n{}\n", section.source, section.text.trim_end()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Returns the repository's instruction files that are present.
    fn repo_files(&self) -> Vec<&ContextSection> {
        self.agents_md.iter().chain(&self.claude_md).collect()
    }

    /// Resolves the harness-specific manifest paths `raw` under `key`, requiring each to exist.
    fn harness_paths(&self, raw: &[String], key: &str) -> Result<Vec<PathBuf>> {
        let manifest = ManifestPaths { environment: self.environment, home: self.home };
        raw.iter().map(|path| manifest.existing(path, key, |found| found.exists(), "does not exist")).collect()
    }

    /// Copies the baseline skills and then the manifest's into `target`, returning each skill's name.
    fn write_skills(&self, target: &Path) -> Result<Vec<String>> {
        fs::create_dir_all(target)?;
        let mut names = Vec::new();
        for skill in BASELINE_SKILLS {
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
    fn existing(&self, raw: &str, key: &str, valid: impl Fn(&Path) -> bool, problem: &str) -> Result<PathBuf> {
        let role = self.environment.role;
        let qualified = format!("[agents.{role}] {key}");
        let path = resolve_manifest_path(raw, &qualified, self.environment.repo_root.as_deref(), self.home)?;
        if valid(&path) {
            Ok(path)
        } else {
            Err(Error::Config(format!("{qualified} lists {raw}, but {} {problem}", path.display())))
        }
    }
}

/// Returns `$XDG_STATE_HOME/egregore/environments/<owner>__<repo>/<role>/<harness>`.
fn environment_dir(machine: &Machine, environment: &AgentEnvironment, harness: Harness) -> PathBuf {
    let project =
        environment.repo.as_ref().map_or_else(|| "no-project".to_owned(), |repo| repo.to_string().replace('/', "__"));
    machine.environments.join(project).join(environment.role.as_str()).join(harness.as_str())
}

/// Swaps `staging` in for `target`, so an agent never reads a half-written environment.
///
/// When another launch of the same role swaps its own copy in first, that copy stays and `staging` is dropped: both
/// were built from the same manifest.
fn replace_dir(staging: &Path, target: &Path) -> Result<()> {
    let retired = target.with_extension(format!("retired-{}", unique_suffix()));
    if fs::symlink_metadata(target).is_ok() {
        fs::rename(target, &retired)?;
    }
    let swapped = fs::rename(staging, target);
    remove_if_present(&retired)?;
    match swapped {
        Ok(()) => Ok(()),
        Err(_) if fs::symlink_metadata(target).is_ok() => remove_if_present(staging),
        Err(err) => Err(err.into()),
    }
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
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let path = entry?.path();
        let target = destination.join(file_name(&path)?);
        if fs::metadata(&path)?.is_dir() {
            copy_dir(&path, &target)?;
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
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(fs::write(path, content)?)
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| Error::Config(format!("cannot write {}: {err}", path.display())))?;
    write_file(path, &text)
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

/// Merges `overlay` into `base`, descending into objects both hold and replacing everything else.
fn merge_into(base: &mut Map<String, Value>, overlay: &Map<String, Value>) {
    for (key, value) in overlay {
        match (base.get_mut(key), value) {
            (Some(Value::Object(existing)), Value::Object(more)) => merge_into(existing, more),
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

/// Splits each MCP server into the stdio and HTTP shapes every harness's JSON shares, naming the URL key `url_key`.
fn mcp_servers_json(servers: &BTreeMap<String, McpServer>, url_key: &str, http_type: Option<&str>) -> Value {
    let entries = servers.iter().map(|(name, server)| {
        let entry = match server {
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
        };
        (name.clone(), entry)
    });
    serde_json::json!({ "mcpServers": entries.collect::<Map<String, Value>>() })
}

#[cfg(test)]
mod tests;
