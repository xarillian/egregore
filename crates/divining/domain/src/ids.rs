//! Identifiers used across the `divining` subsystem.

use std::fmt;

use egregore_contracts::error::{Error, Result};
pub use egregore_contracts::ids::{BoardId, Cursor, MessageId, Seq, ThreadId};
use serde::{Deserialize, Serialize};

/// Identifier for a structured attachment inside a `divining` thread.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AttachmentId(String);

impl AttachmentId {
    /// Parses a non-empty opaque attachment identifier without internal whitespace.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` is empty or contains whitespace.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(Error::Validation("attachment ID must not be empty".to_owned()));
        }
        if trimmed.chars().any(char::is_whitespace) {
            return Err(Error::Validation(format!("attachment ID must not contain whitespace, got `{raw}`")));
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Returns the underlying identifier string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AttachmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for AttachmentId {
    type Error = Error;

    fn try_from(raw: String) -> Result<Self> {
        Self::parse(&raw)
    }
}

impl From<AttachmentId> for String {
    fn from(id: AttachmentId) -> Self {
        id.0
    }
}

#[cfg(test)]
mod tests {
    use super::AttachmentId;

    #[test]
    fn attachment_id_trims_valid_values_and_rejects_empty_or_whitespace() {
        // Setup
        let valid = " att-1 ";
        let invalid = ["", "   ", "att 1", "att\t1"];

        // Execute
        let parsed = AttachmentId::parse(valid).expect("valid attachment id");

        // Assert
        assert_eq!(parsed.as_str(), "att-1");
        assert_eq!(parsed.to_string(), "att-1");
        for raw in invalid {
            assert!(AttachmentId::parse(raw).is_err(), "expected error for `{raw}`");
        }
    }
}
