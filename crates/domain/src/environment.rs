//! What each agent role receives on top of the baseline, read from `[agents.<role>]` in the machine config and in
//! `.agents/egregore.toml`.
//!
//! Egregore builds every agent's skills, commands, context files, and MCP servers from this allowlist instead of
//! letting the harness discover what the machine has installed. The machine config names paths on the machine, and
//! the manifest names paths in the repository.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use egregore_harness_core::HookEvent;
use egregore_harness_core::environment::{CodeIntelligence, EnvironmentSpec, ToolRestrictions};

pub use egregore_harness_core::environment::{
    ANTIGRAVITY_HOOKS, AntigravityEnvironment, COMMANDS, CONTEXT_FILES, ClaudeEnvironment,
    DeclaredEnvironment as RoleEnvironment, DeclaredPath, EXCLUDE_SKILLS, EmbeddedSkill, EmbeddedSkillFile, McpServer,
    PI_EXTENSIONS, PathKind, PiEnvironment, SKILLS, is_machine_path, resolve_manifest_path,
};

use crate::daemon::roles::Role;
use crate::error::{Error, Result};
use crate::ports::RepoId;

/// The `[agents.<role>]` tables of a machine config or a project manifest, keyed by role.
pub type AgentsConfig = BTreeMap<Role, RoleEnvironment>;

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

/// Returns the skill directories a role receives: every skill its `skills` entries give, minus every skill its
/// `exclude_skills` entries give.
///
/// # Errors
///
/// Returns [`Error::Config`] when an entry is missing or names no skill directory.
pub fn role_skills(
    declared: &RoleEnvironment,
    role: Role,
    repo_root: Option<&Path>,
    home: &Path,
) -> Result<Vec<PathBuf>> {
    egregore_harness_core::environment::profile_skills(declared, role.as_str(), repo_root, home)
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
    egregore_harness_core::environment::existing_manifest_path(declared, role.as_str(), repo_root, home)
}

/// A baseline skill compiled into Egregore, and the roles that receive it.
struct RoleBaselineSkill {
    name: &'static str,
    files: &'static [EmbeddedSkillFile],
    roles: &'static [Role],
}

const EVERY_ROLE: &[Role] = &Role::ALL;
const IMPLEMENTATION: &[Role] = &[Role::Implementation];

macro_rules! skill_md {
    ($name:literal) => {
        EmbeddedSkillFile {
            path: "SKILL.md",
            content: include_str!(concat!("../../../skills/", $name, "/SKILL.md")),
            executable: false,
        }
    };
}

/// `mending`, plus every skill Egregore's prompts tell an agent to follow and every skill those name in turn, each
/// given only to the roles whose prompts reach it.
const BASELINE_SKILLS: &[RoleBaselineSkill] = &[
    RoleBaselineSkill {
        name: "mending",
        files: &[
            skill_md!("mending"),
            EmbeddedSkillFile {
                path: "scripts/mending.sh",
                content: include_str!("../../../skills/mending/scripts/mending.sh"),
                executable: true,
            },
        ],
        roles: EVERY_ROLE,
    },
    RoleBaselineSkill {
        name: "implementation-flow",
        files: &[skill_md!("implementation-flow")],
        roles: IMPLEMENTATION,
    },
    RoleBaselineSkill { name: "commit-standards", files: &[skill_md!("commit-standards")], roles: IMPLEMENTATION },
    RoleBaselineSkill { name: "pr-authoring", files: &[skill_md!("pr-authoring")], roles: IMPLEMENTATION },
    RoleBaselineSkill { name: "issue-authoring", files: &[skill_md!("issue-authoring")], roles: EVERY_ROLE },
    RoleBaselineSkill { name: "branch-standards", files: &[skill_md!("branch-standards")], roles: IMPLEMENTATION },
    RoleBaselineSkill { name: "humanize", files: &[skill_md!("humanize")], roles: IMPLEMENTATION },
    RoleBaselineSkill { name: "humanize-technical", files: &[skill_md!("humanize-technical")], roles: IMPLEMENTATION },
];

/// Returns the embedded baseline skills `role` receives.
#[must_use]
pub fn baseline_skills(role: Role) -> Vec<EmbeddedSkill> {
    BASELINE_SKILLS
        .iter()
        .filter(|skill| skill.roles.contains(&role))
        .map(|skill| EmbeddedSkill { name: skill.name, files: skill.files })
        .collect()
}

/// The environment one launch asks for: its role, the repository it serves, and the role's declared set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentEnvironment {
    pub role: Role,
    /// The project the agent serves, or `None` for an aeon outside every project.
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

    /// Returns the aeon's environment in the project whose checkout holds `daemon_cwd`, or the machine config's
    /// `[agents.aeon]` alone when no project holds it.
    #[must_use]
    pub fn for_aeon<'a>(
        daemon_cwd: &Path,
        machine: &AgentsConfig,
        projects: impl IntoIterator<Item = (&'a RepoId, &'a Path, &'a AgentsConfig)>,
    ) -> Self {
        projects
            .into_iter()
            .filter(|(_, root, _)| daemon_cwd.starts_with(root))
            .max_by_key(|(_, root, _)| root.components().count())
            .map_or_else(
                || Self::aeon_outside_projects(machine),
                |(repo, root, manifest)| Self::for_project(Role::Aeon, repo, root, machine, manifest),
            )
    }

    /// Returns the environment of an aeon whose directory lies in no project: the machine config's
    /// `[agents.aeon]` alone.
    #[must_use]
    pub fn aeon_outside_projects(machine: &AgentsConfig) -> Self {
        Self { role: Role::Aeon, repo: None, repo_root: None, declared: table(machine, Role::Aeon) }
    }

    /// Converts this role-aware environment request into the domain-free harness [`EnvironmentSpec`].
    #[must_use]
    pub fn to_environment_spec(&self) -> EnvironmentSpec {
        let scope_label =
            self.repo.as_ref().map_or_else(|| "no-project".to_owned(), |repo| repo.to_string().replace('/', "__"));
        let hook_events = match self.role {
            Role::Aeon => vec![HookEvent::Secrets, HookEvent::Filter],
            Role::Spec | Role::Implementation => {
                vec![HookEvent::Start, HookEvent::Guard, HookEvent::Secrets, HookEvent::Filter, HookEvent::Stop]
            }
        };
        let removed_tools = match self.role {
            Role::Spec => ToolRestrictions {
                claude: vec!["Edit".to_owned(), "NotebookEdit".to_owned()],
                pi: vec!["edit".to_owned()],
            },
            Role::Implementation | Role::Aeon => ToolRestrictions::default(),
        };
        let code_intelligence =
            if self.role == Role::Aeon { CodeIntelligence::Disabled } else { CodeIntelligence::Enabled };
        EnvironmentSpec {
            scope_label,
            profile_label: self.role.as_str().to_owned(),
            repo_root: self.repo_root.clone(),
            declared: self.declared.clone(),
            baseline_skills: baseline_skills(self.role),
            hook_events,
            removed_tools,
            code_intelligence,
        }
    }
}

fn table(agents: &AgentsConfig, role: Role) -> RoleEnvironment {
    agents.get(&role).cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        AgentEnvironment, AgentsConfig, McpServer, RoleEnvironment, baseline_skills, resolve_manifest_path, role_skills,
    };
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
        let parsed = agents("[agents.aeon]\nno_context = true\n").expect("parses");

        assert!(!parsed[&Role::Aeon].is_unconfigured());
        assert!(!parsed.contains_key(&Role::Spec));
        assert!(RoleEnvironment::default().is_unconfigured());
    }

    #[test]
    fn an_empty_harness_table_counts_as_configuration() {
        let parsed = agents("[agents.spec.pi]\n").expect("parses");

        assert!(!parsed[&Role::Spec].is_unconfigured());
    }

    #[test]
    fn the_aeon_takes_its_table_from_the_project_holding_the_daemon_directory() {
        let green = crate::ports::RepoId::parse("acme/green").expect("repo");
        let red = crate::ports::RepoId::parse("acme/red").expect("repo");
        let configured = agents("[agents.aeon]\ncontext_files = [\"notes.md\"]\n").expect("parses");
        let empty = AgentsConfig::new();
        let projects = [(&red, Path::new("/src/red"), &empty), (&green, Path::new("/src/green"), &configured)];

        let machine = AgentsConfig::new();

        let inside = AgentEnvironment::for_aeon(Path::new("/src/green/sub"), &machine, projects);
        let outside = AgentEnvironment::for_aeon(Path::new("/elsewhere"), &machine, projects);

        assert_eq!(inside.repo.as_ref(), Some(&green));
        assert_eq!(inside.repo_root.as_deref(), Some(Path::new("/src/green")));
        assert_eq!(inside.declared.context_files, ["notes.md"]);
        assert_eq!(outside, AgentEnvironment::aeon_outside_projects(&machine));
        assert_eq!(outside.role, Role::Aeon);
    }

    #[test]
    fn the_aeon_takes_the_innermost_project_holding_its_directory() {
        let (outer, inner) = (
            crate::ports::RepoId::parse("acme/outer").expect("repo"),
            crate::ports::RepoId::parse("acme/inner").expect("repo"),
        );
        let agents = AgentsConfig::new();
        let projects = [(&outer, Path::new("/src"), &agents), (&inner, Path::new("/src/inner"), &agents)];

        let environment = AgentEnvironment::for_aeon(Path::new("/src/inner/sub"), &agents, projects);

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
        let outside = AgentEnvironment::aeon_outside_projects(&machine);

        // Assert
        assert_eq!(environment.declared.context_files, ["~/AGENTS.md"]);
        assert_eq!(environment.declared.skills, ["skills/truesight"]);
        assert!(outside.declared.is_unconfigured(), "the machine names nothing for the aeon");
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

    /// The texts each role's agent reads, relative to the repository root. A text sent to more than one role is listed
    /// under each.
    const ROLE_PROMPTS: &[(Role, &[&str])] = &[
        (
            Role::Spec,
            &[
                "crates/engine/src/prompts/daemon_spec_prompt.md",
                "crates/engine/src/prompts/spec_landing.md",
                "crates/engine/src/prompts/reporting_section.md",
                "crates/engine/src/prompts/aeon_report_instruction.md",
                "crates/engine/src/prompts/decision_answer_message.md",
                "crates/domain/src/daemon/stall/prompts/nudge.md",
                "crates/domain/src/daemon/stall/prompts/nudge_no_spec.md",
                "crates/domain/src/daemon/stall/prompts/nudge_same_status.md",
                "harness/env/src/environment/prompts/herdr_instructions.md",
            ],
        ),
        (
            Role::Implementation,
            &[
                "crates/engine/src/prompts/daemon_kickoff_prompt.md",
                "crates/engine/src/prompts/kickoff_spec_section.md",
                "crates/engine/src/prompts/kickoff_review_passes_section.md",
                "crates/engine/src/prompts/decisions_prompt.md",
                "crates/engine/src/prompts/reporting_section.md",
                "crates/engine/src/prompts/aeon_report_instruction.md",
                "crates/engine/src/prompts/ci_repair_prompt.md",
                "crates/engine/src/prompts/comment_handover_prompt.md",
                "crates/engine/src/prompts/conflict_repair_prompt.md",
                "crates/engine/src/prompts/decision_answer_message.md",
                "crates/engine/src/daemon/prompts/verdict_message.md",
                "crates/engine/src/daemon/prompts/verdict_triage_run.md",
                "crates/domain/src/daemon/prompts/branch_update_message.md",
                "crates/domain/src/daemon/prompts/ci_repair_failed_run.md",
                "crates/domain/src/daemon/prompts/ci_repair_message.md",
                "crates/domain/src/daemon/prompts/comment_message.md",
                "crates/domain/src/daemon/prompts/conflict_message.md",
                "crates/domain/src/daemon/prompts/stack_closed_message.md",
                "crates/domain/src/daemon/prompts/stack_merged_message.md",
                "crates/domain/src/daemon/stall/prompts/nudge.md",
                "crates/domain/src/daemon/stall/prompts/nudge_no_pull_request.md",
                "crates/domain/src/daemon/stall/prompts/nudge_red_ci.md",
                "crates/domain/src/daemon/stall/prompts/nudge_same_status.md",
                "harness/env/src/environment/prompts/herdr_instructions.md",
            ],
        ),
        (
            Role::Aeon,
            &[
                "crates/engine/src/prompts/aeon_prompt.md",
                "crates/engine/src/prompts/aeon_watch_prompt.md",
                "crates/engine/src/prompts/decision_channel_answer_note.md",
                "crates/engine/src/prompts/decision_raised_note.md",
                "crates/domain/src/daemon/prompts/spec_review_request_message.md",
                "harness/env/src/environment/prompts/herdr_instructions.md",
            ],
        ),
    ];

    /// Markdown under `crates/` and `harness/` that no launched agent reads: the classifier's prompt and the snag
    /// issue body.
    const NOT_AGENT_PROMPTS: &[&str] =
        &["crates/classify/src/prompts/classify_prompt.md", "crates/engine/src/snag_issue_template.md"];

    fn repo_root() -> &'static Path {
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
    }

    fn backticked_words(text: &str) -> impl Iterator<Item = &str> {
        text.split('`').skip(1).step_by(2)
    }

    fn collect_markdown_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                collect_markdown_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "md") {
                out.push(path);
            }
        }
    }

    fn read(relative: &str) -> String {
        fs::read_to_string(repo_root().join(relative)).expect("prompt")
    }

    fn repo_skills() -> BTreeSet<String> {
        fs::read_dir(repo_root().join("skills"))
            .expect("skills dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .collect()
    }

    fn skills_reached(texts: &[String], repo_skills: &BTreeSet<String>) -> BTreeSet<String> {
        let named = |text: &str| -> Vec<String> {
            backticked_words(text).filter(|word| repo_skills.contains(*word)).map(str::to_owned).collect()
        };
        let mut reached = BTreeSet::new();
        let mut pending: Vec<String> =
            texts.iter().flat_map(|text| named(text)).chain(["mending".to_owned()]).collect();
        while let Some(skill) = pending.pop() {
            if reached.insert(skill.clone()) {
                pending.extend(named(&read(&format!("skills/{skill}/SKILL.md"))));
            }
        }
        reached
    }

    #[test]
    fn each_role_gets_exactly_the_skills_its_prompts_name_in_turn_and_mending() {
        // Setup
        let repo_skills = repo_skills();

        for (role, prompts) in ROLE_PROMPTS {
            let texts: Vec<String> = prompts.iter().map(|prompt| read(prompt)).collect();

            // Execute
            let expected = skills_reached(&texts, &repo_skills);
            let given: BTreeSet<String> =
                baseline_skills(*role).into_iter().map(|skill| skill.name.to_owned()).collect();

            // Assert
            assert_eq!(given, expected, "the {} role", role.as_str());
        }
    }

    #[test]
    fn every_prompt_file_belongs_to_a_role() {
        // Setup
        let mut files = Vec::new();
        for tier in ["crates", "harness"] {
            for crate_dir in fs::read_dir(repo_root().join(tier)).expect("tier dir") {
                let src = crate_dir.expect("entry").path().join("src");
                if src.is_dir() {
                    collect_markdown_files(&src, &mut files);
                }
            }
        }
        let listed: BTreeSet<&str> = ROLE_PROMPTS
            .iter()
            .flat_map(|(_, prompts)| prompts.iter().copied())
            .chain(NOT_AGENT_PROMPTS.iter().copied())
            .collect();

        // Execute
        let unlisted: Vec<String> = files
            .iter()
            .map(|path| path.strip_prefix(repo_root()).expect("under the repository").display().to_string())
            .filter(|relative| !listed.contains(relative.as_str()))
            .collect();

        // Assert
        assert!(unlisted.is_empty(), "prompts no role lists: {unlisted:?}");
        assert!(files.len() > NOT_AGENT_PROMPTS.len(), "the walk found the prompts");
    }
}
