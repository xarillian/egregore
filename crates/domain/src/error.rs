//! Typed domain and operational error definitions.

use std::fmt;
use std::io;

/// Crate-wide result alias using [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Operational and validation failures across Egregore domain, engine, and adapters.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Config(String),
    Classifier(String),
    /// The decision model refused a request larger than it can judge at once.
    TooLargeForModel(String),
    Http(String),
    Tracker(String),
    Forge(String),
    Git(String),
    Database(String),
    RuleCommand(String),
    Validation(String),
    TerminalGone(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Config(msg) => write!(f, "Configuration error: {msg}"),
            Self::Classifier(msg) => write!(f, "Classifier error: {msg}"),
            Self::TooLargeForModel(msg) => write!(f, "Too large for the decision model: {msg}"),
            Self::Http(msg) => write!(f, "HTTP error: {msg}"),
            Self::Tracker(msg) => write!(f, "Issue tracker error: {msg}"),
            Self::Forge(msg) => write!(f, "Code forge error: {msg}"),
            Self::Git(msg) => write!(f, "Git error: {msg}"),
            Self::Database(msg) => write!(f, "SQLite error: {msg}"),
            Self::RuleCommand(msg) => write!(f, "Project rule command error: {msg}"),
            Self::Validation(msg) => write!(f, "Validation error: {msg}"),
            Self::TerminalGone(msg) => write!(f, "Terminal gone: {msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Config(_)
            | Self::Classifier(_)
            | Self::TooLargeForModel(_)
            | Self::Http(_)
            | Self::Tracker(_)
            | Self::Forge(_)
            | Self::Git(_)
            | Self::Database(_)
            | Self::RuleCommand(_)
            | Self::Validation(_)
            | Self::TerminalGone(_) => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}
