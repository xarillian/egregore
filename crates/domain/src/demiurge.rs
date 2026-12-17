//! Configuration, model fallback chain, and terminal identification for the demiurge agent.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::daemon::effect::EffectKey;
use crate::error::{Error, Result};
use crate::ports::TerminalInfo;

/// Fixed terminal name for the long-lived demiurge agent.
pub const DEMIURGE_TERMINAL_NAME: &str = "egregore-demiurge";

/// Terminal name for the daemon that bare `egregore` starts in Herdr when run outside it.
pub const DAEMON_TERMINAL_NAME: &str = "egregore";

/// Terminal label key marking the demiurge role without claiming a harness slot.
pub const DEMIURGE_ROLE_LABEL: &str = "egregore.role";

/// Terminal label value marking the demiurge role.
pub const DEMIURGE_ROLE_VALUE: &str = "demiurge";

/// Value of [`DEMIURGE_ROLE_LABEL`] that bare `egregore` puts on the terminal its daemon runs in.
pub const DAEMON_ROLE_VALUE: &str = "daemon";

/// Default interval in minutes between demiurge factory watch passes.
pub const DEFAULT_WATCH_MINUTES: u64 = 15;

/// Effect kind recording when a demiurge terminal launched, or when the daemon first saw it.
pub const DEMIURGE_LAUNCH: &str = "demiurge-launch";

/// Effect kind recording a watch prompt the daemon sent the demiurge.
const DEMIURGE_WATCH: &str = "demiurge-watch";

/// Concrete `(harness, model, mode)` candidate considered when launching the demiurge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemiurgeModelCandidate {
    pub harness: String,
    pub model: String,
    pub mode: Option<String>,
}

/// Machine-level configuration for `[demiurge]` in `~/.config/egregore/config.toml`. The demiurge's harness and
/// model come from `[[role_slots]]` entries with `role = "demiurge"`, or from [`DemiurgeConfig::default_chain`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DemiurgeConfig {
    /// Reasoning effort the demiurge runs at. A `demiurge` role pool entry takes no effort of its own.
    #[serde(default)]
    pub effort: String,
    /// Minutes between the daemon's watch prompts to the demiurge.
    #[serde(default = "default_watch_minutes")]
    pub watch_minutes: u64,
    /// Which pane Herdr shows once bare `egregore` has started: the daemon's interface or the demiurge.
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
    Demiurge,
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

impl Default for DemiurgeConfig {
    fn default() -> Self {
        Self {
            effort: String::new(),
            watch_minutes: DEFAULT_WATCH_MINUTES,
            show: ShownPane::Daemon,
            interface_mode: InterfaceMode::Auto,
        }
    }
}

impl DemiurgeConfig {
    /// Validates that the demiurge's watch interval is positive.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `watch_minutes` is zero.
    pub fn validate_bounds(&self) -> Result<()> {
        if self.watch_minutes == 0 {
            return Err(Error::Config("demiurge.watch_minutes must be greater than zero".to_owned()));
        }
        Ok(())
    }

    /// Returns the demiurge's model chain when no `[[role_slots]]` entry has `role = "demiurge"`:
    /// `antigravity/gemini-pro-orchestrator-neon`, then `claude/fable`, then `claude/opus`.
    #[must_use]
    pub fn default_chain() -> Vec<DemiurgeModelCandidate> {
        [("antigravity", "gemini-pro-orchestrator-neon"), ("claude", "fable"), ("claude", "opus")]
            .into_iter()
            .map(|(harness, model)| DemiurgeModelCandidate {
                harness: harness.to_owned(),
                model: model.to_owned(),
                mode: None,
            })
            .collect()
    }
}

/// Returns whether `terminal` is the factory's demiurge terminal.
#[must_use]
pub fn is_demiurge_terminal(terminal: &TerminalInfo) -> bool {
    terminal.name.as_deref() == Some(DEMIURGE_TERMINAL_NAME)
        || terminal.labels.get(DEMIURGE_ROLE_LABEL).map(String::as_str) == Some(DEMIURGE_ROLE_VALUE)
}

/// Returns whether `terminal` runs the daemon: the one bare `egregore` names when it starts outside Herdr, or the one
/// it labels when it runs in the maintainer's own terminal.
#[must_use]
pub fn is_daemon_terminal(terminal: &TerminalInfo) -> bool {
    terminal.name.as_deref() == Some(DAEMON_TERMINAL_NAME)
        || terminal.labels.get(DEMIURGE_ROLE_LABEL).map(String::as_str) == Some(DAEMON_ROLE_VALUE)
}

/// Returns the key recording that the demiurge at `address` launched at `launched_at`.
#[must_use]
pub fn launch_key(address: &str, launched_at: u64) -> EffectKey {
    EffectKey { kind: DEMIURGE_LAUNCH, subject: address.to_owned(), event: format!("launched at {launched_at}") }
}

/// Returns the key recording watch prompt `watch` to the demiurge at `address` launched at `launched_at`.
///
/// The launch time is part of the subject because Herdr may hand a later demiurge the same address, and an earlier
/// launch's watches must not count against it.
#[must_use]
pub fn watch_key(address: &str, launched_at: u64, watch: u64) -> EffectKey {
    EffectKey {
        kind: DEMIURGE_WATCH,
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
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use crate::ports::{TerminalActivity, TerminalInfo};

    use super::{
        DAEMON_ROLE_VALUE, DAEMON_TERMINAL_NAME, DEMIURGE_ROLE_LABEL, DEMIURGE_ROLE_VALUE, DEMIURGE_TERMINAL_NAME,
        DemiurgeConfig, due_watch, is_daemon_terminal, is_demiurge_terminal, watch_key,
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
        let own_terminal = terminal("bash", &[(DEMIURGE_ROLE_LABEL, DAEMON_ROLE_VALUE)]);
        let demiurge = terminal("bash", &[(DEMIURGE_ROLE_LABEL, DEMIURGE_ROLE_VALUE)]);

        // Execute
        let found = [&started_in_herdr, &own_terminal, &demiurge].map(is_daemon_terminal);

        // Assert
        assert_eq!(found, [true, true, false]);
    }

    #[test]
    fn no_watch_is_due_before_the_first_interval_after_launch() {
        assert_eq!(due_watch(1_000, 1_899, 15), None);
        assert_eq!(due_watch(1_000, 999, 15), None);
    }

    #[test]
    fn the_first_watch_falls_due_exactly_one_interval_after_launch() {
        assert_eq!(due_watch(1_000, 1_900, 15), Some(1));
    }

    #[test]
    fn missed_watches_collapse_into_the_latest_one() {
        assert_eq!(due_watch(1_000, 1_000 + 2_250, 15), Some(2));
    }

    #[test]
    fn a_zero_interval_never_falls_due() {
        assert_eq!(due_watch(1_000, 5_000, 0), None);
    }

    #[test]
    fn a_relaunch_at_the_same_address_starts_fresh_watch_keys() {
        assert_ne!(watch_key("t-demiurge", 1_000, 1), watch_key("t-demiurge", 2_000, 1));
    }

    #[test]
    fn the_default_chain_starts_on_antigravity_and_falls_back_to_claude() {
        // Execute
        let chain = DemiurgeConfig::default_chain();

        // Assert
        let labels: Vec<String> = chain.iter().map(|c| format!("{}/{}", c.harness, c.model)).collect();
        assert_eq!(labels, ["antigravity/gemini-pro-orchestrator-neon", "claude/fable", "claude/opus"]);
        assert!(chain.iter().all(|c| c.mode.is_none()));
    }

    #[test]
    fn the_removed_model_keys_do_not_load_as_demiurge_settings() {
        // Execute
        let refused = toml::from_str::<DemiurgeConfig>("harness = \"claude\"").expect_err("unknown field").to_string();

        // Assert
        assert!(refused.contains("unknown field `harness`"), "{refused}");
    }

    #[test]
    fn identifies_demiurge_terminal_by_name_or_role_label() {
        let by_name = TerminalInfo {
            address: "t1".to_owned(),
            name: Some(DEMIURGE_TERMINAL_NAME.to_owned()),
            cwd: PathBuf::from("/repo"),
            status_state: "working".to_owned(),
            labels: BTreeMap::new(),
            activity: TerminalActivity::default(),
        };
        let by_label = TerminalInfo {
            address: "t2".to_owned(),
            name: Some("other".to_owned()),
            cwd: PathBuf::from("/repo"),
            status_state: "idle".to_owned(),
            labels: BTreeMap::from([(DEMIURGE_ROLE_LABEL.to_owned(), DEMIURGE_ROLE_VALUE.to_owned())]),
            activity: TerminalActivity::default(),
        };
        let worker = TerminalInfo {
            address: "t3".to_owned(),
            name: Some("servitor".to_owned()),
            cwd: PathBuf::from("/repo"),
            status_state: "working".to_owned(),
            labels: BTreeMap::from([("egregore.harness".to_owned(), "claude".to_owned())]),
            activity: TerminalActivity::default(),
        };

        assert!(is_demiurge_terminal(&by_name));
        assert!(is_demiurge_terminal(&by_label));
        assert!(!is_demiurge_terminal(&worker));
    }
}
