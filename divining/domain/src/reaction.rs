//! Thread and message reactions backed by mutually exclusive foreign keys in SQLite.

use egregore_contracts::error::{Error, Result};
use serde::{Deserialize, Serialize};

use crate::ids::{MessageId, ThreadId};

/// Kind of reaction an actor applies to a thread or message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReactionKind {
    Upvote,
    Downvote,
    Pin,
    Bookmark,
    Dismiss,
    Snooze,
}

impl ReactionKind {
    /// Returns the persisted lowercase name for this reaction kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Upvote => "upvote",
            Self::Downvote => "downvote",
            Self::Pin => "pin",
            Self::Bookmark => "bookmark",
            Self::Dismiss => "dismiss",
            Self::Snooze => "snooze",
        }
    }

    /// Parses a persisted reaction kind.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not match a known reaction kind.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "upvote" => Ok(Self::Upvote),
            "downvote" => Ok(Self::Downvote),
            "pin" => Ok(Self::Pin),
            "bookmark" => Ok(Self::Bookmark),
            "dismiss" => Ok(Self::Dismiss),
            "snooze" => Ok(Self::Snooze),
            other => Err(Error::Validation(format!("unknown reaction kind `{other}`"))),
        }
    }
}

/// Target of a reaction: either a thread or a message, never both.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ReactionTarget {
    Thread(ThreadId),
    Message(MessageId),
}

impl ReactionTarget {
    /// Returns the persisted `target_kind` discriminator string.
    #[must_use]
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Thread(_) => "thread",
            Self::Message(_) => "message",
        }
    }
}

/// Stored reaction record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaction {
    pub id: i64,
    pub target: ReactionTarget,
    pub actor_id: String,
    pub kind: ReactionKind,
    pub created_at: u64,
}

#[cfg(test)]
mod tests {
    use super::ReactionKind;

    #[test]
    fn reaction_kind_round_trips_and_rejects_unknown() {
        // Setup
        let kinds = [
            ReactionKind::Upvote,
            ReactionKind::Downvote,
            ReactionKind::Pin,
            ReactionKind::Bookmark,
            ReactionKind::Dismiss,
            ReactionKind::Snooze,
        ];

        // Execute / Assert
        for kind in kinds {
            assert_eq!(ReactionKind::parse(kind.as_str()).expect("kind"), kind);
        }
        assert!(ReactionKind::parse("heart").is_err());
    }
}
