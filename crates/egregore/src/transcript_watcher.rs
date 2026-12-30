//! Reads when each agent last acted from the transcripts of the sessions that it reported.

use std::time::Duration;

use egregore_contracts::StructuredLog;
use egregore_factory_rules::error::{Error, Result};
use egregore_harness_adapters::transcript::activity::newest_entry_at;
use egregore_swarm_core::{InMemorySwarmState, ReportedSession};

use crate::repeated_failure::log_new_failure;
use crate::rounds::run_rounds;

/// How often the running daemon reads the transcripts.
const ROUND_INTERVAL: Duration = Duration::from_secs(5);

/// Keeps the time of each agent's newest transcript entry in the swarm state.
pub(crate) struct TranscriptWatcher<'a, G> {
    state: &'a InMemorySwarmState,
    log: &'a G,
}

impl<'a, G: StructuredLog> TranscriptWatcher<'a, G> {
    pub(crate) const fn new(state: &'a InMemorySwarmState, log: &'a G) -> Self {
        Self { state, log }
    }

    /// Runs a round every [`ROUND_INTERVAL`] while `keep_running` returns true. A failing round goes to the daemon log
    /// once, and again only when its error changes.
    pub(crate) fn watch(&self, sleep: impl Fn(Duration), keep_running: impl Fn() -> bool) {
        let mut failing = None;
        run_rounds(ROUND_INTERVAL, sleep, keep_running, || {
            log_new_failure(self.log, "read agent transcripts", &self.round(), &mut failing);
        });
    }

    /// Reads every reported session, and returns the first error once each has had its turn.
    fn round(&self) -> Result<()> {
        let sessions = self.state.reported_sessions()?;
        let read = sessions.iter().map(|(agent, session)| self.read(agent, session));
        read.fold(Ok(()), Result::and)
    }

    fn read(&self, agent: &str, session: &ReportedSession) -> Result<()> {
        let ReportedSession { harness, session_id, transcript } = session;
        let newest = newest_entry_at(*harness, transcript, session_id)
            .map_err(|err| Error::Config(format!("{agent}'s transcript {}: {err}", transcript.display())))?;
        newest.map_or(Ok(()), |at| self.state.record_entry(agent, session, at))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use egregore_contracts::SwarmRuntimeState as _;
    use egregore_harness_core::HarnessKind;
    use egregore_swarm_core::{InMemorySwarmState, ReportedSession};
    use egregore_test_support::git::TempRepo;

    use super::TranscriptWatcher;
    use crate::logged_lines::Lines;

    fn session(session_id: &str, transcript: PathBuf) -> ReportedSession {
        ReportedSession { harness: HarnessKind::Pi, session_id: session_id.to_owned(), transcript }
    }

    #[test]
    fn an_agent_gets_the_newest_entry_of_its_sessions_and_an_unreadable_one_is_logged_once() {
        // Setup
        let dir = TempRepo::new("transcript-watcher").expect("directory");
        let (state, log) = (InMemorySwarmState::new(), Lines::default());
        for (name, second) in [("older", 10), ("newer", 50), ("other", 30)] {
            let said = r#"{"role":"assistant","content":[{"type":"text","text":"on it"}]}"#;
            let line = format!(r#"{{"type":"message","timestamp":"1970-01-01T00:00:{second}Z","message":{said}}}"#);
            dir.write(name, &line).expect("transcript");
        }
        state.report_session("ldthmrgp", session("unreadable", dir.path.clone())).expect("report");
        for (agent, name) in [("ldthmrgp", "newer"), ("ldthmrgp", "older"), ("smith", "other")] {
            state.report_session(agent, session(name, dir.path.join(name))).expect("report");
        }
        let rounds = Cell::new(0);

        // Execute
        TranscriptWatcher::new(&state, &log).watch(|_| rounds.set(rounds.get() + 1), || rounds.get() < 4);

        // Assert
        let last_entries = state.agent_readings().expect("readings").last_entries;
        assert_eq!(last_entries, BTreeMap::from([("ldthmrgp".to_owned(), 50), ("smith".to_owned(), 30)]));
        let lines = log.0.borrow();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("not a regular file"), "{lines:?}");
    }
}
