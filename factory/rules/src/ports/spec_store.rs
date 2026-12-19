//! Port trait for versioned factory issue specs stored in `divining` (`egregore.db`).

use crate::error::Result;
use crate::ports::{IssueId, RepoId, SpecReviewOutcome};

/// Stored revision of a factory issue spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSpec {
    pub id: String,
    pub repo: RepoId,
    pub issue: IssueId,
    pub episode: u64,
    pub revision: u32,
    pub commit_sha: String,
    pub author_id: String,
    pub body: String,
    pub created_at: u64,
}

/// New revision input persisted via [`SpecStore::save_spec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewStoredSpec {
    pub repo: RepoId,
    pub issue: IssueId,
    pub episode: u64,
    pub commit_sha: String,
    pub author_id: String,
    pub body: String,
    pub created_at: u64,
}

/// Storage port for factory issue specs and their `divining` review verdicts.
pub trait SpecStore: Send + Sync {
    /// Saves a new revision of a factory issue spec.
    ///
    /// # Errors
    ///
    /// Returns validation or database errors.
    fn save_spec(&self, spec: &NewStoredSpec) -> Result<StoredSpec>;

    /// Loads the latest spec revision for `(repo, issue)`, optionally scoped to `episode`.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    fn latest_spec(&self, repo: &RepoId, issue: &IssueId, episode: Option<u64>) -> Result<Option<StoredSpec>>;

    /// Reports whether any spec revision exists for `(repo, issue, episode)`.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    fn spec_submitted(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool>;

    /// Posts a `spec_draft` thread onto the `divining` board for `spec`.
    ///
    /// # Errors
    ///
    /// Returns validation or database errors.
    fn post_spec_draft(&self, spec: &StoredSpec, title: &str) -> Result<()>;

    /// Records a review verdict for `(repo, issue, episode)`.
    ///
    /// # Errors
    ///
    /// Returns validation or database errors.
    fn record_spec_verdict(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        episode: u64,
        outcome: SpecReviewOutcome,
        reviewed_at: u64,
    ) -> Result<()>;

    /// Reports whether `(repo, issue, episode)` has a recorded review verdict.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    fn spec_reviewed(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool>;
}
