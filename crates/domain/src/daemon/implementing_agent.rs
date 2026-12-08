//! Finds the agent working on a pull request: a live agent terminal inside the checkout of its head branch.

use std::path::Path;

use crate::ports::{Checkout, TerminalInfo};

/// Whether an agent works in the checkout of a branch, and whether it can take a message now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImplementingAgent<'a> {
    /// An idle or done agent that can take a message.
    Ready(&'a TerminalInfo),
    /// An agent still working, which a message would interrupt.
    Busy,
    /// No live agent, or only one that stopped on an error.
    Absent,
}

/// Finds the agent terminal in the checkout of `branch`.
///
/// A terminal belongs to the innermost checkout holding its working directory, since linked worktrees under
/// `.agents/worktrees/` sit inside the main checkout. Terminals without an agent status are shells and never count.
#[must_use]
pub fn find_implementing_agent<'a>(
    branch: &str,
    checkouts: &[Checkout],
    terminals: &'a [TerminalInfo],
) -> ImplementingAgent<'a> {
    let checkout_refs: Vec<&Checkout> = checkouts.iter().collect();
    find_implementing_agent_in(branch, &checkout_refs, terminals, |t| is_busy_status(&t.status_state))
}

pub(crate) fn find_implementing_agent_in<'a, F>(
    branch: &str,
    checkouts: &[&Checkout],
    terminals: impl IntoIterator<Item = &'a TerminalInfo>,
    is_busy: F,
) -> ImplementingAgent<'a>
where
    F: Fn(&TerminalInfo) -> bool,
{
    let Some(checkout) = checkouts.iter().copied().find(|c| c.branch == branch) else {
        return ImplementingAgent::Absent;
    };
    let agents: Vec<&TerminalInfo> = terminals
        .into_iter()
        .filter(|t| !t.status_state.is_empty())
        .filter(|t| innermost_checkout(&t.cwd, checkouts).is_some_and(|c| c.path == checkout.path))
        .collect();
    if agents.iter().any(|t| is_busy(t)) {
        return ImplementingAgent::Busy;
    }
    agents
        .into_iter()
        .find(|t| matches!(t.status_state.as_str(), "idle" | "done"))
        .map_or(ImplementingAgent::Absent, ImplementingAgent::Ready)
}

/// Returns whether a terminal in `status_state` is actively working, as opposed to a plain shell, `idle`, `done`, or
/// `error`.
#[must_use]
pub fn is_busy_status(status_state: &str) -> bool {
    !matches!(status_state, "" | "idle" | "done" | "error")
}

pub(crate) fn innermost_checkout<'a>(cwd: &Path, checkouts: &[&'a Checkout]) -> Option<&'a Checkout> {
    checkouts.iter().copied().filter(|c| cwd.starts_with(&c.path)).max_by_key(|c| c.path.components().count())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{ImplementingAgent, find_implementing_agent, is_busy_status};
    use crate::ports::{Checkout, TerminalInfo};

    const HAND_BRANCH: &str = "egregore/by-hand";
    const MANAGED_BRANCH: &str = "egregore/issue-7";
    const MANAGED_PATH: &str = "/repo/.agents/worktrees/issue-7";

    fn checkouts() -> Vec<Checkout> {
        vec![
            Checkout { path: PathBuf::from("/repo"), branch: HAND_BRANCH.to_owned(), head: String::new() },
            Checkout { path: PathBuf::from(MANAGED_PATH), branch: MANAGED_BRANCH.to_owned(), head: String::new() },
        ]
    }

    fn terminal(address: &str, cwd: &str, status: &str) -> TerminalInfo {
        TerminalInfo {
            address: address.to_owned(),
            name: None,
            cwd: PathBuf::from(cwd),
            status_state: status.to_owned(),
            labels: BTreeMap::new(),
            activity: Default::default(),
        }
    }

    fn ready_address(agent: ImplementingAgent<'_>) -> Option<&str> {
        match agent {
            ImplementingAgent::Ready(terminal) => Some(terminal.address.as_str()),
            ImplementingAgent::Busy | ImplementingAgent::Absent => None,
        }
    }

    #[test]
    fn a_done_agent_in_the_worktree_is_ready() {
        let terminals = [terminal("t1", MANAGED_PATH, "done")];

        let agent = find_implementing_agent(MANAGED_BRANCH, &checkouts(), &terminals);

        assert_eq!(ready_address(agent), Some("t1"));
    }

    #[test]
    fn an_idle_agent_in_a_subdirectory_of_the_main_checkout_is_ready() {
        let terminals = [terminal("t2", "/repo/crates", "idle")];

        let agent = find_implementing_agent(HAND_BRANCH, &checkouts(), &terminals);

        assert_eq!(ready_address(agent), Some("t2"));
    }

    #[test]
    fn an_agent_in_a_nested_worktree_does_not_answer_for_the_main_checkout() {
        let terminals = [terminal("t1", MANAGED_PATH, "done")];

        let agent = find_implementing_agent(HAND_BRANCH, &checkouts(), &terminals);

        assert_eq!(agent, ImplementingAgent::Absent);
    }

    #[test]
    fn a_working_agent_makes_the_checkout_busy_even_beside_a_done_one() {
        let terminals = [terminal("t3", MANAGED_PATH, "done"), terminal("t1", MANAGED_PATH, "working")];

        let agent = find_implementing_agent(MANAGED_BRANCH, &checkouts(), &terminals);

        assert_eq!(agent, ImplementingAgent::Busy);
    }

    #[test]
    fn an_errored_agent_and_a_shell_leave_the_checkout_without_an_agent() {
        let terminals = [terminal("t1", MANAGED_PATH, "error"), terminal("t4", MANAGED_PATH, "")];

        let agent = find_implementing_agent(MANAGED_BRANCH, &checkouts(), &terminals);

        assert_eq!(agent, ImplementingAgent::Absent);
    }

    #[test]
    fn a_branch_checked_out_nowhere_has_no_agent() {
        let terminals = [terminal("t1", MANAGED_PATH, "done")];

        let agent = find_implementing_agent("egregore/elsewhere", &checkouts(), &terminals);

        assert_eq!(agent, ImplementingAgent::Absent);
    }

    #[test]
    fn empty_idle_done_and_error_statuses_are_not_busy() {
        for state in ["", "idle", "done", "error"] {
            assert!(!is_busy_status(state), "expected `{state}` not to be busy");
        }
        for state in ["working", "thinking"] {
            assert!(is_busy_status(state), "expected `{state}` to be busy");
        }
    }
}
