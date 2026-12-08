//! The daemon's claims on issues, as agent-facing commands read them from the ledger.

use egregore_domain::daemon::effect::{CLAIM, issue_subject};
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{IssueId, LedgerStore, RepoId};

/// Returns the issue's current claim episode, counting from 0 for the daemon's first claim.
///
/// # Errors
///
/// Returns [`Error::Validation`] for an issue the daemon never claimed, and any ledger failure.
pub(crate) fn current_episode(ledger: &dyn LedgerStore, repo: &RepoId, issue: &IssueId) -> Result<u64> {
    let claims = ledger.count_effects(CLAIM, &issue_subject(repo, issue))?;
    claims.checked_sub(1).ok_or_else(|| {
        Error::Validation(format!(
            "{repo} {issue} has no claim in this ledger; only an issue the daemon claimed takes this command"
        ))
    })
}
