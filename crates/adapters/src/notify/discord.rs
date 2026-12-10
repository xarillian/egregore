//! Discord Bot DM notification and read-only reply polling adapter.

use std::fmt;
use std::time::Duration;

use serde::Deserialize;

use egregore_domain::decision_scheme::DecisionScheme;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    DecisionNotification, DecisionReplyReader, InboundDecisionMessage, NotificationReceipt, Notifier,
};

const DEFAULT_DISCORD_API_BASE: &str = "https://discord.com/api/v10";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const DISCORD_CONTENT_LIMIT: usize = 2000;

/// Sends decision notifications to a maintainer via Discord Bot DM and polls DM replies read-only.
pub struct DiscordNotifier {
    api_base: String,
    bot_token: String,
    user_id: String,
    agent: ureq::Agent,
}

impl fmt::Debug for DiscordNotifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscordNotifier")
            .field("api_base", &self.api_base)
            .field("bot_token", &"[REDACTED]")
            .field("user_id", &self.user_id)
            .finish()
    }
}

impl DiscordNotifier {
    /// Creates an adapter targeting Discord's v10 REST API.
    #[must_use]
    pub fn new(bot_token: impl Into<String>, user_id: impl Into<String>) -> Self {
        Self::with_api_base(DEFAULT_DISCORD_API_BASE, bot_token, user_id)
    }

    /// Creates an adapter targeting a custom Discord API base URL (for tests).
    #[must_use]
    pub fn with_api_base(
        api_base: impl Into<String>,
        bot_token: impl Into<String>,
        user_id: impl Into<String>,
    ) -> Self {
        let config =
            ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(REQUEST_TIMEOUT)).build();
        Self {
            api_base: api_base.into().trim_end_matches('/').to_owned(),
            bot_token: bot_token.into(),
            user_id: user_id.into(),
            agent: config.into(),
        }
    }

    fn auth_header(&self) -> String {
        format!("Bot {}", self.bot_token)
    }

    fn open_dm_channel(&self) -> Result<String> {
        let url = format!("{}/users/@me/channels", self.api_base);
        let payload = serde_json::json!({ "recipient_id": self.user_id });
        let mut response = self
            .agent
            .post(&url)
            .header("Authorization", &self.auth_header())
            .header("Content-Type", "application/json")
            .header("User-Agent", "egregore")
            .send_json(&payload)
            .map_err(|err| Error::Http(err.to_string()))?;

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            return Err(Error::Http(format!("Discord DM open failed with HTTP {status}: {body}")));
        }
        let channel: DiscordChannel = response
            .body_mut()
            .read_json()
            .map_err(|err| Error::Http(format!("invalid Discord DM channel JSON: {err}")))?;
        Ok(channel.id)
    }

    fn post_message(&self, channel_id: &str, content: &str) -> Result<String> {
        let url = format!("{}/channels/{channel_id}/messages", self.api_base);
        let payload = serde_json::json!({ "content": content });
        let mut response = self
            .agent
            .post(&url)
            .header("Authorization", &self.auth_header())
            .header("Content-Type", "application/json")
            .header("User-Agent", "egregore")
            .send_json(&payload)
            .map_err(|err| Error::Http(err.to_string()))?;

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            return Err(Error::Http(format!("Discord message post failed with HTTP {status}: {body}")));
        }
        let message: DiscordMessage = response
            .body_mut()
            .read_json()
            .map_err(|err| Error::Http(format!("invalid Discord message JSON: {err}")))?;
        Ok(message.id)
    }
}

impl Notifier for DiscordNotifier {
    fn name(&self) -> &'static str {
        "discord"
    }

    fn notify(&self, notification: &DecisionNotification) -> Result<NotificationReceipt> {
        let channel_id = self.open_dm_channel()?;
        let content = format_discord_notification(notification);
        let message_id = self.post_message(&channel_id, &content)?;
        Ok(NotificationReceipt { external_channel_id: Some(channel_id), external_message_id: Some(message_id) })
    }
}

impl DecisionReplyReader for DiscordNotifier {
    fn channel_name(&self) -> &'static str {
        "discord"
    }

    fn expected_author_id(&self) -> &str {
        &self.user_id
    }

    fn read_replies(
        &self,
        external_channel_id: &str,
        after_message_id: Option<&str>,
    ) -> Result<Vec<InboundDecisionMessage>> {
        let mut url = format!("{}/channels/{external_channel_id}/messages?limit=50", self.api_base);
        if let Some(after) = after_message_id.map(str::trim).filter(|s| !s.is_empty()) {
            url.push_str("&after=");
            url.push_str(after);
        }
        let mut response = self
            .agent
            .get(&url)
            .header("Authorization", &self.auth_header())
            .header("User-Agent", "egregore")
            .call()
            .map_err(|err| Error::Http(err.to_string()))?;

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            return Err(Error::Http(format!("Discord read replies failed with HTTP {status}: {body}")));
        }
        let mut raw_messages: Vec<DiscordMessage> = response
            .body_mut()
            .read_json()
            .map_err(|err| Error::Http(format!("invalid Discord messages JSON: {err}")))?;
        raw_messages.sort_by(|a, b| compare_snowflakes(&a.id, &b.id));
        Ok(raw_messages
            .into_iter()
            .map(|msg| InboundDecisionMessage {
                message_id: msg.id,
                channel_id: external_channel_id.to_owned(),
                author_id: msg.author.map_or_else(String::new, |a| a.id),
                content: msg.content,
                reply_to_message_id: msg.message_reference.and_then(|r| r.message_id),
            })
            .collect())
    }
}

fn format_discord_notification(notification: &DecisionNotification) -> String {
    let issue = format!("{} {}", notification.repo, notification.issue);
    let approval = !notification.files.is_empty();
    let kind = if approval { "Approval" } else { "Decision" };
    let mut lines = vec![format!("**{kind} #{}**", notification.decision_id)];
    lines.extend(
        DecisionScheme {
            question: &notification.question,
            issue: &issue,
            why: &notification.why,
            options: &notification.options,
            recommendation: &notification.recommendation,
            background: &notification.context,
        }
        .lines(),
    );
    lines.extend(notification.files.iter().map(|file| format!("File: {} ({})", file.path, file.reason)));
    let answer = if approval { "approve|refuse [note]" } else { "<answer>" };
    lines.push(format!("Reply to this message or prefix `#{} {answer}`.", notification.decision_id));
    truncate_chars(&lines.join("\n"), DISCORD_CONTENT_LIMIT)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(3);
    let mut out: String = text.chars().take(keep).collect();
    out.push_str("...");
    out
}

fn compare_snowflakes(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(left), Ok(right)) => left.cmp(&right),
        _ => a.cmp(b),
    }
}

#[derive(Debug, Deserialize)]
struct DiscordChannel {
    id: String,
}

#[derive(Debug, Deserialize)]
struct DiscordMessage {
    id: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    author: Option<DiscordUser>,
    #[serde(default)]
    message_reference: Option<DiscordMessageReference>,
}

#[derive(Debug, Deserialize)]
struct DiscordUser {
    id: String,
}

#[derive(Debug, Deserialize)]
struct DiscordMessageReference {
    message_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use egregore_domain::ports::{DecisionNotification, IssueId, RepoId};

    use super::{DISCORD_CONTENT_LIMIT, format_discord_notification, truncate_chars};

    #[test]
    fn truncate_chars_respects_utf8_boundaries_and_discord_limit() {
        let multi_byte = "é".repeat(2500);
        let truncated = truncate_chars(&multi_byte, DISCORD_CONTENT_LIMIT);
        assert_eq!(truncated.chars().count(), DISCORD_CONTENT_LIMIT);
        assert!(truncated.ends_with("..."));

        let notification = DecisionNotification {
            decision_id: 4,
            repo: RepoId::parse("acme/app").expect("repo"),
            issue: IssueId::GitHub(125),
            question: "Which mode?".to_owned(),
            why: "The pane needs one".to_owned(),
            options: vec!["A".to_owned(), "B".to_owned()],
            recommendation: "A".to_owned(),
            context: String::new(),
            files: Vec::new(),
        };
        let rendered = format_discord_notification(&notification);
        assert!(rendered.contains("Decision #4"), "{rendered}");
        assert!(rendered.contains("acme/app #125"), "{rendered}");
        assert!(rendered.contains("Which mode?"), "{rendered}");
    }

    #[test]
    fn the_discord_message_shows_the_decision_scheme_in_order() {
        let notification = DecisionNotification {
            decision_id: 4,
            repo: RepoId::parse("acme/app").expect("repo"),
            issue: IssueId::GitHub(125),
            question: "Which mode?".to_owned(),
            why: "The pane needs one".to_owned(),
            options: vec!["A".to_owned(), "B".to_owned()],
            recommendation: "A".to_owned(),
            context: "Background text".to_owned(),
            files: Vec::new(),
        };

        let rendered = format_discord_notification(&notification);

        let order = [
            "Question: Which mode?",
            "Issue: acme/app #125",
            "Why now: The pane needs one",
            "Options:",
            "Recommendation: A",
            "Background: Background text",
        ]
        .map(|part| rendered.find(part).unwrap_or_else(|| panic!("{part} missing from {rendered}")));
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{rendered}");
    }
}
