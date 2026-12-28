//! Configuration for operator notifications under `[notify]`.

use schemars::JsonSchema;
use serde::Deserialize;

/// Notification adapters configured under `[notify]` in `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotifyConfig {
    /// Points Herdr at the aeon terminal when a thread waits on the operator.
    pub herdr: Option<HerdrNotifyConfig>,
}

/// Action the Herdr notifier performs on the aeon terminal (`focus` or `peek`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HerdrNotifyAction {
    #[default]
    Focus,
    Peek,
}

impl HerdrNotifyAction {
    /// Returns the window's name for the action.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Focus => "agent.focus",
            Self::Peek => "terminal.peek",
        }
    }
}

/// Herdr notification configuration (`[notify.herdr]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HerdrNotifyConfig {
    /// What Herdr does with the aeon terminal: `focus` switches to it and `peek` shows it without switching.
    #[serde(default)]
    pub action: HerdrNotifyAction,
}

#[cfg(test)]
mod tests {
    use super::{HerdrNotifyAction, NotifyConfig};

    #[test]
    fn parses_the_herdr_action() {
        // Execute
        let cfg: NotifyConfig = toml::from_str("[herdr]\naction = \"peek\"\n").expect("notify cfg");

        // Assert
        assert_eq!(cfg.herdr.as_ref().map(|h| h.action), Some(HerdrNotifyAction::Peek));
    }
}
