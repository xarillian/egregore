//! Issue tracker port and normalized issue/comment snapshots.

use std::collections::{BTreeMap, BTreeSet};

use crate::config::TriageOnFail;
use crate::daemon::QueuedIssue;
use crate::error::Result;
use crate::labels::Priority;
use crate::triage::issue_rules::IssueType;

use egregore_contracts::queue::QueueChoices;

use super::{IssueId, IssueTransition, SentBackBy, Stage};

/// Normalized triage readiness state reported by an [`IssueTracker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueReadinessState {
    ReadyForTriage,
    /// The issue sits outside the stage triage reads from, and a verdict would move it out of a stage the maintainer
    /// chose. Triage refuses it without writing to the tracker.
    OutsideTriageStage(String),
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
    /// Offers the issue for triage at once when `true`, and leaves it unqueued when `false`.
    pub ready_for_triage: bool,
}

/// Closed issue still carrying factory stage labels that need removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedIssue {
    pub id: IssueId,
    pub closed_at: String,
    pub labels: Vec<String>,
}

/// Whether an issue is open on its tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueState {
    Open,
    /// Closed, completed, or cancelled.
    Closed,
}

/// What the ledger records of an issue, whatever stage it is at. Times are Unix epoch seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedIssue {
    pub id: IssueId,
    pub title: String,
    pub state: IssueState,
    pub opened_at: u64,
    /// `None` for an open issue.
    pub closed_at: Option<u64>,
    pub updated_at: u64,
}

/// How far along an issue is, which sets the colour of its box on the dependency graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    NotStarted,
    Started,
    /// Closed, completed, or cancelled.
    Finished,
}

/// Whether an issue belongs to the tracker project whose dependency graph is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Membership {
    Inside,
    Outside,
}

/// Which of a tracker project's finished issues its dependency graph lists.
use egregore_config::stage::FinishedIssues;

/// Issue with the keys of the issues that block it, as the tracker holds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedIssue {
    /// Key as the tracker writes it: `#12` in the project's repository, `acme/other#4` in another, or `ENG-12` on
    /// Linear. Keys in `blocked_by` use the same form.
    pub key: String,
    pub title: String,
    /// Status name as the tracker shows it, such as `In progress`.
    pub status: String,
    pub progress: Progress,
    pub membership: Membership,
    pub url: Option<String>,
    pub blocked_by: Vec<String>,
}

/// The last verdict on an issue that a comment on it states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageFeedback {
    pub verdict: FeedbackVerdict,
    /// When the comment was last written (Unix epoch seconds).
    pub at: u64,
}

/// What a comment says that triage decided about an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackVerdict {
    Passed,
    SentBack { by: SentBackBy, reasons: Vec<String> },
}

/// Open issues that the tracker found by ID.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FoundIssues {
    pub issues: Vec<QueuedIssue>,
    /// Those of `issues` that are at no stage. Each reads as [`Stage::Triage`].
    pub unstaged: BTreeSet<IssueId>,
}

impl FoundIssues {
    /// Adds `issue`, which the tracker has at `stage`, or at none.
    pub fn push(&mut self, stage: Option<Stage>, issue: QueuedIssue) {
        if stage.is_none() {
            self.unstaged.insert(issue.issue_id.clone());
        }
        self.issues.push(issue);
    }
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

    /// Reads those of `issues` that are open, whatever stage they are at and whether or not they pass `[queue]`. Leaves
    /// out a number the tracker does not know, and one that names a pull request. An empty set asks the tracker nothing.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] on query failure, or for an ID of another
    /// tracker.
    fn find_issues(&self, issues: &BTreeSet<IssueId>) -> Result<FoundIssues>;

    /// Returns those of `issues` that are open and pass `[queue]`, whatever stage they are at. The filter's `status`
    /// does not count, since it narrows queue within stages. An empty set asks the tracker nothing.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] on query failure, or for an ID of another
    /// tracker.
    fn issues_passing_filter(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeSet<IssueId>>;

    /// Returns how many open issues pass `[queue]`, whatever stage they are at. Unlike in
    /// [`Self::issues_passing_filter`], the filter's `status` counts.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on query
    /// failure.
    fn count_passing_filter(&self) -> Result<u32>;

    /// Returns what the open issues offer a queue filter. Reads every open issue, whether or not it passes `[queue]`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on query
    /// failure.
    fn queue_choices(&self) -> Result<QueueChoices>;

    /// Returns the state of each of `issues`. Leaves out a number the tracker does not know, and one that names a pull
    /// request. An empty set asks the tracker nothing.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on query
    /// failure, or for an ID of another tracker.
    fn issue_states_among(&self, issues: &BTreeSet<IssueId>) -> Result<BTreeMap<IssueId, IssueState>>;

    /// Lists the issues updated at or after `since` (Unix epoch seconds), open and closed, or every issue when `since` is
    /// `None`. Leaves out pull requests.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on query
    /// failure.
    fn list_issues_updated_since(&self, since: Option<u64>) -> Result<Vec<TrackedIssue>>;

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

    /// Takes `id` out of the queue and out of any claim, to where issues that are not ready wait, and returns the change.
    /// Does not mark the issue as judged by issue triage.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on transition failure.
    fn return_to_backlog(&self, id: &IssueId) -> Result<IssueTransition> {
        self.set_stage(id, Stage::UnderSpecified)
    }

    /// Returns `id` to the backlog as [`Self::return_to_backlog`] does, then posts `note` as a new comment.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on transition or comment failure.
    fn drop_claim(&self, id: &IssueId, note: &str) -> Result<()> {
        self.return_to_backlog(id)?;
        self.comment_on_issue(id, note)
    }

    /// Applies a failing verdict to `id` as `on_fail` says: moves it back to human refinement, dropping any claim, and
    /// posts or updates `reasons` in `by`'s name. An action that only comments leaves the issue's status where it is;
    /// GitHub then marks it `egregore:under-specified` so the daemon does not judge it again until the maintainer lifts
    /// the label.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] if state update or commenting fails.
    fn mark_not_ready(&self, id: &IssueId, by: SentBackBy, reasons: &[String], on_fail: TriageOnFail) -> Result<()>;

    /// Returns the status that [`Self::list_blocking_relations`] gives an issue at [`Stage::UnderSpecified`]. Compare it
    /// without regard to case.
    fn under_specified_status(&self) -> &str;

    /// Reads the last verdict that a comment of egregore's own account on `id` states, or `None` when none does.
    ///
    /// Returns `None` on a tracker whose issues the daemon triages in the queue, since the ledger has those verdicts.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] on failure.
    fn triage_feedback(&self, id: &IssueId) -> Result<Option<TriageFeedback>>;

    /// Posts `body` on `id` as a new comment and changes nothing else.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`] or [`crate::error::Error::Http`] if commenting fails.
    fn comment_on_issue(&self, id: &IssueId, body: &str) -> Result<()>;

    /// Posts `comment` on `id`, adds `duplicate`, and closes it as completed. Posts the comment first and
    /// closes last, so a failure partway leaves the issue open for the maintainer to see.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] if commenting, labelling, or closing fails.
    fn close_as_solved(&self, id: &IssueId, comment: &str) -> Result<()>;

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

    /// Lists every open issue of the tracker project, and every finished one when `finished` asks for all, then every
    /// issue that blocks one of them, in any state and any project, each with the keys of the issues that block it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Tracker`], [`crate::error::Error::Forge`], or [`crate::error::Error::Http`] on query failure.
    fn list_blocking_relations(&self, finished: FinishedIssues) -> Result<Vec<RelatedIssue>>;
}
