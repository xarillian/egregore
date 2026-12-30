//! Generic structured log records and writer port shared across `swarm`, `factory`, and `interface`.

use std::path::Path;

use crate::error::Result;

/// Visual tone for a structured log record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogTone {
    /// An action the daemon took, with its verb in bold.
    Plain,
    /// Routine bookkeeping, in concrete grey.
    Quiet,
    /// Something that failed or needs attention, in warning red.
    Warning,
}

/// Marks a record as the start or end of a pass, which only the live feed carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogBlock {
    #[default]
    None,
    /// A pass started.
    PassStart,
    /// A pass ended. The record's sentences describe each project's queue.
    PassEnd,
}

/// A single structured record written to `daemon.log`, console output, and the `LogStream` RPC feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    /// Monotonic sequence number assigned by the log hub (0 before publication).
    pub seq: u64,
    /// RFC 3339 local timestamp with offset, such as `2026-12-07T15:45:46-06:00`.
    pub timestamp: String,
    /// Short verb shown in the TUI log column, such as `launched`, `pass`, `merged`, or `failed`.
    pub verb: String,
    /// Single-line summary shown in the TUI log panel.
    pub text: String,
    /// Full human-readable sentences written to `daemon.log` and wrapped on the console.
    pub sentences: Vec<String>,
    /// Visual tone for rendering this record.
    pub tone: LogTone,
    /// Whether the record is a pass boundary.
    pub block: LogBlock,
    /// Optional local timestamp for the next scheduled pass, carried on pass-end records.
    pub next_pass: Option<String>,
}

impl LogRecord {
    /// Returns a record of one sentence, which is also its summary. The log stamps it with the time of the write.
    #[must_use]
    pub fn sentence(tone: LogTone, verb: &str, sentence: String) -> Self {
        Self {
            seq: 0,
            timestamp: String::new(),
            verb: verb.to_owned(),
            text: sentence.clone(),
            sentences: vec![sentence],
            tone,
            block: LogBlock::None,
            next_pass: None,
        }
    }
}

/// Generic sink for structured daemon log records.
pub trait StructuredLog {
    /// Records `record` to the underlying log outputs.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] if writing to the log fails.
    fn emit(&self, record: &LogRecord) -> Result<()>;

    /// Formats `epoch_secs` in the local time form that starts each log line.
    fn local_time(&self, epoch_secs: u64) -> String;

    /// Returns the path of the log file, or `None` when this log writes to the console alone.
    fn path(&self) -> Option<&Path>;
}

#[cfg(test)]
mod tests {
    use super::{LogBlock, LogRecord, LogTone};

    #[test]
    fn a_record_of_one_sentence_shows_it_in_the_panel_and_in_the_log_file() {
        // Setup
        let sentence = "Kept the last valid machine config.".to_owned();

        // Execute
        let record = LogRecord::sentence(LogTone::Warning, "kept", sentence.clone());

        // Assert
        assert_eq!((record.verb.as_str(), record.tone, record.block), ("kept", LogTone::Warning, LogBlock::None));
        assert_eq!(record.text, sentence);
        assert_eq!(record.sentences, [sentence]);
    }
}
