//! The interface's running log: one line per structured [`LogRecord`] received over `LogStream`.

use egregore_contracts::{LogRecord, LogTone};

use crate::keys::TO_POLL;

/// How a log line is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// An action the daemon took, with its verb in bold.
    Plain,
    /// Routine bookkeeping, in Concrete.
    Quiet,
    /// Something that failed or needs a look, in Bauhaus Red.
    Warning,
}

/// One line of the running log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// Local time as `HH:MM`.
    pub time: String,
    pub verb: String,
    pub text: String,
    pub tone: Tone,
}

impl LogLine {
    /// Converts a structured [`LogRecord`] received over `LogStream` into a rendered log line.
    #[must_use]
    pub fn from_record(record: &LogRecord) -> Self {
        let tone = match record.tone {
            LogTone::Plain => Tone::Plain,
            LogTone::Quiet => Tone::Quiet,
            LogTone::Warning => Tone::Warning,
        };
        let standing_by = matches!(record.verb.as_str(), "paused" | "stopped") && record.tone == LogTone::Plain;
        let text = if standing_by {
            // The daemon log's sentence names `egregore daemon run`, which the interface's r key stands in for.
            TO_POLL.to_owned()
        } else {
            record.text.clone()
        };
        Self { time: clock(&record.timestamp).to_owned(), verb: record.verb.clone(), text, tone }
    }

    /// Returns a warning line stamped `time`.
    #[must_use]
    pub fn warning(verb: &str, text: &str, time: &str) -> Self {
        Self { time: clock(time).to_owned(), verb: verb.to_owned(), text: text.to_owned(), tone: Tone::Warning }
    }

    /// Returns a startup step's line: its label as the verb and what it found.
    pub(crate) fn step(label: &str, text: &str, time: &str, tone: Tone) -> Self {
        Self { time: clock(time).to_owned(), verb: label.to_owned(), text: text.to_owned(), tone }
    }
}

/// Keeps `HH:MM` from an RFC 3339 time, or the text itself when it is already short.
#[must_use]
pub fn clock(time: &str) -> &str {
    time.get(11..16).filter(|hhmm| hhmm.as_bytes().get(2) == Some(&b':')).unwrap_or(time)
}

#[cfg(test)]
mod tests {
    use egregore_contracts::{LogBlock, LogRecord, LogTone};

    use super::{LogLine, Tone};

    fn record(verb: &str, text: &str, tone: LogTone, timestamp: &str) -> LogRecord {
        LogRecord {
            seq: 1,
            timestamp: timestamp.to_owned(),
            verb: verb.to_owned(),
            text: text.to_owned(),
            sentences: vec![text.to_owned()],
            tone,
            block: LogBlock::None,
            next_pass: None,
        }
    }

    #[test]
    fn maps_log_record_verb_text_tone_and_clock_time() {
        // Setup
        let rec = record("merged", "PR #12 merged", LogTone::Plain, "2026-12-13T16:42:07-06:00");

        // Execute
        let line = LogLine::from_record(&rec);

        // Assert
        assert_eq!(
            line,
            LogLine {
                time: "16:42".to_owned(),
                verb: "merged".to_owned(),
                text: "PR #12 merged".to_owned(),
                tone: Tone::Plain,
            }
        );
    }

    #[test]
    fn plain_pause_record_shows_the_resume_key_hint() {
        // Setup
        let rec = record("paused", "Run `egregore daemon run`", LogTone::Plain, "2026-12-16T21:02:00-06:00");

        // Execute
        let line = LogLine::from_record(&rec);

        // Assert
        assert_eq!((line.verb.as_str(), line.text.as_str()), ("paused", "hit r to begin polling"));
    }

    #[test]
    fn warning_record_keeps_warning_tone() {
        // Setup
        let rec = record("failed", "worktree teardown failed", LogTone::Warning, "16:42");

        // Execute
        let line = LogLine::from_record(&rec);

        // Assert
        assert_eq!((line.verb.as_str(), line.tone), ("failed", Tone::Warning));
    }
}
