//! Generic structured daemon log writer implementing [`StructuredLog`] and publishing to [`LogHub`].

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::{LogRecord, StructuredLog};
use jiff::Timestamp;
use jiff::tz::TimeZone;

mod console;
mod hub;

use self::console::ConsoleLayout;
pub use self::hub::{DEFAULT_LOG_HISTORY, LogHub};

const LOCAL_TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%:z";

/// Writes each structured log record to a console stream, an append-only log file, and an optional [`LogHub`].
#[derive(Debug)]
pub struct StructuredLogWriter<W> {
    console: Mutex<Console<W>>,
    path: Option<PathBuf>,
    hub: Option<Arc<LogHub>>,
    zone: TimeZone,
}

impl StructuredLogWriter<io::Stdout> {
    /// Opens the log at `path` for a daemon that also writes each line to stdout.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the log's directory cannot be created.
    pub fn stdout(path: PathBuf) -> Result<Self> {
        Self::new(io::stdout(), path)
    }
}

impl<W: Write> StructuredLogWriter<W> {
    /// Opens the log at `path`, creating its directory, and copies each line to `console`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the log's directory cannot be created.
    pub fn new(console: W, path: PathBuf) -> Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        Ok(Self { console: Console::locked(console), path: Some(path), hub: None, zone: TimeZone::system() })
    }

    /// Writes each record to `console` alone without touching `daemon.log`.
    pub fn console_only(console: W) -> Self {
        Self { console: Console::locked(console), path: None, hub: None, zone: TimeZone::system() }
    }

    /// Publishes every emitted record into `hub` for live `LogStream` RPC subscribers.
    #[must_use]
    pub fn with_hub(mut self, hub: Arc<LogHub>) -> Self {
        self.hub = Some(hub);
        self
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

    fn write_to_console(&self, stamp: &str, record: &LogRecord) -> Result<()> {
        let mut console =
            self.console.lock().map_err(|err| Error::Io(io::Error::other(format!("daemon log console: {err}"))))?;
        let Console { out, layout } = &mut *console;
        out.write_all(layout.render(stamp, record.block, &record.sentences).as_bytes())?;
        out.flush()?;
        Ok(())
    }
}

impl<W: Write> StructuredLog for StructuredLogWriter<W> {
    fn emit(&self, record: &LogRecord) -> Result<()> {
        let stamp = if record.timestamp.is_empty() { self.stamp(Timestamp::now()) } else { record.timestamp.clone() };
        self.write_to_console(&stamp, record)?;
        self.append_to_file(&format!("{stamp} {}\n", record.sentences.join(" ")))?;
        if let Some(hub) = &self.hub {
            let mut stamped = record.clone();
            stamped.timestamp = stamp;
            drop(hub.publish(stamped));
        }
        Ok(())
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
    let parsed = text.trim().parse::<Timestamp>().ok().and_then(|at| u64::try_from(at.as_second()).ok());
    parsed.ok_or_else(|| {
        Error::Validation(format!("`{text}` is not an RFC 3339 time after 1970, such as 2026-12-09T19:53:48-06:00"))
    })
}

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
