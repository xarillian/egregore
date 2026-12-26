//! Herdr focus/peek notification bridge for `divining` (never invokes `hc send`).

use std::path::PathBuf;
use std::process::Command;

use egregore_contracts::error::{Error, Result};
use egregore_contracts::window::desktop_program;
use serde::Deserialize;

const AEON_TERMINAL_NAME: &str = "aeon";
const LEGACY_AEON_TERMINAL_NAME: &str = "egregore-aeon";
const LEGACY_DEMIURGE_TERMINAL_NAME: &str = "egregore-demiurge";

/// Action the window's `do` command performs on the aeon terminal for operator notifications.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HerdrFocusAction {
    #[default]
    Focus,
    Peek,
}

impl HerdrFocusAction {
    /// Returns the window's name for the action.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Focus => "agent.focus",
            Self::Peek => "terminal.peek",
        }
    }
}

/// Notifies the operator inside Herdr by focusing or peeking the `aeon` terminal,
/// falling back to still-running legacy `egregore-aeon` or `egregore-demiurge` terminals during upgrades.
#[derive(Debug, Clone)]
pub struct HerdrBridge {
    action: HerdrFocusAction,
    hc_bin: String,
    app_bin: PathBuf,
    target_name: String,
    fallback_names: Vec<String>,
}

impl HerdrBridge {
    /// Creates a Herdr bridge targeting `aeon` with `egregore-aeon` and `egregore-demiurge` fallbacks.
    #[must_use]
    pub fn new(action: HerdrFocusAction) -> Self {
        Self {
            action,
            hc_bin: "hc".to_owned(),
            app_bin: desktop_program(),
            target_name: AEON_TERMINAL_NAME.to_owned(),
            fallback_names: vec![LEGACY_AEON_TERMINAL_NAME.to_owned(), LEGACY_DEMIURGE_TERMINAL_NAME.to_owned()],
        }
    }

    /// Creates a Herdr bridge with custom binary paths and target terminal name (for tests).
    #[must_use]
    pub fn with_bins(
        action: HerdrFocusAction,
        hc_bin: impl Into<String>,
        app_bin: impl Into<PathBuf>,
        target_name: impl Into<String>,
    ) -> Self {
        Self {
            action,
            hc_bin: hc_bin.into(),
            app_bin: app_bin.into(),
            target_name: target_name.into(),
            fallback_names: Vec::new(),
        }
    }

    /// Appends a fallback terminal name tried when the primary lookup fails.
    #[must_use]
    pub fn with_fallback(mut self, fallback_name: impl Into<String>) -> Self {
        self.fallback_names.push(fallback_name.into());
        self
    }

    /// Focuses or peeks the resolved aeon terminal in Herdr.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] or [`Error::Io`] if lookup or the window's command fails.
    pub fn notify_operator(&self) -> Result<()> {
        let address = self.resolve_aeon_address()?;
        let action = self.action.as_str();
        let output = Command::new(&self.app_bin).args(["do", action, "--terminal", &address]).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() };
            return Err(Error::Config(format!(
                "`{} do {action} --terminal {address}` failed: {detail}",
                self.app_bin.display()
            )));
        }
        Ok(())
    }

    fn resolve_aeon_address(&self) -> Result<String> {
        let primary = self.lookup_address(&self.target_name);
        if primary.is_ok() {
            return primary;
        }
        for fallback in &self.fallback_names {
            if let Ok(address) = self.lookup_address(fallback) {
                return Ok(address);
            }
        }
        primary
    }

    fn lookup_address(&self, name: &str) -> Result<String> {
        let output = Command::new(&self.hc_bin).args(["get", "--json", name]).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Config(format!("`{} get --json {name}` failed: {}", self.hc_bin, stderr.trim())));
        }
        let detail: TerminalAddress = serde_json::from_slice(&output.stdout)
            .map_err(|err| Error::Config(format!("invalid `{} get --json {name}` output: {err}", self.hc_bin)))?;
        Ok(detail.address)
    }
}

#[derive(Debug, Deserialize)]
struct TerminalAddress {
    address: String,
}

#[cfg(test)]
mod tests {
    use std::fs;

    use egregore_test_support::write_executable;

    use super::{HerdrBridge, HerdrFocusAction};

    #[test]
    fn falls_back_to_legacy_demiurge_terminal_when_aeon_is_absent() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-divining-herdr-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("dir");
        let hc = dir.join("fake-hc");
        let app = dir.join("fake-app");
        let log = dir.join("app.log");
        write_executable(
            &hc,
            "#!/bin/sh\n\
             if [ \"$3\" = \"egregore-demiurge\" ]; then\n\
               echo '{\"address\":\"t-legacy\"}'\n\
               exit 0\n\
             fi\n\
             exit 1\n",
        )
        .expect("hc");
        write_executable(&app, &format!("#!/bin/sh\necho \"$@\" >> \"{}\"\n", log.display())).expect("app");
        let bridge =
            HerdrBridge::with_bins(HerdrFocusAction::Peek, hc.display().to_string(), app.display().to_string(), "aeon")
                .with_fallback("egregore-aeon")
                .with_fallback("egregore-demiurge");

        // Execute
        bridge.notify_operator().expect("notify");
        let recorded = fs::read_to_string(&log).expect("log");

        // Assert
        drop(fs::remove_dir_all(&dir));
        assert_eq!(recorded.trim(), "do terminal.peek --terminal t-legacy");
    }
}
