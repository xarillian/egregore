//! Herdr notification adapter focusing or peeking the aeon terminal.

use std::process::Command;

use serde::Deserialize;

use egregore_domain::aeon::{AEON_TERMINAL_NAME, LEGACY_DEMIURGE_TERMINAL_NAME};
use egregore_domain::error::{Error, Result};
use egregore_domain::notify::HerdrNotifyAction;
use egregore_domain::ports::{DecisionNotification, NotificationReceipt, Notifier};

/// Notifies the maintainer inside Herdr by focusing or peeking the `egregore-aeon` terminal, falling back to a
/// still-running legacy `egregore-demiurge` terminal during upgrades.
#[derive(Debug, Clone)]
pub struct HerdrNotifier {
    action: HerdrNotifyAction,
    hc_bin: String,
    app_bin: String,
    target_name: String,
    fallback_name: Option<String>,
}

impl HerdrNotifier {
    /// Creates a Herdr notifier using `hc` and `herdr-app` on `PATH` targeting `egregore-aeon`.
    #[must_use]
    pub fn new(action: HerdrNotifyAction) -> Self {
        Self {
            action,
            hc_bin: "hc".to_owned(),
            app_bin: "herdr-app".to_owned(),
            target_name: AEON_TERMINAL_NAME.to_owned(),
            fallback_name: Some(LEGACY_DEMIURGE_TERMINAL_NAME.to_owned()),
        }
    }

    /// Creates a Herdr notifier with custom binaries and target terminal name (for tests).
    #[must_use]
    pub fn with_bins(
        action: HerdrNotifyAction,
        hc_bin: impl Into<String>,
        app_bin: impl Into<String>,
        target_name: impl Into<String>,
    ) -> Self {
        Self {
            action,
            hc_bin: hc_bin.into(),
            app_bin: app_bin.into(),
            target_name: target_name.into(),
            fallback_name: None,
        }
    }

    /// Sets a fallback terminal name tried when the primary target lookup fails.
    #[must_use]
    pub fn with_fallback(mut self, fallback_name: impl Into<String>) -> Self {
        self.fallback_name = Some(fallback_name.into());
        self
    }

    fn resolve_aeon_address(&self) -> Result<String> {
        let primary = self.lookup_address(&self.target_name);
        if primary.is_ok() {
            return primary;
        }
        if let Some(fallback) = &self.fallback_name
            && let Ok(address) = self.lookup_address(fallback)
        {
            return Ok(address);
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

impl Notifier for HerdrNotifier {
    fn name(&self) -> &'static str {
        "herdr"
    }

    fn notify(&self, _notification: &DecisionNotification) -> Result<NotificationReceipt> {
        let address = self.resolve_aeon_address()?;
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

#[cfg(test)]
mod tests {
    use std::fs;

    use egregore_domain::notify::HerdrNotifyAction;
    use egregore_test_support::write_executable;

    use super::HerdrNotifier;

    #[test]
    fn resolve_aeon_address_falls_back_to_legacy_demiurge_terminal_when_aeon_is_absent() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-herdr-fallback-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("dir");
        let hc = dir.join("fake-hc");
        write_executable(
            &hc,
            "#!/bin/sh\n\
             if [ \"$3\" = \"egregore-demiurge\" ]; then\n\
               echo '{\"address\":\"t-legacy\"}'\n\
               exit 0\n\
             fi\n\
             echo 'not found' >&2\n\
             exit 1\n",
        )
        .expect("write hc");
        let notifier =
            HerdrNotifier::with_bins(HerdrNotifyAction::Peek, hc.display().to_string(), "herdr-app", "egregore-aeon")
                .with_fallback("egregore-demiurge");

        // Execute
        let address = notifier.resolve_aeon_address().expect("resolved legacy address");

        // Assert
        drop(fs::remove_dir_all(&dir));
        assert_eq!(address, "t-legacy");
    }

    #[test]
    fn resolve_aeon_address_prefers_egregore_aeon_over_fallback() {
        // Setup
        let dir = std::env::temp_dir().join(format!("egregore-herdr-primary-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("dir");
        let hc = dir.join("fake-hc");
        write_executable(
            &hc,
            "#!/bin/sh\n\
             if [ \"$3\" = \"egregore-aeon\" ]; then\n\
               echo '{\"address\":\"t-aeon\"}'\n\
               exit 0\n\
             fi\n\
             echo '{\"address\":\"t-legacy\"}'\n",
        )
        .expect("write hc");
        let notifier =
            HerdrNotifier::with_bins(HerdrNotifyAction::Focus, hc.display().to_string(), "herdr-app", "egregore-aeon")
                .with_fallback("egregore-demiurge");

        // Execute
        let address = notifier.resolve_aeon_address().expect("resolved primary address");

        // Assert
        drop(fs::remove_dir_all(&dir));
        assert_eq!(address, "t-aeon");
    }
}
