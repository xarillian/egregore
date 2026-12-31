//! Reads when each agent last acted, and on which models, from the transcripts of the sessions that it reported.

use std::collections::BTreeMap;
use std::mem;
use std::time::Duration;

use egregore_contracts::StructuredLog;
use egregore_contracts::time::parse_rfc3339_epoch_secs;
use egregore_factory_rules::error::{Error, Result};
use egregore_harness_adapters::transcript::activity::{NewestEntry, SessionReader};
use egregore_harness_core::transcript::RequestUsage;
use egregore_swarm_core::{InMemorySwarmState, ReportedSession};

use crate::repeated_failure::log_new_failure;
use crate::rounds::run_rounds;

/// How often the running daemon reads the transcripts.
const ROUND_INTERVAL: Duration = Duration::from_secs(5);

/// Keeps the time of each agent's newest transcript entry and the models that answered it in the swarm state.
pub(crate) struct TranscriptWatcher<'a, G> {
    state: &'a InMemorySwarmState,
    log: &'a G,
    /// One for each reported session, by agent and session ID.
    readers: BTreeMap<(String, String), SessionReader>,
}

impl<'a, G: StructuredLog> TranscriptWatcher<'a, G> {
    pub(crate) const fn new(state: &'a InMemorySwarmState, log: &'a G) -> Self {
        Self { state, log, readers: BTreeMap::new() }
    }

    /// Runs a round every [`ROUND_INTERVAL`] while `keep_running` returns true. A failing round goes to the daemon log
    /// once, and again only when its error changes.
    pub(crate) fn watch(&mut self, sleep: impl Fn(Duration), keep_running: impl Fn() -> bool) {
        let mut failing = None;
        run_rounds(ROUND_INTERVAL, sleep, keep_running, || {
            log_new_failure(self.log, "read agent transcripts", &self.round(), &mut failing);
        });
    }

    /// Reads every reported session, and returns the first error once each has had its turn.
    fn round(&mut self) -> Result<()> {
        // Take the readers, so that the reader of a session that is no longer reported is dropped.
        let mut readers = mem::take(&mut self.readers);
        let mut read = Ok(());
        for (agent, session) in self.state.reported_sessions()? {
            let key = (agent, session.session_id.clone());
            let mut reader = readers.remove(&key).unwrap_or_default();
            read = read.and(self.read(&mut reader, &key.0, &session));
            self.readers.insert(key, reader);
        }
        read
    }

    fn read(&self, reader: &mut SessionReader, agent: &str, session: &ReportedSession) -> Result<()> {
        let ReportedSession { harness, session_id, transcript, .. } = session;
        let NewestEntry { at, read } = reader.newest_entry_at(*harness, transcript, session_id);
        if let Some(at) = at {
            self.state.record_entry(agent, session, at)?;
        }
        let request = reader.newest_request(*harness, transcript);
        if let Ok(Some(RequestUsage { model, at, .. })) = &request
            && let Some(at) = parse_rfc3339_epoch_secs(at)
        {
            self.state.record_model(agent, session, model, at)?;
        }
        read.and(request.map(drop))
            .map_err(|err| Error::Config(format!("{agent}'s transcript {}: {err}", transcript.display())))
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
        let session_id = session_id.to_owned();
        ReportedSession { harness: HarnessKind::Pi, root_session_id: session_id.clone(), session_id, transcript }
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

    #[test]
    fn an_agent_gets_each_model_that_its_transcript_names_while_it_is_watched() {
        // Setup
        let dir = TempRepo::new("transcript-models").expect("directory");
        let (state, log) = (InMemorySwarmState::new(), Lines::default());
        state.report_session("ldthmrgp", session("s1", dir.path.join("s1"))).expect("report");
        let answers = [("qwen4", 10), ("gpt-5.6-terra", 50)].map(|(model, second)| {
            let said = format!(r#"{{"role":"assistant","model":"{model}","content":[],"usage":{{"output":5}}}}"#);
            format!(r#"{{"type":"message","id":"{second}","timestamp":"1970-01-01T00:00:{second}Z","message":{said}}}"#)
        });
        let rounds = Cell::new(0);
        let write = |count: usize| {
            dir.write("s1", &answers[..count.min(answers.len())].join("\n")).expect("transcript");
        };

        // Execute
        TranscriptWatcher::new(&state, &log).watch(
            |_| {
                rounds.set(rounds.get() + 1);
                write(rounds.get());
            },
            || rounds.get() < 3,
        );

        // Assert
        let models = state.agent_readings().expect("readings").models;
        let answered = BTreeMap::from([("gpt-5.6-terra".to_owned(), 50), ("qwen4".to_owned(), 10)]);
        assert_eq!(models, BTreeMap::from([("ldthmrgp".to_owned(), answered)]));
    }
}
