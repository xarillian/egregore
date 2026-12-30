//! The issue or archon an agent session belongs to, and whether it started in egregore, as the launcher tells the
//! session hooks.

use std::ffi::OsString;

use crate::window::WINDOW_ENV;
use crate::xdg::BOARD_SOCKET_ENV;

/// The environment variable that names the issue a launched agent works on, such as `#632`.
pub const ISSUE_ENV: &str = "EGREGORE_ISSUE";

/// The environment variable that names the directory through which the worktrees of a project share compiled
/// dependencies.
pub const SHARED_TARGET_ENV: &str = "EGREGORE_SHARED_TARGET";

/// The environment variable that names the archon a session belongs to, as `[archons.<name>]` spells it.
pub const ARCHON_ENV: &str = "EGREGORE_ARCHON";

/// Longest name of an archon, which only a project's archon may have. `$XDG_RUNTIME_DIR/egregore/agents/<name>/board.sock`
/// takes 42 more bytes under `/run/user/1000`, and Linux ends a Unix socket path at 107.
pub const MAX_ARCHON_NAME: usize = 64;

/// The `TERM_PROGRAM` that egregore's window sets in each terminal it starts.
const EGREGORE_PROGRAM: &str = "egregore";

/// Where an agent session started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionOrigin {
    Egregore,
    Outside,
}

impl SessionOrigin {
    /// Returns the word the session log stores.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Egregore => "egregore",
            Self::Outside => "outside",
        }
    }

    /// Returns where the session whose environment `lookup` reads started, or `None` in a Herdr terminal that does not
    /// say whether egregore started it. An empty variable counts as unset.
    #[must_use]
    pub fn of(lookup: impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        let set = |name: &str| lookup(name).filter(|value| !value.is_empty());
        // The daemon gives each agent a board socket. The window leaves `EGREGORE_WINDOW` out on WSL and on other
        // machines, where `TERM_PROGRAM` is the only mark.
        let egregore = set(BOARD_SOCKET_ENV).is_some()
            || set(WINDOW_ENV).is_some()
            || set("TERM_PROGRAM").is_some_and(|program| program == EGREGORE_PROGRAM);
        if egregore {
            Some(Self::Egregore)
        } else if set("HC_TERMINAL_ID").is_some() {
            None
        } else {
            Some(Self::Outside)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::SessionOrigin;

    fn origin(variables: &[(&str, &str)]) -> Option<SessionOrigin> {
        SessionOrigin::of(|name| variables.iter().find(|(key, _)| *key == name).map(|(_, value)| OsString::from(value)))
    }

    #[test]
    fn a_session_started_in_egregore_when_the_daemon_or_the_window_started_its_terminal() {
        // Setup
        let herdr = ("HC_TERMINAL_ID", "t4");
        let cases: [&[(&str, &str)]; 6] = [
            &[("EGREGORE_BOARD_SOCKET", "/run/fxbg.sock"), herdr],
            &[("EGREGORE_WINDOW", "/run/window.sock"), herdr],
            &[("TERM_PROGRAM", "egregore")],
            &[herdr, ("TERM_PROGRAM", "ghostty")],
            &[("TERM_PROGRAM", "ghostty")],
            &[("EGREGORE_BOARD_SOCKET", ""), ("HC_TERMINAL_ID", "")],
        ];

        // Execute
        let origins = cases.map(|case| origin(case).map(SessionOrigin::as_str));

        // Assert
        let (inside, outside) = (Some("egregore"), Some("outside"));
        assert_eq!(origins, [inside, inside, inside, None, outside, outside]);
    }
}
