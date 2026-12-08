//! Issue and pull request triage workflows.

use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{LedgerStore, TriageVerdictRecord};

pub mod issue;
pub mod label_gate;
pub mod review;

pub(super) struct VerdictRecord<'a> {
    pub(super) kind: &'a str,
    pub(super) repo: &'a str,
    pub(super) target_number: u64,
    pub(super) head_sha: Option<&'a str>,
    pub(super) verdict: &'a str,
    pub(super) reasons: &'a [String],
    pub(super) classifiers: &'a [String],
}

pub(super) fn record_verdict(ledger: Option<&dyn LedgerStore>, entry: &VerdictRecord<'_>) -> Result<()> {
    let Some(ledger) = ledger else {
        return Ok(());
    };
    let reasons_json =
        serde_json::to_string(entry.reasons).map_err(|err| Error::Database(format!("JSON error: {err}")))?;
    let classifiers_json =
        serde_json::to_string(entry.classifiers).map_err(|err| Error::Database(format!("JSON error: {err}")))?;

    ledger.record_triage_verdict(&TriageVerdictRecord {
        kind: entry.kind.to_owned(),
        repo: entry.repo.to_owned(),
        target_number: entry.target_number,
        head_sha: entry.head_sha.map(str::to_owned),
        verdict: entry.verdict.to_owned(),
        reasons_json,
        classifiers_json,
    })
}
