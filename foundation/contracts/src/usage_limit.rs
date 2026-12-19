//! Harness usage-limit notice parsed from a resting agent terminal screen.

/// A harness usage-limit notice on a resting agent's screen, and when the harness resumes, if the screen says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimit {
    /// The notice line as the screen shows it, trimmed.
    pub notice: String,
    /// When the limit resets (Unix epoch seconds), or `None` when the screen shows no reset time.
    pub resets_at: Option<u64>,
}
