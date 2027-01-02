//! Typed operational and validation errors shared across Egregore subsystems.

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
    Ipc(String),
    /// The connection to the other end of an IPC call closed before it answered.
    Disconnected(String),
}

const VALIDATION: &str = "Validation error: ";

impl Error {
    /// Returns the reason of the [`Error::Validation`] that `message` carries, without what an RPC and the kind of error
    /// put around it. Returns all of `message` when it carries none.
    #[must_use]
    pub fn validation_reason(message: &str) -> &str {
        message.split_once(VALIDATION).map_or(message, |(_, reason)| reason)
    }

    /// Returns what went wrong without the label of [`Error::Config`], for a message that quotes it.
    #[must_use]
    pub fn into_reason(self) -> String {
        if let Self::Config(reason) = self { reason } else { self.to_string() }
    }

    /// Returns what [`Error::into_reason`] returns, for an error that stays in use.
    #[must_use]
    pub fn reason(&self) -> String {
        if let Self::Config(reason) = self { reason.clone() } else { self.to_string() }
    }
}

/// Returns the error of an undo after the undo time.
#[must_use]
pub fn too_late_to_undo() -> Error {
    Error::Validation("This can no longer be undone.".to_owned())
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
            Self::Validation(msg) => write!(f, "{VALIDATION}{msg}"),
            Self::TerminalGone(msg) => write!(f, "Terminal gone: {msg}"),
            Self::Ipc(msg) | Self::Disconnected(msg) => write!(f, "IPC error: {msg}"),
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
            | Self::TerminalGone(_)
            | Self::Ipc(_)
            | Self::Disconnected(_) => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<capnp::Error> for Error {
    fn from(err: capnp::Error) -> Self {
        // A connection that closes within a message ends it too early rather than disconnecting.
        if matches!(err.kind, capnp::ErrorKind::Disconnected | capnp::ErrorKind::PrematureEndOfFile) {
            Self::Disconnected(err.to_string())
        } else {
            Self::Ipc(err.to_string())
        }
    }
}

impl From<capnp::NotInSchema> for Error {
    fn from(err: capnp::NotInSchema) -> Self {
        Self::Ipc(err.to_string())
    }
}

/// Answers a Cap'n Proto call that failed on an Egregore error with that error's message.
impl From<Error> for capnp::Error {
    fn from(err: Error) -> Self {
        Self::failed(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;
    use std::io;

    use super::Error;

    #[test]
    fn a_reason_drops_the_label_of_a_config_error_and_keeps_any_other_error_whole() {
        // Execute
        let config = Error::Config("bad key".to_owned()).into_reason();
        let git = Error::Git("dirty".to_owned()).into_reason();

        // Assert
        assert_eq!(config, "bad key");
        assert_eq!(git, "Git error: dirty");
    }

    #[test]
    fn a_validation_reason_loses_what_an_rpc_put_around_it_and_any_other_message_stays_whole() {
        // Setup
        let sent = Error::Validation("the answer is empty".to_owned());
        let over_rpc = Error::from(capnp::Error::from(sent)).to_string();
        let other = Error::Database("locked".to_owned()).to_string();

        // Execute
        let reasons = [&over_rpc, &other].map(|message| Error::validation_reason(message));

        // Assert
        assert!(over_rpc.starts_with("IPC error: "), "{over_rpc}");
        assert_eq!(reasons, ["the answer is empty", "SQLite error: locked"]);
    }

    #[test]
    fn display_formats_every_error_variant() {
        // Setup
        let cases = [
            (Error::Io(io::Error::new(io::ErrorKind::NotFound, "missing")), "I/O error: missing"),
            (Error::Config("bad key".to_owned()), "Configuration error: bad key"),
            (Error::Classifier("timeout".to_owned()), "Classifier error: timeout"),
            (Error::TooLargeForModel("99k".to_owned()), "Too large for the decision model: 99k"),
            (Error::Http("502".to_owned()), "HTTP error: 502"),
            (Error::Tracker("404".to_owned()), "Issue tracker error: 404"),
            (Error::Forge("403".to_owned()), "Code forge error: 403"),
            (Error::Git("dirty".to_owned()), "Git error: dirty"),
            (Error::Database("locked".to_owned()), "SQLite error: locked"),
            (Error::RuleCommand("exit 1".to_owned()), "Project rule command error: exit 1"),
            (Error::Validation("empty".to_owned()), "Validation error: empty"),
            (Error::TerminalGone("closed".to_owned()), "Terminal gone: closed"),
            (Error::Ipc("peer mismatch".to_owned()), "IPC error: peer mismatch"),
        ];

        // Execute / Assert
        for (err, expected) in cases {
            assert_eq!(err.to_string(), expected);
        }
    }

    #[test]
    fn source_returns_inner_error_only_for_io() {
        // Setup
        let io_err = Error::from(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        let ipc_err = Error::from(capnp::Error::failed("disconnected".to_owned()));
        let non_io_cases = [
            Error::Config("c".to_owned()),
            Error::Classifier("c".to_owned()),
            Error::TooLargeForModel("c".to_owned()),
            Error::Http("c".to_owned()),
            Error::Tracker("c".to_owned()),
            Error::Forge("c".to_owned()),
            Error::Git("c".to_owned()),
            Error::Database("c".to_owned()),
            Error::RuleCommand("c".to_owned()),
            Error::Validation("c".to_owned()),
            Error::TerminalGone("c".to_owned()),
            ipc_err,
        ];

        // Execute / Assert
        assert!(io_err.source().is_some());
        for err in &non_io_cases {
            assert!(err.source().is_none(), "expected no source for {err}");
        }
    }

    #[test]
    fn from_capnp_error_maps_to_ipc_variant() {
        // Setup
        let capnp_err = capnp::Error::failed("broken pipe".to_owned());

        // Execute
        let err = Error::from(capnp_err);

        // Assert
        assert!(matches!(err, Error::Ipc(ref msg) if msg.contains("broken pipe")));
    }

    #[test]
    fn a_capnp_error_of_a_lost_connection_maps_to_disconnected_with_the_ipc_message() {
        // Setup
        let lost = [
            capnp::Error::disconnected("Peer disconnected.".to_owned()),
            capnp::Error::from_kind(capnp::ErrorKind::PrematureEndOfFile),
        ];

        // Execute
        let errors = lost.map(Error::from);

        // Assert
        for err in errors {
            assert!(matches!(err, Error::Disconnected(_)), "{err:?}");
            assert!(err.to_string().starts_with("IPC error: "), "{err}");
        }
    }

    #[test]
    fn the_reason_of_an_error_is_the_same_for_one_that_stays_in_use() {
        // Setup
        let errors = [Error::Config("no such key".to_owned()), Error::Validation("no such archon".to_owned())];

        // Execute
        let reasons = errors.each_ref().map(Error::reason);

        // Assert
        assert_eq!(reasons[0], "no such key");
        assert_eq!(reasons, errors.map(Error::into_reason));
    }
}
