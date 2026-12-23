//! What a spawned agent or aeon terminal starts with: no secret in its environment, and, when agents act as the
//! servitor, a `gh`, `glab`, and `git` that ask egregore for a token on every call and never reach the operator's
//! own logins.

use std::env;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egregore_contracts::error::Result;

use crate::tool_wrappers;
use crate::{shell_quote, xdg_path};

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

/// Wraps `inner` in `/bin/sh -c '... exec "$@"'` that sets up the terminal for `identity`, never putting a token in
/// `argv`, where `hc get` would show it to every terminal.
///
/// # Errors
///
/// Returns an error when the servitor's tool wrappers cannot be written.
pub fn wrap_with_identity(inner: Vec<String>, identity: &AgentIdentityConfig) -> Result<Vec<String>> {
    let lines = match identity {
        AgentIdentityConfig::Untouched => return Ok(inner),
        AgentIdentityConfig::Operator { unset_env_vars } => vec![unset_secret_variables(unset_env_vars)],
        AgentIdentityConfig::Servitor(servitor) => servitor_lines(servitor)?,
    };
    let script = lines.into_iter().chain(["exec \"$@\"".to_owned()]).collect::<Vec<_>>().join("; ");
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
    tool_wrappers::install(servitor, servitor.search_path.as_deref())?;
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
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use egregore_test_support::{output_when_free, write_executable};

    use super::{AgentIdentityConfig, ServitorLaunch, wrap_with_identity};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-identity-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn servitor(dir: &Path) -> ServitorLaunch {
        ServitorLaunch {
            egregore_bin: dir.join("egregore"),
            config_path: None,
            tool_dir: dir.join("wrappers"),
            search_path: None,
            gh_config_dir: dir.join("gh"),
            unset_env_vars: Vec::new(),
            preflight: None,
        }
    }

    #[test]
    fn a_servitor_terminal_wraps_the_gh_on_its_search_path() {
        // Setup
        let dir = scratch("search-path");
        let real_bin = dir.join("real-bin");
        write_executable(&real_bin.join("gh"), "#!/bin/sh\necho \"stand-in $*\"\n").expect("gh");
        write_executable(&dir.join("egregore"), "#!/bin/sh\necho ghs_test\n").expect("egregore");
        let launch = ServitorLaunch { search_path: Some(real_bin.into_os_string()), ..servitor(&dir) };
        let wrapper = launch.tool_dir.join("gh");

        // Execute
        wrap_with_identity(vec!["true".to_owned()], &AgentIdentityConfig::Servitor(launch)).expect("wrap");
        let output = output_when_free(Command::new(wrapper).arg("api")).expect("runs");

        // Assert
        assert_eq!(String::from_utf8_lossy(&output.stdout), "stand-in api\n");
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn a_servitor_terminal_without_a_search_path_gets_no_wrapper() {
        // Setup
        let dir = scratch("no-search-path");
        let launch = servitor(&dir);
        let wrapper = launch.tool_dir.join("gh");

        // Execute
        wrap_with_identity(vec!["true".to_owned()], &AgentIdentityConfig::Servitor(launch)).expect("wrap");

        // Assert
        assert!(!wrapper.exists());
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn an_agent_environment_drops_the_secret_manager_sessions() {
        // Setup
        let identity = AgentIdentityConfig::operator(["FORGEJO_TOKEN"]);

        // Execute
        let wrapped = wrap_with_identity(vec!["true".to_owned()], &identity).expect("wrap");

        // Assert
        let script = &wrapped[2];
        assert!(script.contains("BW_SESSION"), "{script}");
        assert!(script.contains("OP_SERVICE_ACCOUNT_TOKEN"), "{script}");
        assert!(script.contains("FORGEJO_TOKEN"), "{script}");
    }
}
