//! Configuration for maintainer decision notifications under `[notify]`.

use serde::Deserialize;

use crate::error::{Error, Result};

/// Notification adapters configured under `[notify]` in `~/.config/egregore/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotifyConfig {
    pub discord: Option<DiscordNotifyConfig>,
    pub herdr: Option<HerdrNotifyConfig>,
}

impl NotifyConfig {
    /// Validates configured notification adapters.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `[notify.discord].user_id` is empty or non-numeric.
    pub fn validate(&self) -> Result<()> {
        if let Some(discord) = &self.discord {
            let trimmed = discord.user_id.trim();
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::Config("[notify.discord].user_id must be a numeric Discord user ID".to_owned()));
            }
        }
        Ok(())
    }
}

/// Discord Bot DM notification configuration (`[notify.discord]`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscordNotifyConfig {
    pub user_id: String,
}

/// Action the Herdr notifier performs on the demiurge terminal (`focus` or `peek`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HerdrNotifyAction {
    #[default]
    Focus,
    Peek,
}

impl HerdrNotifyAction {
    /// Returns the `herdr-app do` action name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Focus => "agent.focus",
            Self::Peek => "terminal.peek",
        }
    }
}

/// Herdr notification configuration (`[notify.herdr]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HerdrNotifyConfig {
    #[serde(default)]
    pub action: HerdrNotifyAction,
}

#[cfg(test)]
mod tests {
    use super::{HerdrNotifyAction, NotifyConfig};

    #[test]
    fn parses_discord_and_herdr_together_and_validates_user_id() {
        let cfg: NotifyConfig = toml::from_str(
            r#"
[discord]
user_id = "149367034700890113"

[herdr]
action = "peek"
"#,
        )
        .expect("notify cfg");
        cfg.validate().expect("valid");
        assert_eq!(cfg.discord.as_ref().map(|d| d.user_id.as_str()), Some("149367034700890113"));
        assert_eq!(cfg.herdr.as_ref().map(|h| h.action), Some(HerdrNotifyAction::Peek));

        let bad: NotifyConfig = toml::from_str("[discord]\nuser_id = \"not-a-snowflake\"\n").expect("parse");
        assert!(bad.validate().is_err());
    }
}
