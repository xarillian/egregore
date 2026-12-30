//! Reads and writes of `held_answers`: what the operator did that the daemon holds so that it can be undone.

use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::{MessageId, Seq, ThreadId};
use egregore_contracts::operator_name;
use egregore_divining_domain::{
    AttachmentVerdict, AuthorRole, HeldAction, HeldAnswer, HeldState, Message, NewReply, NewVerdict, ReactionKind,
    ReactionTarget, Reminder, VerdictKind,
};
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension as _, Row, params};

use crate::reads::mark_read_as_of;
use crate::reminders::{end_reminder, set_reminder};
use crate::specs::{Revision, revise_attachment};
use crate::threads::{attachment_thread_id, insert_reaction, insert_reply, record_verdict, thread_exists};
use crate::{DbResult, DiviningStore, to_i64, to_u64, write_transaction};

/// When an undo time starts, in milliseconds since the epoch, and how long it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndoPeriod {
    pub now_ms: u64,
    pub undo_ms: u64,
}

/// What a held action wrote to the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardWrite {
    Reply(Message, Seq),
    Verdict(AttachmentVerdict),
    /// The row id of the reaction.
    Reaction(i64),
    Reminder,
}

/// What [`DiviningStore::apply_held`] did with an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Application {
    Written(BoardWrite),
    /// The board refused it, and it now shows as not applied.
    Refused {
        thread_id: ThreadId,
        reason: String,
    },
    /// Nothing was left to write: the operator undid it, it was written already, or it is a
    /// reaction or a reminder.
    Gone,
}

impl DiviningStore {
    /// Holds `action` for `period` and returns its id. A reply or an answer stays off the board until
    /// [`Self::apply_held`]. A reaction or a reminder is set at once, and [`Self::undo_held`] takes it back.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the board would refuse `action` now or an answer to its attachment already
    /// waits, and [`Error::Database`] on SQLite failure.
    pub fn hold(&self, action: &HeldAction, period: UndoPeriod) -> Result<u64> {
        match action {
            HeldAction::Reaction { .. } | HeldAction::Reminder { .. } => self.hold_applied(action, period),
            HeldAction::Reply { .. } | HeldAction::Verdict { .. } | HeldAction::Revision { .. } => {
                self.hold_answer(action, period)
            }
        }
    }

    fn hold_answer(&self, action: &HeldAction, period: UndoPeriod) -> Result<u64> {
        refuse_second_answer(&self.conn, action)?;
        let thread_id = self.check_applies(action, period.now_ms)?;
        let row = NewRow { thread_id: &thread_id, action, state: HeldState::Waiting, reaction_id: None };
        insert_row(&self.conn, &row, period)
    }

    /// Writes `action` to the board at once, and holds what undoes it.
    fn hold_applied(&self, action: &HeldAction, period: UndoPeriod) -> Result<u64> {
        let tx = write_transaction(&self.conn)?;
        let thread_id = thread_of(&tx, action)?;
        let reaction_id = match write_action(&tx, action, period.now_ms)? {
            BoardWrite::Reaction(id) => Some(id),
            BoardWrite::Reminder | BoardWrite::Reply(..) | BoardWrite::Verdict(_) => None,
        };
        let row = NewRow { thread_id: &thread_id, action, state: HeldState::Applied, reaction_id };
        let id = insert_row(&tx, &row, period)?;
        tx.commit().db()?;
        Ok(id)
    }

    /// Writes `action` to the board and takes it back, so that an invalid one fails before it is held. Returns the
    /// thread it is on.
    fn check_applies(&self, action: &HeldAction, now_ms: u64) -> Result<ThreadId> {
        // Dropping the transaction rolls the write back.
        let tx = write_transaction(&self.conn)?;
        write_action(&tx, action, now_ms)?;
        thread_of(&tx, action)
    }

    /// Ends the undo time of `id`: writes a waiting answer to the board, and forgets it or a reaction or
    /// a reminder, which is there already, in one transaction.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure. A waiting answer then still waits, so the caller can try again.
    /// A board that refuses the answer is not an error: see [`Application::Refused`].
    pub fn apply_held(&self, id: u64, now_ms: u64) -> Result<Application> {
        let tx = write_transaction(&self.conn)?;
        let Some(held) = read_held(&tx, id)?.filter(|held| held.state != HeldState::NotApplied) else {
            return Ok(Application::Gone);
        };
        if held.state == HeldState::Applied {
            delete_row(&tx, id)?;
            tx.commit().db()?;
            return Ok(Application::Gone);
        }
        // The operator read the thread when they answered it, so what came since stays unread. The board keeps its
        // times in seconds.
        let answered_at = to_i64(held.undo_until_ms.saturating_sub(held.undo_ms) / 1000, "answered_at")?;
        let write = || {
            keep_dismissed(&tx, &held.thread_id, now_ms)?;
            write_action(&tx, &held.action, now_ms)
        };
        match mark_read_as_of(&tx, held.thread_id.as_str(), answered_at, write) {
            Ok(written) => {
                delete_row(&tx, id)?;
                tx.commit().db()?;
                Ok(Application::Written(written))
            }
            Err(Error::Validation(reason)) => {
                drop(tx);
                self.conn
                    .execute(
                        "UPDATE held_answers SET state = 'not_applied', reason = ?2 WHERE id = ?1",
                        params![to_i64(id, "id")?, reason],
                    )
                    .db()?;
                Ok(Application::Refused { thread_id: held.thread_id, reason })
            }
            Err(err) => Err(err),
        }
    }

    /// Forgets the held action `id`. A waiting answer then never reaches the board, one that was not applied is
    /// discarded, a reaction comes off the board, and a reminder ends.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if nothing is held under `id`, and [`Error::Database`] on SQLite failure.
    pub fn undo_held(&self, id: u64) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        let Some(held) = read_held(&tx, id)? else {
            return Err(Error::Validation("This can no longer be undone.".to_owned()));
        };
        match &held.action {
            HeldAction::Reminder { thread_id, .. } => end_reminder(&tx, thread_id)?,
            HeldAction::Reaction { .. } => {
                let reaction = "DELETE FROM reactions WHERE id = (SELECT reaction_id FROM held_answers WHERE id = ?1)";
                tx.execute(reaction, params![to_i64(id, "id")?]).db()?;
            }
            HeldAction::Reply { .. } | HeldAction::Verdict { .. } | HeldAction::Revision { .. } => {}
        }
        delete_row(&tx, id)?;
        tx.commit().db()
    }

    /// Holds the answer `id`, which was not applied, for a new undo time.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `id` is not an answer that was not applied, if the board would refuse it now, or
    /// if another answer to its attachment waits, and [`Error::Database`] on SQLite failure.
    pub fn send_again(&self, id: u64, period: UndoPeriod) -> Result<()> {
        let held = read_held(&self.conn, id)?.filter(|held| held.state == HeldState::NotApplied);
        let Some(held) = held else {
            return Err(Error::Validation("This can no longer be sent again.".to_owned()));
        };
        refuse_second_answer(&self.conn, &held.action)?;
        self.check_applies(&held.action, period.now_ms)?;
        self.conn
            .execute(
                "UPDATE held_answers SET state = 'waiting', reason = '', undo_until_ms = ?2, undo_ms = ?3
                 WHERE id = ?1",
                params![to_i64(id, "id")?, undo_until(period)?, to_i64(period.undo_ms, "undo_ms")?],
            )
            .db()?;
        Ok(())
    }

    /// Lists every held action, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
    pub fn held_answers(&self) -> Result<Vec<HeldAnswer>> {
        read_all_held(&self.conn)
    }

    /// Lists the ids of the waiting answers, in the order their undo times end.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn waiting_ids(&self) -> Result<Vec<u64>> {
        let mut stmt =
            self.conn.prepare("SELECT id FROM held_answers WHERE state = 'waiting' ORDER BY undo_until_ms, id").db()?;
        let ids = stmt.query_map([], |r| r.get::<_, i64>(0)).db()?.collect::<rusqlite::Result<Vec<_>>>().db()?;
        ids.into_iter().map(|id| to_u64(id, "id")).collect()
    }

    /// Marks every waiting answer as not applied for `reason` and forgets every reaction and reminder, which stay
    /// on the board. Returns the answers it marked.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
    pub fn mark_not_applied(&self, reason: &str) -> Result<Vec<HeldAnswer>> {
        let tx = write_transaction(&self.conn)?;
        let mut left = read_all_held(&tx)?;
        left.retain(|held| held.state == HeldState::Waiting);
        tx.execute("UPDATE held_answers SET state = 'not_applied', reason = ?1 WHERE state = 'waiting'", [reason])
            .db()?;
        tx.execute("DELETE FROM held_answers WHERE state = 'applied'", []).db()?;
        tx.commit().db()?;
        Ok(left)
    }
}

/// Renews a dismissal that still stands on `thread_id`. The operator's own answer is no news to them, so it does not bring
/// back a thread they dismissed.
fn keep_dismissed(conn: &Connection, thread_id: &ThreadId, now_ms: u64) -> Result<()> {
    conn.execute(
        "UPDATE reactions SET created_at = MAX(created_at, ?3)
         WHERE target_kind = 'thread' AND thread_id = ?1 AND kind = ?2
           AND created_at >= (SELECT last_activity_at FROM threads WHERE id = ?1)",
        params![thread_id.as_str(), ReactionKind::Dismiss.as_str(), to_i64(now_ms / 1000, "created_at")?],
    )
    .db()
    .map(drop)
}

/// Writes `action` to the board as the operator, at `now_ms`.
fn write_action(conn: &Connection, action: &HeldAction, now_ms: u64) -> Result<BoardWrite> {
    // The board keeps its times in seconds.
    let at = now_ms / 1000;
    match action {
        HeldAction::Reply { thread_id, parent_message_id, body } => {
            let reply = NewReply {
                parent_message_id: parent_message_id.clone(),
                ..NewReply::by_operator(thread_id.clone(), body.clone(), at)
            };
            insert_reply(conn, &reply).map(|(message, seq)| BoardWrite::Reply(message, seq))
        }
        HeldAction::Verdict { verdict: VerdictKind::Revise, .. } => {
            Err(Error::Validation("a revise answer carries the revised spec".to_owned()))
        }
        HeldAction::Verdict { attachment_id, verdict, choice, note } => {
            let verdict = NewVerdict {
                choice: choice.clone(),
                note: note.clone(),
                ..NewVerdict::by_operator(attachment_id.clone(), *verdict, at)
            };
            record_verdict(conn, &verdict).map(BoardWrite::Verdict)
        }
        HeldAction::Revision { attachment_id, body, note } => {
            let actor_id = operator_name();
            let revision = Revision {
                attachment_id,
                actor_id: &actor_id,
                actor_role: AuthorRole::Operator,
                body,
                note,
                resolved_at: at,
            };
            revise_attachment(conn, &revision).map(|(_spec, verdict)| BoardWrite::Verdict(verdict))
        }
        HeldAction::Reaction { target, reaction } => {
            insert_reaction(conn, target, &operator_name(), *reaction, at).map(BoardWrite::Reaction)
        }
        HeldAction::Reminder { thread_id, when } => {
            let reminder = Reminder { due_at: when.due_at(at, &TimeZone::system())? };
            set_reminder(conn, thread_id, reminder).map(|()| BoardWrite::Reminder)
        }
    }
}

/// Returns the thread `action` is on.
fn thread_of(conn: &Connection, action: &HeldAction) -> Result<ThreadId> {
    let (thread, id) = match action {
        HeldAction::Reply { thread_id, .. }
        | HeldAction::Reminder { thread_id, .. }
        | HeldAction::Reaction { target: ReactionTarget::Thread(thread_id), .. } => {
            (thread_exists(conn, thread_id)?.then(|| thread_id.clone()), thread_id.as_str())
        }
        HeldAction::Reaction { target: ReactionTarget::Message(message_id), .. } => {
            (message_thread_id(conn, message_id)?, message_id.as_str())
        }
        HeldAction::Verdict { attachment_id, .. } | HeldAction::Revision { attachment_id, .. } => {
            (attachment_thread_id(conn, attachment_id)?, attachment_id.as_str())
        }
    };
    thread.ok_or_else(|| Error::Validation(format!("`{id}` was not found")))
}

fn message_thread_id(conn: &Connection, message_id: &MessageId) -> Result<Option<ThreadId>> {
    let raw: Option<String> = conn
        .query_row("SELECT thread_id FROM messages WHERE id = ?1", [message_id.as_str()], |r| r.get(0))
        .optional()
        .db()?;
    raw.map(|s| ThreadId::parse(&s)).transpose()
}

/// Refuses an answer to an attachment that another answer waits on.
fn refuse_second_answer(conn: &Connection, action: &HeldAction) -> Result<()> {
    let Some(attachment) = action.attachment_id() else { return Ok(()) };
    let waits: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM held_answers WHERE attachment_id = ?1 AND state = 'waiting'",
            [attachment.as_str()],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    match waits {
        Some(_) => Err(Error::Validation(format!("an answer to `{attachment}` already waits"))),
        None => Ok(()),
    }
}

/// A `held_answers` row to insert.
struct NewRow<'a> {
    thread_id: &'a ThreadId,
    action: &'a HeldAction,
    state: HeldState,
    reaction_id: Option<i64>,
}

fn insert_row(conn: &Connection, row: &NewRow<'_>, period: UndoPeriod) -> Result<u64> {
    conn.execute(
        "INSERT INTO held_answers
         (thread_id, attachment_id, action_json, state, reaction_id, undo_until_ms, undo_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            row.thread_id.as_str(),
            row.action.attachment_id().map(|id| id.as_str()),
            row.action.to_json()?,
            row.state.as_str(),
            row.reaction_id,
            undo_until(period)?,
            to_i64(period.undo_ms, "undo_ms")?,
        ],
    )
    .db()?;
    to_u64(conn.last_insert_rowid(), "held_answers.id")
}

pub(crate) fn undo_until(period: UndoPeriod) -> Result<i64> {
    to_i64(period.now_ms.saturating_add(period.undo_ms), "undo_until_ms")
}

fn delete_row(conn: &Connection, id: u64) -> Result<()> {
    conn.execute("DELETE FROM held_answers WHERE id = ?1", params![to_i64(id, "id")?]).db()?;
    Ok(())
}

const HELD_SELECT: &str = "SELECT h.id, h.thread_id, t.title, h.action_json, h.state, h.reason, h.undo_until_ms, \
                           h.undo_ms FROM held_answers h JOIN threads t ON t.id = h.thread_id";

fn read_held(conn: &Connection, id: u64) -> Result<Option<HeldAnswer>> {
    let row = conn
        .query_row(&format!("{HELD_SELECT} WHERE h.id = ?1"), params![to_i64(id, "id")?], read_row)
        .optional()
        .db()?;
    row.map(decode_row).transpose()
}

fn read_all_held(conn: &Connection) -> Result<Vec<HeldAnswer>> {
    let mut stmt = conn.prepare(&format!("{HELD_SELECT} ORDER BY h.id")).db()?;
    let rows = stmt.query_map([], read_row).db()?.collect::<rusqlite::Result<Vec<_>>>().db()?;
    rows.into_iter().map(decode_row).collect()
}

type RawRow = (i64, String, String, String, String, String, i64, i64);

fn read_row(r: &Row<'_>) -> rusqlite::Result<RawRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
}

fn decode_row(row: RawRow) -> Result<HeldAnswer> {
    let (id, thread_id, thread_title, action_json, state, reason, undo_until_ms, undo_ms) = row;
    Ok(HeldAnswer {
        id: to_u64(id, "id")?,
        thread_id: ThreadId::parse(&thread_id)?,
        thread_title,
        action: HeldAction::from_json(&action_json)?,
        state: HeldState::parse(&state)?,
        reason,
        undo_until_ms: to_u64(undo_until_ms, "undo_until_ms")?,
        undo_ms: to_u64(undo_ms, "undo_ms")?,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use egregore_contracts::error::Error;
    use egregore_contracts::ids::ThreadId;
    use egregore_divining_domain::{
        AttachmentId, AttachmentPayload, AuthorRole, HeldAction, HeldState, MessageId, NewReply, NewSpec, NewVerdict,
        ReactionKind, ReactionTarget, RequestedFile, ThreadDetail, ThreadFilter, ThreadStatus, VerdictKind,
    };
    use proptest::prelude::*;
    use proptest::sample::Index;
    use rusqlite::Connection;

    use super::{Application, UndoPeriod};
    use crate::DiviningStore;
    use crate::tests::{new_database, post_by, thread_opened};

    const PERIOD: UndoPeriod = UndoPeriod { now_ms: 10_000_000, undo_ms: 8_000 };

    fn post(store: &DiviningStore, payload: AttachmentPayload) -> ThreadDetail {
        post_by(store, "servitor-1", vec![payload])
    }

    fn file_request() -> AttachmentPayload {
        let file = RequestedFile { path: "Cargo.toml".to_owned(), reason: "add dep".to_owned(), change: None };
        AttachmentPayload::FileRequest { files: vec![file], fingerprint: None }
    }

    fn spec_draft(store: &DiviningStore) -> AttachmentPayload {
        let saved = store
            .save_spec(&NewSpec {
                repo: "acme/app".to_owned(),
                issue: "#7".to_owned(),
                episode: 0,
                commit_sha: String::new(),
                author_id: "servitor-1".to_owned(),
                body: "# Spec".to_owned(),
                created_at: 1_000,
            })
            .expect("save spec");
        AttachmentPayload::SpecDraft {
            repo: saved.repo,
            issue: saved.issue,
            episode: saved.episode,
            spec_id: saved.id,
            revision: saved.revision,
            spec_path: String::new(),
            commit_sha: String::new(),
        }
    }

    fn reply(thread_id: &ThreadId, body: &str) -> HeldAction {
        HeldAction::Reply { thread_id: thread_id.clone(), parent_message_id: None, body: body.to_owned() }
    }

    fn verdict(attachment_id: &AttachmentId, verdict: VerdictKind) -> HeldAction {
        HeldAction::Verdict { attachment_id: attachment_id.clone(), verdict, choice: None, note: String::new() }
    }

    fn board_of(store: &DiviningStore, thread_id: &ThreadId) -> (ThreadDetail, usize) {
        let detail = store.get_thread(thread_id).expect("read").expect("thread");
        let events = store.events_since(egregore_contracts::ids::Cursor::START, 0).expect("events").len();
        (detail, events)
    }

    #[test]
    fn an_answer_the_board_would_refuse_is_refused_when_it_is_held_and_leaves_nothing_behind() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let files = post(&store, file_request());
        let spec = post(&store, spec_draft(&store));
        let thread = &files.summary.id;
        let attachment = &spec.attachments[0].id;
        let before = (board_of(&store, thread), board_of(&store, &spec.summary.id));
        let invalid = [
            reply(thread, "   "),
            reply(&ThreadId::parse("thr-99").expect("id"), "Yes"),
            verdict(&AttachmentId::parse("att-99").expect("id"), VerdictKind::Approve),
            verdict(&files.attachments[0].id, VerdictKind::Ack),
            verdict(attachment, VerdictKind::Refuse),
            verdict(attachment, VerdictKind::Revise),
            HeldAction::Revision { attachment_id: attachment.clone(), body: " ".to_owned(), note: String::new() },
            HeldAction::Reaction {
                target: ReactionTarget::Thread(ThreadId::parse("thr-99").expect("id")),
                reaction: ReactionKind::Pin,
            },
        ];

        // Execute
        let accepted: Vec<&HeldAction> = invalid.iter().filter(|action| store.hold(action, PERIOD).is_ok()).collect();

        // Assert
        assert_eq!(accepted, Vec::<&HeldAction>::new());
        assert_eq!(store.held_answers().expect("held"), []);
        assert_eq!((board_of(&store, thread), board_of(&store, &spec.summary.id)), before);
        assert_eq!(store.latest_spec("acme/app", "#7", None).expect("spec").expect("saved").revision, 1);
    }

    #[test]
    fn what_an_agent_posts_during_the_undo_time_stays_unread_once_the_answer_is_applied() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request()).summary.id;
        let held = store.hold(&reply(&thread, "Yes"), PERIOD).expect("hold");
        let posted_at = PERIOD.now_ms / 1000 + 3;
        let meanwhile = NewReply {
            author_id: "servitor-1".to_owned(),
            author_role: AuthorRole::Servitor,
            ..NewReply::by_operator(thread.clone(), "Wait.".to_owned(), posted_at)
        };
        store.add_reply(&meanwhile).expect("reply");

        // Execute
        store.apply_held(held, PERIOD.now_ms + PERIOD.undo_ms).expect("apply");

        // Assert
        assert_eq!(store.operator_reads().expect("reads").get(&thread), Some(&(PERIOD.now_ms / 1000)));
    }

    #[test]
    fn a_thread_the_operator_opens_during_the_undo_time_stays_read_from_then_once_the_answer_is_applied() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request()).summary.id;
        let held = store.hold(&reply(&thread, "Yes"), PERIOD).expect("hold");
        let opened_at = PERIOD.now_ms / 1000 + 3;
        store.record_engagement(&[thread_opened(&thread, opened_at)]).expect("open");

        // Execute
        store.apply_held(held, PERIOD.now_ms + PERIOD.undo_ms).expect("apply");

        // Assert
        assert_eq!(store.operator_reads().expect("reads").get(&thread), Some(&opened_at));
    }

    #[test]
    fn an_applied_answer_is_dated_in_seconds_at_the_time_it_was_applied() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request());
        let answers = [reply(&thread.summary.id, "Yes"), verdict(&thread.attachments[0].id, VerdictKind::Approve)];
        let held = answers.map(|answer| store.hold(&answer, PERIOD).expect("hold"));

        // Execute
        for id in held {
            store.apply_held(id, 20_000_500).expect("apply");
        }

        // Assert
        let detail = board_of(&store, &thread.summary.id).0;
        let resolved_at = detail.attachments[0].verdict.as_ref().map(|verdict| verdict.resolved_at);
        assert_eq!((detail.messages[0].created_at, resolved_at), (20_000, Some(20_000)));
    }

    #[test]
    fn an_answer_to_an_attachment_that_got_a_verdict_during_the_undo_time_is_not_applied_and_says_why() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request());
        let attachment = &thread.attachments[0].id;
        let id = store.hold(&verdict(attachment, VerdictKind::Approve), PERIOD).expect("hold");
        let elsewhere = NewVerdict::by_operator(attachment.clone(), VerdictKind::Refuse, 10_003);
        let given = store.submit_verdict(&elsewhere).expect("verdict");

        // Execute
        let applied = store.apply_held(id, 20_000_000).expect("apply");
        let held = store.held_answers().expect("held");
        let again = store.send_again(id, PERIOD);

        // Assert
        let reason = format!("attachment `{attachment}` already has a verdict");
        assert_eq!(applied, Application::Refused { thread_id: thread.summary.id.clone(), reason: reason.clone() });
        assert_eq!((held[0].state, &held[0].reason), (HeldState::NotApplied, &reason));
        assert!(again.is_err());
        assert_eq!(board_of(&store, &thread.summary.id).0.attachments[0].verdict, Some(given));
    }

    /// Creates a trigger that fails every `statement`, such as `INSERT ON thread_events`, as a full disk would.
    fn fail_each(store: &DiviningStore, statement: &str) {
        let trigger =
            format!("CREATE TRIGGER fail_apply BEFORE {statement} BEGIN SELECT RAISE(ABORT, 'disk full'); END");
        store.conn.execute_batch(&trigger).expect("trigger");
    }

    fn end_failures(store: &DiviningStore) {
        store.conn.execute_batch("DROP TRIGGER fail_apply").expect("drop");
    }

    #[test]
    fn an_answer_that_a_database_error_kept_off_the_board_still_waits_and_is_written_by_the_next_apply() {
        for statement in ["INSERT ON thread_events", "DELETE ON held_answers"] {
            // Setup
            let store = DiviningStore::open_in_memory().expect("store");
            let thread = post(&store, file_request());
            let id = store.hold(&verdict(&thread.attachments[0].id, VerdictKind::Approve), PERIOD).expect("hold");
            let before = (board_of(&store, &thread.summary.id), store.held_answers().expect("held"));

            // Execute
            fail_each(&store, statement);
            let failed = store.apply_held(id, 20_000_000);
            let after = (board_of(&store, &thread.summary.id), store.held_answers().expect("held"));
            end_failures(&store);
            let retried = store.apply_held(id, 30_000_000);

            // Assert
            assert!(matches!(failed, Err(Error::Database(_))), "{statement}: {failed:?}");
            assert_eq!(after, before, "{statement}");
            assert!(matches!(retried, Ok(Application::Written(_))), "{statement}: {retried:?}");
        }
    }

    #[test]
    fn the_waiting_ids_are_those_of_waiting_answers_only_in_the_order_their_undo_times_end() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request()).summary.id;
        store.hold(&reply(&thread, "Not applied"), PERIOD).expect("hold");
        store.mark_not_applied("restarted").expect("mark");
        let pin = HeldAction::Reaction { target: ReactionTarget::Thread(thread.clone()), reaction: ReactionKind::Pin };
        store.hold(&pin, PERIOD).expect("pin");
        let last = store.hold(&reply(&thread, "Last"), PERIOD).expect("hold");
        let first = store.hold(&reply(&thread, "First"), UndoPeriod { undo_ms: 5_000, ..PERIOD }).expect("hold");

        // Execute
        let waiting = store.waiting_ids().expect("waiting");

        // Assert
        assert_eq!(waiting, [first, last]);
    }

    #[test]
    fn a_second_answer_to_an_attachment_is_refused_while_the_first_waits() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request());
        let attachment = &thread.attachments[0].id;
        store.hold(&verdict(attachment, VerdictKind::Approve), PERIOD).expect("hold");

        // Execute
        let second = store.hold(&verdict(attachment, VerdictKind::Refuse), PERIOD);

        // Assert
        assert!(second.expect_err("second").to_string().contains("already waits"));
        assert_eq!(store.held_answers().expect("held").len(), 1);
    }

    #[test]
    fn a_reaction_is_on_the_board_at_once_and_comes_off_when_undone_until_it_is_forgotten() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request()).summary.id;
        let dismiss =
            HeldAction::Reaction { target: ReactionTarget::Thread(thread.clone()), reaction: ReactionKind::Dismiss };
        let reactions =
            || -> i64 { store.conn.query_row("SELECT COUNT(*) FROM reactions", [], |r| r.get(0)).expect("count") };

        // Execute
        let undone = store.hold(&dismiss, PERIOD).expect("hold");
        let held = reactions();
        let state = store.held_answers().expect("held")[0].state;
        store.undo_held(undone).expect("undo");
        let after_undo = reactions();
        let kept = store.hold(&dismiss, PERIOD).expect("hold again");
        store.apply_held(kept, PERIOD.now_ms).expect("end the undo time");
        let late = store.undo_held(kept);

        // Assert
        assert_eq!((state, held, after_undo, reactions()), (HeldState::Applied, 1, 0, 1));
        assert!(late.expect_err("too late").to_string().contains("This can no longer be undone."));
    }

    fn react(store: &DiviningStore, thread: &ThreadId, reaction: ReactionKind) -> u64 {
        let target = ReactionTarget::Thread(thread.clone());
        store.hold(&HeldAction::Reaction { target, reaction }, PERIOD).expect("hold")
    }

    fn flags(store: &DiviningStore, thread: &ThreadId) -> (bool, bool) {
        let snapshots = store.load_rank_snapshots(None, ThreadFilter::All, 0, 0).expect("snapshots");
        let snapshot = snapshots.iter().find(|snapshot| snapshot.summary.id == *thread).expect("snapshot");
        (snapshot.pinned.is_present(), snapshot.dismissed_at.is_some())
    }

    #[test]
    fn removing_a_pin_after_its_undo_time_unpins_the_thread_and_leaves_its_other_reactions() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request()).summary.id;
        let other = post(&store, file_request()).summary.id;
        for (on, kind) in [
            (&thread, ReactionKind::Pin),
            (&thread, ReactionKind::Pin),
            (&thread, ReactionKind::Dismiss),
            (&other, ReactionKind::Pin),
        ] {
            let held = react(&store, on, kind);
            store.apply_held(held, PERIOD.now_ms).expect("end the undo time");
        }

        // Execute
        let before = (flags(&store, &thread), flags(&store, &other));
        store.remove_reaction(&thread, ReactionKind::Pin).expect("remove");
        store.remove_reaction(&thread, ReactionKind::Pin).expect("remove what is not there");

        // Assert
        assert_eq!(before, ((true, true), (true, false)));
        assert_eq!((flags(&store, &thread), flags(&store, &other)), ((false, true), (true, false)));
    }

    #[test]
    fn removing_a_pin_forgets_its_undo() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request()).summary.id;
        let pin = react(&store, &thread, ReactionKind::Pin);
        let dismissal = react(&store, &thread, ReactionKind::Dismiss);

        // Execute
        store.remove_reaction(&thread, ReactionKind::Pin).expect("remove");

        // Assert
        let held: Vec<u64> = store.held_answers().expect("held").iter().map(|held| held.id).collect();
        assert_eq!(held, [dismissal]);
        assert!(store.undo_held(pin).is_err());
    }

    #[test]
    fn a_dismissal_outlasts_an_answer_held_before_it_and_ends_with_later_activity() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request()).summary.id;
        let stands = || {
            let snapshots = store.load_rank_snapshots(None, ThreadFilter::All, 0, 0).expect("snapshots");
            snapshots[0].dismissed_at >= Some(snapshots[0].summary.last_activity_at)
        };
        let reply = HeldAction::Reply { thread_id: thread.clone(), body: "Later".to_owned(), parent_message_id: None };
        let first = store.hold(&reply, PERIOD).expect("hold");
        react(&store, &thread, ReactionKind::Dismiss);

        // Execute
        store.apply_held(first, PERIOD.now_ms + 60_000).expect("apply");
        let after_own_reply = stands();
        store
            .add_reply(&NewReply {
                id: None,
                thread_id: thread.clone(),
                parent_message_id: None,
                author_id: "servitor-1".to_owned(),
                author_role: AuthorRole::Servitor,
                body: "One more thing".to_owned(),
                created_at: PERIOD.now_ms / 1000 + 90,
            })
            .expect("reply");
        let after_other_reply = stands();
        let second = store.hold(&reply, PERIOD).expect("hold");
        store.apply_held(second, PERIOD.now_ms + 120_000).expect("apply");

        // Assert
        assert_eq!((after_own_reply, after_other_reply, stands()), (true, false, false));
    }

    #[test]
    fn a_thread_counts_as_dismissed_from_its_newest_dismissal() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request()).summary.id;
        let other = post(&store, file_request()).summary.id;
        let target = ReactionTarget::Thread(thread.clone());
        for (kind, at) in [(ReactionKind::Dismiss, 30), (ReactionKind::Dismiss, 20), (ReactionKind::Pin, 40)] {
            store.add_reaction(&target, "operator", kind, at).expect("react");
        }

        // Execute
        let snapshots = store.load_rank_snapshots(None, ThreadFilter::All, 0, 0).expect("snapshots");

        // Assert
        let dismissals: BTreeMap<_, _> =
            snapshots.into_iter().map(|snapshot| (snapshot.summary.id, snapshot.dismissed_at)).collect();
        assert_eq!(dismissals, BTreeMap::from([(thread, Some(30)), (other, None)]));
    }

    #[test]
    fn an_answer_left_waiting_is_marked_not_applied_and_can_be_sent_again() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, file_request());
        let id = store.hold(&verdict(&thread.attachments[0].id, VerdictKind::Approve), PERIOD).expect("hold");

        // Execute
        let left = store.mark_not_applied("The daemon stopped before it applied this.").expect("mark");
        let applied_while_marked = store.apply_held(id, 20_000_000).expect("apply");
        let marked = store.held_answers().expect("held");
        store.send_again(id, UndoPeriod { now_ms: 30_000_000, undo_ms: 5_000 }).expect("send again");
        let again = store.held_answers().expect("held");
        let applied = store.apply_held(id, 40_000_000).expect("apply");

        // Assert
        assert_eq!(left.len(), 1);
        assert_eq!(applied_while_marked, Application::Gone);
        assert_eq!(marked[0].state, HeldState::NotApplied);
        assert_eq!(marked[0].reason, "The daemon stopped before it applied this.");
        assert_eq!((again[0].state, again[0].reason.as_str()), (HeldState::Waiting, ""));
        assert_eq!((again[0].undo_until_ms, again[0].undo_ms), (30_005_000, 5_000));
        assert!(matches!(applied, Application::Written(_)), "{applied:?}");
        assert_eq!(board_of(&store, &thread.summary.id).0.summary.status, ThreadStatus::Resolved);
    }

    #[test]
    fn opening_the_database_again_while_an_answer_waits_leaves_it_waiting() {
        // Setup
        let path = new_database("held-second-open");
        let store = DiviningStore::open(&path).expect("open");
        let thread = post(&store, file_request()).summary.id;
        store.hold(&reply(&thread, "Yes"), PERIOD).expect("hold");

        // Execute
        let other = DiviningStore::open(&path).expect("open again");

        // Assert
        assert_eq!(other.held_answers().expect("held")[0].state, HeldState::Waiting);
    }

    #[test]
    fn a_database_from_before_held_answers_gets_that_table_and_the_work_reactions() {
        // Setup
        let path = new_database("held-upgrade");
        {
            drop(DiviningStore::open(&path).expect("open"));
            let old = Connection::open(&path).expect("raw connection");
            old.execute_batch(
                "DROP TABLE held_answers;
                 DROP TABLE work_reactions;
                 DELETE FROM schema_migrations WHERE component = 'divining' AND version >= 8;",
            )
            .expect("make the older database");
        }

        // Execute
        let upgraded = DiviningStore::open(&path).expect("upgrade");
        let version: i64 = upgraded
            .conn
            .query_row("SELECT MAX(version) FROM schema_migrations WHERE component = 'divining'", [], |r| r.get(0))
            .expect("version");

        // Assert
        assert_eq!(upgraded.held_answers().expect("held"), []);
        assert_eq!(upgraded.work_reactions().expect("reactions"), []);
        assert_eq!(version, 12);
        drop(std::fs::remove_file(&path));
    }

    #[test]
    fn a_revision_that_fails_after_saving_the_spec_leaves_no_saved_spec() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, spec_draft(&store));
        let attachment = &thread.attachments[0].id;
        let approve = verdict(attachment, VerdictKind::Approve);
        let id = store.hold(&approve, PERIOD).expect("hold");
        store.apply_held(id, 20_000_000).expect("apply");

        // Execute
        let revised = store.revise_spec_attachment(attachment, "operator", AuthorRole::Operator, "# Two", "", 2_000);

        // Assert
        assert!(revised.is_err());
        assert_eq!(store.latest_spec("acme/app", "#7", None).expect("spec").expect("saved").revision, 1);
    }

    /// The index of each shared thread's attachment in [`Shared`].
    const FILE_REQUEST: usize = 0;
    const POLL: usize = 1;
    const SPEC_DRAFT: usize = 2;

    /// Threads that every generated action is on, one for each kind of attachment, each with one message.
    struct Shared {
        threads: Vec<ThreadId>,
        attachments: Vec<AttachmentId>,
        messages: Vec<MessageId>,
    }

    fn shared(store: &DiviningStore) -> Shared {
        let spec = spec_draft(store);
        let poll = AttachmentPayload::Poll {
            question: "Which?".to_owned(),
            why_now: String::new(),
            options: vec!["forks".to_owned(), "clones".to_owned()],
            recommendation: String::new(),
        };
        let posted: Vec<ThreadDetail> = [file_request(), poll, spec].map(|payload| post(store, payload)).into();
        let messages = posted.iter().map(|thread| {
            let asked = NewReply {
                author_id: "servitor-1".to_owned(),
                author_role: AuthorRole::Servitor,
                ..NewReply::by_operator(thread.summary.id.clone(), "Well?".to_owned(), 1_000)
            };
            store.add_reply(&asked).expect("reply").0.id
        });
        Shared {
            messages: messages.collect(),
            attachments: posted.iter().map(|thread| thread.attachments[0].id.clone()).collect(),
            threads: posted.into_iter().map(|thread| thread.summary.id).collect(),
        }
    }

    /// An action to hold, by the thread or attachment it is on.
    #[derive(Debug, Clone, Copy)]
    enum Asked {
        Reply(usize),
        MessageReply(usize),
        Verdict(usize, usize),
        Revision,
        ThreadReaction(usize),
        MessageReaction(usize),
    }

    impl Asked {
        /// Returns the action, which carries `mark` wherever it has text.
        fn action(self, shared: &Shared, mark: &str) -> HeldAction {
            let reaction = |target| HeldAction::Reaction { target, reaction: ReactionKind::Pin };
            match self {
                Self::Reply(thread) => reply(&shared.threads[thread], mark),
                Self::MessageReply(on) => HeldAction::Reply {
                    thread_id: shared.threads[on].clone(),
                    parent_message_id: Some(shared.messages[on].clone()),
                    body: mark.to_owned(),
                },
                Self::Verdict(on, pick) => {
                    let offered: &[(VerdictKind, Option<&str>)] = if on == POLL {
                        &[(VerdictKind::Choice, Some("forks")), (VerdictKind::Ack, None)]
                    } else {
                        &[(VerdictKind::Approve, None), (VerdictKind::Refuse, None)]
                    };
                    let (verdict, choice) = offered[pick % offered.len()];
                    let attachment_id = shared.attachments[on].clone();
                    let choice = choice.map(str::to_owned);
                    HeldAction::Verdict { attachment_id, verdict, choice, note: mark.to_owned() }
                }
                Self::Revision => HeldAction::Revision {
                    attachment_id: shared.attachments[SPEC_DRAFT].clone(),
                    body: mark.to_owned(),
                    note: mark.to_owned(),
                },
                Self::ThreadReaction(on) => reaction(ReactionTarget::Thread(shared.threads[on].clone())),
                Self::MessageReaction(on) => reaction(ReactionTarget::Message(shared.messages[on].clone())),
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum Step {
        Hold(Asked),
        Undo(Index),
        Apply(Index),
        FailToApply(Index),
        SendAgain(Index),
        Restart,
    }

    fn asked() -> impl Strategy<Value = Asked> {
        let on = || prop::sample::select(vec![FILE_REQUEST, POLL, SPEC_DRAFT]);
        prop_oneof![
            1 => on().prop_map(Asked::Reply),
            1 => on().prop_map(Asked::MessageReply),
            4 => (on(), 0_usize..2).prop_map(|(on, pick)| Asked::Verdict(on, pick)),
            1 => Just(Asked::Revision),
            1 => on().prop_map(Asked::ThreadReaction),
            1 => on().prop_map(Asked::MessageReaction),
        ]
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            4 => asked().prop_map(Step::Hold),
            2 => any::<Index>().prop_map(Step::Undo),
            3 => any::<Index>().prop_map(Step::Apply),
            2 => any::<Index>().prop_map(Step::FailToApply),
            2 => any::<Index>().prop_map(Step::SendAgain),
            2 => Just(Step::Restart),
        ]
    }

    /// Where an action that was held stands.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Fate {
        Waiting,
        NotApplied,
        Written,
        Undone,
        /// A reaction on the board that can still be undone.
        Reacted,
        /// A reaction on the board for good.
        Kept,
    }

    struct Entry {
        id: u64,
        action: HeldAction,
        fate: Fate,
    }

    /// Returns whether an entry that answers `attachment` stands at `fate`.
    fn any_answer(entries: &[Entry], attachment: Option<&AttachmentId>, fate: Fate) -> bool {
        attachment.is_some()
            && entries.iter().any(|entry| entry.fate == fate && entry.action.attachment_id() == attachment)
    }

    /// Returns whether the board and the lack of another waiting answer allow one to `attachment`.
    fn open_to_an_answer(entries: &[Entry], attachment: Option<&AttachmentId>) -> bool {
        !any_answer(entries, attachment, Fate::Waiting) && !any_answer(entries, attachment, Fate::Written)
    }

    fn take(store: &DiviningStore, shared: &Shared, entries: &mut Vec<Entry>, step: Step) {
        match step {
            Step::Hold(asked) => {
                let action = asked.action(shared, &format!("answer {}", entries.len()));
                let expected = open_to_an_answer(entries, action.attachment_id());
                let held = store.hold(&action, PERIOD);
                assert_eq!(held.is_ok(), expected, "hold {:?}: {:?}", action, held);
                let fate = match action {
                    HeldAction::Reaction { .. } | HeldAction::Reminder { .. } => Fate::Reacted,
                    HeldAction::Reply { .. } | HeldAction::Verdict { .. } | HeldAction::Revision { .. } => {
                        Fate::Waiting
                    }
                };
                entries.extend(held.ok().map(|id| Entry { id, action, fate }));
            }
            Step::Undo(index) if !entries.is_empty() => {
                let entry = index.get_mut(entries);
                let expected = matches!(entry.fate, Fate::Waiting | Fate::NotApplied | Fate::Reacted);
                assert_eq!(store.undo_held(entry.id).is_ok(), expected);
                if expected {
                    entry.fate = Fate::Undone;
                }
            }
            Step::Apply(index) if !entries.is_empty() => {
                let entry = index.get_mut(entries);
                let applied = store.apply_held(entry.id, 20_000_000).expect("apply");
                assert_eq!(matches!(applied, Application::Written(_)), entry.fate == Fate::Waiting);
                entry.fate = match entry.fate {
                    Fate::Waiting => Fate::Written,
                    Fate::Reacted => Fate::Kept,
                    fate @ (Fate::NotApplied | Fate::Written | Fate::Undone | Fate::Kept) => fate,
                };
            }
            Step::FailToApply(index) if !entries.is_empty() => {
                let entry = index.get_mut(entries);
                fail_each(store, "INSERT ON thread_events");
                let applied = store.apply_held(entry.id, 20_000_000);
                end_failures(store);
                if entry.fate == Fate::Waiting {
                    assert!(matches!(applied, Err(Error::Database(_))), "apply {:?}: {applied:?}", entry.action);
                } else {
                    assert_eq!(applied.expect("apply"), Application::Gone);
                }
                // The end of a reaction's undo time writes nothing to `thread_events`, so it succeeds.
                if entry.fate == Fate::Reacted {
                    entry.fate = Fate::Kept;
                }
            }
            Step::SendAgain(index) if !entries.is_empty() => {
                // Pick an answer that was not applied when there is one, or else anything, which is refused.
                let lost: Vec<usize> = (0..entries.len()).filter(|at| entries[*at].fate == Fate::NotApplied).collect();
                let at = if lost.is_empty() { index.index(entries.len()) } else { *index.get(&lost) };
                let attachment = entries[at].action.attachment_id();
                let expected = entries[at].fate == Fate::NotApplied && open_to_an_answer(entries, attachment);
                assert_eq!(store.send_again(entries[at].id, PERIOD).is_ok(), expected);
                if expected {
                    entries[at].fate = Fate::Waiting;
                }
            }
            Step::Restart => {
                store.mark_not_applied("restarted").expect("mark");
                for entry in entries {
                    entry.fate = match entry.fate {
                        Fate::Waiting => Fate::NotApplied,
                        Fate::Reacted => Fate::Kept,
                        fate @ (Fate::NotApplied | Fate::Written | Fate::Undone | Fate::Kept) => fate,
                    };
                }
            }
            Step::Undo(_) | Step::Apply(_) | Step::FailToApply(_) | Step::SendAgain(_) => {}
        }
    }

    /// Checks that the board and `held_answers` hold what `entries` says.
    fn matches_the_board(store: &DiviningStore, shared: &Shared, entries: &[Entry]) {
        let written = || entries.iter().filter(|entry| entry.fate == Fate::Written);

        let mut replies = BTreeSet::new();
        let mut answers = BTreeSet::new();
        for thread in &shared.threads {
            let detail = board_of(store, thread).0;
            let posted = detail.messages.into_iter().filter(|message| message.body != "Well?");
            replies.extend(posted.map(|message| (message.body, message.parent_message_id)));
            answers.extend(detail.attachments.into_iter().filter_map(|attachment| attachment.verdict).map(|v| v.note));
        }
        let expected_replies: BTreeSet<(String, Option<MessageId>)> = written()
            .filter_map(|entry| match &entry.action {
                HeldAction::Reply { body, parent_message_id, .. } => Some((body.clone(), parent_message_id.clone())),
                HeldAction::Verdict { .. }
                | HeldAction::Revision { .. }
                | HeldAction::Reaction { .. }
                | HeldAction::Reminder { .. } => None,
            })
            .collect();
        let expected_answers: BTreeSet<String> = written()
            .filter_map(|entry| match &entry.action {
                HeldAction::Verdict { note, .. } | HeldAction::Revision { note, .. } => Some(note.clone()),
                HeldAction::Reply { .. } | HeldAction::Reaction { .. } | HeldAction::Reminder { .. } => None,
            })
            .collect();
        assert_eq!(replies, expected_replies);
        assert_eq!(answers, expected_answers);

        let revisions = written().filter(|entry| matches!(entry.action, HeldAction::Revision { .. })).count();
        let latest = store.latest_spec("acme/app", "#7", None).expect("spec").expect("saved");
        assert_eq!(usize::try_from(latest.revision).expect("revision"), 1 + revisions);

        let reactions: i64 = store.conn.query_row("SELECT COUNT(*) FROM reactions", [], |r| r.get(0)).expect("count");
        let on_board = entries.iter().filter(|entry| matches!(entry.fate, Fate::Reacted | Fate::Kept)).count();
        assert_eq!(usize::try_from(reactions).expect("count"), on_board);

        let held: Vec<(u64, HeldState)> =
            store.held_answers().expect("held").into_iter().map(|held| (held.id, held.state)).collect();
        let expected_held: Vec<(u64, HeldState)> = entries
            .iter()
            .filter_map(|entry| match entry.fate {
                Fate::Waiting => Some((entry.id, HeldState::Waiting)),
                Fate::NotApplied => Some((entry.id, HeldState::NotApplied)),
                Fate::Reacted => Some((entry.id, HeldState::Applied)),
                Fate::Written | Fate::Undone | Fate::Kept => None,
            })
            .collect();
        assert_eq!(held, expected_held);

        for attachment in &shared.attachments {
            let waiting = entries
                .iter()
                .filter(|entry| entry.fate == Fate::Waiting && entry.action.attachment_id() == Some(attachment));
            assert!(waiting.count() <= 1, "two answers wait on {}", attachment);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        #[test]
        fn the_board_holds_exactly_what_was_applied_and_not_undone_whatever_order_the_steps_take(
            steps in prop::collection::vec(step(), 1..48),
        ) {
            // Setup
            let store = DiviningStore::open_in_memory().expect("store");
            let shared = shared(&store);
            let mut entries = Vec::new();

            for step in steps {
                // Execute
                take(&store, &shared, &mut entries, step);

                // Assert
                matches_the_board(&store, &shared, &entries);
            }
        }
    }
}
