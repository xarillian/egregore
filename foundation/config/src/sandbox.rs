//! Machine-level `[sandbox]` configuration: what every servitor sandbox keeps read-only in every repository.

use schemars::JsonSchema;
use serde::Deserialize;

use crate::error::{Error, Result};

/// Machine-level configuration for `[sandbox]` in `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SandboxConfig {
    /// Paths relative to each repository's main checkout that no servitor can write, whatever the project's
    /// `.agents/guardrails` says and whatever the operator approved. A trailing `/` names a directory, and a `*` matches
    /// any run of characters within one path component. The defaults keep git from running a program a servitor named:
    /// the shared git config and hooks, and each worktree's pointers to its git directory.
    #[serde(default = "default_read_only")]
    pub read_only: Vec<String>,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self { read_only: default_read_only() }
    }
}

impl SandboxConfig {
    /// Checks that every path stays inside the checkout and uses only the pattern syntax the sandbox resolves.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] naming the first path that is empty, absolute, leaves the checkout, or starts with `**/`.
    pub fn validate(&self) -> Result<()> {
        for path in &self.read_only {
            let outside = path.starts_with('/') || path.split('/').any(|part| part == "..");
            if path.trim().is_empty() || outside || path.contains("**") {
                return Err(Error::Config(format!(
                    "sandbox.read_only path `{path}` must be relative to the checkout, without `..` or `**`"
                )));
            }
        }
        Ok(())
    }
}

fn default_read_only() -> Vec<String> {
    [
        ".git/config",
        ".git/hooks/",
        ".git/worktrees/*/commondir",
        ".git/worktrees/*/gitdir",
        ".git/worktrees/*/config.worktree",
        ".agents/worktrees/*/.git",
    ]
    .map(str::to_owned)
    .to_vec()
}

#[cfg(test)]
mod tests {
    use super::SandboxConfig;

    #[test]
    fn a_read_only_path_must_stay_inside_the_checkout() {
        // Setup
        let paths = ["../.ssh/config", "/etc/passwd", "**/hooks/", ".git/config"];

        // Execute
        let accepted: Vec<bool> =
            paths.iter().map(|path| SandboxConfig { read_only: vec![(*path).to_owned()] }.validate().is_ok()).collect();

        // Assert
        assert_eq!(accepted, [false, false, false, true]);
    }
}
