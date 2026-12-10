//! Command lines that start each harness with the agent's prompt and its heading as the terminal title.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{AgentLaunchSpec, DemiurgeLaunchSpec};

use super::secret_hook::{SecretGuard, install_pi_extension};
use crate::git::egregore_credential_helper;
use crate::github::GitHubAppTokenProvider;
use crate::xdg_path;

/// Credentials and environment isolation applied to spawned agent and demiurge terminals.
#[derive(Debug, Clone, Default)]
pub struct AgentIdentityConfig {
    /// GitHub App token and isolated `gh` directory used when `[github_app]` is configured.
    pub github_app: Option<GitHubAppLaunchIdentity>,
    /// Unsets `LINEAR_API_KEY` inside spawned terminals so Linear commands authenticate with OAuth client credentials.
    pub linear_oauth: bool,
}

impl AgentIdentityConfig {
    /// Returns whether any environment wrapper is required before launching a harness.
    #[must_use]
    pub const fn needs_wrapper(&self) -> bool {
        self.github_app.is_some() || self.linear_oauth
    }
}

/// GitHub App launch isolation injected into spawned agent terminals.
pub struct GitHubAppLaunchIdentity {
    /// Isolated `GH_CONFIG_DIR` directory, such as `~/.config/egregore/gh`.
    pub gh_config_dir: PathBuf,
    /// Path to the `egregore` executable invoked for `token` and `token --git-credential`.
    pub egregore_bin: PathBuf,
    /// Optional explicit config path forwarded to `egregore token --config <path>`.
    pub config_path: Option<PathBuf>,
    /// Optional token provider verified before spawning so broken keys fail fast in the daemon.
    pub token_provider: Option<Arc<GitHubAppTokenProvider>>,
}

impl Clone for GitHubAppLaunchIdentity {
    fn clone(&self) -> Self {
        Self {
            gh_config_dir: self.gh_config_dir.clone(),
            egregore_bin: self.egregore_bin.clone(),
            config_path: self.config_path.clone(),
            token_provider: self.token_provider.as_ref().map(Arc::clone),
        }
    }
}

impl fmt::Debug for GitHubAppLaunchIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubAppLaunchIdentity")
            .field("gh_config_dir", &self.gh_config_dir)
            .field("egregore_bin", &self.egregore_bin)
            .field("config_path", &self.config_path)
            .field("has_token_provider", &self.token_provider.is_some())
            .finish()
    }
}

/// Returns the default isolated `GH_CONFIG_DIR` (`$XDG_CONFIG_HOME/egregore/gh`, fallback `~/.config/egregore/gh`).
///
/// # Errors
///
/// Returns [`Error::Config`] if neither `XDG_CONFIG_HOME` nor `HOME` is set.
pub fn default_gh_config_dir() -> Result<PathBuf> {
    xdg_path("XDG_CONFIG_HOME", &[".config"], "gh", "the isolated gh config directory")
}

/// Pi extension that sets the terminal title to the `--egregore-heading` flag, since pi has no option for it.
const PI_HEADING_EXTENSION: &str = include_str!("pi_heading.ts");

/// Opens the demiurge's first message on harnesses that cannot take its prompt as system-level context.
const DEMIURGE_WAIT_INSTRUCTION: &str = include_str!("demiurge_wait_instruction.md").trim_ascii_end();

/// Returns the argv that starts `spec.harness` on `spec.prompt`, wrapped with `identity` when configured.
pub(super) fn build_agent_command(spec: &AgentLaunchSpec, identity: &AgentIdentityConfig) -> Result<Vec<String>> {
    let inner = agent_command(spec)?;
    Ok(wrap_with_identity(inner, identity))
}

/// Returns the argv that starts the demiurge on `spec.harness` in `spec.cwd`, wrapped with `identity` when configured.
pub(super) fn build_demiurge_command(spec: &DemiurgeLaunchSpec, identity: &AgentIdentityConfig) -> Result<Vec<String>> {
    let inner = demiurge_command(spec)?;
    Ok(wrap_with_identity(inner, identity))
}

/// Wraps `inner` in `/bin/sh -c '... exec "$@"'` so credentials and isolation survive `hc run`'s daemon spawn without
/// placing secret tokens into process `argv`.
pub(super) fn wrap_with_identity(inner: Vec<String>, identity: &AgentIdentityConfig) -> Vec<String> {
    if !identity.needs_wrapper() {
        return inner;
    }
    let mut lines: Vec<String> = Vec::new();
    if let Some(gh) = &identity.github_app {
        let gh_dir = shell_quote(&gh.gh_config_dir.display().to_string());
        let token_cmd = match &gh.config_path {
            Some(cfg) => {
                format!(
                    "{} token --config {}",
                    shell_quote(&gh.egregore_bin.display().to_string()),
                    shell_quote(&cfg.display().to_string())
                )
            }
            None => format!("{} token", shell_quote(&gh.egregore_bin.display().to_string())),
        };
        let helper = shell_quote(&egregore_credential_helper(&gh.egregore_bin, gh.config_path.as_deref()));
        lines.push(format!("mkdir -p {gh_dir} || exit 1"));
        lines.push(format!("export GH_CONFIG_DIR={gh_dir}"));
        lines.push("unset GITHUB_TOKEN".to_owned());
        lines.push(format!("GH_TOKEN=\"$({token_cmd})\" || exit 1"));
        lines.push("export GH_TOKEN".to_owned());
        lines.push("export GIT_CONFIG_COUNT=2".to_owned());
        lines.push("export GIT_CONFIG_KEY_0=credential.helper".to_owned());
        lines.push("export GIT_CONFIG_VALUE_0=".to_owned());
        lines.push("export GIT_CONFIG_KEY_1=credential.helper".to_owned());
        lines.push(format!("export GIT_CONFIG_VALUE_1={helper}"));
    }
    if identity.linear_oauth {
        lines.push("unset LINEAR_API_KEY".to_owned());
    }
    lines.push("exec \"$@\"".to_owned());
    let script = lines.join("; ");
    let mut wrapped = Vec::with_capacity(inner.len() + 4);
    wrapped.push("/bin/sh".to_owned());
    wrapped.push("-c".to_owned());
    wrapped.push(script);
    wrapped.push("_".to_owned());
    wrapped.extend(inner);
    wrapped
}

/// Returns the argv that starts `spec.harness` on `spec.prompt`, its terminal titled with `spec.heading`.
pub(super) fn agent_command(spec: &AgentLaunchSpec) -> Result<Vec<String>> {
    let guard = SecretGuard::for_running_binary()?;
    match spec.harness.as_str() {
        "claude" => Ok(claude_command(spec, &guard)),
        "antigravity" => {
            guard.install_for_antigravity()?;
            Ok(antigravity_command(spec))
        }
        "pi" => Ok(pi_command(spec, &install_pi_heading_extension()?, &guard.pi_flags(&install_pi_extension()?))),
        other => Err(Error::Validation(format!("unsupported harness `{other}`"))),
    }
}

/// Returns the argv that starts the demiurge on `spec.harness` in `spec.cwd`.
pub(super) fn demiurge_command(spec: &DemiurgeLaunchSpec) -> Result<Vec<String>> {
    let guard = SecretGuard::for_running_binary()?;
    match spec.harness.as_str() {
        "claude" => Ok(claude_demiurge_command(spec, &guard)),
        "antigravity" => {
            guard.install_for_antigravity()?;
            Ok(antigravity_demiurge_command(spec))
        }
        "pi" => {
            Ok(pi_demiurge_command(spec, &install_pi_heading_extension()?, &guard.pi_flags(&install_pi_extension()?)))
        }
        other => Err(Error::Validation(format!("unsupported harness `{other}`"))),
    }
}

fn claude_demiurge_command(spec: &DemiurgeLaunchSpec, guard: &SecretGuard) -> Vec<String> {
    let mode = spec.mode.as_deref().map(str::trim).filter(|m| !m.is_empty()).unwrap_or("auto");
    let mut cmd = vec!["claude".to_owned(), "--permission-mode".to_owned(), mode.to_owned()];
    if !spec.model.trim().is_empty() {
        cmd.extend(["--model".to_owned(), spec.model.clone()]);
    }
    if !spec.effort.trim().is_empty() {
        cmd.extend(["--effort".to_owned(), spec.effort.clone()]);
    }
    let mut settings = guard.claude_settings();
    // Keep the `truesight` skill out of the demiurge's context: its prompt says "You have truesight", which it should
    // not read as a cue to load the skill.
    settings.insert("skillOverrides".to_owned(), serde_json::json!({ "truesight": "off" }));
    cmd.extend(["--settings".to_owned(), serde_json::Value::Object(settings).to_string()]);
    cmd.extend(["--name".to_owned(), spec.heading.clone(), "--append-system-prompt".to_owned(), spec.prompt.clone()]);
    cmd
}

/// Returns the demiurge's first message: the wait instruction, then the prompt it frames as standing context.
fn demiurge_first_message(prompt: &str) -> String {
    format!("{DEMIURGE_WAIT_INSTRUCTION}\n\n{prompt}")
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

fn pi_demiurge_command(spec: &DemiurgeLaunchSpec, heading_extension: &Path, guard_flags: &[String]) -> Vec<String> {
    let first_message = demiurge_first_message(&spec.prompt);
    pi_argv(heading_extension, guard_flags, &spec.heading, &spec.model, &spec.effort, &first_message)
}

fn claude_command(spec: &AgentLaunchSpec, guard: &SecretGuard) -> Vec<String> {
    let mut cmd = vec!["claude".to_owned(), "--permission-mode".to_owned(), "auto".to_owned()];
    if !spec.model.trim().is_empty() {
        cmd.extend(["--model".to_owned(), spec.model.clone()]);
    }
    if !spec.effort.trim().is_empty() {
        cmd.extend(["--effort".to_owned(), spec.effort.clone()]);
    }
    cmd.extend(["--settings".to_owned(), serde_json::Value::Object(guard.claude_settings()).to_string()]);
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

fn pi_command(spec: &AgentLaunchSpec, heading_extension: &Path, guard_flags: &[String]) -> Vec<String> {
    pi_argv(heading_extension, guard_flags, &spec.heading, &spec.model, &spec.effort, &spec.prompt)
}

/// Returns the pi argv, passing `--model` and `--thinking` only when `model` and `effort` are set, so a blank one
/// leaves pi on its own default.
fn pi_argv(
    heading_extension: &Path,
    guard_flags: &[String],
    heading: &str,
    model: &str,
    effort: &str,
    prompt: &str,
) -> Vec<String> {
    let mut cmd = vec![
        "pi".to_owned(),
        "-e".to_owned(),
        heading_extension.display().to_string(),
        "--egregore-heading".to_owned(),
        heading.to_owned(),
    ];
    cmd.extend_from_slice(guard_flags);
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
pub(super) fn write_if_changed(path: &Path, content: &str) -> Result<()> {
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
pub(super) fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use egregore_domain::ports::{AgentLaunchSpec, AgentWork, DemiurgeLaunchSpec, IssueId, RepoId};

    use super::{
        AgentIdentityConfig, DEMIURGE_WAIT_INSTRUCTION, GitHubAppLaunchIdentity, agent_command, antigravity_command,
        antigravity_demiurge_command, build_agent_command, claude_command, claude_demiurge_command, pi_command,
        pi_demiurge_command, shell_quote, write_if_changed,
    };
    use crate::herdr::secret_hook::SecretGuard;

    fn guard() -> SecretGuard {
        SecretGuard::at("/bin/egregore")
    }

    fn guard_settings() -> String {
        serde_json::Value::Object(guard().claude_settings()).to_string()
    }

    fn pi_guard_flags() -> [String; 4] {
        guard().pi_flags(Path::new("/state/egregore/pi/secret-guard.ts"))
    }

    /// Returns the JSON of the one `--settings` flag in `cmd`.
    fn only_settings(cmd: &[String]) -> serde_json::Value {
        let flags: Vec<usize> =
            cmd.iter().enumerate().filter(|(_, arg)| *arg == "--settings").map(|(at, _)| at).collect();
        assert_eq!(flags.len(), 1, "{cmd:?}");
        serde_json::from_str(&cmd[flags[0] + 1]).expect("settings json")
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
        }
    }

    #[test]
    fn claude_passes_model_and_effort_and_names_its_session_before_the_prompt() {
        let cmd = claude_command(&spec("claude", "opus"), &guard());

        assert_eq!(
            cmd,
            [
                "claude",
                "--permission-mode",
                "auto",
                "--model",
                "opus",
                "--effort",
                "high",
                "--settings",
                &guard_settings(),
                "--name",
                "(#86) Title",
                "Implement #86"
            ]
        );
    }

    #[test]
    fn a_claude_agent_gets_the_secret_guard_in_its_only_settings_flag() {
        let settings = only_settings(&claude_command(&spec("claude", "opus"), &guard()));

        assert_eq!(settings["disableAllHooks"], false);
        assert_eq!(settings["hooks"]["PreToolUse"][0]["matcher"], "*");
        assert_eq!(settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "'/bin/egregore' hook claude secrets");
    }

    #[test]
    fn claude_leaves_a_blank_effort_to_its_own_default() {
        let blank = AgentLaunchSpec { effort: " ".to_owned(), ..spec("claude", "opus") };

        let cmd = claude_command(&blank, &guard());

        assert_eq!(
            cmd,
            [
                "claude",
                "--permission-mode",
                "auto",
                "--model",
                "opus",
                "--settings",
                &guard_settings(),
                "--name",
                "(#86) Title",
                "Implement #86"
            ]
        );
    }

    #[test]
    fn pi_loads_the_heading_extension_and_passes_it_the_heading_model_and_thinking() {
        let cmd =
            pi_command(&spec("pi", "llama.cpp/qwen"), Path::new("/state/egregore/pi/heading.ts"), &pi_guard_flags());

        assert_eq!(
            cmd,
            [
                "pi",
                "-e",
                "/state/egregore/pi/heading.ts",
                "--egregore-heading",
                "(#86) Title",
                "-e",
                "/state/egregore/pi/secret-guard.ts",
                "--egregore-bin",
                "/bin/egregore",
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

        let cmd = pi_command(&blank, Path::new("/state/egregore/pi/heading.ts"), &pi_guard_flags());

        assert_eq!(cmd[..5], ["pi", "-e", "/state/egregore/pi/heading.ts", "--egregore-heading", "(#86) Title"]);
        assert_eq!(cmd[5..], [&pi_guard_flags()[..], &["Implement #86".to_owned()]].concat());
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
        }
    }

    fn opens_with_wait_and_carries_prompt(message: &str) -> bool {
        message.starts_with(DEMIURGE_WAIT_INSTRUCTION) && message.ends_with("Run the factory")
    }

    #[test]
    fn claude_demiurge_gets_its_prompt_as_system_context_with_no_first_message() {
        let claude = claude_demiurge_command(&demiurge_spec("claude", "fable", None, "high"), &guard());

        assert_eq!(claude[..7], ["claude", "--permission-mode", "auto", "--model", "fable", "--effort", "high"]);
        assert_eq!(claude[9..], ["--name", "egregore-demiurge", "--append-system-prompt", "Run the factory"]);
        let settings = only_settings(&claude);
        assert_eq!(settings["skillOverrides"]["truesight"], "off");
        assert_eq!(settings["disableAllHooks"], false);
        assert_eq!(settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "'/bin/egregore' hook claude secrets");
    }

    #[test]
    fn antigravity_demiurge_first_message_opens_with_the_wait_instruction() {
        let agy_orch =
            antigravity_demiurge_command(&demiurge_spec("antigravity", "gemini-neon", Some("orchestrator"), "high"));

        assert_eq!(agy_orch[0..5], ["agy", "--mode", "auto", "--model", "gemini-pro-orchestrator-neon"]);
        assert_eq!(agy_orch[5..7], ["--effort", "high"]);
        assert_eq!(agy_orch[agy_orch.len() - 2], "--prompt-interactive");
        assert!(opens_with_wait_and_carries_prompt(&agy_orch[agy_orch.len() - 1]), "{agy_orch:?}");

        let agy_direct =
            antigravity_demiurge_command(&demiurge_spec("antigravity", "gemini-pro-orchestrator-neon", None, ""));
        assert_eq!(agy_direct[0..5], ["agy", "--mode", "auto", "--model", "gemini-pro-orchestrator-neon"]);
    }

    #[test]
    fn pi_demiurge_first_message_opens_with_the_wait_instruction() {
        let pi = pi_demiurge_command(
            &demiurge_spec("pi", "qwen-32b", None, "medium"),
            Path::new("/state/heading.ts"),
            &pi_guard_flags(),
        );

        assert_eq!(
            pi[..pi.len() - 1],
            [
                "pi",
                "-e",
                "/state/heading.ts",
                "--egregore-heading",
                "egregore-demiurge",
                "-e",
                "/state/egregore/pi/secret-guard.ts",
                "--egregore-bin",
                "/bin/egregore",
                "--model",
                "qwen-32b",
                "--thinking",
                "medium",
            ]
        );
        assert!(opens_with_wait_and_carries_prompt(&pi[pi.len() - 1]), "{pi:?}");
    }

    #[test]
    fn build_agent_command_wraps_github_app_and_linear_oauth_isolation_without_embedding_tokens() {
        let dir = std::env::temp_dir().join(format!("egregore-herdr-wrap-{}", std::process::id()));
        let gh_dir = dir.join("gh");
        let fake_bin = dir.join("fake-egregore");
        fs::create_dir_all(&dir).expect("temp dir");
        fs::write(&fake_bin, "#!/bin/sh\nif [ \"$1\" = \"token\" ]; then printf 'ghs_test_app_token\\n'; fi\n")
            .expect("fake bin");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755)).expect("chmod");
        }

        let identity = AgentIdentityConfig {
            github_app: Some(GitHubAppLaunchIdentity {
                gh_config_dir: gh_dir.clone(),
                egregore_bin: fake_bin.clone(),
                config_path: None,
                token_provider: None,
            }),
            linear_oauth: true,
        };
        let cmd = build_agent_command(&spec("claude", "opus"), &identity).expect("wrapped cmd");

        assert_eq!(cmd[0], "/bin/sh");
        assert_eq!(cmd[1], "-c");
        assert!(cmd[2].contains("export GH_CONFIG_DIR="), "{}", cmd[2]);
        assert!(cmd[2].contains("unset GITHUB_TOKEN"), "{}", cmd[2]);
        assert!(cmd[2].contains("unset LINEAR_API_KEY"), "{}", cmd[2]);
        assert!(cmd[2].contains("GIT_CONFIG_COUNT=2"), "{}", cmd[2]);
        assert!(cmd[2].contains("token --git-credential"), "{}", cmd[2]);
        assert!(cmd[2].ends_with("exec \"$@\""), "{}", cmd[2]);
        assert!(!cmd[2].contains("ghs_test_app_token"), "token must never appear in argv");
        assert_eq!(cmd[3], "_");
        assert_eq!(cmd[4], "claude");

        // Execute the wrapper with a probe command to verify the exported environment inside the child process.
        let mut probe = cmd[0..4].to_vec();
        probe.extend([
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "printf '%s|%s|%s|%s|%s|%s' \"$GH_CONFIG_DIR\" \"$GH_TOKEN\" \"${GITHUB_TOKEN:-unset}\" \"${LINEAR_API_KEY:-unset}\" \"$GIT_CONFIG_COUNT\" \"$GIT_CONFIG_VALUE_1\"".to_owned(),
        ]);
        let output = Command::new(&probe[0])
            .args(&probe[1..])
            .env("GITHUB_TOKEN", "ghp_personal_should_be_unset")
            .env("LINEAR_API_KEY", "lin_api_should_be_unset")
            .output()
            .expect("run wrapper");
        assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
        let printed = String::from_utf8_lossy(&output.stdout);
        let expected_helper = format!("!'{}' token --git-credential", fake_bin.display());
        assert_eq!(printed, format!("{}|ghs_test_app_token|unset|unset|2|{expected_helper}", gh_dir.display()));
        assert!(gh_dir.is_dir(), "GH_CONFIG_DIR must be created");

        drop(fs::remove_dir_all(&dir));
    }
}
