//! What each agent role receives on top of the baseline, read from `[agents.<role>]` in `.agents/egregore.toml`.
//!
//! Egregore builds every agent's skills, commands, context files, and MCP servers from this allowlist instead of
//! letting the harness discover what the machine has installed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::daemon::roles::Role;
use crate::error::{Error, Result};
use crate::ports::RepoId;

/// The `[agents.<role>]` tables of a project manifest, keyed by role.
pub type AgentsConfig = BTreeMap<Role, RoleEnvironment>;

/// What one role receives on top of the baseline.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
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
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServer>,
    /// Silences the warning the daemon logs when a role gets the baseline alone.
    #[serde(default)]
    pub no_context: bool,
    pub claude: Option<ClaudeEnvironment>,
    pub antigravity: Option<AntigravityEnvironment>,
    pub pi: Option<PiEnvironment>,
}

impl RoleEnvironment {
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
/// link still matches.
///
/// # Errors
///
/// Returns [`Error::Config`] when an entry is missing or holds no skill, or when an exclusion removes nothing, which
/// is most likely a typo that would otherwise let the skill through.
pub fn role_skills(
    declared: &RoleEnvironment,
    role: Role,
    repo_root: Option<&Path>,
    home: &Path,
) -> Result<Vec<PathBuf>> {
    let expand = |key: &'static str, raws: &[String]| -> Result<Vec<(String, Vec<PathBuf>)>> {
        raws.iter()
            .map(|raw| {
                let declared = DeclaredPath { key, raw, kind: PathKind::Skills };
                Ok((raw.clone(), skills_in(&existing_manifest_path(declared, role, repo_root, home)?)))
            })
            .collect()
    };
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let included: Vec<PathBuf> = expand(SKILLS, &declared.skills)?.into_iter().flat_map(|(_, skills)| skills).collect();
    let included_resolved: Vec<PathBuf> = included.iter().map(|skill| resolved(skill)).collect();
    let mut excluded = Vec::new();
    for (raw, skills) in expand(EXCLUDE_SKILLS, &declared.exclude_skills)? {
        let skills: Vec<PathBuf> = skills.iter().map(|skill| resolved(skill)).collect();
        if !skills.iter().any(|skill| included_resolved.contains(skill)) {
            return Err(Error::Config(format!(
                "[agents.{role}] {EXCLUDE_SKILLS} lists {raw}, but no {SKILLS} entry gives that skill"
            )));
        }
        excluded.extend(skills);
    }
    Ok(included
        .into_iter()
        .zip(included_resolved)
        .filter(|(_, real)| !excluded.contains(real))
        .map(|(skill, _)| skill)
        .collect())
}

/// Returns the sentence telling the maintainer a role has no table and how to silence the warning.
#[must_use]
pub fn missing_table_notice(role: Role) -> String {
    format!(".agents/egregore.toml has no [agents.{role}]. Set no_context = true there to silence this.")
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcpServer {
    command: Option<Vec<String>>,
    env: Option<BTreeMap<String, String>>,
    url: Option<String>,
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
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeEnvironment {
    #[serde(default)]
    pub settings: Map<String, Value>,
}

/// Antigravity's plugins (through `config.json` settings) and an extra hooks file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AntigravityEnvironment {
    #[serde(default)]
    pub settings: Map<String, Value>,
    pub hooks: Option<String>,
}

/// pi extensions loaded on top of the user's own packages.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiEnvironment {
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
    /// Returns the environment `role` gets in the project `repo` checked out at `repo_root`.
    #[must_use]
    pub fn for_project(role: Role, repo: &RepoId, repo_root: &Path, agents: &AgentsConfig) -> Self {
        Self {
            role,
            repo: Some(repo.clone()),
            repo_root: Some(repo_root.to_path_buf()),
            declared: agents.get(&role).cloned().unwrap_or_default(),
        }
    }

    /// Returns the demiurge's environment: `[agents.demiurge]` of the project whose checkout holds `daemon_cwd`, or
    /// the baseline alone when no project holds it.
    #[must_use]
    pub fn for_demiurge<'a>(
        daemon_cwd: &Path,
        projects: impl IntoIterator<Item = (&'a RepoId, &'a Path, &'a AgentsConfig)>,
    ) -> Self {
        projects
            .into_iter()
            .filter(|(_, root, _)| daemon_cwd.starts_with(root))
            .max_by_key(|(_, root, _)| root.components().count())
            .map_or_else(Self::demiurge_outside_projects, |(repo, root, agents)| {
                Self::for_project(Role::Demiurge, repo, root, agents)
            })
    }

    /// Returns the baseline-only environment of a demiurge whose directory lies in no project.
    #[must_use]
    pub fn demiurge_outside_projects() -> Self {
        Self { role: Role::Demiurge, repo: None, repo_root: None, declared: RoleEnvironment::default() }
    }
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
    use std::path::Path;

    use super::{AgentEnvironment, AgentsConfig, McpServer, RoleEnvironment, resolve_manifest_path};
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
        let parsed = agents(
            r#"
            [agents.implementation]
            skills = ["skills/prompting-models", "~/.agents/skills/pangram"]
            commands = ["commands/mend.md"]
            context_files = ["~/.agents/build/AGENTS.md"]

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
            "#,
        )
        .expect("parses");

        let role = &parsed[&Role::Implementation];
        assert_eq!(role.skills, ["skills/prompting-models", "~/.agents/skills/pangram"]);
        assert_eq!(role.commands, ["commands/mend.md"]);
        assert_eq!(role.context_files, ["~/.agents/build/AGENTS.md"]);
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

        let inside = AgentEnvironment::for_demiurge(Path::new("/src/green/sub"), projects);
        let outside = AgentEnvironment::for_demiurge(Path::new("/elsewhere"), projects);

        assert_eq!(inside.repo.as_ref(), Some(&green));
        assert_eq!(inside.repo_root.as_deref(), Some(Path::new("/src/green")));
        assert_eq!(inside.declared.context_files, ["notes.md"]);
        assert_eq!(outside, AgentEnvironment::demiurge_outside_projects());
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

        let environment = AgentEnvironment::for_demiurge(Path::new("/src/inner/sub"), projects);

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
