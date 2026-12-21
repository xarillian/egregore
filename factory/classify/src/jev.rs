//! Typesafe Jev HTTP adapter implementing [`ClassifierBackend`].

use std::fmt;
use std::time::Duration;

use serde::Serialize;

use egregore_factory_rules::config::DEFAULT_JEV_MODEL;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{ClassificationRequest, ClassificationResponse, ClassifierBackend};

const DEFAULT_JEV_URL: &str = "https://api.typesafe.ai/v1/systemone";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Jev request body pairing the shared classification request with the target Jev model.
#[derive(Serialize)]
struct JevRequest<'a> {
    model: &'a str,
    #[serde(flatten)]
    request: &'a ClassificationRequest,
}

/// Blocking HTTP client for the Typesafe Jev classifier API.
pub struct JevAdapter {
    endpoint_url: String,
    api_key: String,
    model: String,
    agent: ureq::Agent,
}

impl fmt::Debug for JevAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JevAdapter")
            .field("endpoint_url", &self.endpoint_url)
            .field("api_key", &"[REDACTED]")
            .field("model", &self.model)
            .finish()
    }
}

impl JevAdapter {
    /// Creates a Jev adapter targeting the production Typesafe API endpoint.
    #[must_use]
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_endpoint_url(DEFAULT_JEV_URL, api_key)
    }

    /// Creates a Jev adapter targeting a custom endpoint URL (for integration tests).
    #[must_use]
    pub fn with_endpoint_url(endpoint_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let config =
            ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(REQUEST_TIMEOUT)).build();
        Self {
            endpoint_url: endpoint_url.into(),
            api_key: api_key.into(),
            model: DEFAULT_JEV_MODEL.to_owned(),
            agent: config.into(),
        }
    }

    /// Returns this adapter asking for `model` instead of the default Jev model.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Removes the API key from text that may reach a published check, since some APIs echo a rejected key.
    fn redact(&self, text: &str) -> String {
        if self.api_key.is_empty() { text.to_owned() } else { text.replace(&self.api_key, "[REDACTED]") }
    }
}

impl ClassifierBackend for JevAdapter {
    fn label(&self) -> &str {
        "Jev"
    }

    fn evaluate(&self, request: &ClassificationRequest) -> Result<ClassificationResponse> {
        let mut response = self
            .agent
            .post(&self.endpoint_url)
            .header("Authorization", &format!("Bearer {}", self.api_key))
            .header("Content-Type", "application/json")
            .send_json(JevRequest { model: &self.model, request })
            .map_err(|err| Error::Http(err.to_string()))?;

        let status = response.status().as_u16();
        if status != 200 {
            let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            let failure = format!("Jev answered HTTP {status}: {}", self.redact(&body));
            return Err(if exceeds_context(&body) {
                Error::TooLargeForModel(failure)
            } else {
                Error::Classifier(failure)
            });
        }

        response
            .body_mut()
            .read_json::<ClassificationResponse>()
            .map_err(|err| Error::Classifier(format!("invalid Jev JSON response: {err}")))
    }
}

/// Checks whether Jev's error body says the request was longer than its model's context.
fn exceeds_context(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .is_ok_and(|answer| answer["detail"]["error_type"] == "max_tokens_exceeded")
}

#[cfg(test)]
mod tests {
    use super::JevAdapter;

    #[test]
    fn debug_output_names_the_model_and_hides_the_api_key() {
        // Setup
        let jev = JevAdapter::new("sk-secret").with_model("jev-2.0.0");

        // Execute
        let shown = format!("{jev:?}");

        // Assert
        assert!(shown.contains("jev-2.0.0"), "{shown}");
        assert!(shown.contains("[REDACTED]"), "{shown}");
        assert!(!shown.contains("sk-secret"), "{shown}");
    }
}
