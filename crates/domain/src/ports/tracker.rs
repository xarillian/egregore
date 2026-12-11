//! Issue tracker port and normalized issue/comment snapshots.

use crate::config::TriageOnFail;
use crate::daemon::QueuedIssue;
use crate::error::Result;
use crate::labels::Priority;
use crate::triage::issue_rules::IssueType;

use super::{IssueId, IssueTransition, SentBackBy, Stage};

/// Normalized triage readiness state reported by an [`IssueTracker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueReadinessState {
    ReadyForTriage,
    /// The issue sits outside the stage triage reads from, and a verdict would move it out of a stage the maintainer
    /// chose. Triage refuses it without writing to the tracker.
    OutsideTriageStage(String),
    Other(String),
}

/// Author classification used to exclude automated triage comments from classifier input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentAuthorKind {
    Human,
    Bot,
}

/// Comment attached to an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueComment {
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub author_kind: CommentAuthorKind,
}

/// Normalized issue snapshot consumed by readiness triage and review triage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerIssue {
    pub id: IssueId,
    pub title: String,
    pub body: Option<String>,
    pub readiness_state: IssueReadinessState,
    pub labels: Vec<String>,
    pub issue_type: Option<IssueType>,
    pub comments: Vec<IssueComment>,
    pub open_blockers: Vec<String>,
}

/// Draft payload for creating a new issue through [`IssueTracker::create_issue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueDraft {
    pub title: String,
    pub body: String,
    pub priority: Priority,
    pub issue_type: Option<IssueType>,
    pub labels: Vec<String>,
    pub ready_for_triage: bool,
}

/// Closed issue still carrying factory stage labels that need removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedIssue {
    pub id: IssueId,
    pub closed_at: String,
    pub labels: Vec<String>,
}

/// Issue tracker port implemented for GitHub Issues, GitLab Issues, and Linear.
pub trait IssueTracker: Sync {
    /// Fetches a normalized issue snapshot by ID.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] if the issue cannot be retrieved.
    fn get_issue(&self, id: &IssueId) -> Result<TrackerIssue>;

    /// Lists the open issues at a stage the daemon tracks.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] on query failure.
    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>>;

    /// Lists closed issues that still carry a factory stage marker the tracker does not clear on close.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on query failure.
    fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>>;

    /// Removes `labels` from issue `id`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on failure.
    fn release_issue(&self, id: &IssueId, labels: &[String]) -> Result<()>;

    /// Moves an issue to the claimed stage and returns the change.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] on transition failure.
    fn claim_issue(&self, id: &IssueId) -> Result<IssueTransition>;

    /// Records that `id` passed triage, and posts or updates `note` as its triage feedback when there is one. A tracker
    /// that stores a ready stage moves the issue there; GitHub leaves it in Todo for the daemon to claim.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] on transition or comment failure.
    fn mark_ready(&self, id: &IssueId, note: Option<&str>) -> Result<()>;

    /// Takes `id` out of the claimed stage, back to where the maintainer refines it, then posts `note` as a new comment.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on transition or comment failure.
    fn drop_claim(&self, id: &IssueId, note: &str) -> Result<()>;

    /// Applies a failing verdict to `id` as `on_fail` says: moves it back to human refinement, dropping any claim, and
    /// posts or updates `reasons` in `by`'s name. An action that only comments leaves the issue's status where it is;
    /// GitHub then marks it `egregore:under-specified` so the daemon does not judge it again until the maintainer lifts
    /// the label.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] if state update or commenting fails.
    fn mark_not_ready(&self, id: &IssueId, by: SentBackBy, reasons: &[String], on_fail: TriageOnFail) -> Result<()>;

    /// Posts `body` on `id` as a new comment and changes nothing else.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] if commenting fails.
    fn comment_on_issue(&self, id: &IssueId, body: &str) -> Result<()>;

    /// Posts `comment` on `id`, adds `egregore:duplicate`, and closes it as completed. Posts the comment first and
    /// closes last, so a failure partway leaves the issue open for the maintainer to see.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] if commenting, labelling, or closing fails.
    fn close_as_solved(&self, id: &IssueId, comment: &str) -> Result<()>;

    /// Writes `spec` into the collapsed spec section at the bottom of `id`'s description, replacing the section when
    /// one exists. Reads the description just before writing it back, so an edit made meanwhile survives.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] if the description cannot be read or written.
    fn write_spec(&self, id: &IssueId, spec: &str) -> Result<()>;

    /// Moves `id` to `stage`, replacing any mutually exclusive stage label, status, or workflow state, and returns the
    /// change.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on transition failure, or [`crate::error::Error::Tracker`]
    /// when the tracker holds no such stage.
    fn set_stage(&self, id: &IssueId, stage: Stage) -> Result<IssueTransition>;

    /// Reverts `id` to stage `to` and posts `note` explaining why, returning the transition applied.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on transition or comment failure.
    fn revert_stage(&self, id: &IssueId, to: Stage, note: &str) -> Result<IssueTransition>;

    /// Creates a new issue from `draft` and returns its assigned identifier.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] on creation failure.
    fn create_issue(&self, draft: &IssueDraft) -> Result<IssueId>;
}
