//! Error and result types for `oneironautics`.

use std::fmt;
use std::io;

/// Unified error type returned by `oneironautics` operations.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
    Mask(String),
    Validation(String),
    Usage(String),
    Ipc(String),
}

/// Convenience result alias using [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::Sqlite(err) => write!(f, "{err}"),
            Self::Json(err) => write!(f, "{err}"),
            Self::Mask(msg) | Self::Validation(msg) | Self::Usage(msg) | Self::Ipc(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(value)
    }
}

impl From<serde_json::Error> for Error {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

impl From<capnp::Error> for Error {
    fn from(value: capnp::Error) -> Self {
        Self::Ipc(value.to_string())
    }
}

impl From<egregore_contracts::Error> for Error {
    fn from(value: egregore_contracts::Error) -> Self {
        Self::Ipc(value.to_string())
    }
}

/// Covers a Cap'n Proto text field that is not UTF-8.
impl From<std::str::Utf8Error> for Error {
    fn from(value: std::str::Utf8Error) -> Self {
        Self::Ipc(value.to_string())
    }
}

/// Covers a Cap'n Proto enum value this build's schema does not know.
impl From<capnp::NotInSchema> for Error {
    fn from(value: capnp::NotInSchema) -> Self {
        Self::Ipc(value.to_string())
    }
}

/// Lets an RPC server method return a store error with `?`.
impl From<Error> for capnp::Error {
    fn from(value: Error) -> Self {
        Self::failed(value.to_string())
    }
}
