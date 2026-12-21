//! Issue and pull request triage workflows.

use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{LedgerStore, TrackerIssue, TriageVerdictRecord};

pub mod issue;
pub mod review;

/// Returns the `issue` object both triages hand the classifiers, the fields their questions may name.
pub(super) fn classified_issue(issue: &TrackerIssue) -> serde_json::Value {
    serde_json::json!({
        "identifier": issue.id.to_string(),
        "title": issue.title,
        "description": issue.body.as_deref().unwrap_or(""),
    })
}

/// Records `record` in `ledger`, when there is one.
pub(super) fn record_verdict(ledger: Option<&dyn LedgerStore>, record: &TriageVerdictRecord) -> Result<()> {
    ledger.map_or(Ok(()), |ledger| ledger.record_triage_verdict(record))
}
