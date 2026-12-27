//! The daemon's claims on issues, as the ledger records them.

use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind, episode_key, issue_subject};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{IssueId, LedgerStore, RepoId};

/// Returns the issue's current claim episode, counting from 0 for the daemon's first claim, or `None` when the
/// daemon never claimed it.
///
/// # Errors
///
/// Returns any ledger failure.
pub(crate) fn claim_episode(ledger: &dyn LedgerStore, repo: &RepoId, issue: &IssueId) -> Result<Option<u64>> {
    Ok(ledger.count_effects(EffectKind::Claim, &issue_subject(repo, issue))?.checked_sub(1))
}

/// Returns the key recording that the tracker refused to release `issue` from its stopped agent. A later claim changes
/// the key, so the refusal applies to this claim only.
///
/// # Errors
///
/// Returns any ledger failure.
pub(crate) fn stalled_claim_key(ledger: &dyn LedgerStore, repo: &RepoId, issue: &IssueId) -> Result<EffectKey> {
    let claims = ledger.count_effects(EffectKind::Claim, &issue_subject(repo, issue))?;
    Ok(episode_key(EffectKind::StalledClaim, repo, issue, claims))
}

/// Returns the issue's current claim episode for an agent-facing command, which only a claimed issue takes.
///
/// # Errors
///
/// Returns [`Error::Validation`] for an issue the daemon never claimed, and any ledger failure.
pub(crate) fn current_episode(ledger: &dyn LedgerStore, repo: &RepoId, issue: &IssueId) -> Result<u64> {
    claim_episode(ledger, repo, issue)?.ok_or_else(|| {
        Error::Validation(format!(
            "{repo} {issue} has no claim in this ledger; only an issue the daemon claimed takes this command"
        ))
    })
}
