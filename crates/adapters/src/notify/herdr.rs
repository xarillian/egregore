//! Herdr notification adapter focusing or peeking the demiurge terminal.

use std::process::Command;

use serde::Deserialize;

use egregore_domain::demiurge::DEMIURGE_TERMINAL_NAME;
use egregore_domain::error::{Error, Result};
use egregore_domain::notify::HerdrNotifyAction;
use egregore_domain::ports::{DecisionNotification, NotificationReceipt, Notifier};

/// Notifies the maintainer inside Herdr by focusing or peeking the `egregore-demiurge` terminal.
#[derive(Debug, Clone)]
pub struct HerdrNotifier {
    action: HerdrNotifyAction,
    hc_bin: String,
    app_bin: String,
    target_name: String,
}

impl HerdrNotifier {
    /// Creates a Herdr notifier using `hc` and `herdr-app` on `PATH` targeting `egregore-demiurge`.
    #[must_use]
    pub fn new(action: HerdrNotifyAction) -> Self {
        Self::with_bins(action, "hc", "herdr-app", DEMIURGE_TERMINAL_NAME)
    }

    /// Creates a Herdr notifier with custom binaries and target terminal name (for tests).
    #[must_use]
    pub fn with_bins(
        action: HerdrNotifyAction,
        hc_bin: impl Into<String>,
        app_bin: impl Into<String>,
        target_name: impl Into<String>,
    ) -> Self {
        Self { action, hc_bin: hc_bin.into(), app_bin: app_bin.into(), target_name: target_name.into() }
    }

    fn resolve_demiurge_address(&self) -> Result<String> {
        let output = Command::new(&self.hc_bin).args(["get", "--json", &self.target_name]).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Config(format!(
                "`{} get --json {}` failed: {}",
                self.hc_bin,
                self.target_name,
                stderr.trim()
            )));
        }
        let detail: TerminalAddress = serde_json::from_slice(&output.stdout).map_err(|err| {
            Error::Config(format!("invalid `{} get --json {}` output: {err}", self.hc_bin, self.target_name))
        })?;
        Ok(detail.address)
    }
}

impl Notifier for HerdrNotifier {
    fn name(&self) -> &'static str {
        "herdr"
    }

    fn notify(&self, _notification: &DecisionNotification) -> Result<NotificationReceipt> {
        let address = self.resolve_demiurge_address()?;
        let action = self.action.as_str();
        let output = Command::new(&self.app_bin).args(["do", action, "--terminal", &address]).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() };
            return Err(Error::Config(format!("`{} do {action} --terminal {address}` failed: {detail}", self.app_bin)));
        }
        Ok(NotificationReceipt::default())
    }
}

#[derive(Debug, Deserialize)]
struct TerminalAddress {
    address: String,
}
