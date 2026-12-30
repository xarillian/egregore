//! Port trait for versioned factory issue specs stored in `divining` (`egregore.db`).

use crate::error::Result;
use crate::ports::{IssueId, RepoId, SpecReview, SpecRuling};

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

    /// Returns where the review of `spec` stands.
    ///
    /// # Errors
    ///
    /// Returns validation or database errors.
    fn spec_review(&self, spec: &StoredSpec) -> Result<SpecReview>;

    /// Records `ruling` on `spec`.
    ///
    /// # Errors
    ///
    /// Returns a validation error if `spec` already has a ruling, a newer revision replaced it, or it waits for the
    /// operator on the board, and database errors.
    fn rule_on_spec(&self, spec: &StoredSpec, ruling: &SpecRuling) -> Result<()>;

    /// Posts `spec` on the board as `by` for the operator to rule on, saying `why`. `by` hears the operator's verdict.
    ///
    /// # Errors
    ///
    /// Returns validation or database errors.
    fn send_spec_to_operator(&self, spec: &StoredSpec, by: &str, why: &str, at: u64) -> Result<()>;
}
