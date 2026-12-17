//! Command lines that start each harness with the agent's prompt and its heading as the terminal title.

use std::fs;
use std::path::{Path, PathBuf};

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{AgentLaunchSpec, DemiurgeLaunchSpec};

use crate::environment::{self, Harness, LaunchEnvironment, Machine};
use crate::identity::{AgentIdentityConfig, wrap_with_identity};
use crate::{COMPACT_AT_TOKENS, shell_quote, xdg_path};

/// Pi extension that sets the terminal title to the `--egregore-heading` flag, since pi has no option for it.
const PI_HEADING_EXTENSION: &str = include_str!("pi_heading.ts");

/// Opens the demiurge's first message on harnesses that cannot take its prompt as system-level context.
const DEMIURGE_WAIT_INSTRUCTION: &str = include_str!("prompts/demiurge_wait_instruction.md").trim_ascii_end();

/// Returns the argv that starts `spec.harness` on `spec.prompt`, wrapped with `identity` when configured.
///
/// # Errors
/// Returns an error if writing the harness environment or wrapping the identity fails.
pub fn build_agent_command(
    spec: &AgentLaunchSpec,
    identity: &AgentIdentityConfig,
    machine: &Machine,
) -> Result<Vec<String>> {
    let inner = agent_command(spec, machine)?;
    wrap_with_identity(inner, identity)
}

/// Returns the argv that starts the demiurge on `spec.harness` in `spec.cwd`, wrapped with `identity` when configured.
///
/// # Errors
/// Returns an error if writing the harness environment or wrapping the identity fails.
pub fn build_demiurge_command(
    spec: &DemiurgeLaunchSpec,
    identity: &AgentIdentityConfig,
    machine: &Machine,
) -> Result<Vec<String>> {
    let inner = demiurge_command(spec, machine)?;
    wrap_with_identity(inner, identity)
}

/// Returns the argv that starts `spec.harness` on `spec.prompt` in the role's environment, its terminal titled with
/// `spec.heading`.
pub(crate) fn agent_command(spec: &AgentLaunchSpec, machine: &Machine) -> Result<Vec<String>> {
    let harness = harness_named(&spec.harness)?;
    let launch = environment::prepare(&spec.environment, harness, machine)?;
    match harness {
        Harness::Claude => Ok(claude_command(spec, &launch)),
        Harness::Antigravity => Ok(antigravity_command(spec, &launch)),
        Harness::Pi => Ok(pi_command(spec, &install_pi_heading_extension()?, &launch)),
    }
}

/// Returns the argv that starts the demiurge on `spec.harness` in `spec.cwd` and its role's environment.
pub(crate) fn demiurge_command(spec: &DemiurgeLaunchSpec, machine: &Machine) -> Result<Vec<String>> {
    let harness = harness_named(&spec.harness)?;
    let launch = environment::prepare(&spec.environment, harness, machine)?;
    match harness {
        Harness::Claude => Ok(claude_demiurge_command(spec, &launch)),
        Harness::Antigravity => Ok(antigravity_demiurge_command(spec, &launch)),
        Harness::Pi => Ok(pi_demiurge_command(spec, &install_pi_heading_extension()?, &launch)),
    }
}

fn harness_named(name: &str) -> Result<Harness> {
    Harness::named(name).ok_or_else(|| Error::Validation(format!("unsupported harness `{name}`")))
}

/// Returns `program` with the environment's prefix before it and its flags after it.
fn start(launch: &LaunchEnvironment, program: &str) -> Vec<String> {
    let mut cmd = launch.prefix.clone();
    cmd.push(program.to_owned());
    cmd.extend(launch.flags.iter().cloned());
    cmd
}

fn claude_demiurge_command(spec: &DemiurgeLaunchSpec, launch: &LaunchEnvironment) -> Vec<String> {
    let mode = spec.mode.as_deref().map(str::trim).filter(|m| !m.is_empty()).unwrap_or("auto");
    let mut cmd = start(launch, "claude");
    cmd.extend([
        "--permission-mode".to_owned(),
        mode.to_owned(),
        "--autocompact".to_owned(),
        COMPACT_AT_TOKENS.to_string(),
    ]);
    if !spec.model.trim().is_empty() {
        cmd.extend(["--model".to_owned(), spec.model.clone()]);
    }
    if !spec.effort.trim().is_empty() {
        cmd.extend(["--effort".to_owned(), spec.effort.clone()]);
    }
    cmd.extend(["--name".to_owned(), spec.heading.clone(), "--append-system-prompt".to_owned(), spec.prompt.clone()]);
    cmd
}

/// Returns the demiurge's first message: the wait instruction, then the prompt it frames as standing context.
fn demiurge_first_message(prompt: &str) -> String {
    format!("{DEMIURGE_WAIT_INSTRUCTION}\n\n{prompt}")
}

fn antigravity_demiurge_command(spec: &DemiurgeLaunchSpec, launch: &LaunchEnvironment) -> Vec<String> {
    let (cli_model, cli_mode) = resolve_antigravity_model_and_mode(&spec.model, spec.mode.as_deref());
    let settings = serde_json::json!({
        "trustedWorkspaces": [spec.cwd.display().to_string()],
        "title": { "type": "command", "command": format!("printf '%s' {}", shell_quote(&spec.heading)) },
    })
    .to_string();
    let mut cmd = start(launch, "agy");
    cmd.extend(["--mode".to_owned(), cli_mode]);
    if !cli_model.trim().is_empty() {
        cmd.extend(["--model".to_owned(), cli_model]);
    }
    if !spec.effort.trim().is_empty() {
        cmd.extend(["--effort".to_owned(), spec.effort.clone()]);
    }
    cmd.extend([
        "--settings".to_owned(),
        settings,
        "--prompt-interactive".to_owned(),
        demiurge_first_message(&spec.prompt),
    ]);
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

fn pi_demiurge_command(spec: &DemiurgeLaunchSpec, heading_extension: &Path, launch: &LaunchEnvironment) -> Vec<String> {
    let prompt = demiurge_first_message(&spec.prompt);
    pi_argv(launch, heading_extension, &spec.heading, (&spec.model, &spec.effort), &prompt)
}

fn claude_command(spec: &AgentLaunchSpec, launch: &LaunchEnvironment) -> Vec<String> {
    let mut cmd = start(launch, "claude");
    cmd.extend([
        "--permission-mode".to_owned(),
        "auto".to_owned(),
        "--autocompact".to_owned(),
        COMPACT_AT_TOKENS.to_string(),
    ]);
    if !spec.model.trim().is_empty() {
        cmd.extend(["--model".to_owned(), spec.model.clone()]);
    }
    if !spec.effort.trim().is_empty() {
        cmd.extend(["--effort".to_owned(), spec.effort.clone()]);
    }
    cmd.extend(["--name".to_owned(), spec.heading.clone(), spec.prompt.clone()]);
    cmd
}

fn antigravity_command(spec: &AgentLaunchSpec, launch: &LaunchEnvironment) -> Vec<String> {
    // Print the heading from agy's `title` command, whose output agy shows as the terminal title. agy runs it with `sh`.
    let settings = serde_json::json!({
        "trustedWorkspaces": [spec.worktree.display().to_string()],
        "title": { "type": "command", "command": format!("printf '%s' {}", shell_quote(&spec.heading)) },
    })
    .to_string();
    let mut cmd = start(launch, "agy");
    cmd.extend(["--mode".to_owned(), "auto".to_owned()]);
    if !spec.model.trim().is_empty() {
        cmd.extend(["--model".to_owned(), spec.model.clone()]);
    }
    if !spec.effort.trim().is_empty() {
        cmd.extend(["--effort".to_owned(), spec.effort.clone()]);
    }
    cmd.extend(["--settings".to_owned(), settings, "--prompt-interactive".to_owned(), spec.prompt.clone()]);
    cmd
}

fn pi_command(spec: &AgentLaunchSpec, heading_extension: &Path, launch: &LaunchEnvironment) -> Vec<String> {
    pi_argv(launch, heading_extension, &spec.heading, (&spec.model, &spec.effort), &spec.prompt)
}

/// Returns the pi argv, passing `--model` and `--thinking` only when `model` and `effort` are set, so a blank one
/// leaves pi on its own default.
fn pi_argv(
    launch: &LaunchEnvironment,
    heading_extension: &Path,
    heading: &str,
    (model, effort): (&str, &str),
    prompt: &str,
) -> Vec<String> {
    let mut cmd = start(launch, "pi");
    cmd.extend([
        "-e".to_owned(),
        heading_extension.display().to_string(),
        "--egregore-heading".to_owned(),
        heading.to_owned(),
    ]);
    if !model.trim().is_empty() {
        cmd.extend(["--model".to_owned(), model.to_owned()]);
    }
    if !effort.trim().is_empty() {
        cmd.extend(["--thinking".to_owned(), effort.to_owned()]);
    }
    cmd.push(prompt.to_owned());
    cmd
}

/// Writes the pi heading extension under the state directory, unless the copy there already matches.
fn install_pi_heading_extension() -> Result<PathBuf> {
    let path = xdg_path("XDG_STATE_HOME", &[".local", "state"], "pi/heading.ts", "the pi heading extension")?;
    write_if_changed(&path, PI_HEADING_EXTENSION)?;
    Ok(path)
}

/// Writes `content` to `path`, creating its directory, unless the file there already holds it.
fn write_if_changed(path: &Path, content: &str) -> Result<()> {
    if fs::read_to_string(path).is_ok_and(|existing| existing == content) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use egregore_domain::environment::AgentEnvironment;
    use egregore_domain::fingerprint::Fingerprint;
    use egregore_domain::ports::{AgentLaunchSpec, AgentWork, DemiurgeLaunchSpec, IssueId, RepoId};
    use egregore_test_support::write_executable;

    use crate::environment::{LaunchEnvironment, Machine};

    use super::{
        DEMIURGE_WAIT_INSTRUCTION, agent_command, antigravity_command, antigravity_demiurge_command,
        build_agent_command, claude_command, claude_demiurge_command, pi_command, pi_demiurge_command,
        write_if_changed,
    };
    use crate::identity::{AgentIdentityConfig, ServitorLaunch};
    use crate::shell_quote;

    fn bare() -> LaunchEnvironment {
        LaunchEnvironment::default()
    }

    fn spec(harness: &str, model: &str) -> AgentLaunchSpec {
        AgentLaunchSpec {
            name: "hndvrycm".to_owned(),
            title: "#86: Title".to_owned(),
            heading: "(#86) Title".to_owned(),
            repo: RepoId::parse("acme/green").expect("repo"),
            harness: harness.to_owned(),
            model: model.to_owned(),
            effort: "high".to_owned(),
            work: AgentWork::Implement(IssueId::GitHub(86)),
            worktree: PathBuf::from("/wt/issue-86"),
            branch: "egregore/issue-86".to_owned(),
            prompt: "Implement #86".to_owned(),
            cargo_target_dir: None,
            environment: AgentEnvironment::demiurge_outside_projects(&egregore_domain::environment::AgentsConfig::new()),
            fingerprint: Fingerprint::parse("hndvrycm-abc123").expect("fingerprint"),
        }
    }

    #[test]
    fn claude_passes_model_and_effort_and_names_its_session_before_the_prompt() {
        // Setup
        let agent = spec("claude", "opus");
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
    fn claude_leaves_a_blank_effort_to_its_own_default() {
        // Setup
        let blank = AgentLaunchSpec { effort: " ".to_owned(), ..spec("claude", "opus") };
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
        let cmd = pi_command(&spec("pi", "llama.cpp/qwen"), Path::new("/state/egregore/pi/heading.ts"), &bare());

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
        let blank = AgentLaunchSpec { effort: " ".to_owned(), ..spec("pi", "") };

        let cmd = pi_command(&blank, Path::new("/state/egregore/pi/heading.ts"), &bare());

        assert_eq!(
            cmd,
            ["pi", "-e", "/state/egregore/pi/heading.ts", "--egregore-heading", "(#86) Title", "Implement #86"]
        );
    }

    #[test]
    fn antigravity_titles_the_terminal_with_a_command_printing_the_heading() {
        let cmd = antigravity_command(&spec("antigravity", "gemini"), &bare());

        let settings_at = cmd.iter().position(|arg| arg == "--settings").expect("settings flag") + 1;
        let settings: serde_json::Value = serde_json::from_str(&cmd[settings_at]).expect("settings json");
        assert_eq!(settings["title"]["type"], "command");
        assert_eq!(settings["title"]["command"], "printf '%s' '(#86) Title'");
        assert_eq!(settings["trustedWorkspaces"][0], "/wt/issue-86");
        assert_eq!(cmd[cmd.len() - 2..], ["--prompt-interactive", "Implement #86"]);
    }

    #[test]
    fn a_quoted_heading_reaches_the_shell_as_one_literal_word() {
        let heading = r#"(#9) Don't run $(touch pwned) or `id`; "quote" \ it"#;

        let printed = Command::new("sh").arg("-c").arg(format!("printf '%s' {}", shell_quote(heading))).output();

        assert_eq!(String::from_utf8_lossy(&printed.expect("sh").stdout), heading);
    }

    #[test]
    fn installing_the_pi_extension_creates_its_directory_and_replaces_a_stale_copy() {
        let dir = std::env::temp_dir().join(format!("egregore-pi-heading-{}", std::process::id()));
        let path = dir.join("pi/heading.ts");

        write_if_changed(&path, "stale").expect("first install");
        write_if_changed(&path, "current").expect("second install");

        assert_eq!(fs::read_to_string(&path).expect("installed"), "current");
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn an_unknown_harness_is_refused_before_any_environment_is_written() {
        let root = std::env::temp_dir().join(format!("egregore-unknown-harness-{}", std::process::id()));
        let machine = Machine::new(&root.join("home"), &root.join("state"));

        assert!(agent_command(&spec("vim", ""), &machine).is_err());
        assert!(!root.exists());
    }

    #[test]
    fn claude_takes_its_environment_flags_right_after_the_program() {
        // Setup
        let launch =
            LaunchEnvironment { prefix: Vec::new(), flags: vec!["--plugin-dir".to_owned(), "/env/plugin".to_owned()] };

        // Execute
        let cmd = claude_command(&spec("claude", "opus"), &launch);

        // Assert
        assert_eq!(
            cmd[..7],
            ["claude", "--plugin-dir", "/env/plugin", "--permission-mode", "auto", "--autocompact", "400000"]
        );
    }

    #[test]
    fn antigravity_starts_behind_its_environment_prefix() {
        // Setup
        let launch = LaunchEnvironment {
            prefix: vec![
                "env".to_owned(),
                "ANTIGRAVITY_CONFIG_REL_DIR=/env".to_owned(),
                "AGY_CLI_AUTO_COMPACT_OVERRIDE=400000".to_owned(),
            ],
            flags: Vec::new(),
        };

        // Execute
        let agent = antigravity_command(&spec("antigravity", "gemini"), &launch);
        let demiurge = antigravity_demiurge_command(&demiurge_spec("antigravity", "gemini", None, ""), &launch);

        // Assert
        assert_eq!(
            agent[..5],
            ["env", "ANTIGRAVITY_CONFIG_REL_DIR=/env", "AGY_CLI_AUTO_COMPACT_OVERRIDE=400000", "agy", "--mode"]
        );
        assert_eq!(
            demiurge[..4],
            ["env", "ANTIGRAVITY_CONFIG_REL_DIR=/env", "AGY_CLI_AUTO_COMPACT_OVERRIDE=400000", "agy"]
        );
    }

    #[test]
    fn antigravity_agent_and_demiurge_carry_the_compaction_override_before_agy() {
        // Setup
        let root = std::env::temp_dir().join(format!("egregore-agy-compact-{}", std::process::id()));
        drop(fs::remove_dir_all(&root));
        let machine = Machine::new(&root.join("home"), &root.join("state"));

        // Execute
        let agent = agent_command(&spec("antigravity", "gemini"), &machine).expect("agent cmd");
        let demiurge =
            super::demiurge_command(&demiurge_spec("antigravity", "gemini", None, ""), &machine).expect("demiurge cmd");

        // Assert
        assert_eq!(agent[0], "env");
        assert!(agent[1].starts_with("ANTIGRAVITY_CONFIG_REL_DIR="), "{agent:?}");
        assert_eq!(agent[2], "AGY_CLI_AUTO_COMPACT_OVERRIDE=400000");
        assert_eq!(agent[3], "agy");
        assert_eq!(demiurge[0], "env");
        assert!(demiurge[1].starts_with("ANTIGRAVITY_CONFIG_REL_DIR="), "{demiurge:?}");
        assert_eq!(demiurge[2], "AGY_CLI_AUTO_COMPACT_OVERRIDE=400000");
        assert_eq!(demiurge[3], "agy");

        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn pi_takes_its_environment_flags_before_the_heading_extension() {
        let launch = LaunchEnvironment { prefix: Vec::new(), flags: vec!["--agent-dir".to_owned(), "/env".to_owned()] };

        let cmd = pi_demiurge_command(&demiurge_spec("pi", "", None, ""), Path::new("/state/heading.ts"), &launch);

        assert_eq!(cmd[..4], ["pi", "--agent-dir", "/env", "-e"]);
    }

    fn demiurge_spec(harness: &str, model: &str, mode: Option<&str>, effort: &str) -> DemiurgeLaunchSpec {
        DemiurgeLaunchSpec {
            name: "egregore-demiurge".to_owned(),
            heading: "egregore-demiurge".to_owned(),
            harness: harness.to_owned(),
            model: model.to_owned(),
            mode: mode.map(str::to_owned),
            effort: effort.to_owned(),
            cwd: PathBuf::from("/workspace"),
            prompt: "Run the factory".to_owned(),
            environment: AgentEnvironment::demiurge_outside_projects(&egregore_domain::environment::AgentsConfig::new()),
        }
    }

    fn opens_with_wait_and_carries_prompt(message: &str) -> bool {
        message.starts_with(DEMIURGE_WAIT_INSTRUCTION) && message.ends_with("Run the factory")
    }

    #[test]
    fn claude_demiurge_gets_its_prompt_as_system_context_with_no_first_message() {
        // Setup
        let demiurge = demiurge_spec("claude", "fable", None, "high");
        let launch = bare();

        // Execute
        let claude = claude_demiurge_command(&demiurge, &launch);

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
                "egregore-demiurge",
                "--append-system-prompt",
                "Run the factory",
            ]
        );
    }

    #[test]
    fn antigravity_demiurge_first_message_opens_with_the_wait_instruction() {
        let agy_orch = antigravity_demiurge_command(
            &demiurge_spec("antigravity", "gemini-neon", Some("orchestrator"), "high"),
            &bare(),
        );

        assert_eq!(agy_orch[0..5], ["agy", "--mode", "auto", "--model", "gemini-pro-orchestrator-neon"]);
        assert_eq!(agy_orch[5..7], ["--effort", "high"]);
        assert_eq!(agy_orch[agy_orch.len() - 2], "--prompt-interactive");
        assert!(opens_with_wait_and_carries_prompt(&agy_orch[agy_orch.len() - 1]), "{agy_orch:?}");

        let agy_direct = antigravity_demiurge_command(
            &demiurge_spec("antigravity", "gemini-pro-orchestrator-neon", None, ""),
            &bare(),
        );
        assert_eq!(agy_direct[0..5], ["agy", "--mode", "auto", "--model", "gemini-pro-orchestrator-neon"]);
    }

    #[test]
    fn pi_demiurge_first_message_opens_with_the_wait_instruction() {
        let pi = pi_demiurge_command(
            &demiurge_spec("pi", "qwen-32b", None, "medium"),
            Path::new("/state/heading.ts"),
            &bare(),
        );

        assert_eq!(
            pi[..pi.len() - 1],
            [
                "pi",
                "-e",
                "/state/heading.ts",
                "--egregore-heading",
                "egregore-demiurge",
                "--model",
                "qwen-32b",
                "--thinking",
                "medium",
            ]
        );
        assert!(opens_with_wait_and_carries_prompt(&pi[pi.len() - 1]), "{pi:?}");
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
            gh_config_dir: gh_dir.clone(),
            preflight: None,
        });
        let machine = Machine::new(&dir.join("home"), &dir.join("state"));

        // Execute
        let cmd = build_agent_command(&spec("claude", "opus"), &identity, &machine).expect("wrapped cmd");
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
            format!("{}|unset|unset|unset|2|{expected_helper}", gh_dir.display())
        );
        assert!(gh_dir.is_dir(), "GH_CONFIG_DIR must be created");

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn an_operator_terminal_keeps_its_own_logins_but_no_secret_variables() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-herdr-operator-{}", std::process::id()));
        let machine = Machine::new(&dir.join("home"), &dir.join("state"));

        // Execute
        let cmd = build_agent_command(&spec("claude", "opus"), &AgentIdentityConfig::Operator, &machine).expect("cmd");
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
