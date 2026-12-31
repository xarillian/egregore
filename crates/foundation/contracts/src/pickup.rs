//! What the open issues of a project offer its `[pickup]` filter.

use std::time::Duration;

/// How long the daemon lets the tracker take to answer one question about a filter.
pub const PICKUP_TIME_LIMIT: Duration = Duration::from_secs(30);

/// The open issues of a project, and the values that a filter can select them by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PickupChoices {
    /// How many issues are open, whether or not they pass the filter.
    pub open: u32,
    /// The labels of the open issues, sorted, each once.
    pub labels: Vec<String>,
    /// Who opened them, sorted, each once, as `creator` names them.
    pub creators: Vec<String>,
    /// The statuses of an open issue, in workflow order. Empty on a tracker whose filter takes no `status`.
    pub statuses: Vec<String>,
}
