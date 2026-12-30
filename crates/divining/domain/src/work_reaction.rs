//! The operator's reactions to pull requests and issues, which are not threads.

pub use egregore_contracts::work::WorkReactionKind;

/// A reaction to the item of [`WorkForOperator`](egregore_contracts::work::WorkForOperator) whose id is `work`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkReaction {
    pub id: u64,
    pub work: String,
    /// The revision that the item had.
    pub revision: String,
    pub kind: WorkReactionKind,
    /// When the undo time ends, in milliseconds since the epoch.
    pub undo_until_ms: u64,
    pub undo_ms: u64,
}
