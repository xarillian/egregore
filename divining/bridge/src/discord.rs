//! Discord Bot DM notification and reply-polling bridge for `divining`.

use std::fmt;
use std::time::Duration;

use egregore_contracts::error::{Error, Result};
use egregore_divining_domain::{Attachment, AttachmentPayload, FileChange, ThreadSummary};
use serde::Deserialize;

const DEFAULT_DISCORD_API_BASE: &str = "https://discord.com/api/v10";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const DISCORD_CONTENT_LIMIT: usize = 2000;

/// External message receipt returned after posting a thread notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeReceipt {
    pub external_channel_id: String,
    pub external_message_id: String,
}

/// Inbound reply read from a Discord DM channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundBridgeMessage {
    pub message_id: String,
    pub channel_id: String,
    pub author_id: String,
    pub content: String,
    pub reply_to_message_id: Option<String>,
}

/// Sends `divining` thread notifications via Discord Bot DM and polls replies read-only.
pub struct DiscordBridge {
    api_base: String,
    bot_token: String,
    user_id: String,
    agent: ureq::Agent,
}

impl fmt::Debug for DiscordBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscordBridge")
            .field("api_base", &self.api_base)
            .field("bot_token", &"[REDACTED]")
            .field("user_id", &self.user_id)
            .finish()
    }
}

impl DiscordBridge {
    /// Creates a Discord bridge targeting Discord's v10 REST API.
    #[must_use]
    pub fn new(bot_token: impl Into<String>, user_id: impl Into<String>) -> Self {
        Self::with_api_base(DEFAULT_DISCORD_API_BASE, bot_token, user_id)
    }

    /// Creates a Discord bridge targeting a custom API base URL (for tests).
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

    /// Returns the expected operator Discord user ID.
    #[must_use]
    pub fn expected_author_id(&self) -> &str {
        &self.user_id
    }

    /// Sends a formatted thread summary (and optional attachments) as a Discord DM.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] if Discord rejects the request or returns invalid JSON.
    pub fn notify_thread(&self, summary: &ThreadSummary, attachments: &[Attachment]) -> Result<BridgeReceipt> {
        let channel_id = self.open_dm_channel()?;
        let content = format_thread_notification(summary, attachments);
        let message_id = self.post_message(&channel_id, &content)?;
        Ok(BridgeReceipt { external_channel_id: channel_id, external_message_id: message_id })
    }

    /// Reads messages from `channel_id` strictly after `after_message_id`, sorted by snowflake ID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] if Discord rejects the request or returns invalid JSON.
    pub fn read_replies(&self, channel_id: &str, after_message_id: Option<&str>) -> Result<Vec<InboundBridgeMessage>> {
        let mut url = format!("{}/channels/{channel_id}/messages?limit=50", self.api_base);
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
            .map(|msg| InboundBridgeMessage {
                message_id: msg.id,
                channel_id: channel_id.to_owned(),
                author_id: msg.author.map_or_else(String::new, |a| a.id),
                content: msg.content,
                reply_to_message_id: msg.message_reference.and_then(|r| r.message_id),
            })
            .collect())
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

/// Formats a `divining` thread notification respecting Discord's 2000-character limit.
#[must_use]
pub fn format_thread_notification(summary: &ThreadSummary, attachments: &[Attachment]) -> String {
    let mut lines = vec![format!("**[{}] {}** (`{}`)", summary.board_id, summary.title, summary.id)];
    if !summary.body.trim().is_empty() {
        lines.push(summary.body.trim().to_owned());
    }
    for att in attachments {
        if let Ok(payload) = att.decode_payload() {
            match payload {
                AttachmentPayload::FileRequest { files } => {
                    for file in files {
                        lines.push(format!("File: {} ({})", file.path, file.reason));
                        lines.extend(change_lines(file.change.as_ref()));
                    }
                    lines.push(format!("Reply `approve|refuse [note]` or `#{}`.", summary.id));
                }
                AttachmentPayload::SpecDraft { repo, issue, episode, spec_path, .. } => {
                    lines.push(format!("Spec draft: {repo} {issue} ep {episode} ({spec_path})"));
                    lines.push(format!("Reply `approve|revise [note]` or `#{}`.", summary.id));
                }
                AttachmentPayload::Poll { question, options, recommendation, .. } => {
                    lines.push(format!("Poll: {question}"));
                    for (idx, opt) in options.iter().enumerate() {
                        lines.push(format!("{}. {opt}", idx.saturating_add(1)));
                    }
                    if !recommendation.is_empty() {
                        lines.push(format!("Recommendation: {recommendation}"));
                    }
                }
                AttachmentPayload::Note { text, .. } => {
                    lines.push(format!("Note: {text}"));
                }
            }
        }
    }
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

/// The most diff lines a Discord notice shows for one requested file.
const DIFF_LINES: usize = 12;

/// Returns a requested file's change as a fenced diff block, cut to `DIFF_LINES` lines.
fn change_lines(change: Option<&FileChange>) -> Vec<String> {
    let Some(change) = change else {
        return vec!["(no content, so an approval writes nothing)".to_owned()];
    };
    let diff = change.diff();
    let mut lines = vec!["```diff".to_owned()];
    lines.extend(diff.iter().take(DIFF_LINES).cloned());
    if diff.len() > DIFF_LINES {
        lines.push(format!("… {} more lines", diff.len() - DIFF_LINES));
    }
    lines.push("```".to_owned());
    lines
}

#[cfg(test)]
mod tests {
    use egregore_contracts::ids::{BoardId, ThreadId};
    use egregore_divining_domain::{
        Attachment, AttachmentId, AttachmentKind, AttachmentPayload, AuthorRole, ThreadStatus, ThreadSummary, Urgency,
    };

    use egregore_divining_domain::FileChange;

    use super::{DIFF_LINES, DISCORD_CONTENT_LIMIT, change_lines, format_thread_notification, truncate_chars};

    #[test]
    fn formats_thread_notification_and_truncates_utf8_safely() {
        // Setup
        let summary = ThreadSummary {
            tags: Vec::new(),
            id: ThreadId::parse("thr-4").expect("tid"),
            board_id: BoardId::parse("acme").expect("bid"),
            author_id: "servitor".to_owned(),
            author_role: AuthorRole::Servitor,
            title: "Choose mode".to_owned(),
            body: "Background".to_owned(),
            status: ThreadStatus::Open,
            urgency: Urgency::Normal,
            parent_ref: None,
            created_at: 100,
            updated_at: 100,
            last_activity_at: 100,
            reply_count: 0,
            unresolved_attachments: 1,
        };
        let att = Attachment {
            id: AttachmentId::parse("att-1").expect("aid"),
            thread_id: summary.id.clone(),
            message_id: None,
            kind: AttachmentKind::Poll,
            payload_json: AttachmentPayload::Poll {
                question: "Which mode?".to_owned(),
                why_now: "Need one".to_owned(),
                options: vec!["Fast".to_owned(), "Safe".to_owned()],
                recommendation: "Safe".to_owned(),
            }
            .to_json()
            .expect("json"),
            verdict: None,
        };

        // Execute
        let rendered = format_thread_notification(&summary, &[att]);
        let truncated = truncate_chars(&"é".repeat(2500), DISCORD_CONTENT_LIMIT);

        // Assert
        assert!(rendered.contains("Choose mode"));
        assert!(rendered.contains("1. Fast"));
        assert!(rendered.contains("2. Safe"));
        assert!(rendered.contains("Recommendation: Safe"));
        assert_eq!(truncated.chars().count(), DISCORD_CONTENT_LIMIT);
        assert!(truncated.ends_with("..."));
    }

    #[test]
    fn a_long_change_shows_its_first_lines_and_how_many_more_there_are() {
        // Setup
        let after: String = (0..20).map(|n| format!("rule {n}\n")).collect();
        let change = FileChange { before: None, after };

        // Execute
        let (lines, legacy) = (change_lines(Some(&change)), change_lines(None));

        // Assert
        assert_eq!(lines.first().map(String::as_str), Some("```diff"));
        assert_eq!(
            lines.get(DIFF_LINES + 1).map(String::as_str),
            Some("… 9 more lines"),
            "a heading and 20 added lines"
        );
        assert_eq!(legacy, ["(no content, so an approval writes nothing)"]);
    }
}
