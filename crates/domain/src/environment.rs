//! What each agent role receives on top of the baseline, read from `[agents.<role>]` in the machine config and in
//! `.agents/egregore.toml`.
//!
//! Egregore builds every agent's skills, commands, context files, and MCP servers from this allowlist instead of
//! letting the harness discover what the machine has installed. The machine config names paths on the machine, and
//! the manifest names paths in the repository.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::daemon::roles::Role;
use crate::error::{Error, Result};
use crate::ports::RepoId;

/// The `[agents.<role>]` tables of a machine config or a project manifest, keyed by role.
pub type AgentsConfig = BTreeMap<Role, RoleEnvironment>;

/// What one role receives on top of the baseline.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleEnvironment {
    /// Skill directories, each holding a `SKILL.md`, or directories whose subdirectories are skills.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Skills, or directories of them, taken back out of what `skills` gives.
    #[serde(default)]
    pub exclude_skills: Vec<String>,
    /// Slash command or prompt template files.
    #[serde(default)]
    pub commands: Vec<String>,
    /// Instruction files added to the agent's context.
    #[serde(default)]
    pub context_files: Vec<String>,
    /// Names of MCP servers from the harness's own setup that the role receives, signed in as the user is.
    #[serde(default)]
    pub user_mcp_servers: Vec<String>,
    /// MCP servers the role receives, defined here by name, each a `command` or a `url`. A definition replaces the
    /// server of the same name that `user_mcp_servers` names.
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServer>,
    /// Silences the warning the daemon logs when a role gets the baseline alone.
    #[serde(default)]
    pub no_context: bool,
    /// Settings only Claude Code reads.
    pub claude: Option<ClaudeEnvironment>,
    /// Settings and hooks only Antigravity reads.
    pub antigravity: Option<AntigravityEnvironment>,
    /// Extensions only pi loads.
    pub pi: Option<PiEnvironment>,
}

impl RoleEnvironment {
    /// Returns the role's environment with the machine config's `machine` table under the manifest's `manifest`
    /// table. Path lists concatenate, machine entries first and each entry once. MCP servers merge by name and
    /// harness settings by key, and the manifest wins both. A skill exclusion in either table removes from both.
    #[must_use]
    pub fn layered(machine: &Self, manifest: &Self) -> Self {
        Self {
            skills: joined(&machine.skills, &manifest.skills),
            exclude_skills: joined(&machine.exclude_skills, &manifest.exclude_skills),
            commands: joined(&machine.commands, &manifest.commands),
            context_files: joined(&machine.context_files, &manifest.context_files),
            user_mcp_servers: joined(&machine.user_mcp_servers, &manifest.user_mcp_servers),
            mcp_servers: machine.mcp_servers.clone().into_iter().chain(manifest.mcp_servers.clone()).collect(),
            no_context: machine.no_context || manifest.no_context,
            claude: layered_option(machine.claude.as_ref(), manifest.claude.as_ref(), |machine, manifest| {
                ClaudeEnvironment { settings: overlaid(&machine.settings, &manifest.settings) }
            }),
            antigravity: layered_option(
                machine.antigravity.as_ref(),
                manifest.antigravity.as_ref(),
                |machine, manifest| AntigravityEnvironment {
                    settings: overlaid(&machine.settings, &manifest.settings),
                    hooks: manifest.hooks.clone().or_else(|| machine.hooks.clone()),
                },
            ),
            pi: layered_option(machine.pi.as_ref(), manifest.pi.as_ref(), |machine, manifest| PiEnvironment {
                extensions: joined(&machine.extensions, &manifest.extensions),
            }),
        }
    }

    /// Returns whether the role names nothing beyond the baseline and has not said that is intended.
    #[must_use]
    pub fn is_unconfigured(&self) -> bool {
        *self == Self::default()
    }

    /// Returns each path the table names, with its key and what the path must be.
    pub fn declared_paths(&self) -> impl Iterator<Item = DeclaredPath<'_>> {
        fn listed<'a>(key: &'static str, raws: &'a [String], kind: PathKind) -> impl Iterator<Item = DeclaredPath<'a>> {
            raws.iter().map(move |raw| DeclaredPath { key, raw: raw.as_str(), kind })
        }
        let hooks = self.antigravity.iter().filter_map(|agy| agy.hooks.as_deref());
        let extensions = self.pi.iter().flat_map(|pi| listed(PI_EXTENSIONS, &pi.extensions, PathKind::Any));
        listed(SKILLS, &self.skills, PathKind::Skills)
            .chain(listed(EXCLUDE_SKILLS, &self.exclude_skills, PathKind::Skills))
            .chain(listed(COMMANDS, &self.commands, PathKind::File))
            .chain(listed(CONTEXT_FILES, &self.context_files, PathKind::File))
            .chain(hooks.map(|raw| DeclaredPath { key: ANTIGRAVITY_HOOKS, raw, kind: PathKind::File }))
            .chain(extensions)
    }
}

/// Returns `first` followed by each entry of `second` that `first` lacks.
fn joined(first: &[String], second: &[String]) -> Vec<String> {
    let mut all = first.to_vec();
    all.extend(second.iter().filter(|entry| !first.contains(entry)).cloned());
    all
}

/// Returns `base` with each key of `over` set over it.
fn overlaid(base: &Map<String, Value>, over: &Map<String, Value>) -> Map<String, Value> {
    base.clone().into_iter().chain(over.clone()).collect()
}

fn layered_option<T: Clone>(machine: Option<&T>, manifest: Option<&T>, both: impl Fn(&T, &T) -> T) -> Option<T> {
    match (machine, manifest) {
        (Some(machine), Some(manifest)) => Some(both(machine, manifest)),
        (one, other) => one.or(other).cloned(),
    }
}

/// Returns whether `raw` names a path on the machine, under the home directory or from the root, rather than a path
/// in the repository.
#[must_use]
pub(crate) fn is_machine_path(raw: &str) -> bool {
    raw.starts_with("~/") || raw.starts_with('/')
}

/// Refuses a machine config `[agents.<role>]` path that is relative, since the machine config serves every
/// repository and has none to resolve it against.
///
/// # Errors
///
/// Returns [`Error::Config`] naming the role, the key, and the path.
pub(crate) fn require_machine_paths(agents: &AgentsConfig) -> Result<()> {
    for (role, declared) in agents {
        if let Some(path) = declared.declared_paths().find(|path| !is_machine_path(path.raw)) {
            return Err(Error::Config(format!(
                "[agents.{role}] {} in the machine config lists {}, a path relative to no repository: write it from \
                 ~/ or /, or move it to [agents.{role}] in the project's .agents/egregore.toml",
                path.key, path.raw
            )));
        }
    }
    Ok(())
}

/// Manifest keys of the paths a role table names.
pub const SKILLS: &str = "skills";
pub const EXCLUDE_SKILLS: &str = "exclude_skills";
pub const COMMANDS: &str = "commands";
pub const CONTEXT_FILES: &str = "context_files";
pub const ANTIGRAVITY_HOOKS: &str = "antigravity.hooks";
pub const PI_EXTENSIONS: &str = "pi.extensions";

/// A path a role table names, under its manifest key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeclaredPath<'a> {
    pub key: &'static str,
    pub raw: &'a str,
    pub kind: PathKind,
}

/// What a manifest path must be on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    /// A directory holding `SKILL.md`, or a directory with at least one such subdirectory.
    Skills,
    File,
    /// A file or a directory.
    Any,
}

impl PathKind {
    /// Returns what is wrong with `path` for this kind, or `None` when it is fine.
    fn problem(self, path: &Path) -> Option<&'static str> {
        match self {
            Self::Skills => skills_in(path).is_empty().then_some("holds no SKILL.md and no skill directories"),
            Self::File => (!path.is_file()).then_some("is not a file"),
            Self::Any => (!path.exists()).then_some("does not exist"),
        }
    }
}

/// Returns `path` when it is a skill, or else the subdirectories of `path` that are skills, sorted by name.
fn skills_in(path: &Path) -> Vec<PathBuf> {
    let is_skill = |dir: &Path| dir.join("SKILL.md").is_file();
    if is_skill(path) {
        return vec![path.to_path_buf()];
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut skills: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).filter(|dir| is_skill(dir)).collect();
    skills.sort();
    skills
}

/// Returns the skill directories a role receives: every skill its `skills` entries give, minus every skill its
/// `exclude_skills` entries give. Paths are compared once links are resolved, so an exclusion written through a
/// link still matches. An exclusion may name a skill that no `skills` entry gives, so a machine config exclusion
/// aimed at one project's skill leaves the role's launches in other projects alone.
///
/// # Errors
///
/// Returns [`Error::Config`] when an entry is missing or names no skill directory. For an exclusion, that is most
/// likely a typo that would otherwise let the skill through.
pub fn role_skills(
    declared: &RoleEnvironment,
    role: Role,
    repo_root: Option<&Path>,
    home: &Path,
) -> Result<Vec<PathBuf>> {
    let expand = |key: &'static str, raws: &[String]| -> Result<Vec<PathBuf>> {
        let mut skills = Vec::new();
        for raw in raws {
            let declared = DeclaredPath { key, raw, kind: PathKind::Skills };
            skills.extend(skills_in(&existing_manifest_path(declared, role, repo_root, home)?));
        }
        Ok(skills)
    };
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let included = expand(SKILLS, &declared.skills)?;
    let excluded: Vec<PathBuf> =
        expand(EXCLUDE_SKILLS, &declared.exclude_skills)?.iter().map(|skill| resolved(skill)).collect();
    Ok(included.into_iter().filter(|skill| !excluded.contains(&resolved(skill))).collect())
}

/// Returns the sentence telling the maintainer a role has no table and how to silence the warning.
#[must_use]
pub fn missing_table_notice(role: Role) -> String {
    format!(
        "neither the machine config nor .agents/egregore.toml has [agents.{role}]. Set no_context = true in either to \
         silence this."
    )
}

/// Resolves `declared` with [`resolve_manifest_path`] and checks it is the kind its key needs.
///
/// # Errors
///
/// Returns [`Error::Config`] naming the role, the key, the path as written, and what is wrong with it.
pub fn existing_manifest_path(
    declared: DeclaredPath<'_>,
    role: Role,
    repo_root: Option<&Path>,
    home: &Path,
) -> Result<PathBuf> {
    let DeclaredPath { key, raw, kind } = declared;
    let qualified = format!("[agents.{role}] {key}");
    let path = resolve_manifest_path(raw, &qualified, repo_root, home)?;
    match kind.problem(&path) {
        None => Ok(path),
        Some(problem) => Err(Error::Config(format!("{qualified} lists {raw}, but {} {problem}", path.display()))),
    }
}

/// A harness-neutral MCP server: a command to run, or a URL to reach.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawMcpServer")]
pub enum McpServer {
    Stdio { command: Vec<String>, env: BTreeMap<String, String> },
    Http { url: String, headers: BTreeMap<String, String> },
}

/// Describes an MCP server in the schema, since [`McpServer`] reads it through `RawMcpServer`.
impl JsonSchema for McpServer {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        RawMcpServer::schema_name()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        RawMcpServer::json_schema(generator)
    }
}

/// An MCP server: a `command` with optional `env`, or a `url` with optional `headers`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawMcpServer {
    /// Command that starts a stdio server.
    command: Option<Vec<String>>,
    /// Environment variables for the `command`.
    env: Option<BTreeMap<String, String>>,
    /// URL of an HTTP server.
    url: Option<String>,
    /// HTTP headers sent to the `url`.
    headers: Option<BTreeMap<String, String>>,
}

impl TryFrom<RawMcpServer> for McpServer {
    type Error = String;

    fn try_from(raw: RawMcpServer) -> std::result::Result<Self, Self::Error> {
        match (raw.command, raw.url) {
            (Some(command), None) if command.first().is_some_and(|program| !program.trim().is_empty()) => {
                if raw.headers.is_some() {
                    return Err("an MCP server with a command takes env, not headers".to_owned());
                }
                Ok(Self::Stdio { command, env: raw.env.unwrap_or_default() })
            }
            (None, Some(url)) if !url.trim().is_empty() => {
                if raw.env.is_some() {
                    return Err("an MCP server with a url takes headers, not env".to_owned());
                }
                Ok(Self::Http { url, headers: raw.headers.unwrap_or_default() })
            }
            (Some(_), Some(_)) => Err("an MCP server takes a command or a url, not both".to_owned()),
            _ => Err("an MCP server needs a non-empty command or url".to_owned()),
        }
    }
}

/// Settings only Claude Code understands, such as `enabledPlugins`, merged over the baseline settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClaudeEnvironment {
    /// Claude Code settings, such as `enabledPlugins`, merged over the baseline settings.
    #[serde(default)]
    pub settings: Map<String, Value>,
}

/// Antigravity's plugins (through `config.json` settings) and an extra hooks file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AntigravityEnvironment {
    /// Antigravity `config.json` settings, such as `plugins`, merged over the user's.
    #[serde(default)]
    pub settings: Map<String, Value>,
    /// Hooks file merged into the user's Antigravity hooks.
    pub hooks: Option<String>,
}

/// pi extensions loaded on top of the user's own packages.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PiEnvironment {
    /// pi extensions loaded on top of the user's own packages.
    #[serde(default)]
    pub extensions: Vec<String>,
}

/// The environment one launch asks for: its role, the repository it serves, and the role's declared set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentEnvironment {
    pub role: Role,
    /// The project the agent serves, or `None` for a demiurge outside every project.
    pub repo: Option<RepoId>,
    /// The checkout relative paths resolve against and the repository's own instruction file is read from.
    pub repo_root: Option<PathBuf>,
    pub declared: RoleEnvironment,
}

impl AgentEnvironment {
    /// Returns the environment `role` gets in the project `repo` checked out at `repo_root`: the machine config's
    /// `machine` tables under the manifest's `manifest` tables.
    #[must_use]
    pub fn for_project(
        role: Role,
        repo: &RepoId,
        repo_root: &Path,
        machine: &AgentsConfig,
        manifest: &AgentsConfig,
    ) -> Self {
        Self {
            role,
            repo: Some(repo.clone()),
            repo_root: Some(repo_root.to_path_buf()),
            declared: RoleEnvironment::layered(&table(machine, role), &table(manifest, role)),
        }
    }

    /// Returns the demiurge's environment in the project whose checkout holds `daemon_cwd`, or the machine config's
    /// `[agents.demiurge]` alone when no project holds it.
    #[must_use]
    pub fn for_demiurge<'a>(
        daemon_cwd: &Path,
        machine: &AgentsConfig,
        projects: impl IntoIterator<Item = (&'a RepoId, &'a Path, &'a AgentsConfig)>,
    ) -> Self {
        projects
            .into_iter()
            .filter(|(_, root, _)| daemon_cwd.starts_with(root))
            .max_by_key(|(_, root, _)| root.components().count())
            .map_or_else(
                || Self::demiurge_outside_projects(machine),
                |(repo, root, manifest)| Self::for_project(Role::Demiurge, repo, root, machine, manifest),
            )
    }

    /// Returns the environment of a demiurge whose directory lies in no project: the machine config's
    /// `[agents.demiurge]` alone.
    #[must_use]
    pub fn demiurge_outside_projects(machine: &AgentsConfig) -> Self {
        Self { role: Role::Demiurge, repo: None, repo_root: None, declared: table(machine, Role::Demiurge) }
    }
}

fn table(agents: &AgentsConfig, role: Role) -> RoleEnvironment {
    agents.get(&role).cloned().unwrap_or_default()
}

/// Resolves a manifest path: `~/` against `home`, an absolute path as written, anything else against `repo_root`.
///
/// # Errors
///
/// Returns [`Error::Config`] naming `key` when a relative path has no repository to resolve against.
pub fn resolve_manifest_path(raw: &str, key: &str, repo_root: Option<&Path>, home: &Path) -> Result<PathBuf> {
    if let Some(rest) = raw.strip_prefix("~/") {
        return Ok(home.join(rest));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    repo_root
        .map(|root| root.join(path))
        .ok_or_else(|| Error::Config(format!("{key} path {raw} is relative, but the agent serves no repository")))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{AgentEnvironment, AgentsConfig, McpServer, RoleEnvironment, resolve_manifest_path, role_skills};
    use crate::daemon::roles::Role;

    #[derive(serde::Deserialize)]
    struct Manifest {
        #[serde(default)]
        agents: AgentsConfig,
    }

    fn agents(toml_text: &str) -> Result<AgentsConfig, String> {
        toml::from_str::<Manifest>(toml_text).map(|m| m.agents).map_err(|err| err.to_string())
    }

    #[test]
    fn a_full_role_table_reads_every_key() {
        // Setup
        let text = r#"
            [agents.implementation]
            skills = ["skills/prompting-models", "~/.agents/skills/pangram"]
            commands = ["commands/mend.md"]
            context_files = ["~/.agents/build/AGENTS.md"]
            user_mcp_servers = ["figma"]

            [agents.implementation.mcp_servers.linear]
            url = "https://mcp.linear.app/mcp"

            [agents.implementation.mcp_servers.local]
            command = ["npx", "-y", "some-server"]
            env = { KEY = "value" }

            [agents.implementation.claude]
            settings = { enabledPlugins = { "rust-analyzer-lsp@claude-plugins-official" = true } }

            [agents.implementation.antigravity]
            settings = { plugins = { swarm = { enabled = true } } }
            hooks = "~/.agents/harnesses/antigravity/config/hooks.json"

            [agents.implementation.pi]
            extensions = ["~/.pi/agent/packages/memory"]
            "#;

        // Execute
        let parsed = agents(text).expect("parses");

        // Assert
        let role = &parsed[&Role::Implementation];
        assert_eq!(role.skills, ["skills/prompting-models", "~/.agents/skills/pangram"]);
        assert_eq!(role.commands, ["commands/mend.md"]);
        assert_eq!(role.context_files, ["~/.agents/build/AGENTS.md"]);
        assert_eq!(role.user_mcp_servers, ["figma"]);
        assert!(
            matches!(&role.mcp_servers["linear"], McpServer::Http { url, .. } if url == "https://mcp.linear.app/mcp")
        );
        assert!(
            matches!(&role.mcp_servers["local"], McpServer::Stdio { command, env } if command[0] == "npx" && env["KEY"] == "value")
        );
        let claude = role.claude.as_ref().expect("claude table");
        assert_eq!(claude.settings["enabledPlugins"]["rust-analyzer-lsp@claude-plugins-official"], true);
        let agy = role.antigravity.as_ref().expect("antigravity table");
        assert_eq!(agy.settings["plugins"]["swarm"]["enabled"], true);
        assert_eq!(agy.hooks.as_deref(), Some("~/.agents/harnesses/antigravity/config/hooks.json"));
        assert_eq!(role.pi.as_ref().expect("pi table").extensions, ["~/.pi/agent/packages/memory"]);
        assert!(!role.is_unconfigured());
    }

    #[test]
    fn a_role_the_daemon_does_not_launch_is_refused() {
        let err = agents("[agents.reviewer]\nskills = []\n").expect_err("unknown role");

        assert!(err.contains("reviewer"), "{err}");
    }

    #[test]
    fn an_unknown_key_in_a_role_table_is_refused() {
        assert!(agents("[agents.spec]\nplugins = []\n").is_err());
    }

    #[test]
    fn an_mcp_server_with_both_a_url_and_a_command_is_refused() {
        let err = agents("[agents.spec.mcp_servers.x]\nurl = \"https://x\"\ncommand = [\"x\"]\n").expect_err("both");

        assert!(err.contains("not both"), "{err}");
    }

    #[test]
    fn an_mcp_server_with_neither_a_url_nor_a_command_is_refused() {
        assert!(agents("[agents.spec.mcp_servers.x]\nenv = { A = \"b\" }\n").is_err());
    }

    #[test]
    fn a_role_with_no_table_or_only_no_context_names_nothing_extra() {
        let parsed = agents("[agents.demiurge]\nno_context = true\n").expect("parses");

        assert!(!parsed[&Role::Demiurge].is_unconfigured());
        assert!(!parsed.contains_key(&Role::Spec));
        assert!(RoleEnvironment::default().is_unconfigured());
    }

    #[test]
    fn an_empty_harness_table_counts_as_configuration() {
        let parsed = agents("[agents.spec.pi]\n").expect("parses");

        assert!(!parsed[&Role::Spec].is_unconfigured());
    }

    #[test]
    fn the_demiurge_takes_its_table_from_the_project_holding_the_daemon_directory() {
        let green = crate::ports::RepoId::parse("acme/green").expect("repo");
        let red = crate::ports::RepoId::parse("acme/red").expect("repo");
        let configured = agents("[agents.demiurge]\ncontext_files = [\"notes.md\"]\n").expect("parses");
        let empty = AgentsConfig::new();
        let projects = [(&red, Path::new("/src/red"), &empty), (&green, Path::new("/src/green"), &configured)];

        let machine = AgentsConfig::new();

        let inside = AgentEnvironment::for_demiurge(Path::new("/src/green/sub"), &machine, projects);
        let outside = AgentEnvironment::for_demiurge(Path::new("/elsewhere"), &machine, projects);

        assert_eq!(inside.repo.as_ref(), Some(&green));
        assert_eq!(inside.repo_root.as_deref(), Some(Path::new("/src/green")));
        assert_eq!(inside.declared.context_files, ["notes.md"]);
        assert_eq!(outside, AgentEnvironment::demiurge_outside_projects(&machine));
        assert_eq!(outside.role, Role::Demiurge);
    }

    #[test]
    fn the_demiurge_takes_the_innermost_project_holding_its_directory() {
        let (outer, inner) = (
            crate::ports::RepoId::parse("acme/outer").expect("repo"),
            crate::ports::RepoId::parse("acme/inner").expect("repo"),
        );
        let agents = AgentsConfig::new();
        let projects = [(&outer, Path::new("/src"), &agents), (&inner, Path::new("/src/inner"), &agents)];

        let environment = AgentEnvironment::for_demiurge(Path::new("/src/inner/sub"), &agents, projects);

        assert_eq!(environment.repo.as_ref(), Some(&inner));
    }

    #[test]
    fn the_project_manifest_carries_its_agents_tables() {
        let config =
            crate::config::ProjectConfig::parse("[agents.spec]\nskills = [\"skills/truesight\"]\n").expect("manifest");
        let bare = crate::config::ProjectConfig::parse("").expect("empty manifest");

        assert_eq!(config.agents[&Role::Spec].skills, ["skills/truesight"]);
        assert!(bare.agents.is_empty());
    }

    fn role(toml_text: &str) -> RoleEnvironment {
        agents(&format!("[agents.spec]\n{toml_text}")).expect("parses").remove(&Role::Spec).unwrap_or_default()
    }

    #[test]
    fn layered_path_lists_put_machine_entries_first_and_list_each_entry_once() {
        // Setup
        let machine = role("skills = [\"~/skills/a\", \"~/skills/shared\"]\ncontext_files = [\"~/AGENTS.md\"]\n");
        let manifest = role("skills = [\"~/skills/shared\", \"skills/b\"]\ncommands = [\"commands/x.md\"]\n");

        // Execute
        let layered = RoleEnvironment::layered(&machine, &manifest);

        // Assert
        assert_eq!(layered.skills, ["~/skills/a", "~/skills/shared", "skills/b"]);
        assert_eq!(layered.context_files, ["~/AGENTS.md"]);
        assert_eq!(layered.commands, ["commands/x.md"]);
    }

    /// Holds a scratch directory that is removed when the test ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
            let path = std::env::temp_dir().join(format!("egregore-environment-{name}-{nanos}-{}", std::process::id()));
            fs::create_dir_all(&path).expect("scratch directory");
            Self(path)
        }

        /// Writes a skill directory at `relative` and returns its path.
        fn skill(&self, relative: &str) -> PathBuf {
            let dir = self.0.join(relative);
            fs::create_dir_all(&dir).expect("skill directory");
            fs::write(dir.join("SKILL.md"), "---\nname: skill\n---\n").expect("SKILL.md");
            dir
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    #[test]
    fn an_exclusion_in_either_table_removes_skills_that_either_table_gives() {
        // Setup
        let scratch = Scratch::new("layered-exclusions");
        let (home, repo) = (scratch.0.join("home"), scratch.0.join("repo"));
        let kept_machine = scratch.skill("home/skills/kept-machine");
        let noisy_machine = scratch.skill("home/skills/noisy-machine");
        let kept_project = scratch.skill("repo/skills/kept-project");
        let noisy_project = scratch.skill("repo/skills/noisy-project");
        fs::create_dir_all(repo.join("links")).expect("links directory");
        symlink(&noisy_machine, repo.join("links/noisy-machine")).expect("link to the machine skill");
        let machine = crate::daemon::DaemonConfig::parse(&format!(
            "[agents.spec]\nskills = [\"~/skills\"]\nexclude_skills = [\"{}\"]\n",
            noisy_project.display()
        ))
        .expect("machine config")
        .agents;
        let manifest = crate::config::ProjectConfig::parse(
            "[agents.spec]\nskills = [\"skills\"]\nexclude_skills = [\"links/noisy-machine\"]\n",
        )
        .expect("manifest")
        .agents;

        // Execute
        let layered = RoleEnvironment::layered(&machine[&Role::Spec], &manifest[&Role::Spec]);
        let skills = role_skills(&layered, Role::Spec, Some(&repo), &home).expect("skills");

        // Assert
        assert_eq!(skills, [kept_machine, kept_project]);
    }

    #[test]
    fn an_exclusion_that_names_no_skill_directory_fails_the_launch() {
        // Setup
        let scratch = Scratch::new("typo-exclusion");
        let home = scratch.0.join("home");
        scratch.skill("home/skills/truesight");
        let declared = role("skills = [\"~/skills\"]\nexclude_skills = [\"~/skills/truesigth\"]\n");

        // Execute
        let refused = role_skills(&declared, Role::Spec, None, &home).expect_err("typo").to_string();

        // Assert
        assert!(refused.contains("[agents.spec] exclude_skills lists ~/skills/truesigth"), "{refused}");
        assert!(refused.contains("holds no SKILL.md"), "{refused}");
    }

    #[test]
    fn an_exclusion_that_names_a_skill_the_role_is_not_given_removes_nothing() {
        // Setup
        let scratch = Scratch::new("foreign-exclusion");
        let home = scratch.0.join("home");
        let given = scratch.skill("home/skills/truesight");
        scratch.skill("home/elsewhere/noisy");
        let declared = role("skills = [\"~/skills\"]\nexclude_skills = [\"~/elsewhere/noisy\"]\n");

        // Execute
        let skills = role_skills(&declared, Role::Spec, None, &home).expect("skills");

        // Assert
        assert_eq!(skills, [given]);
    }

    #[test]
    fn user_mcp_servers_from_both_layers_join_machine_first() {
        // Setup
        let machine = role("user_mcp_servers = [\"linear\"]\n");
        let manifest = role("user_mcp_servers = [\"figma\", \"linear\"]\n");

        // Execute
        let layered = RoleEnvironment::layered(&machine, &manifest);

        // Assert
        assert_eq!(layered.user_mcp_servers, ["linear", "figma"]);
    }

    #[test]
    fn a_role_table_naming_user_mcp_servers_is_configured() {
        // Setup
        let declared = role("user_mcp_servers = [\"linear\"]\n");

        // Execute
        let unconfigured = declared.is_unconfigured();

        // Assert
        assert!(!unconfigured);
    }

    #[test]
    fn a_manifest_mcp_server_replaces_the_machine_server_of_the_same_name() {
        // Setup
        let machine = role(
            "[agents.spec.mcp_servers.linear]\nurl = \"https://machine\"\n\
             [agents.spec.mcp_servers.memory]\ncommand = [\"memory\"]\n",
        );
        let manifest = role("[agents.spec.mcp_servers.linear]\nurl = \"https://manifest\"\n");

        // Execute
        let layered = RoleEnvironment::layered(&machine, &manifest);

        // Assert
        assert!(matches!(&layered.mcp_servers["linear"], McpServer::Http { url, .. } if url == "https://manifest"));
        assert!(matches!(&layered.mcp_servers["memory"], McpServer::Stdio { .. }));
    }

    #[test]
    fn harness_settings_merge_key_by_key_and_the_manifest_wins() {
        // Setup
        let machine = role(
            "[agents.spec.claude]\nsettings = { model = \"opus\", theme = \"dark\" }\n\
             [agents.spec.antigravity]\nhooks = \"~/hooks.json\"\n\
             [agents.spec.pi]\nextensions = [\"~/pi/memory\"]\n",
        );
        let manifest = role(
            "[agents.spec.claude]\nsettings = { model = \"fable\" }\n\
             [agents.spec.pi]\nextensions = [\"pi/local\"]\n",
        );

        // Execute
        let layered = RoleEnvironment::layered(&machine, &manifest);

        // Assert
        let claude = layered.claude.expect("claude");
        assert_eq!(claude.settings["model"], "fable");
        assert_eq!(claude.settings["theme"], "dark");
        assert_eq!(layered.antigravity.expect("antigravity").hooks.as_deref(), Some("~/hooks.json"));
        assert_eq!(layered.pi.expect("pi").extensions, ["~/pi/memory", "pi/local"]);
    }

    #[test]
    fn a_role_is_unconfigured_only_when_both_layers_name_nothing() {
        // Setup
        let empty = RoleEnvironment::default();
        let silenced = role("no_context = true\n");
        let machine_only = role("context_files = [\"~/AGENTS.md\"]\n");

        // Execute
        let neither = RoleEnvironment::layered(&empty, &empty);
        let silenced_by_machine = RoleEnvironment::layered(&silenced, &empty);
        let named_by_machine = RoleEnvironment::layered(&machine_only, &empty);

        // Assert
        assert!(neither.is_unconfigured());
        assert!(!silenced_by_machine.is_unconfigured());
        assert!(!named_by_machine.is_unconfigured());
    }

    #[test]
    fn a_project_agent_gets_the_machine_table_under_the_manifest_table() {
        // Setup
        let repo = crate::ports::RepoId::parse("acme/green").expect("repo");
        let machine = agents("[agents.implementation]\ncontext_files = [\"~/AGENTS.md\"]\n").expect("machine");
        let manifest = agents("[agents.implementation]\nskills = [\"skills/truesight\"]\n").expect("manifest");

        // Execute
        let environment =
            AgentEnvironment::for_project(Role::Implementation, &repo, Path::new("/src/green"), &machine, &manifest);
        let outside = AgentEnvironment::demiurge_outside_projects(&machine);

        // Assert
        assert_eq!(environment.declared.context_files, ["~/AGENTS.md"]);
        assert_eq!(environment.declared.skills, ["skills/truesight"]);
        assert!(outside.declared.is_unconfigured(), "the machine names nothing for the demiurge");
    }

    #[test]
    fn the_manifest_refuses_a_path_on_the_machine_and_names_the_key() {
        // Execute
        let refused = crate::config::ProjectConfig::parse("[agents.spec]\ncontext_files = [\"~/AGENTS.md\"]\n")
            .expect_err("home path")
            .to_string();
        let absolute = crate::config::ProjectConfig::parse("[agents.spec.pi]\nextensions = [\"/opt/pi\"]\n")
            .expect_err("absolute path")
            .to_string();

        // Assert
        assert!(refused.contains("~/AGENTS.md in [agents.spec] context_files"), "{refused}");
        assert!(refused.contains("machine config") && refused.contains("egregore config migrate"), "{refused}");
        assert!(absolute.contains("/opt/pi in [agents.spec] pi.extensions"), "{absolute}");
    }

    #[test]
    fn the_machine_config_refuses_a_path_relative_to_no_repository() {
        // Execute
        let refused = crate::daemon::DaemonConfig::parse("[agents.spec]\nskills = [\"skills/truesight\"]\n")
            .expect_err("relative path")
            .to_string();
        let accepted = crate::daemon::DaemonConfig::parse("[agents.spec]\nskills = [\"~/skills\", \"/opt/skills\"]\n");

        // Assert
        assert!(refused.contains("[agents.spec] skills") && refused.contains("skills/truesight"), "{refused}");
        assert_eq!(accepted.expect("machine paths").agents[&Role::Spec].skills, ["~/skills", "/opt/skills"]);
    }

    #[test]
    fn manifest_paths_resolve_against_home_or_the_repository() {
        let home = Path::new("/home/me");
        let repo = Some(Path::new("/wt/issue-1"));

        assert_eq!(resolve_manifest_path("~/x", "skills", repo, home).expect("home"), Path::new("/home/me/x"));
        assert_eq!(resolve_manifest_path("/abs", "skills", repo, home).expect("abs"), Path::new("/abs"));
        assert_eq!(
            resolve_manifest_path("skills/a", "skills", repo, home).expect("rel"),
            Path::new("/wt/issue-1/skills/a")
        );
        assert!(resolve_manifest_path("skills/a", "skills", None, home).is_err());
    }
}
