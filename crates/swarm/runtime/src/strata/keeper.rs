//! Stops the Strata servers that egregore started once no agent uses them, so a server does not hold the GPU after
//! its last pi agent.

use std::fmt;
use std::io::{self, Write as _};
use std::time::Duration;

use egregore_config::strata::StrataModel;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::{HarnessLauncher, LogBlock, LogRecord, LogTone, StructuredLog, TerminalInfo};

use super::{StrataServer, Tended, Tending};

/// Why the daemon tends its Strata servers.
///
/// Only a looping daemon's shutdown stops a server at once. On every other occasion a server stops only once it has
/// gone unused for its `idle_stop_minutes`, because another daemon may hold it, or a launch may have readied it for a
/// pi terminal that does not exist yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Occasion {
    /// A daemon is starting.
    Startup,
    /// A looping daemon is running.
    Idle,
    /// A `--once` run is exiting.
    OnceExit,
    /// A looping daemon is stopping.
    Shutdown,
}

impl Occasion {
    const fn tending(self) -> Tending {
        match self {
            Self::Startup | Self::Idle | Self::OnceExit => Tending::WhenIdle,
            Self::Shutdown => Tending::Now,
        }
    }

    fn stop_reason(self, entry: &StrataModel) -> String {
        match self {
            Self::Startup | Self::Idle | Self::OnceExit => {
                format!("no agent used it for {} minutes", entry.idle_stop_minutes)
            }
            Self::Shutdown => "the daemon is stopping".to_owned(),
        }
    }
}

/// Where a [`StrataKeeper`] reads the servers it tends, asked at the start of each round.
pub trait StrataEntries {
    /// Returns the entries to tend, at most one for each model, because a model's entries share one marker file.
    ///
    /// # Errors
    ///
    /// Returns an error when the entries cannot be read.
    fn entries(&self) -> Result<Vec<StrataModel>>;
}

impl<const N: usize> StrataEntries for [StrataModel; N] {
    fn entries(&self) -> Result<Vec<StrataModel>> {
        Ok(self.to_vec())
    }
}

/// Tends the servers behind a machine's `[strata."<model>"]` tables, reading agent terminals from a launcher and
/// writing what it does to the daemon log.
pub struct StrataKeeper<'a, E, L, G> {
    server: &'a StrataServer,
    entries: &'a E,
    launcher: &'a L,
    log: &'a G,
}

impl<E, L, G> fmt::Debug for StrataKeeper<'_, E, L, G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StrataKeeper").field("server", &self.server).finish_non_exhaustive()
    }
}

impl<'a, E: StrataEntries, L: HarnessLauncher, G: StructuredLog> StrataKeeper<'a, E, L, G> {
    /// Returns a keeper for the servers `entries` names that stops servers through `server`.
    #[must_use]
    pub const fn new(server: &'a StrataServer, entries: &'a E, launcher: &'a L, log: &'a G) -> Self {
        Self { server, entries, launcher, log }
    }

    /// Tends every server egregore started once. Logs each server it stops or fails to stop, and outside the running
    /// daemon's rounds each server it leaves running. A failed log line does not keep it from tending the servers after
    /// it.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::error::Error::Io`] when a marker file cannot be read, the error of `entries`, or
    /// the first log line that cannot be written.
    pub fn tend(&self, occasion: Occasion) -> Result<()> {
        let started = self.server.started_among(self.entries.entries()?)?;
        if started.is_empty() {
            return Ok(());
        }
        let terminals = match self.launcher.list_terminals() {
            Ok(terminals) => terminals,
            Err(err) => {
                let reason = format!("listing agent terminals failed: {err}");
                return first_error(started.iter().map(|entry| self.leave(entry, occasion, &reason)));
            }
        };
        first_error(started.iter().map(|entry| self.tend_one(entry, &terminals, occasion)))
    }

    /// Tends the servers every `every`, sleeping with `sleep`, while `keep_running` returns true. A failed round
    /// goes to the daemon log, or to stderr when the log fails, and the next round runs as usual.
    pub fn keep(&self, every: Duration, sleep: impl Fn(Duration), keep_running: impl Fn() -> bool) {
        loop {
            sleep(every);
            if !keep_running() {
                return;
            }
            if let Err(err) = self.tend(Occasion::Idle) {
                self.report(&err);
            }
        }
    }

    fn emit_strata(&self, tone: LogTone, verb: &str, sentence: String) -> Result<()> {
        let record = LogRecord {
            seq: 0,
            timestamp: String::new(),
            verb: verb.to_owned(),
            text: sentence.clone(),
            sentences: vec![sentence],
            tone,
            block: LogBlock::None,
            next_pass: None,
        };
        self.log.emit(&record)
    }

    fn tend_one(&self, entry: &StrataModel, terminals: &[TerminalInfo], occasion: Occasion) -> Result<()> {
        match self.server.tend(entry, terminals, occasion.tending()) {
            Ok(Tended::Stopped) => {
                let reason = occasion.stop_reason(entry);
                self.emit_strata(
                    LogTone::Quiet,
                    "strata",
                    format!("Stopped the Strata server for {}, which egregore started, because {reason}.", entry.model),
                )
            }
            Ok(Tended::InUse(users)) => self.leave(entry, occasion, &using(&users)),
            Ok(Tended::NoStopCommand) => {
                let reason = format!("its [strata.\"{}\"] table sets no stop command", entry.model);
                self.leave(entry, occasion, &reason)
            }
            Ok(Tended::LeftAlone) => Ok(()),
            Err(err) => self.emit_strata(
                LogTone::Warning,
                "failed",
                format!("Could not stop the Strata server for {}: {err}", entry.model),
            ),
        }
    }

    fn report(&self, err: &Error) {
        if let Err(log_err) = self.emit_strata(LogTone::Warning, "failed", format!("tend Strata servers failed: {err}"))
        {
            drop(writeln!(io::stderr().lock(), "Daemon log write failed: {log_err}"));
        }
    }

    /// Logs that a running daemon keeps a server, which matters only when it would otherwise have stopped it now.
    fn leave(&self, entry: &StrataModel, occasion: Occasion, reason: &str) -> Result<()> {
        if occasion == Occasion::Idle {
            return Ok(());
        }
        self.emit_strata(
            LogTone::Quiet,
            "strata",
            format!("Left the Strata server for {} running, because {reason}.", entry.model),
        )
    }
}

/// Returns the first error among `results` once every one has run.
fn first_error(results: impl Iterator<Item = Result<()>>) -> Result<()> {
    results.fold(Ok(()), Result::and)
}

/// Returns why a server stays: the terminals that run on its model.
fn using(users: &[String]) -> String {
    match users {
        [only] => format!("terminal {only} runs on its model"),
        _ => format!("terminals {} run on its model", users.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use egregore_config::strata::StrataModel;
    use egregore_contracts::error::{Error, Result};
    use egregore_contracts::{
        AeonLaunchSpec, AgentLaunchSpec, HarnessLauncher, LaunchOutcome, LogRecord, NamedTab, StructuredLog,
        TerminalInfo,
    };
    use egregore_test_support::http::{MockHttpServer, MockResponse};
    use egregore_test_support::temp_socket_dir;

    use super::{Occasion, StrataKeeper, StrataServer};

    /// Lists no terminals and launches nothing.
    struct NoAgents;

    impl HarnessLauncher for NoAgents {
        fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
            Ok(Vec::new())
        }

        fn launch(&self, _: &AgentLaunchSpec) -> Result<LaunchOutcome> {
            Err(Error::Config("not launched here".to_owned()))
        }

        fn launch_aeon(&self, _: &AeonLaunchSpec) -> Result<LaunchOutcome> {
            Err(Error::Config("not launched here".to_owned()))
        }

        fn send(&self, _: &str, _: &str) -> Result<()> {
            Ok(())
        }

        fn kill_and_remove(&self, _: &str) -> Result<()> {
            Ok(())
        }

        fn finished_at(&self, _: &str) -> Result<Option<u64>> {
            Ok(None)
        }

        fn name_pending_tabs(&self, _: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
            Ok(Vec::new())
        }
    }

    #[derive(Default)]
    struct Lines(RefCell<Vec<String>>);

    impl StructuredLog for Lines {
        fn emit(&self, record: &LogRecord) -> Result<()> {
            self.0.borrow_mut().push(record.text.clone());
            Ok(())
        }

        fn local_time(&self, epoch_secs: u64) -> String {
            epoch_secs.to_string()
        }

        fn path(&self) -> Option<&Path> {
            None
        }
    }

    fn entry(served: &str, base_url: &str) -> StrataModel {
        StrataModel {
            model: format!("local/{served}"),
            serve: vec!["true".to_owned()],
            base_url: base_url.to_owned(),
            ready_timeout_secs: 1,
            min_free_ram_gib: 0,
            stop: Some(vec!["true".to_owned()]),
            idle_stop_minutes: 30,
        }
    }

    #[test]
    fn a_shutdown_stops_only_the_servers_egregore_started() {
        // Setup
        let dir: PathBuf = temp_socket_dir("keeper");
        fs::create_dir_all(&dir).expect("scratch");
        let http = MockHttpServer::with_handler(|_| {
            MockResponse::json(200, r#"{"data":[{"id":"started"},{"id":"foreign"}]}"#)
        })
        .expect("server");
        let entries = ["started", "foreign"].map(|served| entry(served, &http.base_url()));
        let marker = dir.join("local%2Fstarted.started");
        fs::write(&marker, "").expect("marker");
        let server = StrataServer::new(dir.clone(), "pi", dir.clone(), Duration::from_millis(1), || Ok(0));
        let log = Lines::default();

        // Execute
        let tended = StrataKeeper::new(&server, &entries, &NoAgents, &log).tend(Occasion::Shutdown);
        let marked = marker.exists();
        drop(fs::remove_dir_all(&dir));

        // Assert
        assert!(tended.is_ok(), "{tended:?}");
        assert!(!marked, "a stopped server loses its marker");
        let stopped = "Stopped the Strata server for local/started, which egregore started, because the daemon is \
                       stopping.";
        assert_eq!(*log.0.borrow(), [stopped]);
    }
}
