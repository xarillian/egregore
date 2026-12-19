//! In-memory [`SpecStore`] test double for integration tests.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{IssueId, NewStoredSpec, RepoId, SpecReviewOutcome, SpecStore, StoredSpec};

/// Thread-safe in-memory [`SpecStore`] tracking spec revisions and review verdicts.
#[derive(Debug, Default)]
pub(crate) struct MemorySpecStore {
    specs: Mutex<Vec<StoredSpec>>,
    verdicts: Mutex<BTreeMap<(RepoId, IssueId, u64), SpecReviewOutcome>>,
}

/// Returns a shared empty [`MemorySpecStore`] for integration tests that do not exercise spec storage.
pub(crate) fn empty_specs() -> &'static MemorySpecStore {
    static STORE: OnceLock<MemorySpecStore> = OnceLock::new();
    STORE.get_or_init(MemorySpecStore::new)
}

impl MemorySpecStore {
    /// Creates an empty in-memory spec store.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }
}

impl SpecStore for MemorySpecStore {
    fn save_spec(&self, spec: &NewStoredSpec) -> Result<StoredSpec> {
        let mut guard = self.specs.lock().map_err(|e| Error::Database(e.to_string()))?;
        let next_rev = guard
            .iter()
            .filter(|s| s.repo == spec.repo && s.issue == spec.issue && s.episode == spec.episode)
            .map(|s| s.revision)
            .max()
            .unwrap_or(0)
            + 1;
        let stored = StoredSpec {
            id: format!("spec-{}", guard.len() + 1),
            repo: spec.repo.clone(),
            issue: spec.issue.clone(),
            episode: spec.episode,
            revision: next_rev,
            commit_sha: spec.commit_sha.clone(),
            author_id: spec.author_id.clone(),
            body: spec.body.clone(),
            created_at: spec.created_at,
        };
        guard.push(stored.clone());
        Ok(stored)
    }

    fn latest_spec(&self, repo: &RepoId, issue: &IssueId, episode: Option<u64>) -> Result<Option<StoredSpec>> {
        let guard = self.specs.lock().map_err(|e| Error::Database(e.to_string()))?;
        Ok(guard
            .iter()
            .filter(|s| s.repo == *repo && s.issue == *issue && episode.is_none_or(|ep| s.episode == ep))
            .max_by_key(|s| (s.episode, s.revision))
            .cloned())
    }

    fn spec_submitted(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        Ok(self.latest_spec(repo, issue, Some(episode))?.is_some())
    }

    fn post_spec_draft(&self, _spec: &StoredSpec, _title: &str) -> Result<()> {
        Ok(())
    }

    fn record_spec_verdict(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        episode: u64,
        outcome: SpecReviewOutcome,
        _reviewed_at: u64,
    ) -> Result<()> {
        let mut guard = self.verdicts.lock().map_err(|e| Error::Database(e.to_string()))?;
        guard.insert((repo.clone(), issue.clone(), episode), outcome);
        Ok(())
    }

    fn spec_reviewed(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool> {
        let guard = self.verdicts.lock().map_err(|e| Error::Database(e.to_string()))?;
        Ok(guard.contains_key(&(repo.clone(), issue.clone(), episode)))
    }
}
