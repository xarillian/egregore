//! Command lines that start each harness with the agent's prompt and its heading as the terminal title.

use std::fs;
use std::path::{Path, PathBuf};

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{AgentLaunchSpec, DemiurgeLaunchSpec};

use crate::xdg_path;

/// Pi extension that sets the terminal title to the `--egregore-heading` flag, since pi has no option for it.
const PI_HEADING_EXTENSION: &str = include_str!("pi_heading.ts");

/// Returns the argv that starts `spec.harness` on `spec.prompt`, its terminal titled with `spec.heading`.
pub(super) fn agent_command(spec: &AgentLaunchSpec) -> Result<Vec<String>> {
    match spec.harness.as_str() {
        "claude" => Ok(claude_command(spec)),
        "antigravity" => Ok(antigravity_command(spec)),
        "pi" => Ok(pi_command(spec, &install_pi_heading_extension()?)),
        other => Err(Error::Validation(format!("unsupported harness `{other}`"))),
    }
}

/// Returns the argv that starts the demiurge on `spec.harness` in `spec.cwd`.
pub(super) fn demiurge_command(spec: &DemiurgeLaunchSpec) -> Result<Vec<String>> {
    match spec.harness.as_str() {
        "claude" => Ok(claude_demiurge_command(spec)),
        "antigravity" => Ok(antigravity_demiurge_command(spec)),
        "pi" => Ok(pi_demiurge_command(spec, &install_pi_heading_extension()?)),
        other => Err(Error::Validation(format!("unsupported harness `{other}`"))),
    }
}

fn claude_demiurge_command(spec: &DemiurgeLaunchSpec) -> Vec<String> {
    let mode = spec.mode.as_deref().map(str::trim).filter(|m| !m.is_empty()).unwrap_or("auto");
    let mut cmd = vec!["claude".to_owned(), "--permission-mode".to_owned(), mode.to_owned()];
    if !spec.model.trim().is_empty() {
        cmd.extend(["--model".to_owned(), spec.model.clone()]);
    }
    if !spec.effort.trim().is_empty() {
        cmd.extend(["--effort".to_owned(), spec.effort.clone()]);
    }
    cmd.extend(["--name".to_owned(), spec.heading.clone(), spec.prompt.clone()]);
    cmd
}

fn antigravity_demiurge_command(spec: &DemiurgeLaunchSpec) -> Vec<String> {
    let (cli_model, cli_mode) = resolve_antigravity_model_and_mode(&spec.model, spec.mode.as_deref());
    let settings = serde_json::json!({
        "trustedWorkspaces": [spec.cwd.display().to_string()],
        "title": { "type": "command", "command": format!("printf '%s' {}", shell_quote(&spec.heading)) },
    })
    .to_string();
    let mut cmd = vec!["agy".to_owned(), "--mode".to_owned(), cli_mode];
    if !cli_model.trim().is_empty() {
        cmd.extend(["--model".to_owned(), cli_model]);
    }
    if !spec.effort.trim().is_empty() {
        cmd.extend(["--effort".to_owned(), spec.effort.clone()]);
    }
    cmd.extend(["--settings".to_owned(), settings, "--prompt-interactive".to_owned(), spec.prompt.clone()]);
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

fn pi_demiurge_command(spec: &DemiurgeLaunchSpec, heading_extension: &Path) -> Vec<String> {
    pi_argv(heading_extension, &spec.heading, &spec.model, &spec.effort, &spec.prompt)
}

fn claude_command(spec: &AgentLaunchSpec) -> Vec<String> {
    let mut cmd = vec!["claude".to_owned(), "--permission-mode".to_owned(), "auto".to_owned()];
    if !spec.model.trim().is_empty() {
        cmd.extend(["--model".to_owned(), spec.model.clone()]);
    }
    cmd.extend(["--name".to_owned(), spec.heading.clone(), spec.prompt.clone()]);
    cmd
}

fn antigravity_command(spec: &AgentLaunchSpec) -> Vec<String> {
    // Print the heading from agy's `title` command, whose output agy shows as the terminal title. agy runs it with `sh`.
    let settings = serde_json::json!({
        "trustedWorkspaces": [spec.worktree.display().to_string()],
        "title": { "type": "command", "command": format!("printf '%s' {}", shell_quote(&spec.heading)) },
    })
    .to_string();
    let mut cmd = vec!["agy".to_owned(), "--mode".to_owned(), "auto".to_owned()];
    if !spec.model.trim().is_empty() {
        cmd.extend(["--model".to_owned(), spec.model.clone()]);
    }
    if !spec.effort.trim().is_empty() {
        cmd.extend(["--effort".to_owned(), spec.effort.clone()]);
    }
    cmd.extend(["--settings".to_owned(), settings, "--prompt-interactive".to_owned(), spec.prompt.clone()]);
    cmd
}

fn pi_command(spec: &AgentLaunchSpec, heading_extension: &Path) -> Vec<String> {
    pi_argv(heading_extension, &spec.heading, &spec.model, &spec.effort, &spec.prompt)
}

/// Returns the pi argv, passing `--model` and `--thinking` only when `model` and `effort` are set, so a blank one
/// leaves pi on its own default.
fn pi_argv(heading_extension: &Path, heading: &str, model: &str, effort: &str, prompt: &str) -> Vec<String> {
    let mut cmd = vec![
        "pi".to_owned(),
        "-e".to_owned(),
        heading_extension.display().to_string(),
        "--egregore-heading".to_owned(),
        heading.to_owned(),
    ];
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

/// Quotes `text` as one POSIX shell word, so an issue title cannot run as shell code.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use egregore_domain::ports::{AgentLaunchSpec, AgentWork, DemiurgeLaunchSpec, IssueId, RepoId};

    use super::{
        agent_command, antigravity_command, antigravity_demiurge_command, claude_command, claude_demiurge_command,
        pi_command, pi_demiurge_command, shell_quote, write_if_changed,
    };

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
        }
    }

    #[test]
    fn claude_names_its_session_with_the_heading_before_the_prompt() {
        let cmd = claude_command(&spec("claude", "opus"));

        assert_eq!(
            cmd,
            ["claude", "--permission-mode", "auto", "--model", "opus", "--name", "(#86) Title", "Implement #86"]
        );
    }

    #[test]
    fn pi_loads_the_heading_extension_and_passes_it_the_heading_model_and_thinking() {
        let cmd = pi_command(&spec("pi", "llama.cpp/qwen"), Path::new("/state/egregore/pi/heading.ts"));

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

        let cmd = pi_command(&blank, Path::new("/state/egregore/pi/heading.ts"));

        assert_eq!(
            cmd,
            ["pi", "-e", "/state/egregore/pi/heading.ts", "--egregore-heading", "(#86) Title", "Implement #86"]
        );
    }

    #[test]
    fn antigravity_titles_the_terminal_with_a_command_printing_the_heading() {
        let cmd = antigravity_command(&spec("antigravity", "gemini"));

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
    fn an_unknown_harness_is_refused() {
        assert!(agent_command(&spec("vim", "")).is_err());
    }

    #[test]
    fn demiurge_commands_map_claude_antigravity_orchestrator_and_pi() {
        let base = |harness: &str, model: &str, mode: Option<&str>, effort: &str| DemiurgeLaunchSpec {
            name: "egregore-demiurge".to_owned(),
            heading: "egregore-demiurge".to_owned(),
            harness: harness.to_owned(),
            model: model.to_owned(),
            mode: mode.map(str::to_owned),
            effort: effort.to_owned(),
            cwd: PathBuf::from("/workspace"),
            prompt: "Run the factory".to_owned(),
        };

        let claude = claude_demiurge_command(&base("claude", "fable", None, "high"));
        assert_eq!(
            claude,
            [
                "claude",
                "--permission-mode",
                "auto",
                "--model",
                "fable",
                "--effort",
                "high",
                "--name",
                "egregore-demiurge",
                "Run the factory",
            ]
        );

        let agy_orch = antigravity_demiurge_command(&base("antigravity", "gemini-neon", Some("orchestrator"), "high"));
        assert_eq!(agy_orch[0..5], ["agy", "--mode", "auto", "--model", "gemini-pro-orchestrator-neon"]);
        assert_eq!(agy_orch[5..7], ["--effort", "high"]);

        let agy_direct = antigravity_demiurge_command(&base("antigravity", "gemini-pro-orchestrator-neon", None, ""));
        assert_eq!(agy_direct[0..5], ["agy", "--mode", "auto", "--model", "gemini-pro-orchestrator-neon"]);

        let pi = pi_demiurge_command(&base("pi", "qwen-32b", None, "medium"), Path::new("/state/heading.ts"));
        assert_eq!(
            pi,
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
                "Run the factory",
            ]
        );
    }
}
