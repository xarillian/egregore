//! Digest email delivery port shared between `crates/swarm/runtime` and `crates/factory/workflows`.

use crate::error::Result;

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
