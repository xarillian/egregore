//! Applies the issue label gate: the maintainer's `egregore:bypass` skips issue triage, and labels anyone else applies to
//! skip it come back off.

use egregore_domain::error::Result;
use egregore_domain::ports::{IssueId, IssueTracker};
use egregore_domain::triage::label_gate::{AppliedLabel, LabelGate, gate_issue_label};

/// Decides what to do about `applied` on `issue_id` and carries it out through `tracker`.
///
/// # Errors
///
/// Returns an error if the tracker cannot change the issue's labels or comment on it.
pub fn gate_applied_label(
    tracker: &dyn IssueTracker,
    issue_id: &IssueId,
    applied: AppliedLabel<'_>,
) -> Result<LabelGate> {
    let gate = gate_issue_label(applied);
    match &gate {
        LabelGate::SkipTriage { note } => tracker.skip_triage(issue_id, note)?,
        LabelGate::Refuse { note } => tracker.refuse_label(issue_id, applied.label, note)?,
        LabelGate::Allow => {}
    }
    Ok(gate)
}
