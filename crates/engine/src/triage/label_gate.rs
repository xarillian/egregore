//! Applies the issue stage gate: the maintainer moving an issue to ready skips triage, and an unauthorized move to
//! ready is reverted to the issue's previous stage.

use egregore_domain::config::TrackerKind;
use egregore_domain::error::Result;
use egregore_domain::ports::{IssueId, IssueTracker, Stage};
use egregore_domain::triage::label_gate::{AppliedLabel, StageGate, gate_issue_label};

/// Decides what to do about `applied` on `issue_id` and carries it out through `tracker`.
///
/// # Errors
///
/// Returns an error if the tracker cannot read or update the issue's stage or comment on it.
pub fn gate_applied_label(
    tracker: &dyn IssueTracker,
    tracker_kind: TrackerKind,
    issue_id: &IssueId,
    applied: AppliedLabel<'_>,
) -> Result<StageGate> {
    let initial = gate_issue_label(applied, None, tracker_kind);
    match initial {
        StageGate::Allow => Ok(StageGate::Allow),
        StageGate::AllowMaintainerSkip => {
            let _transition = tracker.set_stage(issue_id, Stage::Ready)?;
            Ok(StageGate::AllowMaintainerSkip)
        }
        StageGate::Revert { .. } => {
            let previous = tracker.stage(issue_id)?.previous_stage;
            let gate = gate_issue_label(applied, previous, tracker_kind);
            if let StageGate::Revert { target, ref note } = gate {
                let _transition = tracker.revert_stage(issue_id, target, note)?;
            }
            Ok(gate)
        }
    }
}
