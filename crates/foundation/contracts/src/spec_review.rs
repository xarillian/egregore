//! Where a submitted spec's review stands, which `divining` stores and `factory` acts on.

use crate::error::{Error, Result};

/// Decision that settles a spec revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecVerdict {
    Approved,
    Denied,
}

impl SpecVerdict {
    /// Returns the persisted string representation of this verdict.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
        }
    }

    /// Parses a persisted verdict.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] if `raw` is not a known verdict.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "approved" => Ok(Self::Approved),
            "denied" => Ok(Self::Denied),
            other => Err(Error::Database(format!("unknown spec verdict `{other}`"))),
        }
    }
}

/// Verdict on one spec revision, with who gave it and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecRuling {
    pub verdict: SpecVerdict,
    pub by: String,
    /// Why the spec was denied, or a note on an approval. May be empty for an approval.
    pub reason: String,
    /// When it was given (Unix epoch seconds).
    pub at: u64,
}

/// Where the review of a spec revision stands. A revision waits until someone rules on it, however long that takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecReview {
    WithAeon,
    /// The revision is on the board, and only the operator's verdict there settles it.
    WithOperator,
    Ruled(SpecRuling),
}

#[cfg(test)]
mod tests {
    use super::SpecVerdict;

    #[test]
    fn a_verdict_reads_back_from_the_word_it_is_stored_as() {
        // Setup
        let verdicts = [SpecVerdict::Approved, SpecVerdict::Denied];

        // Execute
        let read = verdicts.map(|verdict| SpecVerdict::parse(verdict.as_str()).ok());

        // Assert
        assert_eq!(read, verdicts.map(Some));
        assert!(SpecVerdict::parse("pending").is_err());
    }
}
