//! What a spawned agent or aeon terminal starts with: no secret in its environment, and, when agents act as the
//! servitor, a `gh`, `glab`, and `git` that ask egregore for a token on every call and never reach the operator's
//! own logins. While the agent's `model_attribution` is off, its git also refuses an attributed commit.

use std::env;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egregore_contracts::error::Result;
use egregore_contracts::model_attribution::{MODEL_ATTRIBUTION_ENV, ModelAttribution};

use crate::environment::running_binary;
use crate::tool_wrappers;
use crate::{shell_quote, xdg_path};

/// The git configured hook that runs on `commit-msg` beside whatever hooks a repository has.
const ATTRIBUTION_HOOK: &str = "hook.egregore-attribution";

/// Whether a launched terminal checks its commits for model attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttributionCheck {
    /// The agent's `model_attribution` is on.
    Skipped,
    /// The agent's `model_attribution` is off, so git runs `egregore_bin` on every commit message.
    Installed { egregore_bin: PathBuf },
}

impl AttributionCheck {
    /// Returns the check for an agent whose setting is `attribution`, run by the binary launching it.
    ///
    /// # Errors
    ///
    /// Returns an error when the running binary's path cannot be read.
    pub fn for_setting(attribution: ModelAttribution) -> Result<Self> {
        Ok(match attribution {
            ModelAttribution::Allowed => Self::Skipped,
            ModelAttribution::Refused => Self::Installed { egregore_bin: running_binary()? },
        })
    }

    /// Returns the shell lines that export the setting and, while it is off, add the hook after whatever git
    /// configuration the terminal already carries in `GIT_CONFIG_COUNT`. Git reads the hook in every repository.
    fn lines(&self) -> Vec<String> {
        let export =
            |attribution: ModelAttribution| format!("export {MODEL_ATTRIBUTION_ENV}={}", attribution.env_value());
        let Self::Installed { egregore_bin } = self else {
            return vec![export(ModelAttribution::Allowed)];
        };
        // git runs the command in a shell, and this script is a shell too, so the path is quoted for both.
        let command = format!("{} hook commit-attribution", shell_quote(&egregore_bin.display().to_string()));
        vec![
            export(ModelAttribution::Refused),
            "git_entry=${GIT_CONFIG_COUNT:-0}".to_owned(),
            format!(
                "export \"GIT_CONFIG_KEY_$git_entry={ATTRIBUTION_HOOK}.event\" \"GIT_CONFIG_VALUE_$git_entry=commit-msg\""
            ),
            format!("export \"GIT_CONFIG_KEY_$((git_entry + 1))={ATTRIBUTION_HOOK}.command\""),
            format!("export \"GIT_CONFIG_VALUE_$((git_entry + 1))=\"{}", shell_quote(&command)),
            "export \"GIT_CONFIG_COUNT=$((git_entry + 2))\"".to_owned(),
        ]
    }
}

/// Check run before spawning a servitor terminal, so a broken App key fails in the daemon and not in the agent.
pub type IdentityPreflight = Arc<dyn Fn() -> Result<()> + Send + Sync>;

/// Who a spawned terminal's tools act as.
#[derive(Debug, Clone, Default)]
pub enum AgentIdentityConfig {
    /// Starts the harness exactly as given, for tests.
    #[default]
    Untouched,
    /// The operator's own `gh`, `glab`, and `git` logins, with every secret variable removed from the terminal.
    Operator { unset_env_vars: Vec<String> },
    /// Egregore's accounts, reached through the tool wrappers and the git credential helper.
    Servitor(ServitorLaunch),
}

impl AgentIdentityConfig {
    /// Builds an [`AgentIdentityConfig::Operator`] that unsets `unset_env_vars` in addition to password-manager
    /// sessions.
    #[must_use]
    pub fn operator(unset_env_vars: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::Operator { unset_env_vars: unset_env_vars.into_iter().map(Into::into).collect() }
    }

    /// Runs the servitor's preflight check, if any, before a terminal is spawned.
    ///
    /// # Errors
    ///
    /// Returns the preflight's error, such as a GitHub App key that cannot mint a token.
    pub fn preflight(&self) -> Result<()> {
        if let Self::Servitor(ServitorLaunch { preflight: Some(check), .. }) = self {
            check()?;
        }
        Ok(())
    }
}

/// How a servitor terminal reaches its credentials.
#[derive(Clone)]
pub struct ServitorLaunch {
    /// The `egregore` executable the tools ask for tokens.
    pub egregore_bin: PathBuf,
    /// The machine configuration passed on to `egregore token --config`, when not the default.
    pub config_path: Option<PathBuf>,
    /// Where the `gh` and `glab` wrappers are written, put first on the terminal's `PATH`.
    pub tool_dir: PathBuf,
    /// The `PATH` searched for the real `gh` and `glab`.
    pub search_path: Option<OsString>,
    /// An empty `GH_CONFIG_DIR`, so `gh` never falls back to the operator's login.
    pub gh_config_dir: PathBuf,
    /// Secret environment variable names unset before the wrapped harness starts.
    pub unset_env_vars: Vec<String>,
    /// Check run before each spawn.
    pub preflight: Option<IdentityPreflight>,
}

impl ServitorLaunch {
    /// Returns the shell command that prints `credential`'s token, as the tool wrappers run it.
    #[must_use]
    pub fn token_command(&self, credential: &str) -> String {
        format!("{} {credential}", token_invocation(&self.egregore_bin, self.config_path.as_deref()))
    }
}

impl fmt::Debug for ServitorLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServitorLaunch")
            .field("egregore_bin", &self.egregore_bin)
            .field("config_path", &self.config_path)
            .field("tool_dir", &self.tool_dir)
            .field("search_path", &self.search_path)
            .field("gh_config_dir", &self.gh_config_dir)
            .field("unset_env_vars", &self.unset_env_vars)
            .field("has_preflight", &self.preflight.is_some())
            .finish()
    }
}

/// Returns the default isolated `GH_CONFIG_DIR` (`$XDG_CONFIG_HOME/egregore/gh`, fallback `~/.config/egregore/gh`).
///
/// # Errors
///
/// Returns [`egregore_contracts::error::Error::Config`] if neither `XDG_CONFIG_HOME` nor `HOME` is set.
pub fn default_gh_config_dir() -> Result<PathBuf> {
    xdg_path("XDG_CONFIG_HOME", &[".config"], "gh", "the isolated gh config directory")
}

/// Returns the default tool wrapper directory (`$XDG_STATE_HOME/egregore/bin`, fallback `~/.local/state/egregore/bin`).
///
/// # Errors
///
/// Returns [`egregore_contracts::error::Error::Config`] if neither `XDG_STATE_HOME` nor `HOME` is set.
pub fn default_tool_dir() -> Result<PathBuf> {
    xdg_path("XDG_STATE_HOME", &[".local", "state"], "bin", "agent tool wrappers")
}

/// Returns the `credential.helper` value pointing git at `<egregore_bin> token --git-credential`.
#[must_use]
pub fn egregore_credential_helper(egregore_bin: &Path, config_path: Option<&Path>) -> String {
    format!("!{} --git-credential", token_invocation(egregore_bin, config_path))
}

/// Returns the shell words that run `egregore token`, with `--config` when the configuration is not the default.
fn token_invocation(egregore_bin: &Path, config_path: Option<&Path>) -> String {
    let bin = shell_quote(&egregore_bin.display().to_string());
    match config_path {
        Some(cfg) => format!("{bin} token --config {}", shell_quote(&cfg.display().to_string())),
        None => format!("{bin} token"),
    }
}

/// Wraps `inner` in `/bin/sh -c '... exec "$@"'` that sets up the terminal for `identity` and `attribution`, never
/// putting a token in `argv`, where `hc get` would show it to every terminal. [`AgentIdentityConfig::Untouched`]
/// returns `inner` as it is.
///
/// # Errors
///
/// Returns an error when the servitor's tool wrappers cannot be written.
pub fn wrap_with_identity(
    inner: Vec<String>,
    identity: &AgentIdentityConfig,
    attribution: &AttributionCheck,
) -> Result<Vec<String>> {
    let lines = match identity {
        AgentIdentityConfig::Untouched => return Ok(inner),
        AgentIdentityConfig::Operator { unset_env_vars } => vec![unset_secret_variables(unset_env_vars)],
        AgentIdentityConfig::Servitor(servitor) => servitor_lines(servitor)?,
    };
    let script =
        lines.into_iter().chain(attribution.lines()).chain(["exec \"$@\"".to_owned()]).collect::<Vec<_>>().join("; ");
    let mut wrapped = Vec::with_capacity(inner.len() + 4);
    wrapped.extend(["/bin/sh".to_owned(), "-c".to_owned(), script, "_".to_owned()]);
    wrapped.extend(inner);
    Ok(wrapped)
}

fn unset_secret_variables(extra: &[String]) -> String {
    let mut names: Vec<String> = extra.to_vec();
    names.extend(password_manager_sessions());
    format!("unset {}", names.join(" "))
}

/// Returns the password-manager sessions in this environment, which would otherwise let an agent read the vault.
///
/// The daemon resolves secrets with a Bitwarden or 1Password session it holds; an agent that inherited that session
/// could read the maintainer's token and sign off its own work.
fn password_manager_sessions() -> Vec<String> {
    const FIXED: [&str; 6] =
        ["BW_SESSION", "BW_PASSWORD", "BW_CLIENTID", "BW_CLIENTSECRET", "OP_SERVICE_ACCOUNT_TOKEN", "OP_CONNECT_TOKEN"];
    let mut names: Vec<String> = FIXED.iter().map(|name| (*name).to_owned()).collect();
    names.extend(env::vars_os().filter_map(|(name, _)| {
        let name = name.to_string_lossy().into_owned();
        name.starts_with("OP_SESSION_").then_some(name)
    }));
    names
}

fn servitor_lines(servitor: &ServitorLaunch) -> Result<Vec<String>> {
    tool_wrappers::install(servitor)?;
    let gh_dir = shell_quote(&servitor.gh_config_dir.display().to_string());
    let tool_dir = shell_quote(&servitor.tool_dir.display().to_string());
    let helper = shell_quote(&egregore_credential_helper(&servitor.egregore_bin, servitor.config_path.as_deref()));
    Ok(vec![
        unset_secret_variables(&servitor.unset_env_vars),
        format!("export PATH={tool_dir}:\"$PATH\""),
        format!("mkdir -p {gh_dir} || exit 1"),
        format!("export GH_CONFIG_DIR={gh_dir}"),
        "export GIT_CONFIG_COUNT=2".to_owned(),
        "export GIT_CONFIG_KEY_0=credential.helper".to_owned(),
        "export GIT_CONFIG_VALUE_0=".to_owned(),
        "export GIT_CONFIG_KEY_1=credential.helper".to_owned(),
        format!("export GIT_CONFIG_VALUE_1={helper}"),
    ])
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use egregore_test_support::output_when_free;

    use super::{AgentIdentityConfig, AttributionCheck, ServitorLaunch, wrap_with_identity};
    use crate::tool_wrappers::tests::{executable, scratch, servitor};

    #[test]
    fn a_servitor_terminal_wraps_the_gh_on_its_search_path() {
        // Setup
        let dir = scratch("identity-search-path");
        executable(&dir.join("real-bin/gh"), "echo \"stand-in $*\"");
        executable(&dir.join("egregore"), "echo ghs_test");
        let launch = servitor(&dir);
        let wrapper = launch.tool_dir.join("gh");

        // Execute
        wrap_with_identity(vec!["true".to_owned()], &AgentIdentityConfig::Servitor(launch), &AttributionCheck::Skipped)
            .expect("wrap");
        let output = output_when_free(Command::new(wrapper).arg("api")).expect("runs");

        // Assert
        assert_eq!(String::from_utf8_lossy(&output.stdout), "stand-in api\n");
    }

    #[test]
    fn a_servitor_terminal_without_a_search_path_gets_no_wrapper() {
        // Setup
        let dir = scratch("identity-no-search-path");
        executable(&dir.join("real-bin/gh"), "echo real");
        let launch = ServitorLaunch { search_path: None, ..servitor(&dir) };
        let wrapper = launch.tool_dir.join("gh");

        // Execute
        wrap_with_identity(vec!["true".to_owned()], &AgentIdentityConfig::Servitor(launch), &AttributionCheck::Skipped)
            .expect("wrap");

        // Assert
        assert!(!wrapper.exists());
    }

    #[test]
    fn an_agent_environment_drops_the_secret_manager_sessions() {
        // Setup
        let identity = AgentIdentityConfig::operator(["FORGEJO_TOKEN"]);

        // Execute
        let wrapped = wrap_with_identity(vec!["true".to_owned()], &identity, &AttributionCheck::Skipped).expect("wrap");

        // Assert
        let script = &wrapped[2];
        assert!(script.contains("BW_SESSION"), "{script}");
        assert!(script.contains("OP_SERVICE_ACCOUNT_TOKEN"), "{script}");
        assert!(script.contains("FORGEJO_TOKEN"), "{script}");
    }
}
