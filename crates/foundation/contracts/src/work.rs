//! The state of each issue as `WorkViewer` on `factory.sock` serves it, shared by the daemon, the client, and the
//! window. Every time is in Unix epoch seconds.

use crate::issue_control::IssueActionKind;
use std::fmt;

use crate::spec_review::SpecRuling;

/// The step of the factory an issue is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Queued,
    Spec,
    SpecReview,
    Implementation,
    PullRequest,
    Merged,
}

impl Step {
    const ALL: [Self; 6] =
        [Self::Queued, Self::Spec, Self::SpecReview, Self::Implementation, Self::PullRequest, Self::Merged];

    /// Returns the words `egregore status` shows and the ledger stores for this step.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Spec => "spec",
            Self::SpecReview => "spec review",
            Self::Implementation => "implementation",
            Self::PullRequest => "pull request",
            Self::Merged => "merged",
        }
    }

    /// Returns the step the stored words name.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|step| step.as_str() == raw)
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who has to act before a wait ends. The order is the one an issue's conditions are listed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WaitsOn {
    Operator,
    Aeon,
    Agent,
    Egregore,
}

impl WaitsOn {
    const ALL: [Self; 4] = [Self::Operator, Self::Aeon, Self::Agent, Self::Egregore];

    /// Returns the word the `waits` table stores.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Aeon => "aeon",
            Self::Agent => "agent",
            Self::Egregore => "egregore",
        }
    }

    /// Returns who the stored word names.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|who| who.as_str() == raw)
    }
}

impl fmt::Display for WaitsOn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Operator => "the operator",
            Self::Aeon => "the aeon",
            Self::Agent => "an agent",
            Self::Egregore => "egregore",
        })
    }
}

/// One thing an issue waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkCondition {
    /// Stable name, such as `open_blockers`.
    pub name: String,
    /// The wait in words.
    pub reason: String,
    pub waits_on: WaitsOn,
    /// When the wait ends, where that is known.
    pub until: Option<u64>,
}

/// One issue in the queue or in progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkIssue {
    /// What `WorkViewer.item` takes. Callers treat it as opaque.
    pub id: String,
    /// The project's `owner/repo`.
    pub project: String,
    /// The issue as its tracker writes it, such as `#12` or `OPS-7`.
    pub issue: String,
    /// Whether no pull request of the project can have the key `issue`. A daemon from before this field reads as `false`.
    pub unique_key: bool,
    pub title: Option<String>,
    /// The project's own name for the priority, such as `p0`.
    pub priority: Option<String>,
    pub step: Step,
    /// Ordered by who they wait on.
    pub conditions: Vec<WorkCondition>,
    pub url: Option<String>,
    /// Empty for an issue that its tracker no longer lists. A daemon from before this field sends none.
    pub labels: Vec<String>,
    /// What the operator can do to the issue now. A daemon from before this field sends none.
    pub actions: Vec<IssueActionKind>,
}

/// The open pull request of an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkPullRequest {
    pub number: u64,
    pub url: String,
}

/// A live agent on an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkAgent {
    pub name: String,
    /// The agent's terminal address.
    pub terminal: String,
    pub stage: Option<String>,
    pub harness: String,
    pub model: Option<String>,
}

/// The latest spec submitted for an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkSpec {
    pub revision: u32,
    pub author: String,
    pub text: String,
    pub created_at: u64,
    /// `None` while it waits for one. A daemon from before this field sends none.
    pub ruling: Option<SpecRuling>,
}

/// The answer to a [`WorkQuestion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkAnswer {
    pub by: String,
    pub text: String,
    pub at: u64,
}

/// A question an agent asked about an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkQuestion {
    pub id: String,
    pub agent: String,
    pub question: String,
    pub why: String,
    /// The board thread that puts the question before the operator.
    pub thread: Option<String>,
    pub asked_at: u64,
    pub answer: Option<WorkAnswer>,
}

/// One recorded change to an issue, its agents, or its pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkChange {
    pub id: u64,
    pub at: u64,
    pub subject: String,
    pub field: String,
    pub old: Option<String>,
    pub new: Option<String>,
    pub reason: Option<String>,
}

/// One move of an issue to another step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkStepChange {
    /// The step it moved to.
    pub step: Step,
    pub at: u64,
    /// Who the issue waited on last in the step it left.
    pub waited_on: Option<WaitsOn>,
}

/// One issue with what is known about its work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkItem {
    pub issue: WorkIssue,
    pub pull_request: Option<WorkPullRequest>,
    pub agents: Vec<WorkAgent>,
    pub spec: Option<WorkSpec>,
    pub questions: Vec<WorkQuestion>,
    /// Oldest first.
    pub history: Vec<WorkChange>,
    /// Oldest first. A daemon from before this field sends none.
    pub steps: Vec<WorkStepChange>,
}

/// A pull request that merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedPullRequest {
    /// The project's `owner/repo`.
    pub project: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub merged_at: u64,
}

/// What holds a pull request for the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestHold {
    ReviewTriage,
    /// Egregore updated the branch after the operator approved it.
    AwaitsReapproval,
    /// The operator holds it for their own review, and it would merge otherwise.
    Operator,
}

/// How many lines a pull request adds and removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinesChanged {
    pub added: u64,
    pub removed: u64,
}

/// What a pull request or an issue asks of the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorAsk {
    HeldPullRequest {
        hold: PullRequestHold,
        /// `None` when the forge did not say.
        size: Option<LinesChanged>,
    },
    /// Issue triage sent the issue back, and no agent has started it.
    UnderSpecifiedIssue,
}

/// A pull request or an issue that waits for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkForOperator {
    /// Its kind, project, and key, such as `issue:acme/app#12`. Callers treat it as opaque.
    pub id: String,
    /// The project's `owner/repo`.
    pub project: String,
    /// Such as `#12` or `OPS-7`.
    pub key: String,
    pub title: String,
    pub url: Option<String>,
    pub ask: OperatorAsk,
    /// What triage said about it.
    pub reasons: Vec<String>,
    /// Changes when the item is news again: the head commit of a pull request, or the time of the verdict on an issue.
    pub revision: String,
    pub reactions: WorkReactions,
    /// What `IssueControl` takes for the issue, or for the issue of the pull request.
    pub issue: Option<String>,
}

/// How the operator reacts to an item of [`WorkForOperator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkReactionKind {
    /// Stands until the operator removes it.
    Pin,
    /// Stands while the item keeps its revision.
    Dismiss,
}

impl WorkReactionKind {
    /// Returns the word the board's store and the window use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pin => "pin",
            Self::Dismiss => "dismiss",
        }
    }

    /// Returns the kind that `raw` names.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        [Self::Pin, Self::Dismiss].into_iter().find(|kind| kind.as_str() == raw)
    }
}

/// Whether the operator dismissed an item at its present revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dismissal {
    #[default]
    None,
    Standing,
}

/// The operator's reactions to an item of [`WorkForOperator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WorkReactions {
    pub pinned: bool,
    pub dismissal: Dismissal,
    /// The newest reaction whose undo time has not ended.
    pub undo: Option<WorkReactionUndo>,
}

/// A reaction that the operator can still undo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkReactionUndo {
    pub id: u64,
    pub kind: WorkReactionKind,
    /// When the undo time ends, in milliseconds since the epoch.
    pub undo_until_ms: u64,
    pub undo_ms: u64,
}

/// Who hears a mention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionKind {
    Aeon,
    /// The agent that works on an issue or a pull request.
    Agent,
    Archon,
}

impl MentionKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Aeon => "aeon",
            Self::Agent => "agent",
            Self::Archon => "archon",
        }
    }
}

/// A name the operator can type after `@` in a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionName {
    pub name: String,
    pub kind: MentionKind,
    /// What the one who hears it does, such as the title of the agent's issue.
    pub about: String,
    /// The `owner/repo` the agent works in. An aeon or an archon has none.
    pub project: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{MentionKind, Step, WaitsOn, WorkReactionKind};

    #[test]
    fn each_kind_of_name_has_the_word_that_a_mod_reads() {
        // Setup
        let kinds = [MentionKind::Aeon, MentionKind::Agent, MentionKind::Archon];

        // Execute
        let words = kinds.map(MentionKind::as_str);

        // Assert
        assert_eq!(words, ["aeon", "agent", "archon"]);
    }

    #[test]
    fn the_word_the_board_stores_for_a_reaction_to_work_parses_back_to_it() {
        // Setup
        let kinds = [WorkReactionKind::Pin, WorkReactionKind::Dismiss];

        // Execute
        let read = kinds.map(|kind| (kind.as_str(), WorkReactionKind::parse(kind.as_str())));
        let unknown = WorkReactionKind::parse("snooze");

        // Assert
        assert_eq!(read, [("pin", Some(WorkReactionKind::Pin)), ("dismiss", Some(WorkReactionKind::Dismiss))]);
        assert_eq!(unknown, None);
    }

    #[test]
    fn each_step_shows_in_the_words_that_status_prints_and_the_ledger_stores_and_parses_back() {
        // Setup
        let steps = [Step::Queued, Step::Spec, Step::SpecReview, Step::Implementation, Step::PullRequest, Step::Merged];

        // Execute
        let shown = steps.map(|step| (step.as_str(), step.to_string(), Step::parse(step.as_str())));
        let unknown = Step::parse("nowhere");

        // Assert
        let words = ["queued", "spec", "spec review", "implementation", "pull request", "merged"];
        let expected: Vec<_> =
            words.iter().zip(steps).map(|(word, step)| (*word, (*word).to_owned(), Some(step))).collect();
        assert_eq!(shown.to_vec(), expected);
        assert_eq!(unknown, None);
    }

    #[test]
    fn the_word_the_waits_table_stores_parses_back_to_who_it_names() {
        // Setup
        let everyone = [WaitsOn::Operator, WaitsOn::Aeon, WaitsOn::Agent, WaitsOn::Egregore];

        // Execute
        let read = everyone.map(|who| (who.as_str(), WaitsOn::parse(who.as_str()), who.to_string()));
        let unknown = WaitsOn::parse("nobody");

        // Assert
        let expected = [
            ("operator", Some(WaitsOn::Operator), "the operator".to_owned()),
            ("aeon", Some(WaitsOn::Aeon), "the aeon".to_owned()),
            ("agent", Some(WaitsOn::Agent), "an agent".to_owned()),
            ("egregore", Some(WaitsOn::Egregore), "egregore".to_owned()),
        ];
        assert_eq!(read, expected);
        assert_eq!(unknown, None);
    }
}
