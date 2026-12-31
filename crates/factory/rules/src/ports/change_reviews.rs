//! The port that stores the reviews of changes.

use crate::adversarial_review::{
    AgentModel, ChangeReview, ClaimedChange, FindingAnswer, FindingId, ReportedFinding, ReviewCase, ReviewId,
    ReviewQuestion, ReviewState,
};
use crate::config::TrackerKind;
use crate::error::Result;

use super::RepoId;

/// A review that an implementing agent asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRequest {
    pub id: ReviewId,
    pub change: CommittedChange,
}

/// The commit that an implementing agent has reviewed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedChange {
    pub branch: String,
    pub commit: String,
    pub author: AgentModel,
}

/// Why a review ended without a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnreportedEnd {
    Skipped,
    Withdrawn,
}

impl From<UnreportedEnd> for ReviewState {
    fn from(end: UnreportedEnd) -> Self {
        match end {
            UnreportedEnd::Skipped => Self::Skipped,
            UnreportedEnd::Withdrawn => Self::Withdrawn,
        }
    }
}

/// Stores the reviews of each change with their findings. Times are Unix epoch seconds.
pub trait ChangeReviewStore {
    /// Stores a requested review, in place of a withdrawn one with the same number.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Validation`] when the change already has the review, or
    /// [`crate::error::Error::Database`] on write failure.
    fn request_review(&self, request: &ReviewRequest, at: u64) -> Result<()>;

    /// Returns the reviews of `change`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure or a stored review that does not parse.
    fn reviews_of(&self, change: &ClaimedChange) -> Result<Vec<ChangeReview>>;

    /// Returns every review of the changes in `repo` that have a review whose end the implementing agent has not heard or
    /// whose reviewer is not closed, oldest first in each change. Reads each issue as one of `tracker`'s.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure or a stored review that does not parse.
    fn unfinished_reviews(&self, repo: &RepoId, tracker: TrackerKind) -> Result<Vec<ChangeReview>>;

    /// Records that `reviewer` started in `terminal`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_reviewer_start(&self, id: &ReviewId, reviewer: &AgentModel, terminal: &str, at: u64) -> Result<()>;

    /// Counts one more pass in which the reviewer did not start.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_failed_reviewer_start(&self, id: &ReviewId) -> Result<()>;

    /// Stores the report of a running review.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Validation`] when the review does not run, or [`crate::error::Error::Database`] on
    /// write failure.
    fn record_report(&self, id: &ReviewId, findings: &[ReportedFinding], at: u64) -> Result<()>;

    /// Stores the implementing agent's answer to a finding, in place of an earlier one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Validation`] when the change has no such finding, or
    /// [`crate::error::Error::Database`] on write failure.
    fn answer_finding(&self, change: &ClaimedChange, finding: FindingId, answer: &FindingAnswer) -> Result<()>;

    /// Records the open question about a review.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_review_question(&self, id: &ReviewId, question: &ReviewQuestion) -> Result<()>;

    /// Removes the open question about a review. `answered` is the case that the operator lets the review wait for.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn close_review_question(&self, id: &ReviewId, answered: Option<ReviewCase>) -> Result<()>;

    /// Puts a review back to where it was before its reviewer started, with no failed start and no question.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn restart_review(&self, id: &ReviewId) -> Result<()>;

    /// Ends an open review without a report, and removes its question.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn end_review(&self, id: &ReviewId, end: UnreportedEnd, at: u64) -> Result<()>;

    /// Records that the implementing agent heard how the review ended, or that no agent needs to.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_review_delivery(&self, id: &ReviewId, at: u64) -> Result<()>;

    /// Records that the reviewer's terminal is closed and its copy removed.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on write failure.
    fn record_reviewer_closed(&self, id: &ReviewId, at: u64) -> Result<()>;
}
