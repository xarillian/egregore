//! Conversions between the [`crate::issue_control`] types and the generated `factory_capnp` builders and readers.

use crate::error::Result;
use crate::factory_capnp as fc;
use crate::issue_control::{IssueActionKind, IssueChangeState, IssueOutsideQueue, RecentIssueChange};
use crate::wire::read_text;

impl From<IssueActionKind> for fc::IssueActionKind {
    fn from(action: IssueActionKind) -> Self {
        match action {
            IssueActionKind::Start => Self::Start,
            IssueActionKind::Pause => Self::Pause,
            IssueActionKind::Resume => Self::Resume,
            IssueActionKind::Hold => Self::Hold,
            IssueActionKind::Release => Self::Release,
            IssueActionKind::AddToQueue => Self::AddToQueue,
            IssueActionKind::RemoveFromQueue => Self::RemoveFromQueue,
            IssueActionKind::BringBack => Self::BringBack,
        }
    }
}

impl From<fc::IssueActionKind> for IssueActionKind {
    fn from(action: fc::IssueActionKind) -> Self {
        match action {
            fc::IssueActionKind::Start => Self::Start,
            fc::IssueActionKind::Pause => Self::Pause,
            fc::IssueActionKind::Resume => Self::Resume,
            fc::IssueActionKind::Hold => Self::Hold,
            fc::IssueActionKind::Release => Self::Release,
            fc::IssueActionKind::AddToQueue => Self::AddToQueue,
            fc::IssueActionKind::RemoveFromQueue => Self::RemoveFromQueue,
            fc::IssueActionKind::BringBack => Self::BringBack,
        }
    }
}

/// Writes `change` into `builder`.
pub fn write_issue_change(mut builder: fc::recent_issue_change::Builder<'_>, change: &RecentIssueChange) {
    builder.set_id(change.id);
    builder.set_work(&change.work);
    builder.set_project(&change.project);
    builder.set_issue(&change.issue);
    builder.set_action(change.action.into());
    builder.set_undo_until_ms(change.undo_until_ms);
    builder.set_undo_ms(change.undo_ms);
    builder.set_state(match change.state {
        IssueChangeState::Waiting => fc::IssueChangeState::Waiting,
        IssueChangeState::Applied => fc::IssueChangeState::Applied,
        IssueChangeState::NotApplied => fc::IssueChangeState::NotApplied,
    });
}

/// Reads a [`RecentIssueChange`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable or holds a value outside the schema.
pub fn read_issue_change(reader: fc::recent_issue_change::Reader<'_>) -> Result<RecentIssueChange> {
    Ok(RecentIssueChange {
        id: reader.get_id(),
        work: read_text(reader.get_work())?,
        project: read_text(reader.get_project())?,
        issue: read_text(reader.get_issue())?,
        action: reader.get_action()?.into(),
        undo_until_ms: reader.get_undo_until_ms(),
        undo_ms: reader.get_undo_ms(),
        state: match reader.get_state()? {
            fc::IssueChangeState::Waiting => IssueChangeState::Waiting,
            fc::IssueChangeState::Applied => IssueChangeState::Applied,
            fc::IssueChangeState::NotApplied => IssueChangeState::NotApplied,
        },
    })
}

/// Writes `issue` into `builder`.
pub fn write_issue_outside_queue(mut builder: fc::issue_outside_queue::Builder<'_>, issue: &IssueOutsideQueue) {
    builder.set_id(&issue.id);
    builder.set_project(&issue.project);
    builder.set_issue(&issue.issue);
    builder.set_title(&issue.title);
    builder.set_is_removed(issue.is_removed);
}

/// Reads an [`IssueOutsideQueue`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable.
pub fn read_issue_outside_queue(reader: fc::issue_outside_queue::Reader<'_>) -> Result<IssueOutsideQueue> {
    Ok(IssueOutsideQueue {
        id: read_text(reader.get_id())?,
        project: read_text(reader.get_project())?,
        issue: read_text(reader.get_issue())?,
        title: read_text(reader.get_title())?,
        is_removed: reader.get_is_removed(),
    })
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;
    use proptest::sample::select;

    use super::*;

    fn change() -> impl Strategy<Value = RecentIssueChange> {
        let states = vec![IssueChangeState::Waiting, IssueChangeState::Applied, IssueChangeState::NotApplied];
        (any::<[String; 3]>(), any::<(u64, u64, u64)>(), select(IssueActionKind::ALL.to_vec()), select(states))
            .prop_map(|([work, project, issue], (id, undo_until_ms, undo_ms), action, state)| RecentIssueChange {
                id,
                work,
                project,
                issue,
                action,
                undo_until_ms,
                undo_ms,
                state,
            })
    }

    fn outside() -> impl Strategy<Value = IssueOutsideQueue> {
        (any::<[String; 4]>(), any::<bool>()).prop_map(|([id, project, issue, title], is_removed)| IssueOutsideQueue {
            id,
            project,
            issue,
            title,
            is_removed,
        })
    }

    proptest! {
        #[test]
        fn a_change_of_an_issue_survives_the_wire(sent in change()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_issue_change(message.init_root(), &sent);
            let received = read_issue_change(message.get_root_as_reader().expect("root")).expect("change");

            // Assert
            prop_assert_eq!(received, sent);
        }

        #[test]
        fn an_issue_outside_the_queue_survives_the_wire(sent in outside()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_issue_outside_queue(message.init_root(), &sent);
            let received = read_issue_outside_queue(message.get_root_as_reader().expect("root")).expect("issue");

            // Assert
            prop_assert_eq!(received, sent);
        }
    }
}
