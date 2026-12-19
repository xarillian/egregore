//! Typed conversions between Rust contract types and generated `common_capnp` builders and readers.

use crate::common_capnp;
use crate::error::{Error, Result};
use crate::ids::{AgentId, BoardId, Cursor, MessageId, Seq, ThreadId};

/// Writes `id` into a generated `common_capnp::board_id::Builder`.
pub fn write_board_id(mut builder: common_capnp::board_id::Builder<'_>, id: &BoardId) {
    builder.set_value(id.as_str());
}

/// Reads and validates a [`BoardId`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the Cap'n Proto field is unreadable or invalid UTF-8, or
/// [`Error::Validation`] if the value is not a valid board ID.
pub fn read_board_id(reader: common_capnp::board_id::Reader<'_>) -> Result<BoardId> {
    let text = reader.get_value()?.to_str().map_err(|err| Error::Ipc(err.to_string()))?;
    BoardId::parse(text)
}

/// Writes `id` into a generated `common_capnp::thread_id::Builder`.
pub fn write_thread_id(mut builder: common_capnp::thread_id::Builder<'_>, id: &ThreadId) {
    builder.set_value(id.as_str());
}

/// Reads and validates a [`ThreadId`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the Cap'n Proto field is unreadable or invalid UTF-8, or
/// [`Error::Validation`] if the value is not a valid thread ID.
pub fn read_thread_id(reader: common_capnp::thread_id::Reader<'_>) -> Result<ThreadId> {
    let text = reader.get_value()?.to_str().map_err(|err| Error::Ipc(err.to_string()))?;
    ThreadId::parse(text)
}

/// Writes `id` into a generated `common_capnp::message_id::Builder`.
pub fn write_message_id(mut builder: common_capnp::message_id::Builder<'_>, id: &MessageId) {
    builder.set_value(id.as_str());
}

/// Reads and validates a [`MessageId`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the Cap'n Proto field is unreadable or invalid UTF-8, or
/// [`Error::Validation`] if the value is not a valid message ID.
pub fn read_message_id(reader: common_capnp::message_id::Reader<'_>) -> Result<MessageId> {
    let text = reader.get_value()?.to_str().map_err(|err| Error::Ipc(err.to_string()))?;
    MessageId::parse(text)
}

/// Writes `id` into a generated `common_capnp::agent_id::Builder`.
pub fn write_agent_id(mut builder: common_capnp::agent_id::Builder<'_>, id: &AgentId) {
    builder.set_value(id.as_str());
}

/// Reads and validates an [`AgentId`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the Cap'n Proto field is unreadable or invalid UTF-8, or
/// [`Error::Validation`] if the value is not a valid agent ID.
pub fn read_agent_id(reader: common_capnp::agent_id::Reader<'_>) -> Result<AgentId> {
    let text = reader.get_value()?.to_str().map_err(|err| Error::Ipc(err.to_string()))?;
    AgentId::parse(text)
}

/// Writes `seq` into a generated `common_capnp::seq::Builder`.
pub fn write_seq(mut builder: common_capnp::seq::Builder<'_>, seq: Seq) {
    builder.set_value(seq.value());
}

/// Reads a [`Seq`] from `reader`.
#[must_use]
pub fn read_seq(reader: common_capnp::seq::Reader<'_>) -> Seq {
    Seq::new(reader.get_value())
}

/// Writes `cursor` into a generated `common_capnp::cursor::Builder`.
pub fn write_cursor(mut builder: common_capnp::cursor::Builder<'_>, cursor: Cursor) {
    builder.set_after_seq(cursor.after_seq());
}

/// Reads a [`Cursor`] from `reader`.
#[must_use]
pub fn read_cursor(reader: common_capnp::cursor::Reader<'_>) -> Cursor {
    Cursor::new(reader.get_after_seq())
}

/// Writes `err` into a generated `common_capnp::error::Builder`.
pub fn write_error(mut builder: common_capnp::error::Builder<'_>, err: &Error) {
    let (kind, message) = match err {
        Error::Io(io_err) => (common_capnp::ErrorKind::Io, io_err.to_string()),
        Error::Config(msg) => (common_capnp::ErrorKind::Config, msg.clone()),
        Error::Validation(msg) => (common_capnp::ErrorKind::Validation, msg.clone()),
        Error::TerminalGone(msg) => (common_capnp::ErrorKind::Unavailable, msg.clone()),
        Error::Classifier(msg)
        | Error::TooLargeForModel(msg)
        | Error::Http(msg)
        | Error::Tracker(msg)
        | Error::Forge(msg)
        | Error::Git(msg)
        | Error::Database(msg)
        | Error::RuleCommand(msg)
        | Error::Ipc(msg) => (common_capnp::ErrorKind::Internal, msg.clone()),
    };
    builder.set_kind(kind);
    builder.set_message(&message);
}

/// Reads an [`Error`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`] if the Cap'n Proto fields cannot be decoded.
pub fn read_error(reader: common_capnp::error::Reader<'_>) -> Result<Error> {
    let message = reader.get_message()?.to_str().map_err(|err| Error::Ipc(err.to_string()))?.to_owned();
    let decoded = match reader.get_kind().map_err(|err| Error::Ipc(err.to_string()))? {
        common_capnp::ErrorKind::Io => Error::Io(std::io::Error::other(message)),
        common_capnp::ErrorKind::Config => Error::Config(message),
        common_capnp::ErrorKind::Validation => Error::Validation(message),
        common_capnp::ErrorKind::Unavailable => Error::TerminalGone(message),
        common_capnp::ErrorKind::NotFound
        | common_capnp::ErrorKind::PermissionDenied
        | common_capnp::ErrorKind::Internal => Error::Ipc(message),
    };
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use capnp::message::Builder;

    use super::{
        read_agent_id, read_board_id, read_cursor, read_error, read_message_id, read_seq, read_thread_id,
        write_agent_id, write_board_id, write_cursor, write_error, write_message_id, write_seq, write_thread_id,
    };
    use crate::common_capnp;
    use crate::error::Error;
    use crate::ids::{AgentId, BoardId, Cursor, MessageId, Seq, ThreadId};

    #[test]
    fn round_trips_ids_seq_and_cursor_over_capnp() {
        // Setup
        let board = BoardId::parse("egregore").expect("board");
        let thread = ThreadId::parse("thr-42").expect("thread");
        let message = MessageId::parse("msg-7").expect("message");
        let agent = AgentId::parse("aeon").expect("agent");
        let seq = Seq::new(19);
        let cursor = Cursor::after(seq);

        // Execute
        let mut board_msg = Builder::new_default();
        write_board_id(board_msg.init_root::<common_capnp::board_id::Builder<'_>>(), &board);
        let got_board = read_board_id(board_msg.get_root_as_reader().expect("board reader")).expect("decoded board");

        let mut thread_msg = Builder::new_default();
        write_thread_id(thread_msg.init_root::<common_capnp::thread_id::Builder<'_>>(), &thread);
        let got_thread =
            read_thread_id(thread_msg.get_root_as_reader().expect("thread reader")).expect("decoded thread");

        let mut message_msg = Builder::new_default();
        write_message_id(message_msg.init_root::<common_capnp::message_id::Builder<'_>>(), &message);
        let got_message =
            read_message_id(message_msg.get_root_as_reader().expect("message reader")).expect("decoded message");

        let mut agent_msg = Builder::new_default();
        write_agent_id(agent_msg.init_root::<common_capnp::agent_id::Builder<'_>>(), &agent);
        let got_agent = read_agent_id(agent_msg.get_root_as_reader().expect("agent reader")).expect("decoded agent");

        let mut seq_msg = Builder::new_default();
        write_seq(seq_msg.init_root::<common_capnp::seq::Builder<'_>>(), seq);
        let got_seq = read_seq(seq_msg.get_root_as_reader().expect("seq reader"));

        let mut cursor_msg = Builder::new_default();
        write_cursor(cursor_msg.init_root::<common_capnp::cursor::Builder<'_>>(), cursor);
        let got_cursor = read_cursor(cursor_msg.get_root_as_reader().expect("cursor reader"));

        // Assert
        assert_eq!(got_board, board);
        assert_eq!(got_thread, thread);
        assert_eq!(got_message, message);
        assert_eq!(got_agent, agent);
        assert_eq!(got_seq, seq);
        assert_eq!(got_cursor, cursor);
    }

    #[test]
    fn round_trips_error_kinds_over_capnp() {
        // Setup
        let cases = [
            Error::Io(std::io::Error::other("disk full")),
            Error::Config("bad value".to_owned()),
            Error::Validation("empty field".to_owned()),
            Error::TerminalGone("pane closed".to_owned()),
            Error::Ipc("stream dropped".to_owned()),
        ];

        // Execute / Assert
        for err in cases {
            let mut msg = Builder::new_default();
            write_error(msg.init_root::<common_capnp::error::Builder<'_>>(), &err);
            let decoded = read_error(msg.get_root_as_reader().expect("error reader")).expect("decoded error");
            assert_eq!(decoded.to_string(), err.to_string());
        }
    }
}
