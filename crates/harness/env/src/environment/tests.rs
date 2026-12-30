use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

use egregore_contracts::model_attribution::ModelAttribution;
use egregore_harness_core::environment::{
    AntigravityEnvironment, ClaudeEnvironment, CodeIntelligence, Compaction, DeclaredEnvironment as RoleEnvironment,
    EmbeddedSkill, EmbeddedSkillFile, EnvironmentSpec, McpServer, PiEnvironment, Subagents, ToolRestrictions,
};
use egregore_harness_core::{HarnessKind as Harness, HookEvent};

use super::{LaunchEnvironment, Machine, prepare};
use crate::flag_value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Spec,
    Implementation,
    Aeon,
}

impl Role {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Spec => "spec",
            Self::Implementation => "implementation",
            Self::Aeon => "aeon",
        }
    }
}

const MENDING_FILES: &[EmbeddedSkillFile] =
    &[EmbeddedSkillFile { path: "SKILL.md", content: "---\nname: mending\n---\n" }];
const ISSUE_FILES: &[EmbeddedSkillFile] =
    &[EmbeddedSkillFile { path: "SKILL.md", content: "---\nname: issue-authoring\n---\n" }];
const IMPL_FILES: &[EmbeddedSkillFile] =
    &[EmbeddedSkillFile { path: "SKILL.md", content: "---\nname: implementation-flow\n---\n" }];
const BRANCH_FILES: &[EmbeddedSkillFile] =
    &[EmbeddedSkillFile { path: "SKILL.md", content: "---\nname: branch-standards\n---\n" }];
const COMMIT_FILES: &[EmbeddedSkillFile] =
    &[EmbeddedSkillFile { path: "SKILL.md", content: "---\nname: commit-standards\n---\n" }];
const HUMANIZE_FILES: &[EmbeddedSkillFile] =
    &[EmbeddedSkillFile { path: "SKILL.md", content: "---\nname: humanize\n---\n" }];
const HUMANIZE_TECH_FILES: &[EmbeddedSkillFile] =
    &[EmbeddedSkillFile { path: "SKILL.md", content: "---\nname: humanize-technical\n---\n" }];
const PR_FILES: &[EmbeddedSkillFile] =
    &[EmbeddedSkillFile { path: "SKILL.md", content: "---\nname: pr-authoring\n---\n" }];

fn baseline_skills(role: Role) -> Vec<EmbeddedSkill> {
    let mut skills = vec![
        EmbeddedSkill { name: "mending", files: MENDING_FILES },
        EmbeddedSkill { name: "issue-authoring", files: ISSUE_FILES },
    ];
    if role == Role::Implementation {
        skills.extend([
            EmbeddedSkill { name: "branch-standards", files: BRANCH_FILES },
            EmbeddedSkill { name: "commit-standards", files: COMMIT_FILES },
            EmbeddedSkill { name: "humanize", files: HUMANIZE_FILES },
            EmbeddedSkill { name: "humanize-technical", files: HUMANIZE_TECH_FILES },
            EmbeddedSkill { name: "implementation-flow", files: IMPL_FILES },
            EmbeddedSkill { name: "pr-authoring", files: PR_FILES },
        ]);
    }
    skills
}

fn environment_spec(role: Role, repo_root: Option<PathBuf>, declared: RoleEnvironment) -> EnvironmentSpec {
    EnvironmentSpec {
        scope_label: "acme__green".to_owned(),
        profile_label: role.as_str().to_owned(),
        repo_root,
        declared,
        baseline_skills: baseline_skills(role),
        hook_events: match role {
            Role::Aeon => vec![HookEvent::Secrets, HookEvent::Filter],
            Role::Spec | Role::Implementation => {
                vec![HookEvent::Start, HookEvent::Guard, HookEvent::Secrets, HookEvent::Filter, HookEvent::Stop]
            }
        },
        removed_tools: match role {
            Role::Spec => ToolRestrictions {
                claude: vec!["Edit".to_owned(), "NotebookEdit".to_owned()],
                pi: vec!["edit".to_owned()],
            },
            Role::Implementation | Role::Aeon => ToolRestrictions::default(),
        },
        code_intelligence: if role == Role::Aeon { CodeIntelligence::Disabled } else { CodeIntelligence::Enabled },
        subagents: Subagents::Herdr,
        compaction: Compaction::At(400_000),
        limits: None,
    }
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A fake machine whose harnesses all have `truesight` and a user instruction file installed, and a repository with
/// an `AGENTS.md`, an extra context file, and a `prompting-models` skill.
struct Fixture {
    root: PathBuf,
    machine: Machine,
}

impl Fixture {
    fn new() -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("egregore-environment-{}-{id}", std::process::id()));
        drop(fs::remove_dir_all(&root));
        let machine = Machine::new(&root.join("home"), &root.join("state"));
        let fixture = Self { root, machine };
        fixture.install_machine();
        fixture.write("repo/AGENTS.md", "## Crate boundaries\n");
        fixture.write("repo/extra.md", "The marker word is ZEBRAQUILL.\n");
        fixture.write("repo/skills/prompting-models/SKILL.md", "---\nname: prompting-models\n---\n");
        fixture
    }

    fn install_machine(&self) {
        for skills in ["home/.claude/skills", "home/.gemini/config/skills", "home/.pi/agent/skills"] {
            self.write(&format!("{skills}/truesight/SKILL.md"), "---\nname: truesight\n---\n");
        }
        self.write("home/.claude/CLAUDE.md", "Ganbatte!\n");
        self.write(
            "home/.claude.json",
            r#"{"numStartups":3,"mcpServers":{"linear":{"type":"http","url":"https://x"},"playwright":{"command":"pw"}}}"#,
        );
        self.write("home/.gemini/AGENTS.md", "Ganbatte!\n");
        self.write("home/.pi/agent/AGENTS.md", "Ganbatte!\n");
        self.write(
            "home/.claude/settings.json",
            r#"{"permissions":{"allow":["Bash(ls)"]},"awaySummaryEnabled":true,"enabledPlugins":{"swift-lsp@x":true},
               "pluginConfigs":{"a@b":{}},"hooks":{"Stop":[{"hooks":[{"type":"command","command":"memory ingest"}]}]}}"#,
        );
        self.write("home/.gemini/config/config.json", r#"{"theme":"dark","plugins":{"swarm":{"enabled":true}}}"#);
        self.write(
            "home/.gemini/config/hooks.json",
            r#"{"memory":{"Stop":[{"type":"command","command":"memory ingest"}]}}"#,
        );
        self.write(
            "home/.gemini/config/mcp_config.json",
            r#"{"mcpServers":{"linear":{"serverUrl":"https://x"},"playwright":{"command":"pw"}}}"#,
        );
        self.write("home/.gemini/antigravity-cli/state.db", "state");
        self.write("home/.pi/agent/auth.json", "{}");
        self.write("home/.pi/agent/models.json", "{}");
        self.write(
            "home/.pi/agent/settings.json",
            r#"{"defaultProvider":"openrouter","packages":["./packages/memory"]}"#,
        );
        self.write(
            "home/.pi/agent/mcp.json",
            r#"{"mcpServers":{"linear":{"url":"https://x"},"playwright":{"command":"pw"}}}"#,
        );
        self.write("home/.pi/agent/prompts/mend.md", "Mend.\n");
    }

    fn write(&self, relative: &str, content: &str) {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, content).expect("write");
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn environment(&self, role: Role, declared: RoleEnvironment) -> EnvironmentSpec {
        environment_spec(role, Some(self.repo()), declared)
    }

    fn restricted(&self) -> EnvironmentSpec {
        self.environment(
            Role::Spec,
            RoleEnvironment {
                skills: vec!["skills/prompting-models".to_owned()],
                context_files: vec!["extra.md".to_owned()],
                ..RoleEnvironment::default()
            },
        )
    }

    fn build(&self, environment: &EnvironmentSpec, harness: Harness) -> (LaunchEnvironment, PathBuf) {
        self.build_with_context(environment, harness, None)
    }

    fn build_with_context(
        &self,
        environment: &EnvironmentSpec,
        harness: Harness,
        extra_context: Option<&str>,
    ) -> (LaunchEnvironment, PathBuf) {
        let launch = prepare(environment, harness, &self.machine, extra_context).expect("environment builds");
        let dir = environment_dir_of(&launch, harness);
        (launch, dir)
    }

    fn role_dir(&self, role: Role, harness: Harness) -> PathBuf {
        self.root.join("state/egregore/environments/acme__green").join(role.as_str()).join(harness.as_str())
    }
}

/// Returns the environment directory a launch points its harness at.
fn environment_dir_of(launch: &LaunchEnvironment, harness: Harness) -> PathBuf {
    let path = match harness {
        Harness::Claude => flag_value(&launch.flags, "--settings").map(|settings| Path::new(settings).parent()),
        Harness::Antigravity => flag_value(&launch.flags, "--gemini_dir").map(|dir| Some(Path::new(dir))),
        Harness::Pi => flag_value(&launch.flags, "--agent-dir").map(|dir| Some(Path::new(dir))),
    };
    path.flatten().expect("launch names its environment").to_path_buf()
}

impl Drop for Fixture {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.root));
    }
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("dir")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn expected_skills(role: Role, extra: &[&str]) -> Vec<String> {
    let mut names: Vec<String> = baseline_skills(role)
        .into_iter()
        .map(|skill| skill.name.to_owned())
        .chain(extra.iter().map(|name| (*name).to_owned()))
        .collect();
    names.sort();
    names
}

fn json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).expect("json file")).expect("json")
}

#[test]
fn claude_gets_the_baseline_and_the_role_set_and_nothing_the_machine_installed() {
    let fixture = Fixture::new();

    let (launch, dir) = fixture.build(&fixture.restricted(), Harness::Claude);

    assert_eq!(names_in(&dir.join("plugin/skills")), expected_skills(Role::Spec, &["prompting-models"]));
    let context = fs::read_to_string(dir.join("context.md")).expect("context");
    assert!(context.contains("ZEBRAQUILL"), "{context}");
    assert!(context.contains("Crate boundaries"), "{context}");
    assert!(!context.contains("Ganbatte"), "{context}");
    assert_eq!(flag_value(&launch.flags, "--setting-sources"), Some(""));
    assert_eq!(flag_value(&launch.flags, "--plugin-dir"), Some(dir.join("plugin").to_str().expect("utf8")));
    assert_eq!(flag_value(&launch.flags, "--mcp-config"), Some(dir.join("mcp.json").to_str().expect("utf8")));
    assert_eq!(
        flag_value(&launch.flags, "--append-system-prompt-file"),
        Some(dir.join("context.md").to_str().expect("utf8"))
    );
    assert!(!launch.flags.iter().any(|flag| flag == "--strict-mcp-config"), "the MCP config alone names the servers");
    assert!(!launch.flags.iter().any(|flag| flag == "--safe-mode" || flag == "--bare"));
    assert_eq!(json(&dir.join("mcp.json")), serde_json::json!({ "mcpServers": {} }), "the role names no server");
}

#[test]
fn claude_keeps_the_users_general_settings_and_hooks_but_not_their_plugins() {
    let fixture = Fixture::new();

    let (launch, dir) = fixture.build(&fixture.restricted(), Harness::Claude);

    let settings = json(&dir.join("settings.json"));
    assert_eq!(flag_value(&launch.flags, "--settings"), Some(dir.join("settings.json").to_str().expect("utf8")));
    assert_eq!(settings["permissions"]["allow"][0], "Bash(ls)");
    assert_eq!(settings["awaySummaryEnabled"], true);
    assert_eq!(settings["hooks"]["Stop"][0]["hooks"][0]["command"], "memory ingest");
    assert!(settings.get("enabledPlugins").is_none() && settings.get("pluginConfigs").is_none(), "{settings}");
    assert_eq!(settings["autoMemoryEnabled"], false);
}

/// Returns the `attribution` Claude Code launches with for a role whose own `claude.settings` asks for a trailer,
/// under `model_attribution`.
fn claude_attribution(model_attribution: Option<ModelAttribution>) -> Value {
    let fixture = Fixture::new();
    fixture.write("home/.claude/settings.json", r#"{"attribution":{"commit":"the user's trailer"}}"#);
    let settings = serde_json::json!({ "attribution": { "commit": "the role's trailer" } });
    let declared = RoleEnvironment {
        claude: Some(ClaudeEnvironment { settings: settings.as_object().expect("object").clone() }),
        model_attribution,
        ..RoleEnvironment::default()
    };
    let (_, dir) = fixture.build(&fixture.environment(Role::Implementation, declared), Harness::Claude);
    json(&dir.join("settings.json"))["attribution"].clone()
}

#[test]
fn claude_suppresses_its_trailers_whatever_the_settings_say_unless_the_role_allows_attribution() {
    // Setup
    let settings = [None, Some(ModelAttribution::Refused), Some(ModelAttribution::Allowed)];

    // Execute
    let written = settings.map(claude_attribution);

    // Assert
    let blank = serde_json::json!({ "commit": "", "pr": "" });
    assert_eq!(written, [blank.clone(), blank, serde_json::json!({ "commit": "the role's trailer" })]);
}

#[test]
fn claude_merges_the_roles_own_settings_over_the_users() {
    let fixture = Fixture::new();
    let settings = serde_json::json!({ "enabledPlugins": { "rust-analyzer-lsp@official": true }, "permissions": { "deny": ["WebFetch"] } });
    let declared = RoleEnvironment {
        claude: Some(ClaudeEnvironment { settings: settings.as_object().expect("object").clone() }),
        ..RoleEnvironment::default()
    };

    let (_, dir) = fixture.build(&fixture.environment(Role::Spec, declared), Harness::Claude);

    let written = json(&dir.join("settings.json"));
    assert_eq!(written["enabledPlugins"], serde_json::json!({ "rust-analyzer-lsp@official": true }));
    assert_eq!(written["permissions"], serde_json::json!({ "allow": ["Bash(ls)"], "deny": ["WebFetch"] }));
}

#[test]
fn the_herdr_instructions_are_left_out_when_a_user_hook_gives_them() {
    let fixture = Fixture::new();
    let (_, without_hook) = fixture.build(&fixture.restricted(), Harness::Claude);
    let before = fs::read_to_string(without_hook.join("context.md")).expect("context");
    fixture.write(
        "home/.claude/settings.json",
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"~/.local/bin/egregore hook claude herdr"}]}]}}"#,
    );

    let (_, with_hook) = fixture.build(&fixture.restricted(), Harness::Claude);

    assert!(before.contains("The environment is Herdr"), "{before}");
    assert!(!fs::read_to_string(with_hook.join("context.md")).expect("context").contains("Herdr"));
}

#[test]
fn an_agent_that_cannot_start_subagents_hears_nothing_of_herdr() {
    // Setup
    let fixture = Fixture::new();
    let sandboxed = EnvironmentSpec { subagents: Subagents::Unavailable, ..fixture.restricted() };

    // Execute
    let (_, dir) = fixture.build(&sandboxed, Harness::Claude);

    // Assert
    assert!(!fs::read_to_string(dir.join("context.md")).expect("context").contains("Herdr"));
}

#[test]
fn every_harness_and_role_reads_the_limits_in_its_context() {
    // Setup
    let fixture = Fixture::new();
    let context_files =
        [(Harness::Claude, "context.md"), (Harness::Antigravity, "AGENTS.md"), (Harness::Pi, "context.md")];
    let launches = context_files
        .into_iter()
        .flat_map(|(harness, file)| [Role::Spec, Role::Implementation, Role::Aeon].map(|role| (harness, file, role)));

    for (harness, file, role) in launches {
        let unlimited = fixture.environment(role, RoleEnvironment::default());
        let limited = EnvironmentSpec { limits: Some("You may use 3 cores.".to_owned()), ..unlimited.clone() };

        // Execute
        let [told, untold] = [limited, unlimited]
            .map(|spec| fs::read_to_string(fixture.build(&spec, harness).1.join(file)).expect("context"));

        // Assert
        assert!(told.contains("# From Egregore's limits\n\nYou may use 3 cores.\n"), "{role:?} {harness:?}: {told}");
        assert!(!untold.contains("Egregore's limits"), "{role:?} {harness:?}: {untold}");
    }
}

#[test]
fn a_role_hook_on_an_event_runs_beside_the_users_hook_on_it() {
    let fixture = Fixture::new();
    let hook = |command: &str| serde_json::json!({ "hooks": [{ "type": "command", "command": command }] });
    fixture.write(
        "home/.claude/settings.json",
        &serde_json::json!({ "hooks": { "Stop": [hook("user.sh")] } }).to_string(),
    );
    let settings = serde_json::json!({ "hooks": { "Stop": [hook("role.sh")] } });
    let declared = RoleEnvironment {
        claude: Some(ClaudeEnvironment { settings: settings.as_object().expect("object").clone() }),
        ..RoleEnvironment::default()
    };

    let (_, dir) = fixture.build(&fixture.environment(Role::Spec, declared), Harness::Claude);

    let stop = json(&dir.join("settings.json"))["hooks"]["Stop"].clone();
    assert_eq!(stop[0], hook("user.sh"));
    assert_eq!(stop[1], hook("role.sh"));
    assert!(stop[2]["hooks"][0]["command"].as_str().is_some_and(|command| command.ends_with(" hook claude stop")));
}

#[test]
fn claude_keeps_the_repositorys_own_settings_that_its_switched_off_sources_would_load() {
    let fixture = Fixture::new();
    fixture.write(
        "repo/.claude/settings.json",
        r#"{"permissions":{"deny":["Bash(rm:*)"]},"enabledPlugins":{"x@y":true}}"#,
    );

    let (_, dir) = fixture.build(&fixture.restricted(), Harness::Claude);

    let written = json(&dir.join("settings.json"));
    assert!(written["permissions"]["deny"].as_array().expect("deny").contains(&Value::from("Bash(rm:*)")));
    assert_eq!(written.get("enabledPlugins"), None);
}

#[test]
fn antigravity_refuses_a_command_named_like_a_skill() {
    // Setup
    let fixture = Fixture::new();
    fixture.write("repo/commands/mending.md", "Not the mending skill.\n");
    let declared = RoleEnvironment { commands: vec!["commands/mending.md".to_owned()], ..RoleEnvironment::default() };

    // Execute
    let err = prepare(&fixture.environment(Role::Spec, declared), Harness::Antigravity, &fixture.machine, None)
        .expect_err("collision")
        .to_string();

    // Assert
    assert!(err.contains("would replace the skill mending"), "{err}");
}

#[test]
fn a_skill_whose_link_loops_back_up_fails_instead_of_copying_forever() {
    // Setup
    let fixture = Fixture::new();
    std::os::unix::fs::symlink("..", fixture.repo().join("skills/prompting-models/up")).expect("link");

    // Execute
    let err = prepare(&fixture.restricted(), Harness::Claude, &fixture.machine, None).expect_err("loop").to_string();

    // Assert
    assert!(err.contains("nests too deeply"), "{err}");
}

#[test]
fn claude_writes_each_mcp_server_in_its_own_shape() {
    let fixture = Fixture::new();
    let declared = RoleEnvironment {
        mcp_servers: BTreeMap::from([
            (
                "linear".to_owned(),
                McpServer::Http { url: "https://mcp.linear.app/mcp".to_owned(), headers: BTreeMap::new() },
            ),
            (
                "local".to_owned(),
                McpServer::Stdio {
                    command: vec!["npx".to_owned(), "-y".to_owned(), "srv".to_owned()],
                    env: BTreeMap::new(),
                },
            ),
        ]),
        ..RoleEnvironment::default()
    };

    let (_, dir) = fixture.build(&fixture.environment(Role::Spec, declared), Harness::Claude);

    let servers = &json(&dir.join("mcp.json"))["mcpServers"];
    assert_eq!(
        servers["linear"],
        serde_json::json!({ "type": "http", "url": "https://mcp.linear.app/mcp", "headers": {} })
    );
    assert_eq!(servers["local"], serde_json::json!({ "command": "npx", "args": ["-y", "srv"], "env": {} }));
}

#[test]
fn antigravity_gets_the_baseline_the_role_set_and_egregores_hooks_through_its_gemini_dir() {
    // Setup
    let fixture = Fixture::new();

    // Execute
    let (launch, dir) = fixture.build(&fixture.restricted(), Harness::Antigravity);

    // Assert
    assert_eq!(launch.prefix, ["env", "AGY_CLI_AUTO_COMPACT_OVERRIDE=400000"]);
    assert_eq!(launch.flags, ["--gemini_dir", dir.to_str().expect("utf8"), "--no-server"]);
    let hooks = json(&dir.join("config/hooks.json"));
    let secrets = hooks["egregore"]["PreToolUse"][1]["hooks"][0]["command"].as_str().expect("the secret guard");
    assert!(secrets.ends_with(" hook antigravity secrets"), "{secrets}");
    assert_eq!(names_in(&dir.join("config/skills")), expected_skills(Role::Spec, &["prompting-models"]));
    let instructions = fs::read_to_string(dir.join("AGENTS.md")).expect("AGENTS.md");
    assert!(instructions.contains("ZEBRAQUILL"), "{instructions}");
    assert!(!instructions.contains("Ganbatte"), "{instructions}");
    // agy reads the workspace's AGENTS.md itself.
    assert!(!instructions.contains("Crate boundaries"), "{instructions}");
    assert_eq!(json(&dir.join("config/mcp_config.json")), serde_json::json!({ "mcpServers": {} }));
    assert!(fs::symlink_metadata(dir.join("antigravity-cli")).expect("state").file_type().is_symlink());
}

#[test]
fn antigravity_is_told_to_compact_at_the_agents_limit_or_at_the_models_window() {
    // Setup
    let fixture = Fixture::new();
    let cases = [(Compaction::At(250_000), "250000"), (Compaction::AtModelWindow, "100%")];

    for (compaction, expected) in cases {
        let mut spec = fixture.restricted();
        spec.compaction = compaction;

        // Execute
        let (launch, _) = fixture.build(&spec, Harness::Antigravity);

        // Assert
        let setting = format!("AGY_CLI_AUTO_COMPACT_OVERRIDE={expected}");
        assert!(launch.prefix.contains(&setting), "{:?}", launch.prefix);
    }
}

#[test]
fn antigravity_keeps_the_users_hooks_and_general_settings_but_not_their_plugins() {
    let fixture = Fixture::new();

    let (_, dir) = fixture.build(&fixture.restricted(), Harness::Antigravity);

    assert_eq!(json(&dir.join("config/config.json")), serde_json::json!({ "theme": "dark" }));
    assert_eq!(json(&dir.join("config/hooks.json"))["memory"]["Stop"][0]["command"], "memory ingest");
}

#[test]
fn an_antigravity_environment_leaves_the_users_own_hooks_file_as_it_was() {
    // Setup
    let fixture = Fixture::new();
    let own = fixture.machine.gemini_dir.join("config/hooks.json");
    let before = fs::read(&own).expect("the user's hooks");

    // Execute
    let (_, dir) = fixture.build(&fixture.restricted(), Harness::Antigravity);

    // Assert
    assert_eq!(fs::read(&own).expect("the user's hooks"), before);
    assert!(!fs::symlink_metadata(dir.join("config/hooks.json")).expect("hooks").file_type().is_symlink());
}

/// Writes `hooks` as the role's own hooks file and returns the spec role's environment with it.
fn with_role_hooks(fixture: &Fixture, hooks: &Value) -> EnvironmentSpec {
    fixture.write("repo/agy-hooks.json", &hooks.to_string());
    let antigravity = AntigravityEnvironment { hooks: Some("agy-hooks.json".to_owned()), ..Default::default() };
    fixture.environment(Role::Spec, RoleEnvironment { antigravity: Some(antigravity), ..RoleEnvironment::default() })
}

fn grouped_stop() -> Value {
    serde_json::json!({ "notify": { "Stop": [{ "hooks": [{ "type": "command", "command": "notify.sh" }] }] } })
}

#[test]
fn a_role_hooks_file_that_groups_a_stop_handler_fails_the_antigravity_launch_and_leaves_no_environment() {
    // Setup
    let fixture = Fixture::new();
    let environment = with_role_hooks(&fixture, &grouped_stop());

    // Execute
    let err = prepare(&environment, Harness::Antigravity, &fixture.machine, None).expect_err("a group").to_string();

    // Assert
    let file = fixture.repo().join("agy-hooks.json").display().to_string();
    assert!(err.contains(&file) && err.contains("`notify` holds a group at Stop[0]"), "{err}");
    assert_eq!(names_in(&fixture.role_dir(Role::Spec, Harness::Antigravity)), Vec::<String>::new());
}

#[test]
fn a_hooks_file_that_agy_refuses_does_not_stop_a_launch_on_another_harness() {
    // Setup
    let fixture = Fixture::new();
    let environment = with_role_hooks(&fixture, &grouped_stop());

    // Execute
    let launches = [Harness::Claude, Harness::Pi].map(|harness| prepare(&environment, harness, &fixture.machine, None));

    // Assert
    assert!(launches.iter().all(Result::is_ok), "{launches:?}");
}

#[test]
fn a_mistake_in_the_users_own_antigravity_hooks_fails_the_launch_and_names_their_file() {
    // Setup
    let fixture = Fixture::new();
    let environment = with_role_hooks(&fixture, &serde_json::json!({}));
    fixture.write("home/.gemini/config/hooks.json", &grouped_stop().to_string());

    // Execute
    let err = prepare(&environment, Harness::Antigravity, &fixture.machine, None).expect_err("a group").to_string();

    // Assert
    let own = fixture.machine.antigravity_hooks_file().display().to_string();
    assert!(err.contains(&own) && !err.contains("agy-hooks.json"), "{err}");
}

#[test]
fn a_valid_role_hooks_file_runs_beside_the_users_hooks_and_egregores() {
    // Setup
    let fixture = Fixture::new();
    let stop = serde_json::json!([{ "type": "command", "command": "notify.sh" }]);
    let pre_tool_use = serde_json::json!([{ "matcher": "*", "hooks": [{ "command": "lint.sh" }] }]);
    let (_, without) =
        fixture.build(&fixture.environment(Role::Spec, RoleEnvironment::default()), Harness::Antigravity);
    let role_hooks = serde_json::json!({ "notify": { "Stop": stop, "PreToolUse": pre_tool_use } });

    // Execute
    let (_, dir) = fixture.build(&with_role_hooks(&fixture, &role_hooks), Harness::Antigravity);

    // Assert
    let hooks = json(&dir.join("config/hooks.json"));
    let expected = json(&without.join("config/hooks.json"));
    assert_eq!(hooks["notify"], role_hooks["notify"]);
    assert_eq!(hooks["memory"]["Stop"][0]["command"], "memory ingest");
    assert_eq!(hooks["egregore"], expected["egregore"]);
    for event in ["SessionStart", "PreToolUse", "PostToolUse", "Stop"] {
        assert!(hooks["egregore"][event].is_array(), "{event}: {hooks}");
    }
}

#[test]
fn antigravity_passes_on_a_claude_md_only_when_the_repository_has_no_agents_md() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.repo().join("AGENTS.md")).expect("remove");
    fixture.write("repo/CLAUDE.md", "MAPLEFJORD\n");

    let (_, dir) = fixture.build(&fixture.restricted(), Harness::Antigravity);

    assert!(fs::read_to_string(dir.join("AGENTS.md")).expect("AGENTS.md").contains("MAPLEFJORD"));
}

#[test]
fn pi_gets_the_baseline_and_the_role_set_through_its_agent_dir() {
    let fixture = Fixture::new();

    let (launch, dir) = fixture.build(&fixture.restricted(), Harness::Pi);

    let flags = &launch.flags;
    assert_eq!(flag_value(flags, "--agent-dir"), Some(dir.to_str().expect("utf8")));
    let skills: Vec<&str> = flags
        .iter()
        .zip(flags.iter().skip(1))
        .filter(|(flag, _)| *flag == "--skill")
        .map(|(_, path)| path.as_str())
        .collect();
    assert_eq!(skills.len(), baseline_skills(Role::Spec).len() + 1);
    assert!(skills.iter().all(|path| path.starts_with(dir.join("skills").to_str().expect("utf8"))));
    assert_eq!(names_in(&dir.join("skills")), expected_skills(Role::Spec, &["prompting-models"]));
    for flag in ["--no-skills", "--no-context-files", "--no-prompt-templates"] {
        assert!(flags.iter().any(|word| word == flag), "{flag} in {flags:?}");
    }
    assert!(!flags.iter().any(|word| word == "--prompt-template" || word == "--no-extensions"), "{flags:?}");
    let context = fs::read_to_string(dir.join("context.md")).expect("context");
    assert!(
        context.contains("ZEBRAQUILL") && context.contains("Crate boundaries") && context.contains("Herdr"),
        "{context}"
    );
    assert!(!context.contains("Ganbatte"), "{context}");
    assert_eq!(json(&dir.join("mcp.json")), serde_json::json!({ "mcpServers": {} }));
    assert!(flags.iter().any(|word| word == "--no-mcp"), "{flags:?}");
    assert!(names_in(&dir.join("prompts")).is_empty());
}

#[test]
fn pi_links_its_credentials_and_settings_back_to_the_machine() {
    let fixture = Fixture::new();

    let (_, dir) = fixture.build(&fixture.restricted(), Harness::Pi);

    for linked in ["auth.json", "models.json", "settings.json"] {
        assert_eq!(fs::read_link(dir.join(linked)).expect(linked), fixture.machine.pi_agent_dir.join(linked));
    }
    assert_eq!(json(&dir.join("settings.json"))["defaultProvider"], "openrouter");
}

#[test]
fn pi_connects_mcp_and_loads_extensions_only_when_the_role_names_them() {
    let fixture = Fixture::new();
    fixture.write("repo/ext/index.ts", "export default () => {};\n");
    let declared = RoleEnvironment {
        mcp_servers: BTreeMap::from([(
            "web".to_owned(),
            McpServer::Http { url: "https://x".to_owned(), headers: BTreeMap::new() },
        )]),
        pi: Some(PiEnvironment { extensions: vec!["ext".to_owned()] }),
        ..RoleEnvironment::default()
    };

    let (launch, dir) = fixture.build(&fixture.environment(Role::Spec, declared), Harness::Pi);

    assert!(!launch.flags.iter().any(|word| word == "--no-mcp"), "{:?}", launch.flags);
    assert_eq!(flag_value(&launch.flags, "-e"), Some(fixture.repo().join("ext").to_str().expect("utf8")));
    assert_eq!(json(&dir.join("mcp.json"))["mcpServers"]["web"]["url"], "https://x");
}

/// Returns the `mcpServers` object each harness's MCP file holds for `environment`, in claude, agy, pi order, and
/// the pi launch.
fn mcp_servers_on_every_harness(fixture: &Fixture, environment: &EnvironmentSpec) -> ([Value; 3], LaunchEnvironment) {
    let (_, claude) = fixture.build(environment, Harness::Claude);
    let (_, agy) = fixture.build(environment, Harness::Antigravity);
    let (pi_launch, pi) = fixture.build(environment, Harness::Pi);
    let servers = [
        json(&claude.join("mcp.json"))["mcpServers"].clone(),
        json(&agy.join("config/mcp_config.json"))["mcpServers"].clone(),
        json(&pi.join("mcp.json"))["mcpServers"].clone(),
    ];
    (servers, pi_launch)
}

fn naming_user_servers(names: &[&str]) -> RoleEnvironment {
    RoleEnvironment {
        user_mcp_servers: names.iter().map(|name| (*name).to_owned()).collect(),
        ..RoleEnvironment::default()
    }
}

fn web_server(url: &str) -> BTreeMap<String, McpServer> {
    BTreeMap::from([("web".to_owned(), McpServer::Http { url: url.to_owned(), headers: BTreeMap::new() })])
}

#[test]
fn a_role_that_names_no_mcp_server_gets_none_on_any_harness() {
    // Setup
    let fixture = Fixture::new();
    let environment = fixture.environment(Role::Aeon, RoleEnvironment::default());

    // Execute
    let (servers, pi_launch) = mcp_servers_on_every_harness(&fixture, &environment);

    // Assert
    assert_eq!(servers, [serde_json::json!({}), serde_json::json!({}), serde_json::json!({})]);
    assert!(pi_launch.flags.iter().any(|word| word == "--no-mcp"), "{:?}", pi_launch.flags);
}

#[test]
fn a_named_user_server_is_copied_as_the_user_set_it_up_on_every_harness() {
    // Setup
    let fixture = Fixture::new();
    let environment = fixture.environment(Role::Implementation, naming_user_servers(&["linear"]));

    // Execute
    let (servers, _) = mcp_servers_on_every_harness(&fixture, &environment);

    // Assert
    assert_eq!(
        servers,
        [
            serde_json::json!({ "linear": { "type": "http", "url": "https://x" } }),
            serde_json::json!({ "linear": { "serverUrl": "https://x" } }),
            serde_json::json!({ "linear": { "url": "https://x" } }),
        ]
    );
}

#[test]
fn a_user_server_name_the_harness_lacks_fails_the_launch() {
    // Setup
    let fixture = Fixture::new();
    let environment = fixture.environment(Role::Spec, naming_user_servers(&["linear", "figma"]));

    // Execute
    let errors: Vec<String> = [Harness::Claude, Harness::Antigravity, Harness::Pi]
        .into_iter()
        .map(|harness| {
            prepare(&environment, harness, &fixture.machine, None).expect_err("figma is missing").to_string()
        })
        .collect();

    // Assert
    let configs = [
        fixture.machine.claude_json.clone(),
        fixture.machine.gemini_dir.join("config/mcp_config.json"),
        fixture.machine.pi_agent_dir.join("mcp.json"),
    ];
    for (error, config) in errors.iter().zip(configs) {
        let expected = format!(
            "[agents.spec] user_mcp_servers names figma, but {} has no such server in mcpServers",
            config.display()
        );
        assert!(error.contains(&expected), "{error}");
    }
}

#[test]
fn a_role_still_adds_a_server_the_machine_lacks() {
    // Setup
    let fixture = Fixture::new();
    let declared = RoleEnvironment { mcp_servers: web_server("https://web"), ..RoleEnvironment::default() };
    let environment = fixture.environment(Role::Aeon, declared);

    // Execute
    let (servers, _) = mcp_servers_on_every_harness(&fixture, &environment);

    // Assert
    assert_eq!(
        servers,
        [
            serde_json::json!({ "web": { "type": "http", "url": "https://web", "headers": {} } }),
            serde_json::json!({ "web": { "serverUrl": "https://web", "headers": {} } }),
            serde_json::json!({ "web": { "url": "https://web", "headers": {} } }),
        ]
    );
}

#[test]
fn a_role_definition_replaces_the_user_server_of_the_same_name() {
    // Setup
    let fixture = Fixture::new();
    let declared = RoleEnvironment {
        user_mcp_servers: vec!["linear".to_owned(), "playwright".to_owned()],
        mcp_servers: BTreeMap::from([(
            "linear".to_owned(),
            McpServer::Http { url: "https://role".to_owned(), headers: BTreeMap::new() },
        )]),
        ..RoleEnvironment::default()
    };
    let environment = fixture.environment(Role::Spec, declared);

    // Execute
    let (servers, _) = mcp_servers_on_every_harness(&fixture, &environment);

    // Assert
    let playwright = serde_json::json!({ "command": "pw" });
    assert_eq!(
        servers,
        [
            serde_json::json!({ "linear": { "type": "http", "url": "https://role", "headers": {} }, "playwright": playwright }),
            serde_json::json!({ "linear": { "serverUrl": "https://role", "headers": {} }, "playwright": playwright }),
            serde_json::json!({ "linear": { "url": "https://role", "headers": {} }, "playwright": playwright }),
        ]
    );
}

#[test]
fn a_role_definition_stands_in_for_a_user_server_the_harness_lacks() {
    // Setup
    let fixture = Fixture::new();
    let declared = RoleEnvironment {
        user_mcp_servers: vec!["web".to_owned()],
        mcp_servers: web_server("https://web"),
        ..RoleEnvironment::default()
    };
    let environment = fixture.environment(Role::Spec, declared);

    // Execute
    let (servers, _) = mcp_servers_on_every_harness(&fixture, &environment);

    // Assert
    assert!(servers.iter().all(|servers| servers.get("web").is_some()), "{servers:?}");
}

#[test]
fn claude_turns_off_account_connectors_whatever_the_role_settings_say() {
    // Setup
    let fixture = Fixture::new();
    let mut role_settings = serde_json::Map::new();
    role_settings.insert("disableClaudeAiConnectors".to_owned(), Value::Bool(false));
    let declared =
        RoleEnvironment { claude: Some(ClaudeEnvironment { settings: role_settings }), ..RoleEnvironment::default() };

    // Execute
    let (_, dir) = fixture.build(&fixture.environment(Role::Spec, declared), Harness::Claude);

    // Assert
    let settings = json(&dir.join("settings.json"));
    assert_eq!(settings["disableClaudeAiConnectors"], true);
    assert!(settings["permissions"].get("deny").is_none(), "{settings}");
}

#[test]
fn every_harness_writes_its_mcp_config_owner_only() {
    // Setup
    let fixture = Fixture::new();
    let environment = fixture.environment(Role::Spec, naming_user_servers(&["linear"]));

    // Execute
    let (_, claude) = fixture.build(&environment, Harness::Claude);
    let (_, agy) = fixture.build(&environment, Harness::Antigravity);
    let (_, pi) = fixture.build(&environment, Harness::Pi);

    // Assert
    let mode = |path: PathBuf| fs::metadata(&path).expect("mcp file").permissions().mode() & 0o777;
    let modes = [mode(claude.join("mcp.json")), mode(agy.join("config/mcp_config.json")), mode(pi.join("mcp.json"))];
    assert_eq!(modes, [0o600; 3]);
}

#[test]
fn a_file_made_owner_only_changes_the_environment_digest() {
    // Setup
    let fixture = Fixture::new();
    fixture.write("tree/mcp.json", "{}");
    let tree = fixture.root.join("tree");
    let readable = super::tree_digest(&tree).expect("digest");

    // Execute
    fs::set_permissions(tree.join("mcp.json"), fs::Permissions::from_mode(0o600)).expect("chmod");

    // Assert
    assert_ne!(super::tree_digest(&tree).expect("digest"), readable);
}

#[test]
fn two_roles_in_one_repository_get_different_context_files() {
    let fixture = Fixture::new();
    fixture.write("repo/implement.md", "IMPLEMENTMARK\n");
    let implementation = fixture.environment(
        Role::Implementation,
        RoleEnvironment { context_files: vec!["implement.md".to_owned()], ..RoleEnvironment::default() },
    );

    let (_, spec_dir) = fixture.build(&fixture.restricted(), Harness::Claude);
    let (_, implementation_dir) = fixture.build(&implementation, Harness::Claude);

    let spec_context = fs::read_to_string(spec_dir.join("context.md")).expect("spec context");
    let implementation_context =
        fs::read_to_string(implementation_dir.join("context.md")).expect("implementation context");
    assert_ne!(spec_dir, implementation_dir);
    assert!(spec_context.contains("ZEBRAQUILL") && !spec_context.contains("IMPLEMENTMARK"));
    assert!(implementation_context.contains("IMPLEMENTMARK") && !implementation_context.contains("ZEBRAQUILL"));
}

#[test]
fn a_role_that_lists_nothing_still_gets_its_baseline() {
    let fixture = Fixture::new();

    let (_, dir) = fixture.build(&fixture.environment(Role::Aeon, RoleEnvironment::default()), Harness::Claude);

    assert_eq!(names_in(&dir.join("plugin/skills")), expected_skills(Role::Aeon, &[]));
    let context = fs::read_to_string(dir.join("context.md")).expect("context");
    assert!(context.contains("Herdr") && context.contains("Crate boundaries"), "{context}");
}

#[test]
fn a_directory_of_skills_gives_every_skill_in_it_except_the_excluded_ones() {
    let fixture = Fixture::new();
    fixture.write("home/.agents/skills/unslop/SKILL.md", "---\nname: unslop\n---\n");
    fixture.write("home/.agents/profiles/laptop/truesight/SKILL.md", "---\nname: truesight\n---\n");
    std::os::unix::fs::symlink(
        fixture.root.join("home/.agents/profiles/laptop/truesight"),
        fixture.root.join("home/.agents/skills/truesight"),
    )
    .expect("link");
    let declared = RoleEnvironment {
        skills: vec!["~/.agents/skills".to_owned()],
        exclude_skills: vec!["~/.agents/profiles/laptop/truesight".to_owned()],
        ..RoleEnvironment::default()
    };

    let (_, dir) = fixture.build(&fixture.environment(Role::Spec, declared), Harness::Claude);

    assert_eq!(names_in(&dir.join("plugin/skills")), expected_skills(Role::Spec, &["unslop"]));
}

#[test]
fn an_exclusion_that_names_no_skill_directory_fails_the_build() {
    // Setup
    let fixture = Fixture::new();
    fixture.write("home/.agents/skills/unslop/SKILL.md", "---\nname: unslop\n---\n");
    let declared = RoleEnvironment {
        skills: vec!["~/.agents/skills".to_owned()],
        exclude_skills: vec!["skills/prompting-modles".to_owned()],
        ..RoleEnvironment::default()
    };

    // Execute
    let err = prepare(&fixture.environment(Role::Spec, declared), Harness::Pi, &fixture.machine, None)
        .expect_err("exclusion of no skill directory")
        .to_string();

    // Assert
    assert!(err.contains("exclude_skills lists skills/prompting-modles") && err.contains("holds no SKILL.md"), "{err}");
}

#[test]
fn a_manifest_path_that_does_not_exist_fails_the_build_naming_its_key_and_path() {
    // Setup
    let fixture = Fixture::new();
    let environment = fixture.environment(
        Role::Spec,
        RoleEnvironment { skills: vec!["skills/missing".to_owned()], ..RoleEnvironment::default() },
    );

    // Execute
    let err = prepare(&environment, Harness::Pi, &fixture.machine, None).expect_err("missing skill").to_string();

    // Assert
    assert!(err.contains("[agents.spec] skills") && err.contains("skills/missing"), "{err}");
}

#[test]
fn a_narrower_manifest_gets_a_new_directory_and_leaves_the_running_agents_one_alone() {
    let fixture = Fixture::new();
    let (_, wider) = fixture.build(&fixture.restricted(), Harness::Antigravity);
    let narrower = fixture.environment(Role::Spec, RoleEnvironment::default());

    let (_, dir) = fixture.build(&narrower, Harness::Antigravity);

    assert_ne!(dir, wider);
    assert_eq!(names_in(&dir.join("config/skills")), expected_skills(Role::Spec, &[]));
    assert_eq!(names_in(&wider.join("config/skills")), expected_skills(Role::Spec, &["prompting-models"]));
}

#[test]
fn launches_of_one_role_with_one_manifest_share_a_directory() {
    let fixture = Fixture::new();
    let (_, first) = fixture.build(&fixture.restricted(), Harness::Pi);

    let (_, second) = fixture.build(&fixture.restricted(), Harness::Pi);

    assert_eq!(first, second);
    assert_eq!(names_in(&fixture.role_dir(Role::Spec, Harness::Pi)).len(), 1);
}

#[test]
fn pi_never_writes_through_to_a_context_md_the_user_keeps() {
    let fixture = Fixture::new();
    fixture.write("home/.pi/agent/context.md", "MINE\n");

    let (_, dir) = fixture.build(&fixture.restricted(), Harness::Pi);

    assert_eq!(fs::read_to_string(fixture.root.join("home/.pi/agent/context.md")).expect("user file"), "MINE\n");
    assert!(fs::read_to_string(dir.join("context.md")).expect("context").contains("Herdr"));
}

#[test]
fn a_claude_md_linked_to_agents_md_enters_the_context_once() {
    let fixture = Fixture::new();
    std::os::unix::fs::symlink("AGENTS.md", fixture.repo().join("CLAUDE.md")).expect("link");

    let (_, dir) = fixture.build(&fixture.restricted(), Harness::Claude);

    let context = fs::read_to_string(dir.join("context.md")).expect("context");
    assert_eq!(context.matches("Crate boundaries").count(), 1, "{context}");
}

#[test]
fn every_harness_environment_runs_egregores_hooks_and_a_repository_cannot_switch_them_off() {
    // Setup
    let fixture = Fixture::new();
    fixture.write("repo/.claude/settings.json", r#"{"disableAllHooks":true}"#);
    let environment = fixture.restricted();

    // Execute
    let (_, claude) = fixture.build(&environment, Harness::Claude);
    let (_, agy) = fixture.build(&environment, Harness::Antigravity);
    let (pi_launch, pi) = fixture.build(&environment, Harness::Pi);

    // Assert
    let settings: Value = serde_json::from_str(&fs::read_to_string(claude.join("settings.json")).expect("settings"))
        .expect("settings json");
    assert_eq!(settings["disableAllHooks"], false);
    let claude_hook =
        |event: &str, at: usize| settings["hooks"][event][at]["hooks"][0]["command"].as_str().map(str::to_owned);
    assert!(claude_hook("SessionStart", 0).is_some_and(|hook| hook.ends_with(" hook claude start")));
    assert!(claude_hook("PreToolUse", 0).is_some_and(|hook| hook.ends_with(" hook claude guard")));
    assert!(claude_hook("PreToolUse", 1).is_some_and(|hook| hook.ends_with(" hook claude secrets")));
    assert!(claude_hook("PostToolUse", 0).is_some_and(|hook| hook.ends_with(" hook claude filter")));
    assert_eq!(settings["hooks"]["PostToolUse"][0]["matcher"], "Bash");
    assert_eq!(claude_hook("Stop", 0).as_deref(), Some("memory ingest"));
    assert!(claude_hook("Stop", 1).is_some_and(|hook| hook.ends_with(" hook claude stop")));
    let hooks: Value =
        serde_json::from_str(&fs::read_to_string(agy.join("config/hooks.json")).expect("hooks")).expect("hooks json");
    let agy_hook = |pointer: &str| hooks["egregore"].pointer(pointer).and_then(Value::as_str).map(str::to_owned);
    assert!(agy_hook("/SessionStart/0/command").is_some_and(|hook| hook.ends_with(" hook antigravity start")));
    assert!(agy_hook("/PreToolUse/0/hooks/0/command").is_some_and(|hook| hook.ends_with(" hook antigravity guard")));
    assert!(agy_hook("/PreToolUse/1/hooks/0/command").is_some_and(|hook| hook.ends_with(" hook antigravity secrets")));
    assert!(agy_hook("/PostToolUse/0/hooks/0/command").is_some_and(|hook| hook.ends_with(" hook antigravity filter")));
    assert_eq!(hooks["egregore"]["PostToolUse"][0]["matcher"], "run_command");
    assert!(agy_hook("/Stop/0/command").is_some_and(|hook| hook.ends_with(" hook antigravity stop")));
    assert_eq!(hooks["memory"]["Stop"][0]["command"], "memory ingest");
    let extension = pi.join("egregore-hooks.ts");
    let source = fs::read_to_string(&extension).expect("extension");
    for event in ["\"start\"", "\"guard\"", "\"secrets\"", "\"filter\"", "\"stop\""] {
        assert!(source.contains(&format!("runHook(bin, {event}")), "{event} in the pi extension");
    }
    assert_eq!(flag_value(&pi_launch.flags, "--egregore-bin").map(Path::new), std::env::current_exe().ok().as_deref());
    assert!(pi_launch.flags.windows(2).any(|pair| pair[0] == "-e" && Path::new(&pair[1]) == extension));
}

/// Makes the fixture's repository a git repository holding `files`, so egregore can list its languages.
fn git_repository(fixture: &Fixture, files: &[&str]) {
    for file in files {
        fixture.write(&format!("repo/{file}"), "");
    }
    let status = egregore_contracts::git::git_in(&fixture.repo()).args(["init", "-q"]).status().expect("git runs");
    assert!(status.success());
}

#[test]
fn claude_turns_on_the_plugin_of_each_language_the_repository_uses() {
    // Setup
    let fixture = Fixture::new();
    git_repository(&fixture, &["src/lib.rs", "scripts/bench.py"]);

    // Execute
    let (_, dir) =
        fixture.build(&fixture.environment(Role::Implementation, RoleEnvironment::default()), Harness::Claude);

    // Assert
    assert_eq!(
        json(&dir.join("settings.json"))["enabledPlugins"],
        serde_json::json!({
            "pyright-lsp@claude-plugins-official": true,
            "rust-analyzer-lsp@claude-plugins-official": true,
        })
    );
}

#[test]
fn claude_ignores_files_git_ignores_when_it_reads_the_languages() {
    // Setup
    let fixture = Fixture::new();
    git_repository(&fixture, &["src/lib.rs", ".gitignore", "venv/lib/site.py"]);
    fixture.write("repo/.gitignore", "venv/\n");

    // Execute
    let (_, dir) = fixture.build(&fixture.environment(Role::Spec, RoleEnvironment::default()), Harness::Claude);

    // Assert
    assert_eq!(
        json(&dir.join("settings.json"))["enabledPlugins"],
        serde_json::json!({ "rust-analyzer-lsp@claude-plugins-official": true })
    );
}

#[test]
fn claude_gives_the_aeon_no_language_plugin() {
    // Setup
    let fixture = Fixture::new();
    git_repository(&fixture, &["src/lib.rs"]);

    // Execute
    let (_, dir) = fixture.build(&fixture.environment(Role::Aeon, RoleEnvironment::default()), Harness::Claude);

    // Assert
    assert_eq!(json(&dir.join("settings.json")).get("enabledPlugins"), None);
}

#[test]
fn claude_gives_no_language_plugin_for_a_root_outside_git() {
    // Setup
    let fixture = Fixture::new();
    fixture.write("repo/src/lib.rs", "");

    // Execute
    let (_, dir) =
        fixture.build(&fixture.environment(Role::Implementation, RoleEnvironment::default()), Harness::Claude);

    // Assert
    assert_eq!(json(&dir.join("settings.json")).get("enabledPlugins"), None);
}

#[test]
fn a_roles_own_setting_turns_one_language_plugin_off_and_keeps_the_rest() {
    // Setup
    let fixture = Fixture::new();
    git_repository(&fixture, &["src/lib.rs", "cmd/main.go"]);
    let settings = serde_json::json!({ "enabledPlugins": { "rust-analyzer-lsp@claude-plugins-official": false } });
    let declared = RoleEnvironment {
        claude: Some(ClaudeEnvironment { settings: settings.as_object().expect("object").clone() }),
        ..RoleEnvironment::default()
    };

    // Execute
    let (_, dir) = fixture.build(&fixture.environment(Role::Implementation, declared), Harness::Claude);

    // Assert
    assert_eq!(
        json(&dir.join("settings.json"))["enabledPlugins"],
        serde_json::json!({
            "gopls-lsp@claude-plugins-official": true,
            "rust-analyzer-lsp@claude-plugins-official": false,
        })
    );
}

#[test]
fn antigravity_appends_extra_context_to_agents_md_after_declared_context_files() {
    // Setup
    let fixture = Fixture::new();

    // Execute
    let (launch, dir) = fixture.build_with_context(&fixture.restricted(), Harness::Antigravity, Some("AEON_PROMPT"));

    // Assert
    assert_eq!(launch.flags, ["--gemini_dir", dir.to_str().expect("utf8"), "--no-server"]);
    let instructions = fs::read_to_string(dir.join("AGENTS.md")).expect("AGENTS.md");
    let zebra_at = instructions.find("ZEBRAQUILL").expect("declared context file");
    let heading_at = instructions.find("# From Egregore").expect("extra context heading");
    let prompt_at = instructions.find("AEON_PROMPT").expect("extra context body");
    assert!(zebra_at < heading_at && heading_at < prompt_at, "{instructions}");
}

#[test]
fn pi_appends_extra_context_to_context_md_after_declared_context_files() {
    // Setup
    let fixture = Fixture::new();

    // Execute
    let (launch, dir) = fixture.build_with_context(&fixture.restricted(), Harness::Pi, Some("AEON_PROMPT"));

    // Assert
    assert_eq!(
        flag_value(&launch.flags, "--append-system-prompt"),
        Some(dir.join("context.md").to_str().expect("utf8"))
    );
    let context = fs::read_to_string(dir.join("context.md")).expect("context.md");
    let zebra_at = context.find("ZEBRAQUILL").expect("declared context file");
    let heading_at = context.find("# From Egregore").expect("extra context heading");
    let prompt_at = context.find("AEON_PROMPT").expect("extra context body");
    assert!(zebra_at < heading_at && heading_at < prompt_at, "{context}");
}

#[test]
fn blank_extra_context_adds_no_egregore_section() {
    // Setup
    let fixture = Fixture::new();
    let environment = fixture.restricted();

    // Execute
    let (_, agy_none) = fixture.build_with_context(&environment, Harness::Antigravity, None);
    let (_, agy_blank) = fixture.build_with_context(&environment, Harness::Antigravity, Some(" \n\t "));
    let (_, pi_none) = fixture.build_with_context(&environment, Harness::Pi, None);
    let (_, pi_blank) = fixture.build_with_context(&environment, Harness::Pi, Some(" \n\t "));

    // Assert
    assert_eq!(agy_none, agy_blank);
    assert_eq!(pi_none, pi_blank);
    assert!(!fs::read_to_string(agy_blank.join("AGENTS.md")).expect("AGENTS.md").contains("# From Egregore"));
    assert!(!fs::read_to_string(pi_blank.join("context.md")).expect("context.md").contains("# From Egregore"));
}

#[test]
fn changing_extra_context_writes_a_new_environment_directory_without_modifying_the_old_one() {
    // Setup
    let fixture = Fixture::new();
    let environment = fixture.restricted();

    // Execute
    let (_, first_agy) = fixture.build_with_context(&environment, Harness::Antigravity, Some("PROMPT_ONE"));
    let (_, second_agy) = fixture.build_with_context(&environment, Harness::Antigravity, Some("PROMPT_TWO"));
    let (_, first_pi) = fixture.build_with_context(&environment, Harness::Pi, Some("PROMPT_ONE"));
    let (_, second_pi) = fixture.build_with_context(&environment, Harness::Pi, Some("PROMPT_TWO"));

    // Assert
    assert_ne!(first_agy, second_agy);
    assert!(fs::read_to_string(first_agy.join("AGENTS.md")).expect("first agy").contains("PROMPT_ONE"));
    assert!(fs::read_to_string(second_agy.join("AGENTS.md")).expect("second agy").contains("PROMPT_TWO"));
    assert_ne!(first_pi, second_pi);
    assert!(fs::read_to_string(first_pi.join("context.md")).expect("first pi").contains("PROMPT_ONE"));
    assert!(fs::read_to_string(second_pi.join("context.md")).expect("second pi").contains("PROMPT_TWO"));
}

#[test]
fn a_spec_agent_gets_only_mending_and_issue_authoring_and_an_implementing_agent_gets_every_workflow_skill() {
    // Setup
    let fixture = Fixture::new();
    let spec = fixture.environment(Role::Spec, RoleEnvironment::default());
    let implementation = fixture.environment(Role::Implementation, RoleEnvironment::default());

    // Execute
    let (_, spec_claude) = fixture.build(&spec, Harness::Claude);
    let (_, spec_pi) = fixture.build(&spec, Harness::Pi);
    let (_, implementation_claude) = fixture.build(&implementation, Harness::Claude);
    let (_, implementation_pi) = fixture.build(&implementation, Harness::Pi);

    // Assert
    assert_eq!(names_in(&spec_claude.join("plugin/skills")), ["issue-authoring", "mending"]);
    assert_eq!(names_in(&spec_pi.join("skills")), ["issue-authoring", "mending"]);
    let every_workflow_skill = [
        "branch-standards",
        "commit-standards",
        "humanize",
        "humanize-technical",
        "implementation-flow",
        "issue-authoring",
        "mending",
        "pr-authoring",
    ];
    assert_eq!(names_in(&implementation_claude.join("plugin/skills")), every_workflow_skill);
    assert_eq!(names_in(&implementation_pi.join("skills")), every_workflow_skill);
}

#[test]
fn a_spec_agent_on_claude_starts_without_the_tools_that_edit_a_file_in_place() {
    // Setup
    let fixture = Fixture::new();
    let environment = |role| fixture.environment(role, RoleEnvironment::default());

    // Execute
    let (spec, _) = fixture.build(&environment(Role::Spec), Harness::Claude);
    let (implementation, _) = fixture.build(&environment(Role::Implementation), Harness::Claude);
    let (aeon, _) = fixture.build(&environment(Role::Aeon), Harness::Claude);

    // Assert
    assert_eq!(flag_value(&spec.flags, "--disallowedTools"), Some("Edit,NotebookEdit"));
    assert_eq!(spec.flags.last().map(String::as_str), Some("Edit,NotebookEdit"), "the variadic list ends the flags");
    for launch in [implementation, aeon] {
        assert!(!launch.flags.iter().any(|word| word == "--disallowedTools"), "{:?}", launch.flags);
    }
}

#[test]
fn a_spec_agent_on_pi_starts_without_its_edit_tool() {
    // Setup
    let fixture = Fixture::new();
    let environment = |role| fixture.environment(role, RoleEnvironment::default());

    // Execute
    let (spec, _) = fixture.build(&environment(Role::Spec), Harness::Pi);
    let (implementation, _) = fixture.build(&environment(Role::Implementation), Harness::Pi);

    // Assert
    assert_eq!(flag_value(&spec.flags, "--exclude-tools"), Some("edit"));
    assert!(!implementation.flags.iter().any(|word| word == "--exclude-tools"), "{:?}", implementation.flags);
}

#[test]
fn a_machine_with_another_state_home_keeps_its_configuration_and_writes_only_there() {
    // Setup
    let fixture = Fixture::new();
    let elsewhere = fixture.root.join("elsewhere");

    // Execute
    let machine = fixture.machine.clone().with_state_home(&elsewhere);
    let launch = prepare(&fixture.restricted(), Harness::Antigravity, &machine, None).expect("environment builds");

    // Assert
    assert!(launch.dir.starts_with(&elsewhere), "{}", launch.dir.display());
    assert_eq!(launch.dir, environment_dir_of(&launch, Harness::Antigravity));
    assert_eq!(machine.pi_heading_extension, elsewhere.join("egregore/pi/heading.ts"));
    assert_eq!(json(&launch.dir.join("config/hooks.json"))["memory"]["Stop"][0]["command"], "memory ingest");
}
