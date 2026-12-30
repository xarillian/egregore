//! What the operator did on the board that the daemon holds so that it can be undone.

use egregore_contracts::error::{Error, Result};
use serde::{Deserialize, Serialize};

use crate::attachment::VerdictKind;
use crate::ids::{AttachmentId, MessageId, ThreadId};
use crate::persisted::persisted_enum;
use crate::reaction::{ReactionKind, ReactionTarget};
use crate::reminder::RemindWhen;

/// One change the operator asked the board for. It names no author: the daemon writes it as the operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HeldAction {
    Reply {
        thread_id: ThreadId,
        parent_message_id: Option<MessageId>,
        body: String,
    },
    Verdict {
        attachment_id: AttachmentId,
        verdict: VerdictKind,
        choice: Option<String>,
        note: String,
    },
    /// Saves `body` as the next revision of an attached spec, and records a `revise` verdict.
    Revision {
        attachment_id: AttachmentId,
        body: String,
        note: String,
    },
    Reaction {
        target: ReactionTarget,
        reaction: ReactionKind,
    },
    Reminder {
        thread_id: ThreadId,
        when: RemindWhen,
    },
}

impl HeldAction {
    /// Returns the word for what the action does: `reply`, a verdict, `revise`, a reaction, or `reminder`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Reply { .. } => "reply",
            Self::Verdict { verdict, .. } => verdict.as_str(),
            Self::Revision { .. } => VerdictKind::Revise.as_str(),
            Self::Reaction { reaction, .. } => reaction.as_str(),
            Self::Reminder { .. } => "reminder",
        }
    }

    /// Returns the attachment the action answers.
    #[must_use]
    pub const fn attachment_id(&self) -> Option<&AttachmentId> {
        match self {
            Self::Verdict { attachment_id, .. } | Self::Revision { attachment_id, .. } => Some(attachment_id),
            Self::Reply { .. } | Self::Reaction { .. } | Self::Reminder { .. } => None,
        }
    }

    /// Returns the option a `choice` verdict picked, or when a reminder brings its thread back.
    #[must_use]
    pub fn choice(&self) -> Option<&str> {
        match self {
            Self::Verdict { choice, .. } => choice.as_deref(),
            Self::Reminder { when, .. } => Some(when.as_str()),
            Self::Reply { .. } | Self::Revision { .. } | Self::Reaction { .. } => None,
        }
    }

    /// Returns what the operator wrote: the reply, the revised spec, or the verdict's note.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::Reply { body, .. } | Self::Revision { body, .. } => body,
            Self::Verdict { note, .. } => note,
            Self::Reaction { .. } | Self::Reminder { .. } => "",
        }
    }

    /// Encodes the action as the store and the wire carry it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the action does not encode.
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|err| Error::Validation(format!("failed to encode held action: {err}")))
    }

    /// Decodes what [`Self::to_json`] wrote.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` is not an action.
    pub fn from_json(raw: &str) -> Result<Self> {
        serde_json::from_str(raw).map_err(|err| Error::Validation(format!("invalid held action JSON: {err}")))
    }
}

persisted_enum! {
    /// Where a held answer stands.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum HeldState: "held answer state" {
        /// The board does not have it yet.
        Waiting = "waiting",
        /// A reaction or a reminder the board already has, which the operator can still undo.
        Applied = "applied",
        /// The board does not have it, and nothing adds it unless the operator sends it again.
        NotApplied = "not_applied",
    }
}

/// One action the daemon holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldAnswer {
    pub id: u64,
    pub thread_id: ThreadId,
    pub thread_title: String,
    pub action: HeldAction,
    pub state: HeldState,
    /// Why the board does not have it. Blank unless `state` is [`HeldState::NotApplied`].
    pub reason: String,
    /// When the undo time ends, in milliseconds since the epoch.
    pub undo_until_ms: u64,
    /// The full undo time, in milliseconds.
    pub undo_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::HeldAction;
    use crate::attachment::VerdictKind;
    use crate::ids::{AttachmentId, ThreadId};
    use crate::reaction::{ReactionKind, ReactionTarget};
    use crate::reminder::RemindWhen;

    #[test]
    fn each_kind_of_action_has_a_name_and_only_a_choice_verdict_and_a_reminder_have_a_choice() {
        // Setup
        let thread_id = ThreadId::parse("thr-1").expect("thread id");
        let attachment_id = AttachmentId::parse("att-1").expect("attachment id");
        let verdict = |verdict, choice: Option<&str>| HeldAction::Verdict {
            attachment_id: attachment_id.clone(),
            verdict,
            choice: choice.map(str::to_owned),
            note: String::new(),
        };
        let actions = [
            HeldAction::Reply { thread_id: thread_id.clone(), parent_message_id: None, body: "Yes".to_owned() },
            verdict(VerdictKind::Approve, None),
            verdict(VerdictKind::Choice, Some("forks")),
            HeldAction::Revision {
                attachment_id: attachment_id.clone(),
                body: "# Spec".to_owned(),
                note: String::new(),
            },
            HeldAction::Reaction { target: ReactionTarget::Thread(thread_id.clone()), reaction: ReactionKind::Pin },
            HeldAction::Reminder { thread_id, when: RemindWhen::TomorrowMorning },
        ];

        // Execute
        let described = actions.each_ref().map(|action| (action.name(), action.choice()));

        // Assert
        assert_eq!(
            described,
            [
                ("reply", None),
                ("approve", None),
                ("choice", Some("forks")),
                ("revise", None),
                ("pin", None),
                ("reminder", Some("tomorrow_morning")),
            ]
        );
    }

    #[test]
    fn only_a_verdict_and_a_revision_name_an_attachment_and_a_reaction_and_a_reminder_have_no_text() {
        // Setup
        let thread_id = ThreadId::parse("thr-1").expect("thread id");
        let attachment_id = AttachmentId::parse("att-1").expect("attachment id");
        let actions = [
            HeldAction::Reply { thread_id: thread_id.clone(), parent_message_id: None, body: "Yes".to_owned() },
            HeldAction::Verdict {
                attachment_id: attachment_id.clone(),
                verdict: VerdictKind::Refuse,
                choice: None,
                note: "Too broad".to_owned(),
            },
            HeldAction::Revision {
                attachment_id: attachment_id.clone(),
                body: "# Spec".to_owned(),
                note: "Shorter".to_owned(),
            },
            HeldAction::Reaction { target: ReactionTarget::Thread(thread_id.clone()), reaction: ReactionKind::Pin },
            HeldAction::Reminder { thread_id, when: RemindWhen::InAnHour },
        ];

        // Execute
        let described = actions.each_ref().map(|action| (action.attachment_id(), action.text()));

        // Assert
        let attachment = Some(&attachment_id);
        assert_eq!(
            described,
            [(None, "Yes"), (attachment, "Too broad"), (attachment, "# Spec"), (None, ""), (None, "")]
        );
    }
}
