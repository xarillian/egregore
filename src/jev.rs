//! Client for the Typesafe Jev classifier API.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

const DEFAULT_JEV_URL: &str = "https://api.typesafe.ai/v1/systemone";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Question payload sent to Jev per classifier.
#[derive(Debug, Clone, Serialize)]
pub struct JevQuestion {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub instructions: String,
    pub criteria: BTreeMap<String, String>,
}

/// Request payload sent to Jev's `/v1/systemone` endpoint.
#[derive(Debug, Clone, Serialize)]
pub struct JevRequest<'a> {
    pub model: &'a str,
    pub state: serde_json::Value,
    pub questions: &'a BTreeMap<String, JevQuestion>,
}

/// Per-question probabilities and top choice returned by Jev.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct JevAnswer {
    pub choice: String,
    pub probabilities: BTreeMap<String, f64>,
}

/// Token accounting returned by Jev.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct JevUsage {
    #[serde(default)]
    pub input_tokens: u64,
}

/// Complete response returned by Jev.
#[derive(Debug, Clone, Deserialize)]
pub struct JevResponse {
    pub model: String,
    #[serde(default)]
    pub usage: JevUsage,
    pub answers: BTreeMap<String, JevAnswer>,
}

/// Blocking HTTP client for Jev classifier evaluation.
pub struct JevClient {
    endpoint_url: String,
    api_key: String,
    agent: ureq::Agent,
}

impl fmt::Debug for JevClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JevClient").field("endpoint_url", &self.endpoint_url).field("api_key", &"[REDACTED]").finish()
    }
}

impl JevClient {
    /// Creates a Jev client targeting the production Typesafe API endpoint.
    #[must_use]
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_endpoint_url(DEFAULT_JEV_URL, api_key)
    }

    /// Creates a Jev client targeting a custom endpoint URL (such as a local test server).
    #[must_use]
    pub fn with_endpoint_url(endpoint_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let config =
            ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(REQUEST_TIMEOUT)).build();
        Self { endpoint_url: endpoint_url.into(), api_key: api_key.into(), agent: config.into() }
    }

    /// Submits `state` and `questions` to Jev under `model` and parses the classifier probabilities.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] on transport failures or [`Error::Jev`] on non-200 responses or invalid JSON.
    pub fn evaluate(
        &self,
        model: &str,
        state: serde_json::Value,
        questions: &BTreeMap<String, JevQuestion>,
    ) -> Result<JevResponse> {
        let payload = JevRequest { model, state, questions };
        let mut response = self
            .agent
            .post(&self.endpoint_url)
            .header("Authorization", &format!("Bearer {}", self.api_key))
            .header("Content-Type", "application/json")
            .send_json(&payload)?;

        let status = response.status().as_u16();
        if status != 200 {
            let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            return Err(Error::Jev(format!("Jev answered HTTP {status}: {body}")));
        }

        response
            .body_mut()
            .read_json::<JevResponse>()
            .map_err(|err| Error::Jev(format!("invalid Jev JSON response: {err}")))
    }
}
