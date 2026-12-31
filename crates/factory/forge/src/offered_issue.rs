//! Reads the choices of a pickup filter from a tracker's open issues.

use std::collections::BTreeSet;

use egregore_contracts::pickup::PickupChoices;
use egregore_factory_rules::error::{Error, Result};

/// What one open issue offers a pickup filter.
pub(crate) struct OfferedIssue {
    pub(crate) labels: Vec<String>,
    /// Who opened the issue, as `[pickup] creator` names them. `None` for an account that is gone.
    pub(crate) creator: Option<String>,
}

/// Returns the choices that `issues`, all the open ones, and `statuses` give.
pub(crate) fn choices(issues: impl IntoIterator<Item = OfferedIssue>, statuses: Vec<String>) -> Result<PickupChoices> {
    let (mut open, mut labels, mut creators) = (0, BTreeSet::new(), BTreeSet::new());
    for issue in issues {
        open += 1;
        labels.extend(issue.labels);
        creators.extend(issue.creator);
    }
    Ok(PickupChoices {
        open: issue_count(open)?,
        labels: labels.into_iter().collect(),
        creators: creators.into_iter().collect(),
        statuses,
    })
}

/// Returns the number of issues in a listing of length `len`.
pub(crate) fn issue_count(len: usize) -> Result<u32> {
    u32::try_from(len)
        .map_err(|_out_of_range| Error::Tracker(format!("the tracker listed {len} issues, too many to count")))
}
