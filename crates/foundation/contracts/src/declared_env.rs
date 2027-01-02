//! Declared harness environment configuration shared between `crates/config` and `crates/harness/core`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::model_attribution::ModelAttribution;

/// Manifest keys of the paths a role table names.
pub const SKILLS: &str = "skills";
pub const EXCLUDE_SKILLS: &str = "exclude_skills";
pub const COMMANDS: &str = "commands";
pub const CONTEXT_FILES: &str = "context_files";
pub const ANTIGRAVITY_HOOKS: &str = "antigravity.hooks";
pub const PI_EXTENSIONS: &str = "pi.extensions";

/// What one role receives on top of the baseline.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeclaredEnvironment {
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
    /// MCP servers the role receives, defined here by name, each a `command` or a `url`, over `user_mcp_servers`.
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServer>,
    /// Silences the warning the daemon logs when a role gets the baseline alone.
    #[serde(default)]
    pub no_context: bool,
    /// Allows the agent's commits and pull request descriptions to carry model attribution, such as a
    /// `Co-Authored-By` trailer naming a model. Off by default.
    pub model_attribution: Option<ModelAttribution>,
    /// Settings only Claude Code reads.
    pub claude: Option<ClaudeEnvironment>,
    /// Settings and hooks only Antigravity reads.
    pub antigravity: Option<AntigravityEnvironment>,
    /// Extensions only pi loads.
    pub pi: Option<PiEnvironment>,
}

impl DeclaredEnvironment {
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
            model_attribution: manifest.model_attribution.or(machine.model_attribution),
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
    /// `model_attribution` gives the role no context, so it does not count.
    #[must_use]
    pub fn is_unconfigured(&self) -> bool {
        *self == Self { model_attribution: self.model_attribution, ..Self::default() }
    }

    /// Returns whether the role's commits and pull requests may carry model attribution, which they may not unless a
    /// table says so.
    #[must_use]
    pub fn model_attribution(&self) -> ModelAttribution {
        self.model_attribution.unwrap_or_default()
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
pub fn is_machine_path(raw: &str) -> bool {
    raw.starts_with("~/") || raw.starts_with('/')
}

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
#[must_use]
pub fn skills_in(path: &Path) -> Vec<PathBuf> {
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

/// Returns the skill directories a profile receives: every skill its `skills` entries give, minus every skill its
/// `exclude_skills` entries give. Paths are compared once links are resolved, so an exclusion written through a
/// link still matches. An exclusion may name a skill that no `skills` entry gives, so a machine config exclusion
/// aimed at one project's skill leaves the profile's launches in other projects alone.
///
/// # Errors
///
/// Returns [`Error::Config`] when an entry is missing or names no skill directory. For an exclusion, that is most
/// likely a typo that would otherwise let the skill through.
pub fn profile_skills(
    declared: &DeclaredEnvironment,
    profile_label: &str,
    repo_root: Option<&Path>,
    home: &Path,
) -> Result<Vec<PathBuf>> {
    let expand = |key: &'static str, raws: &[String]| -> Result<Vec<PathBuf>> {
        let mut skills = Vec::new();
        for raw in raws {
            let declared = DeclaredPath { key, raw, kind: PathKind::Skills };
            skills.extend(skills_in(&existing_manifest_path(declared, profile_label, repo_root, home)?));
        }
        Ok(skills)
    };
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let included = expand(SKILLS, &declared.skills)?;
    let excluded: Vec<PathBuf> =
        expand(EXCLUDE_SKILLS, &declared.exclude_skills)?.iter().map(|skill| resolved(skill)).collect();
    Ok(included.into_iter().filter(|skill| !excluded.contains(&resolved(skill))).collect())
}

/// Resolves `declared` with [`resolve_manifest_path`] and checks it is the kind its key needs.
///
/// # Errors
///
/// Returns [`Error::Config`] naming the profile, the key, the path as written, and what is wrong with it.
pub fn existing_manifest_path(
    declared: DeclaredPath<'_>,
    profile_label: &str,
    repo_root: Option<&Path>,
    home: &Path,
) -> Result<PathBuf> {
    let DeclaredPath { key, raw, kind } = declared;
    let qualified = format!("[agents.{profile_label}] {key}");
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

/// One file of an embedded baseline skill, its path relative to the skill directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedSkillFile {
    pub path: &'static str,
    pub content: &'static str,
}

/// A baseline skill compiled into a caller binary and handed to the environment builder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedSkill {
    pub name: &'static str,
    pub files: &'static [EmbeddedSkillFile],
}

#[cfg(test)]
mod tests {
    use super::DeclaredEnvironment;
    use crate::model_attribution::ModelAttribution;

    fn table(model_attribution: Option<ModelAttribution>) -> DeclaredEnvironment {
        DeclaredEnvironment { model_attribution, ..DeclaredEnvironment::default() }
    }

    #[test]
    fn model_attribution_is_refused_unless_a_table_allows_it_and_the_manifest_wins() {
        // Setup
        let (on, off, unset) =
            (table(Some(ModelAttribution::Allowed)), table(Some(ModelAttribution::Refused)), table(None));

        // Execute
        let layered = [(&unset, &unset), (&on, &off), (&off, &on), (&on, &unset)]
            .map(|(machine, manifest)| DeclaredEnvironment::layered(machine, manifest).model_attribution());

        // Assert
        assert_eq!(
            layered,
            [
                ModelAttribution::Refused,
                ModelAttribution::Refused,
                ModelAttribution::Allowed,
                ModelAttribution::Allowed
            ]
        );
    }

    #[test]
    fn a_role_that_only_sets_model_attribution_is_unconfigured() {
        // Setup
        let role = table(Some(ModelAttribution::Allowed));

        // Execute
        let unconfigured = role.is_unconfigured();

        // Assert
        assert!(unconfigured);
    }

    #[test]
    fn a_role_that_names_anything_besides_model_attribution_is_configured() {
        // Setup
        let role = DeclaredEnvironment { no_context: true, ..table(Some(ModelAttribution::Allowed)) };

        // Execute
        let unconfigured = role.is_unconfigured();

        // Assert
        assert!(!unconfigured);
    }
}
