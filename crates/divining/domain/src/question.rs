//! Questions servitors put to the aeon, kept apart from the board the operator reads.

use egregore_contracts::error::{Error, Result};

/// What every question's identifier starts with, which tells it from a thread's.
pub const QUESTION_ID_PREFIX: &str = "q-";

/// A question a servitor cannot go on without an answer to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub id: String,
    /// When it was asked (Unix epoch seconds).
    pub at: u64,
    pub agent: String,
    pub repo: String,
    /// The issue the servitor works on, or empty when its branch names none.
    pub issue: String,
    pub question: String,
    pub why: String,
    /// The board thread that puts the question before the operator, once the aeon has posted one.
    pub thread_id: Option<String>,
    pub answer: Option<Answer>,
}

/// The answer to a [`Question`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    pub by: String,
    pub at: u64,
}

/// Input used to ask a [`Question`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewQuestion {
    pub at: u64,
    pub agent: String,
    pub repo: String,
    pub issue: String,
    pub question: String,
    pub why: String,
}

impl NewQuestion {
    /// Checks that the question says who asks, what, and why.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] naming the first empty field.
    pub fn validate(&self) -> Result<()> {
        for (name, value) in [("agent", &self.agent), ("question", &self.question), ("why", &self.why)] {
            if value.trim().is_empty() {
                return Err(Error::Validation(format!("a question's {name} must not be empty")));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::NewQuestion;

    #[test]
    fn a_question_that_does_not_say_who_asks_what_and_why_is_refused() {
        // Setup
        let whole = NewQuestion {
            at: 1,
            agent: "ldthmrgp".to_owned(),
            repo: "acme/app".to_owned(),
            issue: String::new(),
            question: "Forks or clones?".to_owned(),
            why: "Both fit.".to_owned(),
        };
        let blank = || " ".to_owned();
        let partial = [
            NewQuestion { agent: blank(), ..whole.clone() },
            NewQuestion { question: blank(), ..whole.clone() },
            NewQuestion { why: blank(), ..whole.clone() },
        ];

        // Execute
        let refused = partial.map(|question| question.validate().is_err());

        // Assert
        assert_eq!(refused, [true; 3]);
        assert!(whole.validate().is_ok(), "an issue is optional");
    }
}
