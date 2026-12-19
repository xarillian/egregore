//! Append-only attention and engagement event types.

use egregore_contracts::error::{Error, Result};
use serde::{Deserialize, Serialize};

use crate::ids::{BoardId, Seq, ThreadId};

/// Kind of maintainer interaction recorded in `attention_log`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngagementKind {
    FeedImpression,
    ScrollSkip,
    DwellSample,
    ThreadOpened,
    ReplySent,
    ReactionSet,
    ThreadDismissed,
    ThreadSnoozed,
}

impl EngagementKind {
    /// Returns the persisted lowercase tag for this engagement event.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FeedImpression => "feed_impression",
            Self::ScrollSkip => "scroll_skip",
            Self::DwellSample => "dwell_sample",
            Self::ThreadOpened => "thread_opened",
            Self::ReplySent => "reply_sent",
            Self::ReactionSet => "reaction_set",
            Self::ThreadDismissed => "thread_dismissed",
            Self::ThreadSnoozed => "thread_snoozed",
        }
    }

    /// Parses a persisted engagement event tag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not match a known engagement event.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "feed_impression" => Ok(Self::FeedImpression),
            "scroll_skip" => Ok(Self::ScrollSkip),
            "dwell_sample" => Ok(Self::DwellSample),
            "thread_opened" => Ok(Self::ThreadOpened),
            "reply_sent" => Ok(Self::ReplySent),
            "reaction_set" => Ok(Self::ReactionSet),
            "thread_dismissed" => Ok(Self::ThreadDismissed),
            "thread_snoozed" => Ok(Self::ThreadSnoozed),
            other => Err(Error::Validation(format!("unknown engagement kind `{other}`"))),
        }
    }

    /// Returns whether this event is high-frequency and eligible for batched writes and retention pruning.
    #[must_use]
    pub const fn is_high_frequency(self) -> bool {
        matches!(self, Self::FeedImpression | Self::ScrollSkip | Self::DwellSample)
    }
}

/// Unsequenced engagement event submitted to the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEngagementEvent {
    pub kind: EngagementKind,
    pub thread_id: Option<ThreadId>,
    pub board_id: Option<BoardId>,
    pub dwell_ms: u64,
    pub metadata_json: String,
    pub created_at: u64,
}

/// Sequenced engagement event read from `attention_log`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngagementEvent {
    pub seq: Seq,
    pub kind: EngagementKind,
    pub thread_id: Option<ThreadId>,
    pub board_id: Option<BoardId>,
    pub dwell_ms: u64,
    pub metadata_json: String,
    pub created_at: u64,
}

#[cfg(test)]
mod tests {
    use super::EngagementKind;

    #[test]
    fn engagement_kind_distinguishes_high_frequency_events() {
        // Setup
        let high = [EngagementKind::FeedImpression, EngagementKind::ScrollSkip, EngagementKind::DwellSample];
        let immediate = [
            EngagementKind::ThreadOpened,
            EngagementKind::ReplySent,
            EngagementKind::ReactionSet,
            EngagementKind::ThreadDismissed,
            EngagementKind::ThreadSnoozed,
        ];

        // Execute / Assert
        for kind in high {
            assert!(kind.is_high_frequency());
            assert_eq!(EngagementKind::parse(kind.as_str()).expect("kind"), kind);
        }
        for kind in immediate {
            assert!(!kind.is_high_frequency());
            assert_eq!(EngagementKind::parse(kind.as_str()).expect("kind"), kind);
        }
        assert!(EngagementKind::parse("hover").is_err());
    }
}
