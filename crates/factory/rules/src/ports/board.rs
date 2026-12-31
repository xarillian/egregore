//! Port trait for what agents and the operator say to each other through `divining` (`egregore.db`).

use std::collections::BTreeSet;
use std::fmt;

use crate::adversarial_review::{ReviewCase, ReviewId};
use crate::error::Result;
use crate::ports::{AgentWork, IssueId, RepoId};

/// Something a servitor asked for and cannot go on without.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRequest {
    /// The board thread or question that carries it, such as `thr-7` or `q-3`.
    pub id: String,
    /// The name of the servitor that asked.
    pub agent: String,
    /// When it asked (Unix epoch seconds).
    pub asked_at: u64,
    pub kind: RequestKind,
}

/// What an [`OpenRequest`] asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestKind {
    /// The operator's approval of an exact file change.
    Approval {
        title: String,
    },
    Question(AskedQuestion),
}

/// A question a servitor put to the aeon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskedQuestion {
    pub repo: String,
    /// The issue the servitor works on, or empty when its branch names none.
    pub issue: String,
    pub question: String,
    pub why: String,
    pub with: AnswerFrom,
}

/// Who a question waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerFrom {
    Aeon,
    /// The aeon put the question on the board.
    Operator,
}

impl fmt::Display for OpenRequest {
    /// Writes the request as the reason its servitor is blocked: `approval thr-7: Approve changes to 1 file`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            RequestKind::Approval { title } => write!(f, "approval {}: {title}", self.id),
            RequestKind::Question(asked) => write!(f, "question {}: {}", self.id, asked.question),
        }
    }
}

/// News from the board that an agent has to hear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Letter {
    /// Names the news, so an agent hears it once.
    pub id: String,
    /// The thread or question it is about.
    pub subject: String,
    /// What happened, such as `approved by xarillian`.
    pub about: String,
    pub text: String,
    /// The ledger subjects under which hearing it is recorded: an agent's board name, or the work a mention names. A
    /// [`BoardStore`] leaves them empty, and the pass that finds the reader fills them.
    pub addressees: BTreeSet<String>,
}

/// Reply in which the operator names agents with `@`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    /// The news of the reply.
    pub letter: Letter,
    /// The id of the reply on the board.
    pub message: String,
    /// The names after an `@`, such as `aeon` or `issue-528`.
    pub names: BTreeSet<String>,
    /// The board that holds the thread.
    pub board: String,
    /// The issue or pull request the thread is about, such as `acme/app#12` or `acme/appOPS-7`.
    pub parent_ref: Option<String>,
}

/// Change that decision-model lints hold for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintHold {
    pub repo: RepoId,
    pub pr_number: u64,
    /// Web address of the pull request.
    pub url: String,
    pub head_sha: String,
    /// The `Lints` status description, which names the lints that hold the change.
    pub description: String,
    /// The lint report on the head, or `None` when there is none to quote.
    pub report: Option<String>,
}

/// A request to the operator that work waits on, by what names its board thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockingRequest {
    /// A question, by its ID, such as `q-3`.
    Question(String),
    /// A request to change files, or to say whether an issue starts or what becomes of a stalled agent's work, by its
    /// thread, such as `thr-7`.
    Thread(String),
    /// The spec of `issue`.
    Spec { repo: RepoId, issue: IssueId },
    /// The lints that hold `pull_request`.
    LintHold { repo: RepoId, pull_request: u64 },
}

/// Issue that issue triage neither starts nor sends back by itself, put to the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueQuestion {
    pub repo: RepoId,
    pub issue_id: IssueId,
    pub title: String,
    /// What the rules that ask for the operator found.
    pub reasons: Vec<String>,
}

/// Board thread of an [`IssueQuestion`] that has no answer yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenIssueQuestion {
    /// The board thread, such as `thr-7`.
    pub thread: String,
    /// The repository, as `owner/repo`.
    pub repo: String,
    /// The issue, as its tracker writes it, such as `#42`.
    pub issue: String,
}

impl OpenIssueQuestion {
    /// Returns whether the question is about `issue_id` in `repo`.
    #[must_use]
    pub fn is_about(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.repo == repo.to_string() && self.issue == issue_id.to_string()
    }
}

/// Work whose agents keep stalling, put to the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StallQuestion {
    pub repo: RepoId,
    pub work: AgentWork,
    pub title: String,
    /// Each stall and its reason, the agent's last message, and what each answer does, as Markdown.
    pub body: String,
}

/// Where the thread of a [`StallQuestion`] stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StallAnswer {
    Unanswered,
    /// A new agent continues the work.
    StartAgent {
        /// What the operator wrote with the answer, or empty.
        note: String,
    },
    /// No agent continues the work: its issue goes back to the maintainer, or its pull request stays with the operator.
    /// A thread that closed without the operator's answer counts as one.
    HandBack {
        /// What the operator wrote, or empty.
        note: String,
        /// When the operator answered or the thread closed (Unix epoch seconds), and `0` for a thread that is gone.
        at: u64,
    },
}

/// A review of a change that cannot go on, put to the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewInquiry {
    pub id: ReviewId,
    pub case: ReviewCase,
    pub title: String,
    /// What holds the review and what each answer does, as Markdown.
    pub body: String,
}

/// Where the thread of a [`ReviewInquiry`] stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewAnswer {
    Unanswered,
    /// The review goes on as [`ReviewCase::first_option`] says. Every answer of the operator but a skip counts as this one.
    GoOn,
    Skip,
    /// The thread closed, or is gone, without an answer from the operator.
    Withdrawn,
}

/// Spec on the board that the operator has not ruled on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecOnBoard {
    /// The board thread, such as `thr-7`.
    pub thread: String,
    /// The repository, as `owner/repo`.
    pub repo: String,
    /// The issue, as its tracker writes it, such as `#42`.
    pub issue: String,
    /// The claim episode the spec was submitted in.
    pub episode: u64,
}

impl SpecOnBoard {
    /// Returns whether the spec is about `issue_id` in `repo`.
    #[must_use]
    pub fn is_about(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.repo == repo.to_string() && self.issue == issue_id.to_string()
    }
}

/// Where the thread of an [`IssueQuestion`] stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueAnswer {
    Unanswered,
    Start,
    SendBack {
        /// What the operator wrote with the answer, or empty.
        note: String,
    },
    /// The thread closed, or is gone, without an answer from the operator.
    Withdrawn,
}

/// Storage port for the requests servitors wait on and the news agents have yet to hear.
pub trait BoardStore: Send + Sync {
    /// Lists the approvals and questions no one has answered, oldest first.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    fn open_requests(&self) -> Result<Vec<OpenRequest>>;

    /// Lists what others said to `agent`, by its board name, oldest first: answers to its questions, and replies and
    /// verdicts on the threads it started. It includes news the agent has already heard.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    fn letters_to(&self, agent: &str) -> Result<Vec<Letter>>;

    /// Lists the operator's replies that name anyone with `@`, oldest first. It includes replies every agent has heard.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    fn mentions(&self) -> Result<Vec<Mention>>;

    /// Replies `text` to the message `answered` on `thread` in egregore's name. The reply is news to no agent.
    ///
    /// # Errors
    ///
    /// Returns database errors, or a validation error when there is no such thread.
    fn post_mention_notice(&self, thread: &str, answered: &str, text: &str, at: u64) -> Result<()>;

    /// Puts `hold` before the operator on its repository's board. While the thread of an earlier hold on the same pull
    /// request is open, it replies there, which brings back a thread that the operator dismissed. A thread that already
    /// names the head gets nothing.
    ///
    /// # Errors
    ///
    /// Returns database errors, or a validation error when the repository gives no valid board name.
    fn post_lint_hold(&self, hold: &LintHold, at: u64) -> Result<HoldPost>;

    /// Records that `requests` are the ones work waits on, as read at `read_at` (Unix epoch seconds). A thread posted
    /// at `read_at` or later keeps what was recorded of it, and a request without an open thread counts for nothing.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    fn record_blocking_requests(&self, requests: &[BlockingRequest], read_at: u64) -> Result<()>;

    /// Asks the operator on the repository's board whether to start an issue, and returns the thread.
    ///
    /// # Errors
    ///
    /// Returns database errors, or a validation error when the repository gives no valid board name.
    fn ask_about_issue(&self, question: &IssueQuestion, at: u64) -> Result<String>;

    /// Lists the issue questions the operator has not answered, on every board.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    fn open_issue_questions(&self) -> Result<Vec<OpenIssueQuestion>>;

    /// Returns what the operator answered on the issue question in `thread`.
    ///
    /// # Errors
    ///
    /// Returns database errors, or a validation error when `thread` is no thread name.
    fn issue_answer(&self, thread: &str) -> Result<IssueAnswer>;

    /// Asks the operator on the repository's board what becomes of work whose agent stalled, and returns the thread. An
    /// open thread that already asks about the work is returned instead of a second one.
    ///
    /// # Errors
    ///
    /// Returns database errors, or a validation error when the repository gives no valid board name.
    fn ask_about_stall(&self, question: &StallQuestion, at: u64) -> Result<String>;

    /// Returns what the operator answered on the stall question in `thread`.
    ///
    /// # Errors
    ///
    /// Returns database errors, or a validation error when `thread` is no thread name.
    fn stall_answer(&self, thread: &str) -> Result<StallAnswer>;

    /// Asks the operator on the repository's board how a review goes on, and returns the thread. An open thread that already
    /// asks the same is returned instead of a second one.
    ///
    /// # Errors
    ///
    /// Returns database errors, or a validation error when the repository gives no valid board name.
    fn ask_about_review(&self, inquiry: &ReviewInquiry, at: u64) -> Result<String>;

    /// Returns what the operator answered on the review question in `thread`.
    ///
    /// # Errors
    ///
    /// Returns database errors, or a validation error when `thread` is no thread name.
    fn review_answer(&self, thread: &str) -> Result<ReviewAnswer>;

    /// Closes the question in `thread` with `why`, unless it already closed.
    ///
    /// # Errors
    ///
    /// Returns database errors, or a validation error when `thread` is no thread name.
    fn withdraw_question(&self, thread: &str, why: &str, at: u64) -> Result<()>;

    /// Lists the specs the operator has not ruled on, on every board.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    fn specs_on_board(&self) -> Result<Vec<SpecOnBoard>>;

    /// Resolves the spec's `thread` without a verdict and says `why` on it, unless it already closed.
    ///
    /// # Errors
    ///
    /// Returns database errors, or a validation error when `thread` is no thread name.
    fn withdraw_spec(&self, thread: &str, why: &str, at: u64) -> Result<()>;
}

/// What posting a lint hold did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldPost {
    /// The board has a new thread, or a new reply on the open one.
    Posted,
    /// The open thread already named the head.
    ThreadAlreadyOpen,
}
