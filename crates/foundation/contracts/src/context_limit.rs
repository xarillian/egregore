//! The context token limit that a launch takes, from a `context_limit` key in the machine config or the default.

use std::ops::RangeInclusive;

use crate::error::{Error, Result};

/// Context tokens a launch is limited to when no `context_limit` key reaches it.
///
/// The maintainer chose 400,000 tokens on 2026-12-17.
pub const DEFAULT_CONTEXT_LIMIT: u64 = 400_000;

/// Context limit of one launch. Only a limit that the machine config writes can be refused.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ContextLimit {
    /// No `context_limit` key reaches the launch, so it takes [`DEFAULT_CONTEXT_LIMIT`].
    #[default]
    Default,
    /// The machine config's `key` set `tokens`.
    Set { tokens: u64, key: String },
}

impl ContextLimit {
    /// Returns the limit in context tokens.
    #[must_use]
    pub const fn tokens(&self) -> u64 {
        match self {
            Self::Default => DEFAULT_CONTEXT_LIMIT,
            Self::Set { tokens, .. } => *tokens,
        }
    }

    /// Refuses a written limit outside `accepted`, the range that the harness and model in `launch` take. The default
    /// is never refused.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] naming the key, `launch`, and the range.
    pub fn require_within(&self, launch: &str, accepted: RangeInclusive<u64>) -> Result<()> {
        let Self::Set { tokens, key } = self else {
            return Ok(());
        };
        if accepted.contains(tokens) {
            return Ok(());
        }
        Err(Error::Config(format!(
            "{key} is {tokens}, but {launch} accepts {} to {} context tokens. Change it, or set context_limit in that \
             range on the [[role_slots]] entry that runs {launch}",
            accepted.start(),
            accepted.end()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::{ContextLimit, DEFAULT_CONTEXT_LIMIT};

    #[test]
    fn only_a_written_limit_outside_the_accepted_range_is_refused() {
        // Setup: the limit, its tokens, and whether 100,000 to 200,000 refuses it.
        let written = |tokens| ContextLimit::Set { tokens, key: "harnesses.claude.context_limit".to_owned() };
        let cases = [
            (ContextLimit::Default, DEFAULT_CONTEXT_LIMIT, None),
            (written(150_000), 150_000, None),
            (written(200_001), 200_001, Some("harnesses.claude.context_limit is 200001, but opus on claude")),
        ];

        for (limit, tokens, expected) in cases {
            // Execute
            let refusal = limit.require_within("opus on claude", 100_000..=200_000).err().map(|err| err.to_string());

            // Assert
            assert_eq!(limit.tokens(), tokens);
            assert_eq!(refusal.is_some(), expected.is_some(), "{limit:?}: {refusal:?}");
            assert!(refusal.zip(expected).is_none_or(|(refusal, start)| refusal.contains(start)), "{limit:?}");
        }
    }
}
