//! Classifier backend port and classification request/response types.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Question rubric sent to a [`ClassifierBackend`].
#[derive(Debug, Clone, Serialize)]
pub struct ClassifierQuestion {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub instructions: String,
    pub criteria: BTreeMap<String, String>,
}

/// Request sent to a [`ClassifierBackend`].
#[derive(Debug, Clone, Serialize)]
pub struct ClassificationRequest {
    pub state: serde_json::Value,
    pub questions: BTreeMap<String, ClassifierQuestion>,
}

/// Per-question probabilities and top choice returned by a [`ClassifierBackend`].
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ClassifierAnswer {
    pub choice: String,
    pub probabilities: BTreeMap<String, f64>,
}

/// Token accounting returned by a classifier backend (0 when unavailable).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ClassifierUsage {
    #[serde(default)]
    pub input_tokens: u64,
}

/// Complete response returned by a [`ClassifierBackend`].
#[derive(Debug, Clone, Deserialize)]
pub struct ClassificationResponse {
    pub model: String,
    #[serde(default)]
    pub usage: ClassifierUsage,
    pub answers: BTreeMap<String, ClassifierAnswer>,
}

/// Classifier evaluation port implemented by Jev, local CLI harness voting, and local decision models.
pub trait ClassifierBackend {
    /// Returns the name triage feedback gives this classifier, such as `Jev`.
    fn label(&self) -> &str;

    /// Evaluates `request.questions` against `request.state`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Classifier`] or [`crate::error::Error::Http`] on evaluation failure.
    fn evaluate(&self, request: &ClassificationRequest) -> Result<ClassificationResponse>;
}
