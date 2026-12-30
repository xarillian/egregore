//! Command lines that start each harness with its prompt or system context and its heading as the terminal title.

use std::path::Path;

use egregore_contracts::error::Result;
use egregore_contracts::files::write_if_changed;
use egregore_harness_core::launch::{LaunchSpec, StartupNetwork};
use egregore_harness_core::{HarnessKind, shell_quote};
use egregore_harness_env::environment::{self, LaunchEnvironment, Machine};
use egregore_harness_env::identity::{AgentIdentityConfig, AttributionCheck, wrap_with_identity};

/// Pi extension that sets the terminal title to the `--egregore-heading` flag, since pi has no option for it.
const PI_HEADING_EXTENSION: &str = include_str!("pi_heading.ts");

/// Returns the argv that starts `spec.harness` for `spec`, wrapped with `identity` when configured.
///
/// # Errors
///
/// Returns an error if writing the harness environment or wrapping the identity fails.
pub fn build_command(spec: &LaunchSpec, identity: &AgentIdentityConfig, machine: &Machine) -> Result<Vec<String>> {
    let inner = harness_command(spec, machine)?;
    let attribution = AttributionCheck::for_setting(spec.environment.declared.model_attribution())?;
    wrap_with_identity(inner, identity, &attribution)
}

/// Returns the argv that starts `spec.harness` in the prepared environment without identity wrapping.
fn harness_command(spec: &LaunchSpec, machine: &Machine) -> Result<Vec<String>> {
    let extra_context = match spec.harness {
        HarnessKind::Antigravity | HarnessKind::Pi => spec.system_context.as_deref(),
        HarnessKind::Claude => None,
    };
    let launch = environment::prepare(&spec.environment, spec.harness, machine, extra_context)?;
    match spec.harness {
        HarnessKind::Claude => Ok(claude_command(spec, &launch)),
        HarnessKind::Antigravity => Ok(antigravity_command(spec, &launch)),
        HarnessKind::Pi => Ok(pi_command(spec, install_pi_heading_extension(machine)?, &launch)),
    }
}

/// Returns `program` with the environment's prefix before it and its flags after it.
pub(crate) fn start(launch: &LaunchEnvironment, program: &str) -> Vec<String> {
    let mut cmd = launch.prefix.clone();
    cmd.push(program.to_owned());
    cmd.extend(launch.flags.iter().cloned());
    cmd
}

fn claude_command(spec: &LaunchSpec, launch: &LaunchEnvironment) -> Vec<String> {
    let mode = spec.mode.as_deref().map(str::trim).filter(|m| !m.is_empty()).unwrap_or("auto");
    let mut cmd = start(launch, "claude");
    cmd.extend([
        "--permission-mode".to_owned(),
        mode.to_owned(),
        "--autocompact".to_owned(),
        spec.environment.compaction.claude_autocompact(),
    ]);
    push_flag_if_set(&mut cmd, "--model", &spec.model);
    push_flag_if_set(&mut cmd, "--effort", &spec.effort);
    cmd.extend(["--name".to_owned(), spec.heading.clone()]);
    push_resumed_session(&mut cmd, "--resume", spec);
    push_flag_if_set(&mut cmd, "--append-system-prompt", spec.system_context.as_deref().unwrap_or_default());
    cmd.extend(spec.first_message.clone());
    cmd
}

fn antigravity_command(spec: &LaunchSpec, launch: &LaunchEnvironment) -> Vec<String> {
    let (cli_model, cli_mode) = resolve_antigravity_model_and_mode(&spec.model, spec.mode.as_deref());
    // Print the heading from agy's `title` command, whose output agy shows as the terminal title. agy runs it with `sh`.
    let settings = serde_json::json!({
        "trustedWorkspaces": [spec.cwd.display().to_string()],
        "title": { "type": "command", "command": format!("printf '%s' {}", shell_quote(&spec.heading)) },
    })
    .to_string();
    let mut cmd = start(launch, "agy");
    cmd.extend(["--mode".to_owned(), cli_mode]);
    push_flag_if_set(&mut cmd, "--model", &cli_model);
    push_flag_if_set(&mut cmd, "--effort", &spec.effort);
    cmd.extend(["--settings".to_owned(), settings]);
    push_resumed_session(&mut cmd, "--resume", spec);
    push_flag_if_set(&mut cmd, "--prompt-interactive", spec.first_message.as_deref().unwrap_or_default());
    cmd
}

fn resolve_antigravity_model_and_mode(model: &str, mode: Option<&str>) -> (String, String) {
    let trimmed_model = model.trim();
    match mode.map(str::trim).filter(|m| !m.is_empty()) {
        Some("orchestrator") => {
            let mapped = match trimmed_model {
                "gemini-neon" | "neon" => "gemini-pro-orchestrator-neon",
                "gemini-carbon" | "carbon" => "gemini-pro-orchestrator",
                "gemini-argon" | "argon" => "gemini-pro-orchestrator-argon",
                other => other,
            };
            (mapped.to_owned(), "auto".to_owned())
        }
        Some(other) => (trimmed_model.to_owned(), other.to_owned()),
        None => (trimmed_model.to_owned(), "auto".to_owned()),
    }
}

/// Returns the pi argv. A system-context prompt reaches pi through its environment's context file, so only an initial
/// message goes on the command line.
fn pi_command(spec: &LaunchSpec, heading_extension: &Path, launch: &LaunchEnvironment) -> Vec<String> {
    let mut cmd = start(launch, "pi");
    cmd.extend([
        "-e".to_owned(),
        heading_extension.display().to_string(),
        "--egregore-heading".to_owned(),
        spec.heading.clone(),
    ]);
    push_flag_if_set(&mut cmd, "--model", &spec.model);
    push_flag_if_set(&mut cmd, "--thinking", &spec.effort);
    if let Some(dir) = &spec.session_dir {
        cmd.extend(["--session-dir".to_owned(), dir.display().to_string()]);
    }
    // `--session-id` would start a new session where the ID names none.
    push_resumed_session(&mut cmd, "--session", spec);
    if spec.startup_network == StartupNetwork::Offline {
        cmd.push("--offline".to_owned());
    }
    cmd.extend(spec.first_message.clone());
    cmd
}

/// Appends `flag` and the ID of the session that `spec` continues, if any.
fn push_resumed_session(cmd: &mut Vec<String>, flag: &str, spec: &LaunchSpec) {
    push_flag_if_set(cmd, flag, spec.resume_session_id.as_deref().unwrap_or_default());
}

/// Appends `flag value` unless `value` is blank, so a blank setting leaves the harness on its own default.
fn push_flag_if_set(cmd: &mut Vec<String>, flag: &str, value: &str) {
    if !value.trim().is_empty() {
        cmd.extend([flag.to_owned(), value.to_owned()]);
    }
}

/// Writes the pi heading extension under `machine`'s state directory, unless the copy there already matches.
fn install_pi_heading_extension(machine: &Machine) -> Result<&Path> {
    write_if_changed(&machine.pi_heading_extension, PI_HEADING_EXTENSION, None)?;
    Ok(&machine.pi_heading_extension)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use egregore_contracts::model_attribution::ModelAttribution;
    use egregore_harness_core::environment::{
        CodeIntelligence, Compaction, DeclaredEnvironment, EnvironmentSpec, Subagents, ToolRestrictions,
    };
    use egregore_harness_core::launch::{LaunchSpec, StartupNetwork};
    use egregore_harness_core::{HarnessKind, HookEvent, shell_quote};
    use egregore_harness_env::environment::{LaunchEnvironment, Machine};
    use egregore_harness_env::identity::{AgentIdentityConfig, ServitorLaunch};
    use egregore_test_support::write_executable;

    use super::{antigravity_command, build_command, claude_command, harness_command, pi_command};
    use crate::flag_value;

    fn bare() -> LaunchEnvironment {
        LaunchEnvironment::default()
    }

    fn env_spec(profile: &str) -> EnvironmentSpec {
        EnvironmentSpec {
            scope_label: "acme__green".to_owned(),
            profile_label: profile.to_owned(),
            repo_root: None,
            declared: DeclaredEnvironment::default(),
            baseline_skills: Vec::new(),
            hook_events: vec![HookEvent::Secrets, HookEvent::Filter],
            removed_tools: ToolRestrictions::default(),
            code_intelligence: CodeIntelligence::Disabled,
            subagents: Subagents::Herdr,
            compaction: Compaction::At(400_000),
            limits: None,
        }
    }

    fn agent_spec(harness: HarnessKind, model: &str) -> LaunchSpec {
        LaunchSpec {
            harness,
            model: model.to_owned(),
            effort: "high".to_owned(),
            mode: None,
            heading: "(#86) Title".to_owned(),
            cwd: PathBuf::from("/wt/issue-86"),
            system_context: None,
            first_message: Some("Implement #86".to_owned()),
            resume_session_id: None,
            session_dir: None,
            startup_network: StartupNetwork::Standard,
            environment: env_spec("implementation"),
        }
    }

    fn system_spec(harness: HarnessKind, model: &str, mode: Option<&str>, effort: &str) -> LaunchSpec {
        LaunchSpec {
            harness,
            model: model.to_owned(),
            effort: effort.to_owned(),
            mode: mode.map(str::to_owned),
            heading: "aeon".to_owned(),
            cwd: PathBuf::from("/workspace"),
            system_context: Some("Run the factory".to_owned()),
            first_message: None,
            resume_session_id: None,
            session_dir: None,
            startup_network: StartupNetwork::Standard,
            environment: env_spec("aeon"),
        }
    }

    #[test]
    fn claude_passes_model_and_effort_and_names_its_session_before_the_prompt() {
        // Setup
        let agent = agent_spec(HarnessKind::Claude, "opus");
        let launch = bare();

        // Execute
        let cmd = claude_command(&agent, &launch);

        // Assert
        assert_eq!(
            cmd,
            [
                "claude",
                "--permission-mode",
                "auto",
                "--autocompact",
                "400000",
                "--model",
                "opus",
                "--effort",
                "high",
                "--name",
                "(#86) Title",
                "Implement #86"
            ]
        );
    }

    #[test]
    fn claude_is_told_to_compact_at_the_agents_limit() {
        // Setup
        let mut agent = agent_spec(HarnessKind::Claude, "opus");
        agent.environment.compaction = Compaction::At(250_000);

        // Execute
        let cmd = claude_command(&agent, &bare());

        // Assert
        assert!(cmd.windows(2).any(|w| w == ["--autocompact", "250000"]), "{cmd:?}");
    }

    #[test]
    fn an_archon_starts_with_its_standing_instructions_and_the_message_that_wakes_it() {
        // Setup
        let archon = |harness| LaunchSpec {
            system_context: Some("Watch the queue".to_owned()),
            session_dir: Some(PathBuf::from("/archons/herald/sessions")),
            startup_network: StartupNetwork::Offline,
            ..agent_spec(harness, "model")
        };

        // Execute
        let claude = claude_command(&archon(HarnessKind::Claude), &bare());
        let pi = pi_command(&archon(HarnessKind::Pi), Path::new("/state/heading.ts"), &bare());

        // Assert
        assert_eq!(claude[claude.len() - 3..], ["--append-system-prompt", "Watch the queue", "Implement #86"]);
        assert_eq!(pi[pi.len() - 4..], ["--session-dir", "/archons/herald/sessions", "--offline", "Implement #86"]);
    }

    #[test]
    fn claude_leaves_a_blank_effort_to_its_own_default() {
        // Setup
        let blank = LaunchSpec { effort: " ".to_owned(), ..agent_spec(HarnessKind::Claude, "opus") };
        let launch = bare();

        // Execute
        let cmd = claude_command(&blank, &launch);

        // Assert
        assert_eq!(
            cmd,
            [
                "claude",
                "--permission-mode",
                "auto",
                "--autocompact",
                "400000",
                "--model",
                "opus",
                "--name",
                "(#86) Title",
                "Implement #86"
            ]
        );
    }

    #[test]
    fn pi_loads_the_heading_extension_and_passes_it_the_heading_model_and_thinking() {
        // Setup
        let agent = agent_spec(HarnessKind::Pi, "llama.cpp/qwen");

        // Execute
        let cmd = pi_command(&agent, Path::new("/state/egregore/pi/heading.ts"), &bare());

        // Assert
        assert_eq!(
            cmd,
            [
                "pi",
                "-e",
                "/state/egregore/pi/heading.ts",
                "--egregore-heading",
                "(#86) Title",
                "--model",
                "llama.cpp/qwen",
                "--thinking",
                "high",
                "Implement #86",
            ]
        );
    }

    #[test]
    fn pi_leaves_a_blank_model_and_effort_to_its_own_defaults() {
        // Setup
        let blank = LaunchSpec { effort: " ".to_owned(), ..agent_spec(HarnessKind::Pi, "") };

        // Execute
        let cmd = pi_command(&blank, Path::new("/state/egregore/pi/heading.ts"), &bare());

        // Assert
        assert_eq!(
            cmd,
            ["pi", "-e", "/state/egregore/pi/heading.ts", "--egregore-heading", "(#86) Title", "Implement #86"]
        );
    }

    #[test]
    fn antigravity_titles_the_terminal_with_a_command_printing_the_heading() {
        // Setup
        let agent = agent_spec(HarnessKind::Antigravity, "gemini");

        // Execute
        let cmd = antigravity_command(&agent, &bare());

        // Assert
        let settings_at = cmd.iter().position(|arg| arg == "--settings").expect("settings flag") + 1;
        let settings: serde_json::Value = serde_json::from_str(&cmd[settings_at]).expect("settings json");
        assert_eq!(settings["title"]["type"], "command");
        assert_eq!(settings["title"]["command"], "printf '%s' '(#86) Title'");
        assert_eq!(settings["trustedWorkspaces"][0], "/wt/issue-86");
        assert_eq!(cmd[cmd.len() - 2..], ["--prompt-interactive", "Implement #86"]);
    }

    #[test]
    fn a_resumed_session_and_its_next_message_are_all_that_a_resume_adds_to_each_command_line() {
        // Setup
        let heading_extension = Path::new("/state/heading.ts");
        let command = |spec: &LaunchSpec| match spec.harness {
            HarnessKind::Claude => claude_command(spec, &bare()),
            HarnessKind::Antigravity => antigravity_command(spec, &bare()),
            HarnessKind::Pi => pi_command(spec, heading_extension, &bare()),
        };
        let expected = [
            (HarnessKind::Claude, vec!["--resume", "8ee3ad3c", "Implement #86"]),
            (HarnessKind::Antigravity, vec!["--resume", "8ee3ad3c", "--prompt-interactive", "Implement #86"]),
            (HarnessKind::Pi, vec!["--session", "8ee3ad3c", "Implement #86"]),
        ];

        for (harness, tail) in expected {
            // Execute
            let new = agent_spec(harness, "model");
            let resumed = LaunchSpec { resume_session_id: Some("8ee3ad3c".to_owned()), ..new.clone() };
            let [new, resumed] = [new, resumed].map(|spec| command(&spec));

            // Assert
            assert_eq!(resumed[resumed.len() - tail.len()..], tail, "{resumed:?}");
            let without_session = [&resumed[..resumed.len() - tail.len()], &resumed[resumed.len() - tail.len() + 2..]];
            assert_eq!(without_session.concat(), new);
        }
    }

    #[test]
    fn a_quoted_heading_reaches_the_shell_as_one_literal_word() {
        // Setup
        let heading = r#"(#9) Don't run $(touch pwned) or `id`; "quote" \ it"#;

        // Execute
        let printed = Command::new("sh").arg("-c").arg(format!("printf '%s' {}", shell_quote(heading))).output();

        // Assert
        assert_eq!(String::from_utf8_lossy(&printed.expect("sh").stdout), heading);
    }

    #[test]
    fn claude_takes_its_environment_flags_right_after_the_program() {
        // Setup
        let launch = LaunchEnvironment { flags: vec!["--plugin-dir".to_owned(), "/env/plugin".to_owned()], ..bare() };

        // Execute
        let cmd = claude_command(&agent_spec(HarnessKind::Claude, "opus"), &launch);

        // Assert
        assert_eq!(
            cmd[..7],
            ["claude", "--plugin-dir", "/env/plugin", "--permission-mode", "auto", "--autocompact", "400000"]
        );
    }

    #[test]
    fn antigravity_agent_and_aeon_get_the_environment_and_no_shared_server_before_any_other_flag() {
        // Setup
        let scratch = ScratchMachine::new("agy-flags");
        let specs =
            [agent_spec(HarnessKind::Antigravity, "gemini"), system_spec(HarnessKind::Antigravity, "gemini", None, "")];

        for spec in specs {
            // Execute
            let cmd = harness_command(&spec, &scratch.machine).expect("agy command");

            // Assert
            assert_eq!(cmd[..4], ["env", "AGY_CLI_AUTO_COMPACT_OVERRIDE=400000", "agy", "--gemini_dir"]);
            assert!(Path::new(&cmd[4]).join("config/hooks.json").is_file(), "{cmd:?}");
            assert_eq!(cmd[5..7], ["--no-server", "--mode"]);
            for flag in ["--gemini_dir", "--no-server"] {
                assert_eq!(cmd.iter().filter(|word| *word == flag).count(), 1, "{cmd:?}");
            }
        }
    }

    #[test]
    fn pi_takes_its_environment_flags_before_the_heading_extension() {
        // Setup
        let launch = LaunchEnvironment { flags: vec!["--agent-dir".to_owned(), "/env".to_owned()], ..bare() };

        // Execute
        let cmd = pi_command(&system_spec(HarnessKind::Pi, "", None, ""), Path::new("/state/heading.ts"), &launch);

        // Assert
        assert_eq!(cmd[..4], ["pi", "--agent-dir", "/env", "-e"]);
    }

    #[test]
    fn claude_aeon_gets_its_prompt_as_system_context_with_no_first_message() {
        // Setup
        let aeon = system_spec(HarnessKind::Claude, "fable", None, "high");
        let launch = bare();

        // Execute
        let claude = claude_command(&aeon, &launch);

        // Assert
        assert_eq!(
            claude,
            [
                "claude",
                "--permission-mode",
                "auto",
                "--autocompact",
                "400000",
                "--model",
                "fable",
                "--effort",
                "high",
                "--name",
                "aeon",
                "--append-system-prompt",
                "Run the factory",
            ]
        );
    }

    #[test]
    fn antigravity_aeon_starts_without_a_first_message() {
        // Setup
        let orch_spec = system_spec(HarnessKind::Antigravity, "gemini-neon", Some("orchestrator"), "high");
        let direct_spec = system_spec(HarnessKind::Antigravity, "gemini-pro-orchestrator-neon", None, "");

        // Execute
        let agy_orch = antigravity_command(&orch_spec, &bare());
        let agy_direct = antigravity_command(&direct_spec, &bare());

        // Assert
        assert_eq!(agy_orch.len(), 9, "{agy_orch:?}");
        assert_eq!(
            agy_orch[..8],
            ["agy", "--mode", "auto", "--model", "gemini-pro-orchestrator-neon", "--effort", "high", "--settings"]
        );
        let orch_settings: serde_json::Value = serde_json::from_str(&agy_orch[8]).expect("settings json");
        assert_eq!(orch_settings["trustedWorkspaces"], serde_json::json!(["/workspace"]));
        assert_eq!(orch_settings["title"]["command"], "printf '%s' 'aeon'");
        assert!(!agy_orch.iter().any(|arg| arg == "--prompt-interactive" || arg.contains("Run the factory")));

        assert_eq!(agy_direct.len(), 7, "{agy_direct:?}");
        assert_eq!(agy_direct[..6], ["agy", "--mode", "auto", "--model", "gemini-pro-orchestrator-neon", "--settings"]);
        assert!(!agy_direct.iter().any(|arg| arg == "--prompt-interactive" || arg.contains("Run the factory")));
    }

    #[test]
    fn pi_aeon_starts_without_a_first_message() {
        // Setup
        let configured = system_spec(HarnessKind::Pi, "qwen-32b", None, "medium");
        let defaults = system_spec(HarnessKind::Pi, "", None, " ");

        // Execute
        let pi = pi_command(&configured, Path::new("/state/heading.ts"), &bare());
        let pi_defaults = pi_command(&defaults, Path::new("/state/heading.ts"), &bare());

        // Assert
        assert_eq!(
            pi,
            [
                "pi",
                "-e",
                "/state/heading.ts",
                "--egregore-heading",
                "aeon",
                "--model",
                "qwen-32b",
                "--thinking",
                "medium",
            ]
        );
        assert_eq!(pi_defaults, ["pi", "-e", "/state/heading.ts", "--egregore-heading", "aeon"]);
    }

    struct ScratchMachine {
        root: PathBuf,
        machine: Machine,
    }

    impl ScratchMachine {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!("egregore-{label}-{}", std::process::id()));
            drop(fs::remove_dir_all(&root));
            let machine = Machine::new(&root.join("home"), &root.join("state"));
            Self { root, machine }
        }
    }

    impl Drop for ScratchMachine {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.root));
        }
    }

    #[test]
    fn antigravity_aeon_command_puts_prompt_in_agents_md_and_omits_it_from_argv() {
        // Setup
        let scratch = ScratchMachine::new("aeon-cmd-agy");
        let spec = system_spec(HarnessKind::Antigravity, "gemini-neon", Some("orchestrator"), "high");

        // Execute
        let cmd = harness_command(&spec, &scratch.machine).expect("antigravity aeon command");

        // Assert
        let env_dir = Path::new(flag_value(&cmd, "--gemini_dir").expect("--gemini_dir"));
        let agents_md = fs::read_to_string(env_dir.join("AGENTS.md")).expect("AGENTS.md");
        assert!(!cmd.iter().any(|word| word == "--add-dir"), "{cmd:?}");
        assert!(agents_md.contains("# From Egregore"), "{agents_md}");
        assert!(agents_md.contains("Run the factory"), "{agents_md}");
        assert!(!cmd.iter().any(|arg| arg == "--prompt-interactive" || arg.contains("Run the factory")), "{cmd:?}");
    }

    #[test]
    fn pi_aeon_command_puts_prompt_in_context_md_and_omits_it_from_argv() {
        // Setup
        let scratch = ScratchMachine::new("aeon-cmd-pi");
        let spec = system_spec(HarnessKind::Pi, "qwen-32b", None, "medium");

        // Execute
        let cmd = harness_command(&spec, &scratch.machine).expect("pi aeon command");

        // Assert
        let agent_dir = Path::new(flag_value(&cmd, "--agent-dir").expect("--agent-dir"));
        let context_path = Path::new(flag_value(&cmd, "--append-system-prompt").expect("--append-system-prompt"));
        assert_eq!(context_path, agent_dir.join("context.md"));
        let context = fs::read_to_string(context_path).expect("context.md");
        assert!(context.contains("# From Egregore"), "{context}");
        assert!(context.contains("Run the factory"), "{context}");
        assert!(!cmd.iter().any(|arg| arg.contains("Run the factory")), "{cmd:?}");
    }

    #[test]
    fn claude_aeon_command_passes_prompt_on_argv_without_duplicating_it_in_context_md() {
        // Setup
        let scratch = ScratchMachine::new("aeon-cmd-claude");
        let spec = system_spec(HarnessKind::Claude, "fable", None, "high");

        // Execute
        let cmd = harness_command(&spec, &scratch.machine).expect("claude aeon command");

        // Assert
        let context_file = flag_value(&cmd, "--append-system-prompt-file").expect("--append-system-prompt-file");
        let inline_prompt = flag_value(&cmd, "--append-system-prompt").expect("--append-system-prompt");
        assert_eq!(inline_prompt, "Run the factory");
        let context = fs::read_to_string(context_file).expect("context.md");
        assert!(!context.contains("Run the factory"), "{context}");
        assert!(!context.contains("# From Egregore"), "{context}");
    }

    #[test]
    fn a_servitor_terminal_gets_wrapped_tools_and_no_token_in_argv_or_environment() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-herdr-wrap-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        let gh_dir = dir.join("gh");
        let fake_bin = dir.join("fake-egregore");
        write_executable(&fake_bin, "#!/bin/sh\nif [ \"$1\" = \"token\" ]; then printf 'ghs_test_app_token\\n'; fi\n")
            .expect("fake bin");
        let identity = AgentIdentityConfig::Servitor(ServitorLaunch {
            egregore_bin: fake_bin.clone(),
            config_path: None,
            tool_dir: dir.join("wrappers"),
            search_path: None,
            gh_config_dir: gh_dir.clone(),
            unset_env_vars: vec!["GH_TOKEN".to_owned(), "GITHUB_TOKEN".to_owned(), "LINEAR_API_KEY".to_owned()],
            preflight: None,
        });
        let machine = Machine::new(&dir.join("home"), &dir.join("state"));

        // Execute
        let cmd = build_command(&agent_spec(HarnessKind::Claude, "opus"), &identity, &machine).expect("wrapped cmd");
        let mut probe = cmd[0..4].to_vec();
        probe.extend([
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "printf '%s|%s|%s|%s|%s|%s' \"$GH_CONFIG_DIR\" \"${GH_TOKEN:-unset}\" \"${GITHUB_TOKEN:-unset}\" \"${LINEAR_API_KEY:-unset}\" \"$GIT_CONFIG_COUNT\" \"$GIT_CONFIG_VALUE_1\"".to_owned(),
        ]);
        let output = Command::new(&probe[0])
            .args(&probe[1..])
            .env("GH_TOKEN", "ghs_stale_should_be_unset")
            .env("GITHUB_TOKEN", "ghp_personal_should_be_unset")
            .env("LINEAR_API_KEY", "lin_api_should_be_unset")
            .output()
            .expect("run wrapper");

        // Assert
        assert_eq!(&cmd[..2], ["/bin/sh", "-c"]);
        assert_eq!(cmd[3], "_");
        assert_eq!(cmd[4], "claude");
        assert!(cmd[2].contains("export PATH="), "{}", cmd[2]);
        assert!(!cmd[2].contains("ghs_test_app_token"), "token must never appear in argv");
        assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
        let expected_helper = format!("!'{}' token --git-credential", fake_bin.display());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("{}|unset|unset|unset|4|{expected_helper}", gh_dir.display())
        );
        assert!(gh_dir.is_dir(), "GH_CONFIG_DIR must be created");

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn every_harness_checks_commits_for_model_attribution_until_its_role_allows_it() {
        // Setup
        let scratch = ScratchMachine::new("attribution-check");
        let identity = AgentIdentityConfig::operator(["TYPESAFE_API_KEY"]);
        let script = |harness, model_attribution| {
            let mut spec = agent_spec(harness, "");
            spec.environment.declared.model_attribution = model_attribution;
            build_command(&spec, &identity, &scratch.machine).expect("cmd").swap_remove(2)
        };

        for harness in HarnessKind::ALL {
            // Execute
            let refused = script(harness, None);
            let allowed = script(harness, Some(ModelAttribution::Allowed));

            // Assert
            assert!(refused.contains("hook commit-attribution"), "{refused}");
            assert!(refused.contains("EGREGORE_MODEL_ATTRIBUTION=refused"), "{refused}");
            assert!(!allowed.contains("hook commit-attribution"), "{allowed}");
            assert!(allowed.contains("EGREGORE_MODEL_ATTRIBUTION=allowed"), "{allowed}");
        }
    }

    #[test]
    fn an_operator_terminal_keeps_its_own_logins_but_no_secret_variables() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-herdr-operator-{}", std::process::id()));
        let machine = Machine::new(&dir.join("home"), &dir.join("state"));
        let identity = AgentIdentityConfig::operator(["TYPESAFE_API_KEY"]);

        // Execute
        let cmd = build_command(&agent_spec(HarnessKind::Claude, "opus"), &identity, &machine).expect("cmd");
        let mut probe = cmd[0..4].to_vec();
        probe.extend([
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "printf '%s|%s' \"${TYPESAFE_API_KEY:-unset}\" \"$HOME\"".to_owned(),
        ]);
        let output = Command::new(&probe[0])
            .args(&probe[1..])
            .env("TYPESAFE_API_KEY", "sk_should_be_unset")
            .env("HOME", "/home/operator")
            .output()
            .expect("run wrapper");

        // Assert
        assert!(!cmd[2].contains("GH_CONFIG_DIR"), "{}", cmd[2]);
        assert_eq!(String::from_utf8_lossy(&output.stdout), "unset|/home/operator");

        drop(fs::remove_dir_all(&dir));
    }
}
