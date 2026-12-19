//! Classifies the live agents carrying one fingerprint: whether one can take a message now.

use std::path::Path;

use crate::ports::{Checkout, TerminalInfo};

/// Whether an agent carries a fingerprint, and whether it can take a message now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImplementingAgent<'a> {
    /// An idle or done agent that can take a message.
    Ready(&'a TerminalInfo),
    /// An agent still working, which a message would interrupt.
    Busy,
    /// An agent that stopped on an error. It keeps its fingerprint until someone closes its terminal.
    Errored(&'a TerminalInfo),
    /// No live agent.
    Absent,
}

/// Classifies `agents`, the live agents carrying one fingerprint.
pub(crate) fn classify_agents<'a>(
    agents: impl IntoIterator<Item = &'a TerminalInfo>,
    is_busy: impl Fn(&TerminalInfo) -> bool,
) -> ImplementingAgent<'a> {
    let agents: Vec<&TerminalInfo> = agents.into_iter().collect();
    if agents.iter().any(|t| is_busy(t)) {
        return ImplementingAgent::Busy;
    }
    let with_state = |states: &[&str]| agents.iter().copied().find(|t| states.contains(&t.status_state.as_str()));
    with_state(&["idle", "done"])
        .map(ImplementingAgent::Ready)
        .or_else(|| with_state(&["error"]).map(ImplementingAgent::Errored))
        .unwrap_or(ImplementingAgent::Absent)
}

/// Returns whether a terminal in `status_state` is actively working, as opposed to a plain shell, `idle`, `done`, or
/// `error`.
#[must_use]
pub fn is_busy_status(status_state: &str) -> bool {
    !matches!(status_state, "" | "idle" | "done" | "error")
}

/// Returns the checkout holding `cwd`. Linked worktrees under `.agents/worktrees/` sit inside the main checkout, so the
/// deepest one wins.
pub(crate) fn innermost_checkout<'a>(cwd: &Path, checkouts: &[&'a Checkout]) -> Option<&'a Checkout> {
    checkouts.iter().copied().filter(|c| cwd.starts_with(&c.path)).max_by_key(|c| c.path.components().count())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{ImplementingAgent, classify_agents, is_busy_status};
    use crate::ports::TerminalInfo;

    fn terminal(address: &str, status: &str) -> TerminalInfo {
        TerminalInfo {
            address: address.to_owned(),
            name: None,
            cwd: PathBuf::from("/repo/.agents/worktrees/issue-7"),
            status_state: status.to_owned(),
            labels: BTreeMap::new(),
            activity: Default::default(),
        }
    }

    fn classify(terminals: &[TerminalInfo]) -> ImplementingAgent<'_> {
        classify_agents(terminals, |t| is_busy_status(&t.status_state))
    }

    #[test]
    fn a_done_agent_is_ready() {
        let terminals = [terminal("t1", "done")];

        assert_eq!(classify(&terminals), ImplementingAgent::Ready(&terminals[0]));
    }

    #[test]
    fn a_working_agent_makes_the_fingerprint_busy_even_beside_a_done_one() {
        let terminals = [terminal("t3", "done"), terminal("t1", "working")];

        assert_eq!(classify(&terminals), ImplementingAgent::Busy);
    }

    #[test]
    fn an_errored_agent_holds_its_fingerprint_unless_a_ready_one_shares_it() {
        let errored = [terminal("t1", "error")];
        let beside_ready = [terminal("t1", "error"), terminal("t2", "idle")];

        assert_eq!(classify(&errored), ImplementingAgent::Errored(&errored[0]));
        assert_eq!(classify(&beside_ready), ImplementingAgent::Ready(&beside_ready[1]));
    }

    #[test]
    fn no_agent_is_absent() {
        assert_eq!(classify(&[]), ImplementingAgent::Absent);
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
