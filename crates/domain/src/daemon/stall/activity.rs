//! Activity marks: since when each agent has shown the same state, status message, and foreground command.
//!
//! `hc` moves a terminal's `status_ms` when its state changes, not when its status message does, so the daemon keeps
//! its own marks between passes.

use crate::daemon::world::HARNESS_LABEL;
use crate::ports::{ActivityMark, TerminalInfo};

/// Advances `stored` marks to what `terminals` show at `now`, covering only agent terminals.
///
/// A terminal showing what its stored mark shows keeps the mark's `since`. Any other agent terminal is marked at
/// `now`, and marks of terminals that no longer exist drop out.
#[must_use]
pub fn advance_activity(stored: &[ActivityMark], terminals: &[TerminalInfo], now: u64) -> Vec<ActivityMark> {
    terminals
        .iter()
        .filter(|terminal| terminal.labels.contains_key(HARNESS_LABEL))
        .map(|terminal| {
            let seen = ActivityMark {
                terminal: terminal.address.clone(),
                state: terminal.status_state.clone(),
                status_message: terminal.activity.status_message.clone(),
                foreground: terminal.activity.foreground.clone(),
                since: now,
            };
            match stored.iter().find(|mark| mark.terminal == seen.terminal) {
                Some(prior) if shows_the_same(prior, &seen) => ActivityMark { since: prior.since, ..seen },
                _ => seen,
            }
        })
        .collect()
}

fn shows_the_same(prior: &ActivityMark, seen: &ActivityMark) -> bool {
    prior.state == seen.state && prior.status_message == seen.status_message && prior.foreground == seen.foreground
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::advance_activity;
    use crate::daemon::world::HARNESS_LABEL;
    use crate::ports::{ActivityMark, TerminalActivity, TerminalInfo};

    fn agent(address: &str, state: &str, message: &str, foreground: &str) -> TerminalInfo {
        TerminalInfo {
            address: address.to_owned(),
            name: None,
            cwd: PathBuf::from("/wt"),
            status_state: state.to_owned(),
            labels: BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]),
            activity: TerminalActivity {
                status_message: Some(message.to_owned()),
                foreground: Some(foreground.to_owned()),
                ..TerminalActivity::default()
            },
        }
    }

    fn mark(address: &str, state: &str, message: &str, foreground: &str, since: u64) -> ActivityMark {
        ActivityMark {
            terminal: address.to_owned(),
            state: state.to_owned(),
            status_message: Some(message.to_owned()),
            foreground: Some(foreground.to_owned()),
            since,
        }
    }

    #[test]
    fn an_agent_showing_the_same_thing_keeps_its_mark() {
        let stored = [mark("t1", "working", "Running tests", "cargo test", 100)];

        let advanced = advance_activity(&stored, &[agent("t1", "working", "Running tests", "cargo test")], 900);

        assert_eq!(advanced, [mark("t1", "working", "Running tests", "cargo test", 100)]);
    }

    #[test]
    fn a_new_state_message_or_foreground_command_restarts_the_mark() {
        let stored = [mark("t1", "working", "Running tests", "cargo test", 100)];
        let changes = [
            agent("t1", "idle", "Running tests", "cargo test"),
            agent("t1", "working", "Reading files", "cargo test"),
            agent("t1", "working", "Running tests", "cargo bench"),
        ];

        for changed in changes {
            let advanced = advance_activity(&stored, std::slice::from_ref(&changed), 900);

            assert_eq!(advanced.iter().map(|m| m.since).collect::<Vec<_>>(), [900], "{changed:?}");
        }
    }

    #[test]
    fn a_new_agent_is_marked_now_and_shells_and_gone_terminals_carry_no_mark() {
        let stored = [mark("t-gone", "working", "Running tests", "cargo test", 100)];
        let mut shell = agent("t-shell", "", "", "zsh");
        shell.labels.clear();

        let advanced = advance_activity(&stored, &[agent("t-new", "working", "Thinking", "claude"), shell], 900);

        assert_eq!(advanced, [mark("t-new", "working", "Thinking", "claude", 900)]);
    }
}
