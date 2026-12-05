//! Typed error and result definitions for Egregore.

use std::fmt;
use std::io;

/// Crate-wide result alias using [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Operational and validation failures returned across Egregore subsystems.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Config(String),
    Classifier(String),
    Http(String),
    GitHub(String),
    Jev(String),
    Git(String),
    Database(String),
    RuleCommand(String),
    Validation(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Config(msg) => write!(f, "Configuration error: {msg}"),
            Self::Classifier(msg) => write!(f, "Classifier error: {msg}"),
            Self::Http(msg) => write!(f, "HTTP error: {msg}"),
            Self::GitHub(msg) => write!(f, "GitHub API error: {msg}"),
            Self::Jev(msg) => write!(f, "Jev API error: {msg}"),
            Self::Git(msg) => write!(f, "Git error: {msg}"),
            Self::Database(msg) => write!(f, "SQLite error: {msg}"),
            Self::RuleCommand(msg) => write!(f, "Project rule command error: {msg}"),
            Self::Validation(msg) => write!(f, "Validation error: {msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Config(_)
            | Self::Classifier(_)
            | Self::Http(_)
            | Self::GitHub(_)
            | Self::Jev(_)
            | Self::Git(_)
            | Self::Database(_)
            | Self::RuleCommand(_)
            | Self::Validation(_) => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(err: rusqlite::Error) -> Self {
        Self::Database(err.to_string())
    }
}

impl From<ureq::Error> for Error {
    fn from(err: ureq::Error) -> Self {
        Self::Http(err.to_string())
    }
}
