//! Credential isolation and GitHub App token helper configuration for spawned agent terminals.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egregore_domain::error::Result;

use crate::{shell_quote, xdg_path};

/// Preflight check run before spawning an agent with GitHub App identity, so broken keys fail fast in the daemon.
pub type IdentityPreflight = Arc<dyn Fn() -> Result<()> + Send + Sync>;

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

    /// Runs any configured preflight check (such as minting a GitHub App token) before spawning a terminal.
    ///
    /// # Errors
    ///
    /// Returns the preflight error if token minting fails.
    pub fn preflight(&self) -> Result<()> {
        if let Some(gh) = &self.github_app
            && let Some(check) = &gh.preflight
        {
            check()?;
        }
        Ok(())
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
    /// Optional preflight check verified before spawning so broken keys fail fast in the daemon.
    pub preflight: Option<IdentityPreflight>,
}

impl Clone for GitHubAppLaunchIdentity {
    fn clone(&self) -> Self {
        Self {
            gh_config_dir: self.gh_config_dir.clone(),
            egregore_bin: self.egregore_bin.clone(),
            config_path: self.config_path.clone(),
            preflight: self.preflight.as_ref().map(Arc::clone),
        }
    }
}

impl fmt::Debug for GitHubAppLaunchIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubAppLaunchIdentity")
            .field("gh_config_dir", &self.gh_config_dir)
            .field("egregore_bin", &self.egregore_bin)
            .field("config_path", &self.config_path)
            .field("has_preflight", &self.preflight.is_some())
            .finish()
    }
}

/// Returns the default isolated `GH_CONFIG_DIR` (`$XDG_CONFIG_HOME/egregore/gh`, fallback `~/.config/egregore/gh`).
///
/// # Errors
///
/// Returns [`egregore_domain::error::Error::Config`] if neither `XDG_CONFIG_HOME` nor `HOME` is set.
pub fn default_gh_config_dir() -> Result<PathBuf> {
    xdg_path("XDG_CONFIG_HOME", &[".config"], "gh", "the isolated gh config directory")
}

/// Returns the `credential.helper` value pointing git at `<egregore_bin> token --git-credential`.
#[must_use]
pub fn egregore_credential_helper(egregore_bin: &Path, config_path: Option<&Path>) -> String {
    let bin = shell_quote(&egregore_bin.display().to_string());
    match config_path {
        Some(cfg) => format!("!{bin} token --config {} --git-credential", shell_quote(&cfg.display().to_string())),
        None => format!("!{bin} token --git-credential"),
    }
}

/// Wraps `inner` in `/bin/sh -c '... exec "$@"'` so credentials and isolation survive `hc run`'s daemon spawn without
/// placing secret tokens into process `argv`.
#[must_use]
pub fn wrap_with_identity(inner: Vec<String>, identity: &AgentIdentityConfig) -> Vec<String> {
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
