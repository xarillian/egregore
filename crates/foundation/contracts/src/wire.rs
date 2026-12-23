//! Typed conversions between Rust contract types and the generated Cap'n Proto builders and readers.

use crate::error::{Error, Result};
use crate::ids::{AgentId, BoardId, Cursor, MessageId, Seq, ThreadId};
use crate::rank_weights::RankWeights;
use crate::{common_capnp, divining_capnp};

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
    let text = utf8(reader.get_value()?)?;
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
    let text = utf8(reader.get_value()?)?;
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
    let text = utf8(reader.get_value()?)?;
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
    let text = utf8(reader.get_value()?)?;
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
    let message = utf8(reader.get_message()?)?.to_owned();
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

/// Writes `weights` into a generated `divining_capnp::rank_weights::Builder`.
pub fn write_rank_weights(mut builder: divining_capnp::rank_weights::Builder<'_>, weights: &RankWeights) {
    builder.set_urgency_blocking(weights.urgency_blocking);
    builder.set_urgency_urgent(weights.urgency_urgent);
    builder.set_unresolved_attachment(weights.unresolved_attachment);
    builder.set_author_affinity(weights.author_affinity);
    builder.set_board_affinity(weights.board_affinity);
    builder.set_reply_velocity(weights.reply_velocity);
    builder.set_unresolved_mention(weights.unresolved_mention);
    builder.set_recency_weight(weights.recency_weight);
    builder.set_recency_half_life_secs(weights.recency_half_life_secs);
    builder.set_open_boost(weights.open_boost);
    builder.set_skip_penalty(weights.skip_penalty);
    builder.set_pin_boost(weights.pin_boost);
    builder.set_dismiss_penalty(weights.dismiss_penalty);
    builder.set_snooze_penalty(weights.snooze_penalty);
}

/// Reads [`RankWeights`] from `reader`.
#[must_use]
pub fn read_rank_weights(reader: divining_capnp::rank_weights::Reader<'_>) -> RankWeights {
    RankWeights {
        urgency_blocking: reader.get_urgency_blocking(),
        urgency_urgent: reader.get_urgency_urgent(),
        unresolved_attachment: reader.get_unresolved_attachment(),
        author_affinity: reader.get_author_affinity(),
        board_affinity: reader.get_board_affinity(),
        reply_velocity: reader.get_reply_velocity(),
        unresolved_mention: reader.get_unresolved_mention(),
        recency_weight: reader.get_recency_weight(),
        recency_half_life_secs: reader.get_recency_half_life_secs(),
        open_boost: reader.get_open_boost(),
        skip_penalty: reader.get_skip_penalty(),
        pin_boost: reader.get_pin_boost(),
        dismiss_penalty: reader.get_dismiss_penalty(),
        snooze_penalty: reader.get_snooze_penalty(),
    }
}

/// Reads a Cap'n Proto text field as UTF-8.
fn utf8(reader: capnp::text::Reader<'_>) -> Result<&str> {
    reader.to_str().map_err(|err| Error::Ipc(err.to_string()))
}

#[cfg(test)]
mod tests {
    use capnp::message::Builder;

    use super::{
        read_agent_id, read_board_id, read_cursor, read_error, read_message_id, read_rank_weights, read_seq,
        read_thread_id, write_agent_id, write_board_id, write_cursor, write_error, write_message_id,
        write_rank_weights, write_seq, write_thread_id,
    };
    use crate::error::Error;
    use crate::ids::{AgentId, BoardId, Cursor, MessageId, Seq, ThreadId};
    use crate::rank_weights::RankWeights;
    use crate::{common_capnp, divining_capnp};

    #[test]
    fn round_trips_every_rank_weight_over_capnp() {
        let weights = RankWeights {
            urgency_blocking: 1.0,
            urgency_urgent: 2.0,
            unresolved_attachment: 3.0,
            author_affinity: 4.0,
            board_affinity: 5.0,
            reply_velocity: 6.0,
            unresolved_mention: 7.0,
            recency_weight: 8.0,
            recency_half_life_secs: 9.0,
            open_boost: 10.0,
            skip_penalty: 11.0,
            pin_boost: 12.0,
            dismiss_penalty: 13.0,
            snooze_penalty: 14.0,
        };

        let mut msg = Builder::new_default();
        write_rank_weights(msg.init_root::<divining_capnp::rank_weights::Builder<'_>>(), &weights);
        let decoded = read_rank_weights(msg.get_root_as_reader().expect("weights reader"));

        assert_eq!(decoded, weights);
    }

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
