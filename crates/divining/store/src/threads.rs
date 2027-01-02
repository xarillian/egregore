//! Board, thread, message, attachment, verdict, reaction, and subscription operations.

use std::collections::{BTreeMap, BTreeSet};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::{BoardId, Cursor, MessageId, Seq, ThreadId};
use egregore_divining_domain::{
    Attachment, AttachmentId, AttachmentKind, AttachmentPayload, AttachmentVerdict, AuthorRole, Board, Message,
    NewAttachment, NewReply, NewThread, NewVerdict, ParentKind, ParentRef, ReactionKind, ReactionTarget, ThreadDetail,
    ThreadEvent, ThreadEventBody, ThreadFilter, ThreadStatus, ThreadSummary, Urgency, VerdictKind, board_tags,
    validate_author_tags, validate_resolver_for_kind, validate_verdict_for_kind,
};
use egregore_divining_rank::{FlagState, ThreadSnapshot};
use rusqlite::{Connection, OptionalExtension as _, Row, params, params_from_iter};

use crate::questions::{answer_from_verdict, raise_question};
use crate::reads::mark_read;
use crate::reminders::{end_reminder_on_change, end_reminders_on_older_versions};
use crate::specs::{check_postable, settle_from_verdict};
use crate::tags::{SetBy, insert_tags};
use crate::{DbResult, DiviningStore, sql_limit, to_i64, to_u32, to_u64, write_transaction};

/// The `subscription_checkpoints` consumer whose cursor stands before the first reply that delivers its `@` mentions. It
/// never moves.
pub(crate) const OPERATOR_MENTIONS: &str = "mentions";

impl DiviningStore {
    /// Creates `slug` if absent and returns the resulting [`Board`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `slug` is invalid or [`Error::Database`] on SQLite failure.
    pub fn ensure_board(&self, slug: &str, project_scope: &str, description: &str, created_at: u64) -> Result<Board> {
        let board_id = BoardId::parse(slug)?;
        let id = board_id.as_str().to_owned();
        self.conn
            .execute(
                "INSERT INTO boards (id, slug, project_scope, description, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(slug) DO NOTHING",
                params![id, id, project_scope, description, to_i64(created_at, "created_at")?],
            )
            .db()?;
        let row = self.conn.query_row(&format!("{BOARD_SELECT} WHERE slug = ?1"), params![id], read_board_row).db()?;
        decode_board_row(row)
    }

    /// Lists all boards sorted by slug.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn list_boards(&self) -> Result<Vec<Board>> {
        let mut stmt = self.conn.prepare(&format!("{BOARD_SELECT} ORDER BY slug ASC")).db()?;
        let rows = stmt.query_map([], read_board_row).db()?.collect::<rusqlite::Result<Vec<_>>>().db()?;
        rows.into_iter().map(decode_board_row).collect()
    }

    /// Creates a new thread and any initial structured attachments atomically inside a transaction.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the title or any attachment payload is invalid, or
    /// [`Error::Database`] on SQLite failure.
    pub fn post_thread(&self, request: &NewThread) -> Result<ThreadDetail> {
        self.post_thread_sequenced(request).map(|(thread, _seq)| thread)
    }

    /// Creates a thread as [`Self::post_thread`] does, and returns the seq of its `thread_posted` event too.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the title or any attachment payload is invalid, or
    /// [`Error::Database`] on SQLite failure.
    pub fn post_thread_sequenced(&self, request: &NewThread) -> Result<(ThreadDetail, Seq)> {
        let title = request.title.trim();
        if title.is_empty() {
            return Err(Error::Validation("thread title must not be empty".to_owned()));
        }
        let author_id = request.author_id.trim();
        if author_id.is_empty() {
            return Err(Error::Validation("author_id must not be empty".to_owned()));
        }
        for att in &request.attachments {
            att.payload.validate()?;
        }
        validate_author_tags(&request.tags)?;
        let created_at = to_i64(request.created_at, "created_at")?;
        let parent = request.parent_ref.as_ref();

        let tx = write_transaction(&self.conn)?;
        for att in &request.attachments {
            if let AttachmentPayload::SpecDraft { spec_id, .. } = &att.payload {
                check_postable(&tx, spec_id)?;
            }
        }
        let thread_id = match &request.id {
            Some(id) => id.clone(),
            None => self.next_id("thr")?,
        };
        tx.execute(
            "INSERT INTO boards (id, slug, project_scope, description, created_at)
             VALUES (?1, ?2, ?3, '', ?4)
             ON CONFLICT(id) DO NOTHING",
            params![request.board_id.as_str(), request.board_id.as_str(), request.board_id.as_str(), created_at],
        )
        .db()?;
        tx.execute(
            "INSERT INTO threads
             (id, board_id, author_id, author_role, title, body, status, urgency, parent_ref, parent_kind,
              created_at, updated_at, last_activity_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'open', ?7, ?8, ?9, ?10, ?10, ?10)",
            params![
                thread_id.as_str(),
                request.board_id.as_str(),
                author_id,
                request.author_role.as_str(),
                title,
                request.body.trim(),
                request.urgency.as_str(),
                parent.map(|parent| &parent.name),
                parent.and_then(ParentRef::kind_name),
                created_at,
            ],
        )
        .db()?;

        for (index, att) in request.attachments.iter().enumerate() {
            insert_attachment(&tx, &thread_id, None, att, index)?;
            end_reminders_on_older_versions(&tx, author_id, &att.payload)?;
        }
        insert_tags(&tx, &thread_id, &request.tags, SetBy::Author)?;
        insert_tags(&tx, &thread_id, &board_tags(&request.attachments), SetBy::Board)?;
        raise_question(&tx, parent.map(|parent| parent.name.as_str()), thread_id.as_str())?;
        if request.author_role == AuthorRole::Operator {
            mark_read(&tx, thread_id.as_str(), created_at)?;
        }
        tx.execute(
            "INSERT INTO thread_events (thread_id, event_kind, message_id, attachment_id, created_at)
             VALUES (?1, 'thread_posted', NULL, NULL, ?2)",
            params![thread_id.as_str(), created_at],
        )
        .db()?;
        let seq = Seq::new(to_u64(tx.last_insert_rowid(), "thread_events.seq")?);
        tx.commit().db()?;
        let thread = self
            .get_thread(&thread_id)?
            .ok_or_else(|| Error::Database(format!("thread `{thread_id}` missing after insert")))?;
        Ok((thread, seq))
    }

    /// Returns whether a thread with `thread_id` exists.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn thread_exists(&self, thread_id: &ThreadId) -> Result<bool> {
        thread_exists(&self.conn, thread_id)
    }

    /// Returns the board ID of `thread_id`, if the thread exists.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn thread_board_id(&self, thread_id: &ThreadId) -> Result<Option<BoardId>> {
        let raw: Option<String> = self
            .conn
            .query_row("SELECT board_id FROM threads WHERE id = ?1", params![thread_id.as_str()], |r| r.get(0))
            .optional()
            .db()?;
        raw.map(|s| BoardId::parse(&s)).transpose()
    }

    /// Returns the thread ID owning `attachment_id`, if the attachment exists.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn attachment_thread_id(&self, attachment_id: &AttachmentId) -> Result<Option<ThreadId>> {
        attachment_thread_id(&self.conn, attachment_id)
    }

    /// Fetches a single thread's summary metadata.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
    pub fn get_thread_summary(&self, thread_id: &ThreadId) -> Result<Option<ThreadSummary>> {
        let sql = format!("{THREAD_SUMMARY_SELECT} WHERE t.id = ?1");
        let row = self.conn.query_row(&sql, params![thread_id.as_str()], read_summary_row).optional().db()?;
        row.map(decode_summary_row).transpose()
    }

    /// Fetches full thread details including nested messages and attachments.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
    pub fn get_thread(&self, thread_id: &ThreadId) -> Result<Option<ThreadDetail>> {
        let Some(summary) = self.get_thread_summary(thread_id)? else {
            return Ok(None);
        };
        let messages = self.list_messages(thread_id)?;
        let attachments = self.list_attachments(thread_id)?;
        Ok(Some(ThreadDetail { summary, messages, attachments }))
    }

    /// Lists thread summaries filtered by optional `board_id` and [`ThreadFilter`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
    pub fn list_threads(&self, board_id: Option<&BoardId>, filter: ThreadFilter) -> Result<Vec<ThreadSummary>> {
        let mut clauses = Vec::new();
        if board_id.is_some() {
            clauses.push("t.board_id = ?1");
        }
        if filter == ThreadFilter::OpenOnly {
            clauses.push("t.status = 'open'");
        }
        let where_sql = if clauses.is_empty() { String::new() } else { format!(" WHERE {}", clauses.join(" AND ")) };
        let sql = format!("{THREAD_SUMMARY_SELECT}{where_sql} ORDER BY t.last_activity_at DESC, t.id ASC");
        let mut stmt = self.conn.prepare(&sql).db()?;
        let raw_rows = stmt
            .query_map(params_from_iter(board_id.map(BoardId::as_str)), read_summary_row)
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        raw_rows.into_iter().map(decode_summary_row).collect()
    }

    /// Appends a reply to a thread, updates `last_activity_at`, and appends a `reply_posted` event.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `body` is empty or the thread/parent does not exist, or
    /// [`Error::Database`] on SQLite failure.
    pub fn add_reply(&self, request: &NewReply) -> Result<(Message, Seq)> {
        let tx = write_transaction(&self.conn)?;
        let posted = insert_reply(&tx, request)?;
        tx.commit().db()?;
        Ok(posted)
    }

    /// Marks the thread of `last_word` resolved without a verdict on its attachments, and appends `last_word` to it. A
    /// thread that is no longer open takes no reply.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the body of `last_word` is empty, or [`Error::Database`] on SQLite failure.
    pub fn resolve_with_reply(&self, last_word: &NewReply) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        let resolved = tx
            .execute(
                "UPDATE threads SET status = 'resolved' WHERE id = ?1 AND status = 'open'",
                params![last_word.thread_id.as_str()],
            )
            .db()?;
        if resolved > 0 {
            insert_reply(&tx, last_word)?;
        }
        tx.commit().db()
    }

    /// Records a typed verdict on an attachment, logs an `attachment_resolved` event, and marks
    /// the owning thread `resolved` once all of its attachments carry verdicts.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the attachment does not exist or already has a verdict, its thread is no longer
    /// open, or the verdict violates the attachment kind's contract. Refuses `revise` too, which
    /// [`Self::revise_spec_attachment`] records along with the edited spec.
    pub fn submit_verdict(&self, request: &NewVerdict) -> Result<AttachmentVerdict> {
        let tx = write_transaction(&self.conn)?;
        let verdict = record_verdict(&tx, request)?;
        // Refuse it only once the checks above passed, so an attachment that is no spec gets its own error.
        if verdict.verdict == VerdictKind::Revise {
            return Err(Error::Validation(
                "`revise` needs the edited spec: edit it in the window, or refuse it with a note".to_owned(),
            ));
        }
        tx.commit().db()?;
        Ok(verdict)
    }

    /// Reads thread events strictly after `cursor`, ordered by monotonic `seq`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
    pub fn events_since(&self, cursor: Cursor, limit: u32) -> Result<Vec<ThreadEvent>> {
        self.read_events(cursor, limit, EventScope::All)
    }

    /// Returns the `seq` of the newest thread event, or `0` on an empty board.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn latest_event_seq(&self) -> Result<Seq> {
        let newest: i64 =
            self.conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM thread_events", [], |row| row.get(0)).db()?;
        Ok(Seq::new(to_u64(newest, "seq")?))
    }

    /// Reads the events in `scope` with `seq > cursor`.
    fn read_events(&self, cursor: Cursor, limit: u32, scope: EventScope<'_>) -> Result<Vec<ThreadEvent>> {
        let (condition, value) = scope.condition();
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT seq, thread_id, event_kind, message_id, attachment_id, created_at
                 FROM thread_events
                 WHERE seq > ?1 AND {condition}
                 ORDER BY seq ASC
                 LIMIT ?2"
            ))
            .db()?;
        let rows = stmt
            .query_map(params![to_i64(cursor.after_seq(), "cursor")?, sql_limit(limit), value], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;

        let mut events = Vec::new();
        for (raw_seq, raw_thread, kind, raw_msg, raw_att, raw_created) in rows {
            let seq = Seq::new(to_u64(raw_seq, "seq")?);
            let thread_id = ThreadId::parse(&raw_thread)?;
            let created_at = to_u64(raw_created, "created_at")?;
            let body = match kind.as_str() {
                "thread_posted" => {
                    let summary = self
                        .get_thread_summary(&thread_id)?
                        .ok_or_else(|| Error::Database(format!("thread `{thread_id}` missing for event {seq}")))?;
                    ThreadEventBody::ThreadPosted(summary)
                }
                "reply_posted" => {
                    let msg_id =
                        raw_msg.ok_or_else(|| Error::Database("reply_posted missing message_id".to_owned()))?;
                    let msg = self
                        .get_message(&MessageId::parse(&msg_id)?)?
                        .ok_or_else(|| Error::Database(format!("message `{msg_id}` missing for event {seq}")))?;
                    ThreadEventBody::ReplyPosted(msg)
                }
                "attachment_resolved" => {
                    let att_id = raw_att
                        .ok_or_else(|| Error::Database("attachment_resolved missing attachment_id".to_owned()))?;
                    let verdict = self
                        .get_verdict(&AttachmentId::parse(&att_id)?)?
                        .ok_or_else(|| Error::Database(format!("verdict `{att_id}` missing for event {seq}")))?;
                    ThreadEventBody::AttachmentResolved(verdict)
                }
                other => return Err(Error::Database(format!("unknown thread event kind `{other}`"))),
            };
            events.push(ThreadEvent { seq, thread_id, created_at, body });
        }
        Ok(events)
    }

    /// Reads what others said after `cursor` on the threads `author_id` started, oldest first. Leaves out each notice
    /// that a mention reached no agent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
    pub fn answers_to(&self, author_id: &str, cursor: Cursor) -> Result<Vec<ThreadEvent>> {
        let mut said = self.read_events(cursor, 0, EventScope::OnThreadsBy(author_id))?;
        said.retain(|event| match &event.body {
            ThreadEventBody::ThreadPosted(_) => false,
            ThreadEventBody::ReplyPosted(reply) => {
                reply.author_id != author_id && !is_mention_notice(reply.author_role, reply.parent_message_id.as_ref())
            }
            ThreadEventBody::AttachmentResolved(verdict) => verdict.actor_id != author_id,
        });
        Ok(said)
    }

    /// Reads the operator's replies that hold an `@`, oldest first. Leaves out replies posted before the upgrade that
    /// began to deliver mentions.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
    pub fn operator_replies_naming_agents(&self) -> Result<Vec<ThreadEvent>> {
        let since = self.subscription_checkpoint(OPERATOR_MENTIONS)?;
        self.read_events(since, 0, EventScope::OperatorRepliesWithAt)
    }

    /// Reads verdicts with `seq > cursor`, each with the thread its attachment belongs to, for durable subscriber
    /// catch-up.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
    pub fn verdicts_since(&self, cursor: Cursor, limit: u32) -> Result<Vec<(ThreadId, AttachmentVerdict)>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT v.attachment_id, v.seq, v.actor_id, v.actor_role, v.verdict, v.choice, v.note, v.message_id,
                        v.resolved_at, a.thread_id
                 FROM attachment_verdicts v
                 JOIN attachments a ON a.id = v.attachment_id
                 WHERE v.seq > ?1
                 ORDER BY v.seq ASC
                 LIMIT ?2",
            )
            .db()?;
        let rows = stmt
            .query_map(params![to_i64(cursor.after_seq(), "cursor")?, sql_limit(limit)], |r| {
                Ok((r.get::<_, String>(9)?, read_verdict_row(r)?))
            })
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        rows.into_iter().map(|(thread_id, row)| Ok((ThreadId::parse(&thread_id)?, decode_verdict_row(row)?))).collect()
    }

    /// Records the last verdict sequence number consumed by `consumer`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn ack_subscription(&self, consumer: &str, seq: Seq, updated_at: u64) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO subscription_checkpoints (consumer, last_verdict_seq, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(consumer) DO UPDATE SET
                     last_verdict_seq = MAX(subscription_checkpoints.last_verdict_seq, excluded.last_verdict_seq),
                     updated_at = excluded.updated_at",
                params![consumer, to_i64(seq.value(), "seq")?, to_i64(updated_at, "updated_at")?],
            )
            .db()?;
        Ok(())
    }

    /// Returns the last acknowledged verdict cursor for `consumer`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn subscription_checkpoint(&self, consumer: &str) -> Result<Cursor> {
        let raw: Option<i64> = self
            .conn
            .query_row(
                "SELECT last_verdict_seq FROM subscription_checkpoints WHERE consumer = ?1",
                params![consumer],
                |r| r.get(0),
            )
            .optional()
            .db()?;
        match raw {
            Some(seq) => Ok(Cursor::new(to_u64(seq, "last_verdict_seq")?)),
            None => Ok(Cursor::START),
        }
    }

    /// Inserts a reaction targeting strictly either a thread or a message.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] if the target foreign key does not exist or SQLite rejects the row.
    pub fn add_reaction(
        &self,
        target: &ReactionTarget,
        actor_id: &str,
        kind: ReactionKind,
        created_at: u64,
    ) -> Result<()> {
        insert_reaction(&self.conn, target, actor_id, kind, created_at).map(drop)
    }

    /// Takes every `kind` reaction off the thread, whoever added it, because the ranking reads a reaction of any actor.
    /// Also forgets what [`Self::undo_held`] could take back of them. Succeeds when the thread has no such reaction.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn remove_reaction(&self, thread_id: &ThreadId, kind: ReactionKind) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        let removed = params![thread_id.as_str(), kind.as_str()];
        tx.execute(
            "DELETE FROM held_answers WHERE reaction_id IN
             (SELECT id FROM reactions WHERE target_kind = 'thread' AND thread_id = ?1 AND kind = ?2)",
            removed,
        )
        .db()?;
        tx.execute("DELETE FROM reactions WHERE target_kind = 'thread' AND thread_id = ?1 AND kind = ?2", removed)
            .db()?;
        tx.commit().db()
    }

    /// Returns when each dismissed thread was last dismissed.
    fn dismissal_times(&self) -> Result<BTreeMap<ThreadId, u64>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT thread_id, MAX(created_at) FROM reactions
                 WHERE target_kind = 'thread' AND kind = ?1 GROUP BY thread_id",
            )
            .db()?;
        let rows = stmt
            .query_map([ReactionKind::Dismiss.as_str()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        rows.into_iter().map(|(thread, at)| Ok((ThreadId::parse(&thread)?, to_u64(at, "created_at")?))).collect()
    }

    /// Loads [`ThreadSnapshot`] values suitable for passing directly into `egregore_divining_rank::rank`, each with the
    /// reminder that stands at `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
    pub fn load_rank_snapshots(
        &self,
        board_id: Option<&BoardId>,
        filter: ThreadFilter,
        recent_since_epoch_secs: u64,
        now_epoch_secs: u64,
    ) -> Result<Vec<ThreadSnapshot>> {
        let summaries = self.list_threads(board_id, filter)?;
        let pinned = self.thread_ids_with_reaction(ReactionKind::Pin)?;
        let dismissals = self.dismissal_times()?;
        let reminders = self.standing_reminders(now_epoch_secs)?;
        let recent_replies = self.recent_reply_counts(recent_since_epoch_secs)?;
        let snapshots = summaries.into_iter().map(|summary| {
            let has_mention = summary.unresolved_attachments > 0
                || summary.body.contains("@operator")
                || summary.title.contains("@operator");
            ThreadSnapshot {
                pinned: FlagState::from(pinned.contains(&summary.id)),
                dismissed_at: dismissals.get(&summary.id).copied(),
                reminder: reminders.get(&summary.id).copied(),
                unresolved_mention: FlagState::from(has_mention),
                recent_reply_count: recent_replies.get(&summary.id).copied().unwrap_or(0),
                summary,
            }
        });
        Ok(snapshots.collect())
    }

    /// Returns how many replies each thread received at or after `since_epoch_secs`, leaving out threads with none.
    fn recent_reply_counts(&self, since_epoch_secs: u64) -> Result<BTreeMap<ThreadId, u32>> {
        let mut stmt = self
            .conn
            .prepare("SELECT thread_id, COUNT(*) FROM messages WHERE created_at >= ?1 GROUP BY thread_id")
            .db()?;
        let rows = stmt
            .query_map(params![to_i64(since_epoch_secs, "recent_since")?], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        rows.into_iter()
            .map(|(thread, count)| Ok((ThreadId::parse(&thread)?, to_u32(count, "recent_reply_count")?)))
            .collect()
    }

    fn thread_ids_with_reaction(&self, kind: ReactionKind) -> Result<BTreeSet<ThreadId>> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT thread_id FROM reactions WHERE target_kind = 'thread' AND kind = ?1")
            .db()?;
        let rows = stmt
            .query_map(params![kind.as_str()], |r| r.get::<_, String>(0))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        let mut ids = BTreeSet::new();
        for raw in rows {
            ids.insert(ThreadId::parse(&raw)?);
        }
        Ok(ids)
    }

    fn list_messages(&self, thread_id: &ThreadId) -> Result<Vec<Message>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, thread_id, parent_message_id, author_id, author_role, body, created_at
                 FROM messages WHERE thread_id = ?1 ORDER BY created_at ASC, id ASC",
            )
            .db()?;
        let rows = stmt
            .query_map(params![thread_id.as_str()], read_message_row)
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        rows.into_iter().map(decode_message_row).collect()
    }

    fn get_message(&self, message_id: &MessageId) -> Result<Option<Message>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, thread_id, parent_message_id, author_id, author_role, body, created_at
                 FROM messages WHERE id = ?1",
                params![message_id.as_str()],
                read_message_row,
            )
            .optional()
            .db()?;
        row.map(decode_message_row).transpose()
    }

    fn list_attachments(&self, thread_id: &ThreadId) -> Result<Vec<Attachment>> {
        self.query_attachments(
            &format!("{ATTACHMENT_SELECT} WHERE a.thread_id = ?1 ORDER BY a.id ASC"),
            params![thread_id.as_str()],
        )
    }

    /// Runs `sql`, a query on [`ATTACHMENT_SELECT`], and returns its attachments with their verdicts.
    fn query_attachments(&self, sql: &str, query: impl rusqlite::Params) -> Result<Vec<Attachment>> {
        let mut stmt = self.conn.prepare(sql).db()?;
        let rows = stmt
            .query_map(query, |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;

        let mut out = Vec::new();
        for (raw_id, raw_tid, raw_mid, raw_kind, payload_json) in rows {
            let id = AttachmentId::parse(&raw_id)?;
            let verdict = self.get_verdict(&id)?;
            out.push(Attachment {
                id,
                thread_id: ThreadId::parse(&raw_tid)?,
                message_id: raw_mid.as_deref().map(MessageId::parse).transpose()?,
                kind: AttachmentKind::parse(&raw_kind)?,
                payload_json,
                verdict,
            });
        }
        Ok(out)
    }

    fn get_verdict(&self, attachment_id: &AttachmentId) -> Result<Option<AttachmentVerdict>> {
        let row = self
            .conn
            .query_row(
                "SELECT attachment_id, seq, actor_id, actor_role, verdict, choice, note, message_id, resolved_at
                 FROM attachment_verdicts WHERE attachment_id = ?1",
                params![attachment_id.as_str()],
                read_verdict_row,
            )
            .optional()
            .db()?;
        row.map(decode_verdict_row).transpose()
    }

    fn next_id(&self, prefix: &str) -> Result<ThreadId> {
        let next: i64 =
            self.conn.query_row("SELECT COALESCE(MAX(rowid), 0) + 1 FROM threads", [], |r| r.get(0)).db()?;
        ThreadId::parse(&format!("{prefix}-{next}"))
    }
}

/// Which thread events a read returns.
#[derive(Debug, Clone, Copy)]
enum EventScope<'a> {
    All,
    /// The events on the threads this author started.
    OnThreadsBy(&'a str),
    /// The operator's replies with an `@` in the text.
    OperatorRepliesWithAt,
}

impl<'a> EventScope<'a> {
    /// Returns the SQL condition, and the value of its `?3`.
    const fn condition(self) -> (&'static str, Option<&'a str>) {
        match self {
            Self::All => ("?3 IS NULL", None),
            Self::OnThreadsBy(author) => ("thread_id IN (SELECT id FROM threads WHERE author_id = ?3)", Some(author)),
            Self::OperatorRepliesWithAt => (
                "event_kind = 'reply_posted'
                 AND message_id IN (SELECT id FROM messages WHERE author_role = ?3 AND instr(body, '@') > 0)",
                Some(AuthorRole::Operator.as_str()),
            ),
        }
    }
}

pub(crate) fn thread_exists(conn: &Connection, thread_id: &ThreadId) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row("SELECT 1 FROM threads WHERE id = ?1", params![thread_id.as_str()], |r| r.get(0))
        .optional()
        .db()?;
    Ok(found.is_some())
}

/// Returns the thread ID owning `attachment_id`, if the attachment exists.
pub(crate) fn attachment_thread_id(conn: &Connection, attachment_id: &AttachmentId) -> Result<Option<ThreadId>> {
    let raw: Option<String> = conn
        .query_row("SELECT thread_id FROM attachments WHERE id = ?1", params![attachment_id.as_str()], |r| r.get(0))
        .optional()
        .db()?;
    raw.map(|s| ThreadId::parse(&s)).transpose()
}

/// Returns whether a reply tells the operator that their mention reached no agent. Only these replies by the factory
/// answer a message, and they are news to no one else.
fn is_mention_notice(author_role: AuthorRole, answered: Option<&MessageId>) -> bool {
    author_role == AuthorRole::Factory && answered.is_some()
}

/// Writes `request` as [`DiviningStore::add_reply`] does, in the transaction `conn` holds.
pub(crate) fn insert_reply(conn: &Connection, request: &NewReply) -> Result<(Message, Seq)> {
    let body = request.body.trim();
    if body.is_empty() {
        return Err(Error::Validation("reply body must not be empty".to_owned()));
    }
    if !thread_exists(conn, &request.thread_id)? {
        return Err(Error::Validation(format!("no thread {}", request.thread_id)));
    }
    let message_id = match &request.id {
        Some(id) => id.clone(),
        None => next_message_id(conn)?,
    };
    let created_at = to_i64(request.created_at, "created_at")?;
    conn.execute(
        "INSERT INTO messages (id, thread_id, parent_message_id, author_id, author_role, body, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            message_id.as_str(),
            request.thread_id.as_str(),
            request.parent_message_id.as_ref().map(MessageId::as_str),
            request.author_id.trim(),
            request.author_role.as_str(),
            body,
            created_at,
        ],
    )
    .db()?;
    conn.execute(
        "UPDATE threads SET updated_at = ?1, last_activity_at = MAX(last_activity_at, ?1) WHERE id = ?2",
        params![created_at, request.thread_id.as_str()],
    )
    .db()?;
    if request.author_role == AuthorRole::Operator {
        mark_read(conn, request.thread_id.as_str(), created_at)?;
    } else if !is_mention_notice(request.author_role, request.parent_message_id.as_ref()) {
        end_reminder_on_change(conn, &request.thread_id)?;
    }
    conn.execute(
        "INSERT INTO thread_events (thread_id, event_kind, message_id, attachment_id, created_at)
         VALUES (?1, 'reply_posted', ?2, NULL, ?3)",
        params![request.thread_id.as_str(), message_id.as_str(), created_at],
    )
    .db()?;
    let seq = Seq::new(to_u64(conn.last_insert_rowid(), "thread_events.seq")?);
    let message = Message {
        id: message_id,
        thread_id: request.thread_id.clone(),
        parent_message_id: request.parent_message_id.clone(),
        author_id: request.author_id.trim().to_owned(),
        author_role: request.author_role,
        body: body.to_owned(),
        created_at: request.created_at,
    };
    Ok((message, seq))
}

/// Records `request` as [`DiviningStore::submit_verdict`] does, in the transaction `conn` holds.
pub(crate) fn record_verdict(conn: &Connection, request: &NewVerdict) -> Result<AttachmentVerdict> {
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT a.thread_id, a.kind, t.status FROM attachments a JOIN threads t ON t.id = a.thread_id
             WHERE a.id = ?1",
            params![request.attachment_id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .db()?;
    let Some((raw_thread_id, raw_kind, status)) = row else {
        return Err(Error::Validation(format!("attachment `{}` was not found", request.attachment_id)));
    };
    let thread_id = ThreadId::parse(&raw_thread_id)?;
    let kind = AttachmentKind::parse(&raw_kind)?;
    let choice = request.choice.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    validate_verdict_for_kind(kind, request.verdict, choice.as_deref())?;
    validate_resolver_for_kind(kind, request.actor_role)?;

    let existing: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM attachment_verdicts WHERE attachment_id = ?1",
            params![request.attachment_id.as_str()],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    if existing.is_some() {
        return Err(Error::Validation(format!("attachment `{}` already has a verdict", request.attachment_id)));
    }
    if status != ThreadStatus::Open.as_str() {
        return Err(Error::Validation(format!("thread `{thread_id}` is no longer open, so it takes no verdict")));
    }

    let resolved_at = to_i64(request.resolved_at, "resolved_at")?;
    conn.execute(
        "INSERT INTO thread_events (thread_id, event_kind, message_id, attachment_id, created_at)
         VALUES (?1, 'attachment_resolved', ?2, ?3, ?4)",
        params![
            thread_id.as_str(),
            request.message_id.as_ref().map(MessageId::as_str),
            request.attachment_id.as_str(),
            resolved_at,
        ],
    )
    .db()?;
    let seq_i64 = conn.last_insert_rowid();
    let seq = Seq::new(to_u64(seq_i64, "thread_events.seq")?);
    conn.execute(
        "INSERT INTO attachment_verdicts
         (attachment_id, seq, actor_id, actor_role, verdict, choice, note, message_id, resolved_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            request.attachment_id.as_str(),
            seq_i64,
            request.actor_id.trim(),
            request.actor_role.as_str(),
            request.verdict.as_str(),
            choice.as_deref(),
            request.note.trim(),
            request.message_id.as_ref().map(MessageId::as_str),
            resolved_at,
        ],
    )
    .db()?;
    if request.actor_role == AuthorRole::Operator {
        mark_read(conn, thread_id.as_str(), resolved_at)?;
    }

    let remaining: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM attachments a
             LEFT JOIN attachment_verdicts v ON v.attachment_id = a.id
             WHERE a.thread_id = ?1 AND v.attachment_id IS NULL",
            params![thread_id.as_str()],
            |r| r.get(0),
        )
        .db()?;
    if remaining == 0 {
        conn.execute(
            "UPDATE threads SET status = 'resolved', updated_at = ?1, last_activity_at = MAX(last_activity_at, ?1)
             WHERE id = ?2 AND status = 'open'",
            params![resolved_at, thread_id.as_str()],
        )
        .db()?;
    } else {
        conn.execute(
            "UPDATE threads SET updated_at = ?1, last_activity_at = MAX(last_activity_at, ?1) WHERE id = ?2",
            params![resolved_at, thread_id.as_str()],
        )
        .db()?;
    }
    let verdict = AttachmentVerdict {
        attachment_id: request.attachment_id.clone(),
        seq,
        actor_id: request.actor_id.trim().to_owned(),
        actor_role: request.actor_role,
        verdict: request.verdict,
        choice,
        note: request.note.trim().to_owned(),
        message_id: request.message_id.clone(),
        resolved_at: request.resolved_at,
    };
    answer_from_verdict(conn, thread_id.as_str(), &verdict)?;
    settle_from_verdict(conn, &verdict)?;

    Ok(verdict)
}

/// Writes a reaction as [`DiviningStore::add_reaction`] does, and returns its row id.
pub(crate) fn insert_reaction(
    conn: &Connection,
    target: &ReactionTarget,
    actor_id: &str,
    kind: ReactionKind,
    created_at: u64,
) -> Result<i64> {
    let (thread_id, message_id) = match target {
        ReactionTarget::Thread(tid) => (Some(tid.as_str()), None),
        ReactionTarget::Message(mid) => (None, Some(mid.as_str())),
    };
    conn.execute(
        "INSERT INTO reactions (target_kind, thread_id, message_id, actor_id, kind, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            target.kind_str(),
            thread_id,
            message_id,
            actor_id.trim(),
            kind.as_str(),
            to_i64(created_at, "created_at")?,
        ],
    )
    .db()?;
    Ok(conn.last_insert_rowid())
}

fn next_message_id(conn: &Connection) -> Result<MessageId> {
    let next: i64 = conn.query_row("SELECT COALESCE(MAX(rowid), 0) + 1 FROM messages", [], |r| r.get(0)).db()?;
    MessageId::parse(&format!("msg-{next}"))
}
pub(crate) fn insert_attachment(
    tx: &rusqlite::Connection,
    thread_id: &ThreadId,
    message_id: Option<&MessageId>,
    att: &NewAttachment,
    index: usize,
) -> Result<AttachmentId> {
    let att_id = match &att.id {
        Some(id) => id.clone(),
        None => AttachmentId::parse(&format!("{thread_id}-att-{}", index.saturating_add(1)))?,
    };
    let payload_json = att.payload.to_json()?;
    tx.execute(
        "INSERT INTO attachments (id, thread_id, message_id, kind, payload_json)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            att_id.as_str(),
            thread_id.as_str(),
            message_id.map(MessageId::as_str),
            att.kind().as_str(),
            payload_json,
        ],
    )
    .db()?;
    Ok(att_id)
}

const BOARD_SELECT: &str = "SELECT id, slug, project_scope, description, created_at FROM boards";

type RawBoardRow = (String, String, String, String, i64);

fn read_board_row(r: &Row<'_>) -> rusqlite::Result<RawBoardRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
}

fn decode_board_row((id, slug, project_scope, description, created_at): RawBoardRow) -> Result<Board> {
    Ok(Board { id, slug, project_scope, description, created_at: to_u64(created_at, "created_at")? })
}

pub(crate) const THREAD_SUMMARY_SELECT: &str = "
SELECT
    t.id,
    t.board_id,
    t.author_id,
    t.author_role,
    t.title,
    t.body,
    t.status,
    t.urgency,
    t.parent_ref,
    t.created_at,
    t.updated_at,
    t.last_activity_at,
    (SELECT COUNT(*) FROM messages m WHERE m.thread_id = t.id),
    (SELECT COUNT(*) FROM attachments a LEFT JOIN attachment_verdicts v ON v.attachment_id = a.id
     WHERE a.thread_id = t.id AND v.attachment_id IS NULL),
    (SELECT group_concat(g.tag, ' ') FROM thread_tags g WHERE g.thread_id = t.id),
    t.parent_kind
FROM threads t";

type RawSummaryRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    i64,
    i64,
    i64,
    i64,
    i64,
    Option<String>,
    Option<String>,
);

pub(crate) fn read_summary_row(r: &Row<'_>) -> rusqlite::Result<RawSummaryRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
        r.get(11)?,
        r.get(12)?,
        r.get(13)?,
        r.get(14)?,
        r.get(15)?,
    ))
}

pub(crate) fn decode_summary_row(row: RawSummaryRow) -> Result<ThreadSummary> {
    let parent_kind = row.15.as_deref().map(ParentKind::parse).transpose()?;
    Ok(ThreadSummary {
        tags: sorted_tags(row.14.as_deref()),
        id: ThreadId::parse(&row.0)?,
        board_id: BoardId::parse(&row.1)?,
        author_id: row.2,
        author_role: AuthorRole::parse(&row.3)?,
        title: row.4,
        body: row.5,
        status: ThreadStatus::parse(&row.6)?,
        urgency: Urgency::parse(&row.7)?,
        parent_ref: row.8.map(|name| ParentRef { name, kind: parent_kind }),
        created_at: to_u64(row.9, "created_at")?,
        updated_at: to_u64(row.10, "updated_at")?,
        last_activity_at: to_u64(row.11, "last_activity_at")?,
        reply_count: to_u32(row.12, "reply_count")?,
        unresolved_attachments: to_u32(row.13, "unresolved_attachments")?,
    })
}

/// Returns the space-separated `tags` in order.
fn sorted_tags(tags: Option<&str>) -> Vec<String> {
    let mut tags: Vec<String> = tags.map_or_else(Vec::new, |tags| tags.split(' ').map(str::to_owned).collect());
    tags.sort();
    tags
}

type RawMessageRow = (String, String, Option<String>, String, String, String, i64);

fn read_message_row(r: &Row<'_>) -> rusqlite::Result<RawMessageRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
}

fn decode_message_row(row: RawMessageRow) -> Result<Message> {
    Ok(Message {
        id: MessageId::parse(&row.0)?,
        thread_id: ThreadId::parse(&row.1)?,
        parent_message_id: row.2.as_deref().map(MessageId::parse).transpose()?,
        author_id: row.3,
        author_role: AuthorRole::parse(&row.4)?,
        body: row.5,
        created_at: to_u64(row.6, "created_at")?,
    })
}

type RawVerdictRow = (String, i64, String, String, String, Option<String>, String, Option<String>, i64);

/// Selects an attachment as `a`, in the column order `query_attachments` reads.
const ATTACHMENT_SELECT: &str = "SELECT a.id, a.thread_id, a.message_id, a.kind, a.payload_json FROM attachments a";

fn read_verdict_row(r: &Row<'_>) -> rusqlite::Result<RawVerdictRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
}

fn decode_verdict_row(row: RawVerdictRow) -> Result<AttachmentVerdict> {
    Ok(AttachmentVerdict {
        attachment_id: AttachmentId::parse(&row.0)?,
        seq: Seq::new(to_u64(row.1, "seq")?),
        actor_id: row.2,
        actor_role: AuthorRole::parse(&row.3)?,
        verdict: VerdictKind::parse(&row.4)?,
        choice: row.5,
        note: row.6,
        message_id: row.7.as_deref().map(MessageId::parse).transpose()?,
        resolved_at: to_u64(row.8, "resolved_at")?,
    })
}
