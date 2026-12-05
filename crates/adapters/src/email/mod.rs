//! Resend HTTP email delivery adapter implementing [`EmailSender`].

use std::fmt;
use std::time::Duration;

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{DigestEmail, EmailSender};

const DEFAULT_RESEND_URL: &str = "https://api.resend.com/emails";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Sends morning digest emails over the Resend REST API.
pub struct ResendEmailAdapter {
    endpoint_url: String,
    api_key: String,
    agent: ureq::Agent,
}

impl fmt::Debug for ResendEmailAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResendEmailAdapter")
            .field("endpoint_url", &self.endpoint_url)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

impl ResendEmailAdapter {
    /// Creates an adapter targeting `https://api.resend.com/emails`.
    #[must_use]
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_endpoint(DEFAULT_RESEND_URL, api_key)
    }

    /// Creates an adapter targeting a custom Resend endpoint URL (for tests).
    #[must_use]
    pub fn with_endpoint(endpoint_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let config =
            ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(REQUEST_TIMEOUT)).build();
        Self { endpoint_url: endpoint_url.into(), api_key: api_key.into(), agent: config.into() }
    }
}

impl EmailSender for ResendEmailAdapter {
    fn send(&self, email: &DigestEmail) -> Result<()> {
        let payload = serde_json::json!({
            "from": email.from,
            "to": [&email.to],
            "subject": email.subject,
            "text": email.text_body,
            "html": email.html_body,
        });
        let mut response = self
            .agent
            .post(&self.endpoint_url)
            .header("Authorization", &format!("Bearer {}", self.api_key))
            .header("Content-Type", "application/json")
            .header("User-Agent", "egregore")
            .send_json(&payload)
            .map_err(|err| Error::Http(err.to_string()))?;

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            return Err(Error::Http(format!("Resend returned HTTP {status}: {body}")));
        }
        Ok(())
    }
}
