//! Versioned factory issue spec records stored by `divining`.

use serde::{Deserialize, Serialize};

/// Persisted factory issue spec revision stored in `egregore.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecRecord {
    pub id: String,
    pub repo: String,
    pub issue: String,
    pub episode: u64,
    pub revision: u32,
    pub commit_sha: String,
    pub author_id: String,
    pub body: String,
    pub created_at: u64,
}

/// Input used to create a new revision in the `specs` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSpec {
    pub repo: String,
    pub issue: String,
    pub episode: u64,
    pub commit_sha: String,
    pub author_id: String,
    pub body: String,
    pub created_at: u64,
}
