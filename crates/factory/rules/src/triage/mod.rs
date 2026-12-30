//! Pure triage rules, YAML classifier rubrics, probability scoring, and summary rendering.

pub mod blocker_note;
pub mod classifiers;
pub mod issue_rules;
pub mod label_gate;
pub mod lints;
pub mod review_rules;
pub mod summary;

/// Outcome of evaluating an issue against fixed readiness rules and classifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueTriageOutcome {
    Ready,
    /// The issue goes back to the maintainer, for each of these reasons.
    NotReady(Vec<String>),
    /// The issue waits for the operator's answer on the board.
    Asked {
        thread: String,
        /// What the rules found, or none when an earlier triage already asked.
        reasons: Vec<String>,
    },
    /// Triage judged nothing and left the issue as it was, because the tracker reports it outside the triage stage, as
    /// this describes (such as "is closed").
    OutsideTriageStage(String),
}
