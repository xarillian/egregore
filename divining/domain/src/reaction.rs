//! Thread and message reactions backed by mutually exclusive foreign keys in SQLite.

use serde::{Deserialize, Serialize};

use crate::ids::{MessageId, ThreadId};
use crate::persisted::persisted_enum;

persisted_enum! {
    /// Kind of reaction an actor applies to a thread or message.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ReactionKind: "reaction kind" {
        Upvote = "upvote",
        Downvote = "downvote",
        Pin = "pin",
        Bookmark = "bookmark",
        Dismiss = "dismiss",
        Snooze = "snooze",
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
