//! Notification, decision reply polling, and digest email delivery ports.

use crate::error::Result;

use super::{DecisionNotification, InboundDecisionMessage, NotificationReceipt};

/// Rendered morning digest email payload sent by [`EmailSender`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestEmail {
    pub to: String,
    pub from: String,
    pub subject: String,
    pub text_body: String,
    pub html_body: String,
}

/// Email delivery port (implemented via Resend API).
pub trait EmailSender {
    /// Sends `email`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Http`] or [`crate::error::Error::Config`] on delivery failure.
    fn send(&self, email: &DigestEmail) -> Result<()>;
}

/// Port for notifying the maintainer when an agent records a new decision.
pub trait Notifier: Sync {
    /// Returns the adapter channel name (for example `"discord"` or `"herdr"`).
    fn name(&self) -> &'static str;

    /// Sends one notification for `notification`, returning external channel/message IDs when applicable.
    ///
    /// # Errors
    ///
    /// Returns an error if delivery fails.
    fn notify(&self, notification: &DecisionNotification) -> Result<NotificationReceipt>;
}

/// Read-only port for polling maintainer replies from an external notification channel.
pub trait DecisionReplyReader: Sync {
    /// Returns the channel name matching [`Notifier::name`] (for example `"discord"`).
    fn channel_name(&self) -> &'static str;

    /// Returns the maintainer's external author ID expected on valid replies.
    fn expected_author_id(&self) -> &str;

    /// Reads messages from `external_channel_id` strictly newer than `after_message_id`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Http`] if polling the external channel fails.
    fn read_replies(
        &self,
        external_channel_id: &str,
        after_message_id: Option<&str>,
    ) -> Result<Vec<InboundDecisionMessage>>;
}
