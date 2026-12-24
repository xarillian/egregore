//! Dreams: passes over sessions no earlier dream covered, and the only place notes come from.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};

use crate::error::{Error, Result};
use crate::mask::Masker;

/// The sessions a dream covers: every one that ended before the dream started, that no dream has covered, and that is
/// not the dreamer's own. `?1` is the dream.
const UNCOVERED: &str = "FROM sessions s JOIN dreams d ON d.id = ?1
     WHERE s.ended_at <= d.started_at AND s.id IS NOT d.session_id
       AND NOT EXISTS (SELECT 1 FROM dream_sessions covered WHERE covered.session_id = s.id)";

/// A session waiting for a dream to cover it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncoveredSession {
    pub id: String,
    pub project: String,
    pub started_at: Option<String>,
    pub title: Option<String>,
}

/// A dream that is open, with the sessions it covers, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDream {
    pub id: i64,
    pub sessions: Vec<UncoveredSession>,
}

/// A dream that has ended, with how many sessions it covered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndedDream {
    pub id: i64,
    pub sessions: usize,
}

/// Opens a dream for `dreamer`, the session that dreams, when the harness names it.
///
/// # Errors
///
/// Returns [`Error::Validation`] if a dream is already open, or [`Error::Sqlite`] if the write fails.
pub fn start_dream(conn: &mut Connection, dreamer: Option<&str>) -> Result<OpenDream> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(open) = open_dream(&tx)? {
        return Err(Error::Validation(format!("dream {open} is still open. End it with `oneironautics dream end`")));
    }
    let id = tx.query_row("INSERT INTO dreams (session_id) VALUES (?1) RETURNING id", [dreamer], |r| r.get(0))?;
    let sessions = uncovered_sessions(&tx, id)?;
    tx.commit()?;
    Ok(OpenDream { id, sessions })
}

/// Saves `text` as a note of the open dream, with secrets masked, and returns its ID. `sources` are the events that the
/// note rests on.
///
/// # Errors
///
/// Returns [`Error::Validation`] if no dream is open, the text is blank, or an event is missing, and [`Error::Mask`] or
/// [`Error::Sqlite`] if masking or the write fails.
pub fn write_note(conn: &mut Connection, masker: &dyn Masker, text: &str, sources: &[i64]) -> Result<i64> {
    let text = text.trim();
    if text.is_empty() {
        return Err(Error::Validation("a note cannot be empty".to_owned()));
    }
    let sources: BTreeSet<i64> = sources.iter().copied().collect();
    if sources.is_empty() {
        return Err(Error::Validation("name the events that the note rests on with --from".to_owned()));
    }
    let masked = masker.mask_secrets(&[text.to_owned()])?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let dream = require_open_dream(&tx)?;
    let note = tx.query_row(
        "INSERT INTO notes (dream_id, note) VALUES (?1, ?2) RETURNING id",
        params![dream, masked.concat()],
        |r| r.get(0),
    )?;
    for event in sources {
        let cited = tx.execute(
            "INSERT INTO note_sources (note_id, event_id) SELECT ?1, id FROM events WHERE id = ?2",
            params![note, event],
        )?;
        if cited == 0 {
            return Err(Error::Validation(format!("there is no event {event}")));
        }
    }
    tx.commit()?;
    Ok(note)
}

/// Ends the open dream and records the sessions that it covered.
///
/// A session that went on after the dream started is left for the next dream, which can then see all of it.
///
/// # Errors
///
/// Returns [`Error::Validation`] if no dream is open, or [`Error::Sqlite`] if the write fails.
pub fn end_dream(conn: &mut Connection) -> Result<EndedDream> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let id = require_open_dream(&tx)?;
    let sessions =
        tx.execute(&format!("INSERT INTO dream_sessions (dream_id, session_id) SELECT d.id, s.id {UNCOVERED}"), [id])?;
    tx.execute("UPDATE dreams SET ended_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(EndedDream { id, sessions })
}

fn open_dream(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn.query_row("SELECT id FROM dreams WHERE ended_at IS NULL", [], |r| r.get(0)).optional()?)
}

fn require_open_dream(conn: &Connection) -> Result<i64> {
    open_dream(conn)?
        .ok_or_else(|| Error::Validation("no dream is open. Start one with `oneironautics dream start`".to_owned()))
}

fn uncovered_sessions(conn: &Connection, dream: i64) -> Result<Vec<UncoveredSession>> {
    let mut stmt = conn
        .prepare(&format!("SELECT s.id, s.project, s.started_at, s.title {UNCOVERED} ORDER BY s.started_at, s.id"))?;
    let rows = stmt.query_map([dream], |r| {
        Ok(UncoveredSession { id: r.get(0)?, project: r.get(1)?, started_at: r.get(2)?, title: r.get(3)? })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rusqlite::Connection;

    use super::{end_dream, start_dream, write_note};
    use crate::log::open_log;
    use crate::mask::Masker;

    struct RedactSecret;
    impl Masker for RedactSecret {
        fn mask_secrets(&self, texts: &[String]) -> crate::error::Result<Vec<String>> {
            Ok(texts.iter().map(|text| text.replace("TOPSECRET", "[masked]")).collect())
        }
    }

    /// A log with two finished sessions, one that ends in the future, and one that is dreaming.
    fn log_with_sessions() -> Connection {
        let conn = open_log(Path::new(":memory:")).expect("open");
        conn.execute_batch(
            "INSERT INTO sessions (id, harness, project, cwd, started_at, ended_at) VALUES
                 ('second', 'pi', '/p', '/p', '2026-12-02T00:00:00Z', '2026-12-02T01:00:00Z'),
                 ('first', 'claude', '/p', '/p', '2026-12-01T00:00:00Z', '2026-12-01T01:00:00Z'),
                 ('running', 'claude', '/p', '/p', '2026-12-03T00:00:00Z', '9999-01-01T00:00:00Z'),
                 ('dreamer', 'claude', '/p', '/p', '2026-12-04T00:00:00Z', '2026-12-04T00:01:00Z');
             INSERT INTO events (id, session_id, seq, at, kind, content) VALUES
                 (1, 'first', 0, '2026-12-01T00:00:00Z', 'user', 'a'),
                 (2, 'first', 1, '2026-12-01T00:00:01Z', 'assistant', 'b');",
        )
        .expect("seed");
        conn
    }

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).expect("count")
    }

    #[test]
    fn a_dream_covers_each_finished_session_once() {
        // Setup
        let mut conn = log_with_sessions();

        // Execute
        let dream = start_dream(&mut conn, Some("dreamer")).expect("start");
        let ended = end_dream(&mut conn).expect("end");
        let next = start_dream(&mut conn, Some("dreamer")).expect("start again");

        // Assert
        let listed: Vec<&str> = dream.sessions.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(listed, ["first", "second"]);
        assert_eq!((ended.id, ended.sessions), (dream.id, 2));
        assert_eq!(next.sessions, []);
    }

    #[test]
    fn a_second_dream_cannot_start_while_one_is_open() {
        // Setup
        let mut conn = log_with_sessions();
        start_dream(&mut conn, None).expect("start");

        // Execute
        let second = start_dream(&mut conn, None);

        // Assert
        assert!(second.expect_err("refused").to_string().contains("dream 1 is still open"));
        assert_eq!(count(&conn, "dreams"), 1);
    }

    #[test]
    fn a_note_in_an_open_dream_is_masked_and_cites_each_event_once() {
        // Setup
        let mut conn = log_with_sessions();
        start_dream(&mut conn, None).expect("start");

        // Execute
        let id = write_note(&mut conn, &RedactSecret, " key TOPSECRET ", &[2, 1, 2]).expect("note");

        // Assert
        let note: String =
            conn.query_row("SELECT note FROM notes WHERE id = ?1", [id], |r| r.get(0)).expect("stored note");
        assert_eq!(note, "key [masked]");
        assert_eq!(count(&conn, "note_sources"), 2);
    }

    #[test]
    fn a_note_is_refused_without_an_open_dream_text_or_a_known_event() {
        // Setup
        let mut conn = log_with_sessions();

        // Execute
        let closed = write_note(&mut conn, &RedactSecret, "n", &[1]);
        start_dream(&mut conn, None).expect("start");
        let blank = write_note(&mut conn, &RedactSecret, "  ", &[1]);
        let uncited = write_note(&mut conn, &RedactSecret, "n", &[]);
        let unknown = write_note(&mut conn, &RedactSecret, "n", &[1, 99]);

        // Assert
        assert!(closed.expect_err("closed").to_string().contains("no dream is open"));
        assert!(blank.expect_err("blank").to_string().contains("cannot be empty"));
        assert!(uncited.expect_err("uncited").to_string().contains("--from"));
        assert!(unknown.expect_err("unknown").to_string().contains("no event 99"));
        assert_eq!((count(&conn, "notes"), count(&conn, "note_sources")), (0, 0));
    }

    #[test]
    fn ending_needs_an_open_dream() {
        // Setup
        let mut conn = log_with_sessions();

        // Execute
        let ended = end_dream(&mut conn);

        // Assert
        assert!(ended.expect_err("nothing open").to_string().contains("no dream is open"));
    }
}
