//! Daemon log adapter implementing [`DaemonLog`]: one stamped line per event appended to `daemon.log`, and the same
//! events laid out by pass on the console.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use jiff::Timestamp;
use jiff::tz::TimeZone;

use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::DaemonLog;

use self::console::ConsoleLayout;

mod console;

/// RFC 3339 with the UTC offset, such as `2026-12-07T15:45:46-06:00`.
const LOCAL_TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%:z";

/// Writes each daemon event, stamped with the local time, to a console stream and to an append-only log file.
#[derive(Debug)]
pub struct DaemonLogWriter<W> {
    console: Mutex<Console<W>>,
    /// `None` when a command reads the factory without acting on it, leaving lines out of `daemon.log`.
    path: Option<PathBuf>,
    zone: TimeZone,
}

impl DaemonLogWriter<io::Stdout> {
    /// Opens the log at `path` for a daemon that also writes each line to stdout.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the log's directory cannot be created.
    pub fn stdout(path: PathBuf) -> Result<Self> {
        Self::new(io::stdout(), path)
    }
}

impl<W: Write> DaemonLogWriter<W> {
    /// Opens the log at `path`, creating its directory, and copies each line to `console`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the log's directory cannot be created.
    pub fn new(console: W, path: PathBuf) -> Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        Ok(Self { console: Console::locked(console), path: Some(path), zone: TimeZone::system() })
    }

    /// Writes each event to `console` alone without touching `daemon.log`.
    pub fn console_only(console: W) -> Self {
        Self { console: Console::locked(console), path: None, zone: TimeZone::system() }
    }

    fn stamp(&self, at: Timestamp) -> String {
        at.to_zoned_datetime(self.zone.clone()).strftime(LOCAL_TIME_FORMAT).to_string()
    }

    fn append_to_file(&self, line: &str) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(line.as_bytes())?;
        Ok(())
    }

    fn write_to_console(&self, stamp: &str, event: &DaemonEvent<'_>, sentences: &[String]) -> Result<()> {
        let mut console =
            self.console.lock().map_err(|err| Error::Io(io::Error::other(format!("daemon log console: {err}"))))?;
        let Console { out, layout } = &mut *console;
        out.write_all(layout.render(stamp, event, sentences).as_bytes())?;
        out.flush()?;
        Ok(())
    }
}

impl<W: Write> DaemonLog for DaemonLogWriter<W> {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        let stamp = self.stamp(Timestamp::now());
        let sentences = event.sentences(&|secs| self.local_time(secs));
        self.write_to_console(&stamp, event, &sentences)?;
        self.append_to_file(&format!("{stamp} {}\n", sentences.join(" ")))
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        i64::try_from(epoch_secs)
            .ok()
            .and_then(|secs| Timestamp::from_second(secs).ok())
            .map_or_else(|| format!("@{epoch_secs}"), |at| self.stamp(at))
    }

    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

/// Reads a time given as RFC 3339, including the local form `daemon.log` lines start with, as Unix epoch seconds.
///
/// # Errors
///
/// Returns [`Error::Validation`] when `text` is not an RFC 3339 time or falls before the epoch.
pub fn parse_time(text: &str) -> Result<u64> {
    let at: Timestamp = text.trim().parse().map_err(|err| {
        Error::Validation(format!("`{text}` is not an RFC 3339 time such as 2026-12-09T19:53:48-06:00: {err}"))
    })?;
    u64::try_from(at.as_second()).map_err(|error| Error::Validation(format!("`{text}` is before 1970: {error}")))
}

/// Console stream with the layout state of the pass block it is writing.
#[derive(Debug)]
struct Console<W> {
    out: W,
    layout: ConsoleLayout,
}

impl<W> Console<W> {
    fn locked(out: W) -> Mutex<Self> {
        Mutex::new(Self { out, layout: ConsoleLayout::default() })
    }
}

/// Returns `$XDG_STATE_HOME/egregore/daemon.log`, or `~/.local/state/egregore/daemon.log` when it is unset.
///
/// # Errors
///
/// Returns [`Error::Config`] if neither `XDG_STATE_HOME` nor `HOME` is set.
pub fn default_path() -> Result<PathBuf> {
    crate::xdg_path("XDG_STATE_HOME", &[".local", "state"], "daemon.log", "the daemon log")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use jiff::tz::{self, TimeZone};

    use egregore_domain::daemon_log::{DaemonEvent, PassTally};
    use egregore_domain::ports::{DaemonLog, RepoId};

    use super::{Console, DaemonLogWriter};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "egregore-daemon-log-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("dir");
            Self(path)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    #[test]
    fn times_are_local_rfc_3339_with_the_utc_offset() {
        let log = DaemonLogWriter {
            console: Console::locked(Vec::new()),
            path: Some(std::env::temp_dir().join("unused-daemon.log")),
            zone: TimeZone::fixed(tz::offset(-6)),
        };

        assert_eq!(log.local_time(1_700_000_000), "2023-11-14T16:13:20-06:00");
    }

    #[test]
    fn the_log_file_gets_one_stamped_line_per_event_while_the_console_gets_a_block() {
        let dir = ScratchDir::new();
        let path = dir.0.join("state/daemon.log");
        fs::write(dir.0.join("console"), "").expect("console");
        let console = fs::OpenOptions::new().append(true).open(dir.0.join("console")).expect("console");
        let log = DaemonLogWriter::new(console, path.clone()).expect("log");
        let green = RepoId::parse("acme/green").expect("slug");
        let outlook = ["Nothing queued or in flight for acme/green.".to_owned()];
        let tally = PassTally { launched: 0, repaired: 0, cleaned: 0, paused: 0, rate_limited: 0, active: 0 };

        log.record(&DaemonEvent::PassStarted { projects: std::slice::from_ref(&green) }).expect("start");
        log.record(&DaemonEvent::IssueUnlisted { repo: &green, issue: "#12" }).expect("unlisted");
        log.record(&DaemonEvent::PassFinished { tally, took_secs: 1, next_pass_at: None, outlook: &outlook })
            .expect("end");

        let written = fs::read_to_string(&path).expect("log file");
        let messages: Vec<&str> = written.lines().filter_map(|line| line.split_once(' ').map(|(_, m)| m)).collect();
        assert_eq!(
            messages,
            [
                "Pass started, polling acme/green.",
                "acme/green#12 is no longer listed among open egregore issues.",
                "Pass complete in 1s: 0 launched, 0 repaired, 0 cleaned, 0 paused (default branch red), 0 rate-limited, \
                 0 active. Nothing queued or in flight for acme/green. No next pass.",
            ]
        );
        assert!(written.lines().all(|line| line.starts_with("20")), "{written}");
        let console = fs::read_to_string(dir.0.join("console")).expect("console");
        let console: Vec<&str> = console.lines().collect();
        assert!(console[0].ends_with(" Pass started, polling acme/green."), "{console:?}");
        assert_eq!(console[1], "  acme/green#12 is no longer listed among open egregore issues.");
        assert_eq!(console.last(), Some(&""));
    }
}
