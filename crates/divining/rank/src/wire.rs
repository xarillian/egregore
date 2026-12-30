//! Conversions between [`RankedThread`] and the generated `divining_capnp` builders and readers.

use egregore_contracts::divining_capnp as dc;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::wire::{list_len, read_texts, write_texts};
use egregore_divining_domain::Reminder;
use egregore_divining_domain::wire::{read_summary, write_summary};

use crate::{FlagState, RankedThread};

pub fn write_ranked(mut b: dc::ranked_thread::Builder<'_>, r: &RankedThread) {
    write_summary(b.reborrow().init_summary(), &r.summary);
    b.set_score(r.score);
    b.set_read_at(r.read_at.unwrap_or(0));
    b.set_pinned(r.pinned.is_present());
    b.set_dismissed_at(r.dismissed_at.unwrap_or(0));
    let mut reminder = b.reborrow().init_reminder();
    match r.reminder {
        None => reminder.set_none(()),
        Some(Reminder { due_at: Some(at) }) => reminder.set_due_at(at),
        Some(Reminder { due_at: None }) => reminder.set_when_something_changes(()),
    }
    write_texts(b.init_reasons(list_len(r.reasons.len())), &r.reasons);
}

/// Reads a [`RankedThread`] from `r`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if a field is unreadable, or [`Error::Validation`] if an identifier is invalid.
pub fn read_ranked(r: dc::ranked_thread::Reader<'_>) -> Result<RankedThread> {
    Ok(RankedThread {
        summary: read_summary(r.get_summary()?)?,
        score: r.get_score(),
        reasons: read_texts(r.get_reasons()?)?,
        read_at: Some(r.get_read_at()).filter(|at| *at > 0),
        pinned: FlagState::from(r.get_pinned()),
        dismissed_at: Some(r.get_dismissed_at()).filter(|at| *at > 0),
        reminder: match r.get_reminder().which().map_err(|err| Error::Ipc(err.to_string()))? {
            dc::ranked_thread::reminder::None(()) => None,
            dc::ranked_thread::reminder::DueAt(at) => Some(Reminder { due_at: Some(at) }),
            dc::ranked_thread::reminder::WhenSomethingChanges(()) => Some(Reminder { due_at: None }),
        },
    })
}

#[cfg(test)]
mod properties {
    use egregore_contracts::ids::{BoardId, ThreadId};
    use egregore_divining_domain::{AuthorRole, ThreadStatus, ThreadSummary, Urgency};
    use proptest::prelude::*;

    use super::*;

    fn summary() -> ThreadSummary {
        ThreadSummary {
            id: ThreadId::parse("thr-1").expect("thread id"),
            board_id: BoardId::parse("egregore").expect("board id"),
            author_id: "servitor".to_owned(),
            author_role: AuthorRole::Servitor,
            title: "Title".to_owned(),
            body: "Body".to_owned(),
            status: ThreadStatus::Open,
            urgency: Urgency::Urgent,
            parent_ref: None,
            created_at: 1,
            updated_at: 2,
            last_activity_at: 3,
            reply_count: 4,
            unresolved_attachments: 5,
            tags: vec!["ui".to_owned()],
        }
    }

    proptest! {
        // A time of zero is how the wire says that the operator never read, or did not dismiss, the thread.
        #[test]
        fn a_ranked_thread_survives_the_wire(
            score in -1.0e12..1.0e12,
            reasons in prop::collection::vec(any::<String>(), 0..4),
            read_at in prop::option::of(1..u64::MAX),
            pinned in any::<bool>().prop_map(FlagState::from),
            dismissed_at in prop::option::of(1..u64::MAX),
            reminder in prop::option::of(any::<Option<u64>>().prop_map(|due_at| Reminder { due_at })),
        ) {
            // Setup
            let sent = RankedThread { summary: summary(), score, reasons, read_at, pinned, dismissed_at, reminder };
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_ranked(message.init_root(), &sent);
            let received = read_ranked(message.get_root_as_reader().expect("root")).expect("ranked thread");

            // Assert
            prop_assert_eq!(received, sent);
        }
    }
}
