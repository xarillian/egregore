//! Configuration, model fallback chain, and terminal identification for the aeon agent.

use egregore_contracts::ContextLimit;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use egregore_contracts::{
    AEON_HARNESS_LABEL, AEON_ROLE_LABEL, AEON_ROLE_VALUE, AEON_TERMINAL_NAME, DAEMON_ROLE_VALUE, DAEMON_TERMINAL_NAME,
    LEGACY_AEON_TERMINAL_NAME, LEGACY_DEMIURGE_ROLE_VALUE, LEGACY_DEMIURGE_TERMINAL_NAME, is_aeon_terminal,
    is_daemon_terminal,
};

use crate::error::{Error, Result};

/// Default interval in minutes between aeon factory watch passes.
pub const DEFAULT_WATCH_MINUTES: u64 = 15;

/// Concrete `(harness, model, mode)` candidate considered when launching the aeon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AeonModelCandidate {
    pub harness: String,
    pub model: String,
    pub mode: Option<String>,
    pub context_limit: ContextLimit,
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
    /// Text that egregore adds to the end of the prompt that starts the aeon. A running aeon reads a change at its next
    /// start.
    #[serde(default)]
    pub instructions: String,
}

/// Terminal interface presentation settings under `[interface]` in `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InterfaceConfig {
    /// Which pane has the focus in the tab of the interface once bare `egregore` has started: the daemon's interface or
    /// the aeon. egregore's own window shows its Home page in front of that tab.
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
        Self { effort: String::new(), watch_minutes: DEFAULT_WATCH_MINUTES, instructions: String::new() }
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
                context_limit: ContextLimit::Default,
            })
            .collect()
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

    use egregore_contracts::{TerminalActivity, TerminalInfo};

    use super::{
        AEON_ROLE_LABEL, AEON_ROLE_VALUE, AEON_TERMINAL_NAME, AeonConfig, DAEMON_ROLE_VALUE, DAEMON_TERMINAL_NAME,
        LEGACY_DEMIURGE_ROLE_VALUE, LEGACY_DEMIURGE_TERMINAL_NAME, due_watch, is_aeon_terminal, is_daemon_terminal,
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
    fn the_default_chain_starts_on_antigravity_and_falls_back_to_claude() {
        // Setup & Execute
        let chain = AeonConfig::default_chain();

        // Assert
        let labels: Vec<String> = chain.iter().map(|c| format!("{}/{}", c.harness, c.model)).collect();
        assert_eq!(labels, ["antigravity/gemini-pro-orchestrator-neon", "claude/fable", "claude/opus"]);
        assert!(chain.iter().all(|c| c.mode.is_none()));
    }

    #[test]
    fn the_aeon_has_no_instructions_until_the_config_sets_them() {
        // Setup
        let inputs = ["", "instructions = \"Be brief.\""];

        // Execute
        let instructions = inputs.map(|input| toml::from_str::<AeonConfig>(input).expect("aeon table").instructions);

        // Assert
        assert_eq!(instructions, ["", "Be brief."]);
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
