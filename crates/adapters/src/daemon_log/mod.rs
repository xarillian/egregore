//! Daemon log adapter implementing [`DaemonLog`], writing each line to the console and appending it to a log file.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Mutex;

use jiff::Timestamp;
use jiff::tz::TimeZone;

use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::DaemonLog;

/// RFC 3339 with the UTC offset, such as `2026-12-07T15:45:46-06:00`.
const LOCAL_TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%:z";

/// Writes each daemon event, stamped with the local time, to a console stream and to an append-only log file.
#[derive(Debug)]
pub struct DaemonLogWriter<W> {
    console: Mutex<W>,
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
        Ok(Self { console: Mutex::new(console), path: Some(path), zone: TimeZone::system() })
    }

    /// Writes each line to `console` alone without touching `daemon.log`.
    pub fn console_only(console: W) -> Self {
        Self { console: Mutex::new(console), path: None, zone: TimeZone::system() }
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        i64::try_from(epoch_secs)
            .ok()
            .and_then(|secs| Timestamp::from_second(secs).ok())
            .map_or_else(|| format!("@{epoch_secs}"), |at| self.stamp(at))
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

    fn write_to_console(&self, line: &str) -> Result<()> {
        let mut console =
            self.console.lock().map_err(|err| Error::Io(io::Error::other(format!("daemon log console: {err}"))))?;
        console.write_all(line.as_bytes())?;
        console.flush()?;
        Ok(())
    }
}

impl<W: Write> DaemonLog for DaemonLogWriter<W> {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        let line = format!("{} {}\n", self.stamp(Timestamp::now()), event.describe(&|secs| self.local_time(secs)));
        self.write_to_console(&line)?;
        self.append_to_file(&line)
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
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use jiff::tz::{self, TimeZone};

    use egregore_domain::daemon_log::DaemonEvent;
    use egregore_domain::ports::{DaemonLog, RepoId};

    use super::DaemonLogWriter;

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
            console: Mutex::new(Vec::new()),
            path: Some(std::env::temp_dir().join("unused-daemon.log")),
            zone: TimeZone::fixed(tz::offset(-6)),
        };

        assert_eq!(log.local_time(1_700_000_000), "2023-11-14T16:13:20-06:00");
    }

    #[test]
    fn each_event_goes_to_the_console_and_is_appended_to_the_log_file() {
        let dir = ScratchDir::new();
        let path = dir.0.join("state/daemon.log");
        fs::write(dir.0.join("console"), "").expect("console");
        let console = fs::OpenOptions::new().append(true).open(dir.0.join("console")).expect("console");
        let log = DaemonLogWriter::new(console, path.clone()).expect("log");
        let projects = [RepoId::parse("acme/green").expect("slug")];

        log.record(&DaemonEvent::PassStarted { projects: &projects }).expect("first");
        log.record(&DaemonEvent::PassStarted { projects: &[] }).expect("second");

        let written = fs::read_to_string(&path).expect("log file");
        let console = fs::read_to_string(dir.0.join("console")).expect("console");
        assert_eq!(written, console);
        let messages: Vec<&str> = written.lines().filter_map(|line| line.split_once(' ').map(|(_, m)| m)).collect();
        assert_eq!(messages, ["Pass started, polling acme/green.", "Pass started with no projects to poll."]);
    }
}
