//! Configuration, model fallback chain, and terminal identification for the aeon agent.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::daemon::effect::EffectKey;
use crate::error::{Error, Result};
use crate::ports::TerminalInfo;

/// Fixed terminal name for the long-lived aeon agent.
pub const AEON_TERMINAL_NAME: &str = "aeon";

/// Previous aeon terminal name kept for recognizing already-running terminals during upgrade.
pub const LEGACY_AEON_TERMINAL_NAME: &str = "egregore-aeon";

/// Previous terminal name kept for recognizing already-running terminals during upgrade.
pub const LEGACY_DEMIURGE_TERMINAL_NAME: &str = "egregore-demiurge";

/// Terminal name for the daemon that bare `egregore` starts in Herdr when run outside it.
pub const DAEMON_TERMINAL_NAME: &str = "egregore";

/// Terminal label key marking the aeon role without claiming a harness slot.
pub const AEON_ROLE_LABEL: &str = "egregore.role";

/// Terminal label value marking the aeon role.
pub const AEON_ROLE_VALUE: &str = "aeon";

/// Previous role label value kept for recognizing already-running terminals during upgrade.
const LEGACY_DEMIURGE_ROLE_VALUE: &str = "demiurge";

/// Value of [`AEON_ROLE_LABEL`] that bare `egregore` puts on the terminal its daemon runs in.
pub const DAEMON_ROLE_VALUE: &str = "daemon";

/// Default interval in minutes between aeon factory watch passes.
pub const DEFAULT_WATCH_MINUTES: u64 = 15;

/// Effect kind recording when an aeon terminal launched, or when the daemon first saw it.
pub const AEON_LAUNCH: &str = "aeon-launch";

/// Effect kind recording a watch prompt the daemon sent the aeon.
const AEON_WATCH: &str = "aeon-watch";

/// Concrete `(harness, model, mode)` candidate considered when launching the aeon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AeonModelCandidate {
    pub harness: String,
    pub model: String,
    pub mode: Option<String>,
}

/// Machine-level configuration for `[aeon]` in `~/.config/egregore/config.toml`. The aeon's harness and
/// model come from `[[role_slots]]` entries with `role = "aeon"`, or from [`AeonConfig::default_chain`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AeonConfig {
    /// Reasoning effort the aeon runs at. An `aeon` role pool entry takes no effort of its own.
    #[serde(default)]
    pub effort: String,
    /// Minutes between the daemon's watch prompts to the aeon.
    #[serde(default = "default_watch_minutes")]
    pub watch_minutes: u64,
    /// Which pane Herdr shows once bare `egregore` has started: the daemon's interface or the aeon.
    #[serde(default)]
    pub show: ShownPane,
    /// Whether the daemon's interface draws in day mode, night mode, or the mode closer to the terminal's background.
    #[serde(default)]
    pub interface_mode: InterfaceMode,
}

/// The pane bare `egregore` shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ShownPane {
    #[default]
    Daemon,
    Aeon,
}

/// How the daemon's interface picks day or night.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum InterfaceMode {
    /// Day on a light terminal background, night on a dark one, and day when the terminal does not say.
    #[default]
    Auto,
    Day,
    Night,
}

impl Default for AeonConfig {
    fn default() -> Self {
        Self {
            effort: String::new(),
            watch_minutes: DEFAULT_WATCH_MINUTES,
            show: ShownPane::Daemon,
            interface_mode: InterfaceMode::Auto,
        }
    }
}

impl AeonConfig {
    /// Validates that the aeon's watch interval is positive.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `watch_minutes` is zero.
    pub fn validate_bounds(&self) -> Result<()> {
        if self.watch_minutes == 0 {
            return Err(Error::Config("aeon.watch_minutes must be greater than zero".to_owned()));
        }
        Ok(())
    }

    /// Returns the aeon's model chain when no `[[role_slots]]` entry has `role = "aeon"`:
    /// `antigravity/gemini-pro-orchestrator-neon`, then `claude/fable`, then `claude/opus`.
    #[must_use]
    pub fn default_chain() -> Vec<AeonModelCandidate> {
        [("antigravity", "gemini-pro-orchestrator-neon"), ("claude", "fable"), ("claude", "opus")]
            .into_iter()
            .map(|(harness, model)| AeonModelCandidate {
                harness: harness.to_owned(),
                model: model.to_owned(),
                mode: None,
            })
            .collect()
    }
}

/// Returns whether `terminal` is the factory's aeon terminal, including legacy `egregore-aeon` and
/// `egregore-demiurge` terminals.
#[must_use]
pub fn is_aeon_terminal(terminal: &TerminalInfo) -> bool {
    matches!(
        terminal.name.as_deref(),
        Some(AEON_TERMINAL_NAME | LEGACY_AEON_TERMINAL_NAME | LEGACY_DEMIURGE_TERMINAL_NAME)
    ) || matches!(
        terminal.labels.get(AEON_ROLE_LABEL).map(String::as_str),
        Some(AEON_ROLE_VALUE | LEGACY_DEMIURGE_ROLE_VALUE)
    )
}

/// Returns whether `terminal` runs the daemon: the one bare `egregore` names when it starts outside Herdr, or the one
/// it labels when it runs in the maintainer's own terminal.
#[must_use]
pub fn is_daemon_terminal(terminal: &TerminalInfo) -> bool {
    terminal.name.as_deref() == Some(DAEMON_TERMINAL_NAME)
        || terminal.labels.get(AEON_ROLE_LABEL).map(String::as_str) == Some(DAEMON_ROLE_VALUE)
}

/// Returns the key recording that the aeon at `address` launched at `launched_at`.
#[must_use]
pub fn launch_key(address: &str, launched_at: u64) -> EffectKey {
    EffectKey { kind: AEON_LAUNCH, subject: address.to_owned(), event: format!("launched at {launched_at}") }
}

/// Returns the key recording watch prompt `watch` to the aeon at `address` launched at `launched_at`.
///
/// The launch time is part of the subject because Herdr may hand a later aeon the same address, and an earlier
/// launch's watches must not count against it.
#[must_use]
pub fn watch_key(address: &str, launched_at: u64, watch: u64) -> EffectKey {
    EffectKey {
        kind: AEON_WATCH,
        subject: format!("{address} launched at {launched_at}"),
        event: format!("watch {watch}"),
    }
}

/// Returns the number of the latest watch boundary (`launched_at + k * watch_minutes * 60`, `k >= 1`) at or before
/// `now`, or `None` before the first one.
///
/// Missed boundaries collapse into the latest, so a daemon that was down sends one watch prompt instead of a burst.
#[must_use]
pub fn due_watch(launched_at: u64, now: u64, watch_minutes: u64) -> Option<u64> {
    let elapsed = now.checked_sub(launched_at)?;
    let watch = elapsed.checked_div(watch_minutes.saturating_mul(60))?;
    (watch > 0).then_some(watch)
}

const fn default_watch_minutes() -> u64 {
    DEFAULT_WATCH_MINUTES
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::ports::{TerminalActivity, TerminalInfo};

    use super::{
        AEON_ROLE_LABEL, AEON_ROLE_VALUE, AEON_TERMINAL_NAME, AeonConfig, DAEMON_ROLE_VALUE, DAEMON_TERMINAL_NAME,
        LEGACY_DEMIURGE_ROLE_VALUE, LEGACY_DEMIURGE_TERMINAL_NAME, due_watch, is_aeon_terminal, is_daemon_terminal,
        watch_key,
    };

    fn terminal(name: &str, labels: &[(&str, &str)]) -> TerminalInfo {
        TerminalInfo {
            address: "t1".to_owned(),
            name: Some(name.to_owned()),
            cwd: PathBuf::from("/repo"),
            status_state: "idle".to_owned(),
            labels: labels.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect(),
            activity: TerminalActivity::default(),
        }
    }

    #[test]
    fn a_daemon_is_found_by_its_herdr_name_or_by_the_label_on_the_maintainers_own_terminal() {
        // Setup
        let started_in_herdr = terminal(DAEMON_TERMINAL_NAME, &[]);
        let own_terminal = terminal("bash", &[(AEON_ROLE_LABEL, DAEMON_ROLE_VALUE)]);
        let aeon = terminal("bash", &[(AEON_ROLE_LABEL, AEON_ROLE_VALUE)]);

        // Execute
        let found = [&started_in_herdr, &own_terminal, &aeon].map(is_daemon_terminal);

        // Assert
        assert_eq!(found, [true, true, false]);
    }

    #[test]
    fn no_watch_is_due_before_the_first_interval_after_launch() {
        // Setup
        let (launched_at, watch_minutes) = (1_000, 15);

        // Execute
        let before = (due_watch(launched_at, 1_899, watch_minutes), due_watch(launched_at, 999, watch_minutes));

        // Assert
        assert_eq!(before, (None, None));
    }

    #[test]
    fn the_first_watch_falls_due_exactly_one_interval_after_launch() {
        // Setup
        let (launched_at, now, watch_minutes) = (1_000, 1_900, 15);

        // Execute
        let due = due_watch(launched_at, now, watch_minutes);

        // Assert
        assert_eq!(due, Some(1));
    }

    #[test]
    fn missed_watches_collapse_into_the_latest_one() {
        // Setup
        let (launched_at, now, watch_minutes) = (1_000, 1_000 + 2_250, 15);

        // Execute
        let due = due_watch(launched_at, now, watch_minutes);

        // Assert
        assert_eq!(due, Some(2));
    }

    #[test]
    fn a_zero_interval_never_falls_due() {
        // Setup
        let (launched_at, now, watch_minutes) = (1_000, 5_000, 0);

        // Execute
        let due = due_watch(launched_at, now, watch_minutes);

        // Assert
        assert_eq!(due, None);
    }

    #[test]
    fn a_relaunch_at_the_same_address_starts_fresh_watch_keys() {
        // Setup
        let address = "t-aeon";

        // Execute
        let first = watch_key(address, 1_000, 1);
        let second = watch_key(address, 2_000, 1);

        // Assert
        assert_ne!(first, second);
    }

    #[test]
    fn the_default_chain_starts_on_antigravity_and_falls_back_to_claude() {
        // Setup & Execute
        let chain = AeonConfig::default_chain();

        // Assert
        let labels: Vec<String> = chain.iter().map(|c| format!("{}/{}", c.harness, c.model)).collect();
        assert_eq!(labels, ["antigravity/gemini-pro-orchestrator-neon", "claude/fable", "claude/opus"]);
        assert!(chain.iter().all(|c| c.mode.is_none()));
    }

    #[test]
    fn the_removed_model_keys_do_not_load_as_aeon_settings() {
        // Setup
        let input = "harness = \"claude\"";

        // Execute
        let refused = toml::from_str::<AeonConfig>(input).expect_err("unknown field").to_string();

        // Assert
        assert!(refused.contains("unknown field `harness`"), "{refused}");
    }

    #[test]
    fn identifies_aeon_and_legacy_demiurge_terminals_by_name_or_role_label() {
        // Setup
        let by_name = terminal(AEON_TERMINAL_NAME, &[]);
        let by_label = terminal("other", &[(AEON_ROLE_LABEL, AEON_ROLE_VALUE)]);
        let legacy_name = terminal(LEGACY_DEMIURGE_TERMINAL_NAME, &[]);
        let legacy_label = terminal("other", &[(AEON_ROLE_LABEL, LEGACY_DEMIURGE_ROLE_VALUE)]);
        let worker = terminal("servitor", &[("egregore.harness", "claude")]);

        // Execute
        let matched = [&by_name, &by_label, &legacy_name, &legacy_label, &worker].map(is_aeon_terminal);

        // Assert
        assert_eq!(matched, [true, true, true, true, false]);
    }
}
