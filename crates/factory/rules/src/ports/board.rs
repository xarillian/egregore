//! Port trait for what agents and the operator say to each other through `divining` (`egregore.db`).

use std::fmt;

use crate::error::Result;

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
}
