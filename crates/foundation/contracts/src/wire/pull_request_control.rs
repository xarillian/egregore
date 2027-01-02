//! Conversions between the [`crate::pull_request_control`] types and the generated `factory_capnp` builders and readers.

use crate::error::Result;
use crate::factory_capnp as fc;
use crate::pull_request_control::{PullRequestAction, PullRequestChangeState, RecentPullRequestChange};
use crate::wire::read_text;

impl From<PullRequestAction> for fc::PullRequestAction {
    fn from(action: PullRequestAction) -> Self {
        match action {
            PullRequestAction::Approve => Self::Approve,
            PullRequestAction::SendBack => Self::SendBack,
        }
    }
}

impl From<fc::PullRequestAction> for PullRequestAction {
    fn from(action: fc::PullRequestAction) -> Self {
        match action {
            fc::PullRequestAction::Approve => Self::Approve,
            fc::PullRequestAction::SendBack => Self::SendBack,
        }
    }
}

/// Writes `change` into `builder`.
pub fn write_pull_request_change(
    mut builder: fc::recent_pull_request_change::Builder<'_>,
    change: &RecentPullRequestChange,
) {
    builder.set_id(change.id);
    builder.set_work(&change.work);
    builder.set_project(&change.project);
    builder.set_pull_request(&change.pull_request);
    if let Some(issue) = &change.issue {
        builder.set_has_issue(true);
        builder.set_issue(issue);
    }
    builder.set_action(change.action.into());
    builder.set_undo_until_ms(change.undo_until_ms);
    builder.set_undo_ms(change.undo_ms);
    let (state, reason) = match &change.state {
        PullRequestChangeState::Waiting => (fc::PullRequestChangeState::Waiting, ""),
        PullRequestChangeState::Applying => (fc::PullRequestChangeState::Applying, ""),
        PullRequestChangeState::Applied => (fc::PullRequestChangeState::Applied, ""),
        PullRequestChangeState::NotApplied { reason } => (fc::PullRequestChangeState::NotApplied, reason.as_str()),
    };
    builder.set_state(state);
    builder.set_reason(reason);
}

/// Reads a [`RecentPullRequestChange`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable or holds a value outside the schema.
pub fn read_pull_request_change(reader: fc::recent_pull_request_change::Reader<'_>) -> Result<RecentPullRequestChange> {
    Ok(RecentPullRequestChange {
        id: reader.get_id(),
        work: read_text(reader.get_work())?,
        project: read_text(reader.get_project())?,
        pull_request: read_text(reader.get_pull_request())?,
        issue: if reader.get_has_issue() { Some(read_text(reader.get_issue())?) } else { None },
        action: reader.get_action()?.into(),
        undo_until_ms: reader.get_undo_until_ms(),
        undo_ms: reader.get_undo_ms(),
        state: match reader.get_state()? {
            fc::PullRequestChangeState::Waiting => PullRequestChangeState::Waiting,
            fc::PullRequestChangeState::Applying => PullRequestChangeState::Applying,
            fc::PullRequestChangeState::Applied => PullRequestChangeState::Applied,
            fc::PullRequestChangeState::NotApplied => {
                PullRequestChangeState::NotApplied { reason: read_text(reader.get_reason())? }
            }
        },
    })
}

#[cfg(test)]
mod properties {
    use proptest::option;
    use proptest::prelude::*;
    use proptest::sample::select;

    use super::*;

    fn state() -> impl Strategy<Value = PullRequestChangeState> {
        prop_oneof![
            Just(PullRequestChangeState::Waiting),
            Just(PullRequestChangeState::Applying),
            Just(PullRequestChangeState::Applied),
            any::<String>().prop_map(|reason| PullRequestChangeState::NotApplied { reason }),
        ]
    }

    fn change() -> impl Strategy<Value = RecentPullRequestChange> {
        let texts = (any::<[String; 3]>(), option::of(any::<String>()));
        (texts, any::<(u64, u64, u64)>(), select(PullRequestAction::ALL.to_vec()), state()).prop_map(
            |(([work, project, pull_request], issue), (id, undo_until_ms, undo_ms), action, state)| {
                RecentPullRequestChange {
                    id,
                    work,
                    project,
                    pull_request,
                    issue,
                    action,
                    undo_until_ms,
                    undo_ms,
                    state,
                }
            },
        )
    }

    proptest! {
        #[test]
        fn a_change_of_a_pull_request_survives_the_wire(sent in change()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_pull_request_change(message.init_root(), &sent);
            let received = read_pull_request_change(message.get_root_as_reader().expect("root")).expect("change");

            // Assert
            prop_assert_eq!(received, sent);
        }
    }
}
