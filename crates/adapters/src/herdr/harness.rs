//! Command lines that start each harness with the agent's prompt and its heading as the terminal title.

use std::fs;
use std::path::{Path, PathBuf};

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::AgentLaunchSpec;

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
    vec![
        "pi".to_owned(),
        "-e".to_owned(),
        heading_extension.display().to_string(),
        "--egregore-heading".to_owned(),
        spec.heading.clone(),
        spec.prompt.clone(),
    ]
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

    use egregore_domain::ports::{AgentLaunchSpec, AgentWork, IssueId, RepoId};

    use super::{agent_command, antigravity_command, claude_command, pi_command, shell_quote, write_if_changed};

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
    fn pi_loads_the_heading_extension_and_passes_it_the_heading() {
        let cmd = pi_command(&spec("pi", ""), Path::new("/state/egregore/pi/heading.ts"));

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
}
