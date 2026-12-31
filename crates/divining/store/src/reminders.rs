//! Reads and writes of `reminders`, which keep a thread out of the Inbox until a time or a change.

use std::collections::{BTreeMap, BTreeSet};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::ThreadId;
use egregore_divining_domain::{AttachmentPayload, Reminder};
use rusqlite::{Connection, Params, params};

use crate::{DbResult, DiviningStore, to_i64, to_u64, write_transaction};

/// Selects the threads that carry a spec for the issue `?2` of the repository `?1`.
const THREADS_WITH_SPEC: &str = "SELECT thread_id FROM attachments WHERE kind = 'spec_draft'
     AND json_extract(payload_json, '$.repo') = ?1 AND json_extract(payload_json, '$.issue') = ?2";

impl DiviningStore {
    /// Returns the threads, open or not, that carry a spec for `issue` of `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if a stored thread ID is malformed.
    pub fn threads_with_spec(&self, repo: &str, issue: &str) -> Result<Vec<ThreadId>> {
        let mut stmt = self.conn.prepare(THREADS_WITH_SPEC).db()?;
        let rows = stmt.query_map([repo, issue], |r| r.get::<_, String>(0)).db()?;
        rows.collect::<rusqlite::Result<Vec<_>>>().db()?.iter().map(|thread| ThreadId::parse(thread)).collect()
    }

    /// Ends the reminder on `thread_id`, and forgets what [`Self::undo_held`] could take back of it. Succeeds when the
    /// thread has none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn remove_reminder(&self, thread_id: &ThreadId) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        end_reminder(&tx, thread_id)?;
        tx.commit().db()
    }

    /// Records which open threads block work: those in `blocking`, and no other of those posted before `read_at`, when
    /// `blocking` was read. Ends the reminder that waits for a change on each thread that an earlier call recorded as
    /// not blocking and that blocks work now.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if a stored thread ID is malformed.
    pub fn record_blocking_threads(&self, blocking: &BTreeSet<ThreadId>, read_at: u64) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        for (thread, blocked_before) in open_threads_before(&tx, read_at)? {
            let blocks = blocking.contains(&thread);
            if blocked_before == Some(blocks) {
                continue;
            }
            // A thread judged for the first time may have blocked work before its reminder was set.
            if blocks && blocked_before == Some(false) {
                end_reminder_on_change(&tx, &thread)?;
            }
            tx.execute("UPDATE threads SET blocks_work = ?2 WHERE id = ?1", params![thread.as_str(), blocks]).db()?;
        }
        tx.commit().db()
    }

    /// Returns the reminder of each thread that has one which is not due at `now_epoch_secs`.
    pub(crate) fn standing_reminders(&self, now_epoch_secs: u64) -> Result<BTreeMap<ThreadId, Reminder>> {
        let mut stmt =
            self.conn.prepare("SELECT thread_id, due_at FROM reminders WHERE due_at IS NULL OR due_at > ?1").db()?;
        let rows = stmt
            .query_map([to_i64(now_epoch_secs, "now")?], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        rows.into_iter()
            .map(|(thread, due_at)| {
                let due_at = due_at.map(|at| to_u64(at, "due_at")).transpose()?;
                Ok((ThreadId::parse(&thread)?, Reminder { due_at }))
            })
            .collect()
    }
}

/// Returns each open thread posted before `read_at`, with whether it blocked work when that was last recorded.
fn open_threads_before(conn: &Connection, read_at: u64) -> Result<Vec<(ThreadId, Option<bool>)>> {
    let mut stmt =
        conn.prepare("SELECT id, blocks_work FROM threads WHERE status = 'open' AND created_at < ?1").db()?;
    let rows = stmt
        .query_map([to_i64(read_at, "read_at")?], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<bool>>(1)?)))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    rows.into_iter().map(|(thread, blocks)| Ok((ThreadId::parse(&thread)?, blocks))).collect()
}

/// Sets `reminder` on `thread_id` in place of an earlier one.
///
/// # Errors
///
/// Returns [`Error::Validation`] if the thread is not open.
pub(crate) fn set_reminder(conn: &Connection, thread_id: &ThreadId, reminder: Reminder) -> Result<()> {
    let open: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM threads WHERE id = ?1 AND status = 'open')",
            [thread_id.as_str()],
            |r| r.get(0),
        )
        .db()?;
    if !open {
        return Err(Error::Validation(format!("`{thread_id}` is not an open thread")));
    }
    end_reminder(conn, thread_id)?;
    let due_at = reminder.due_at.map(|at| to_i64(at, "due_at")).transpose()?;
    conn.execute("INSERT INTO reminders (thread_id, due_at) VALUES (?1, ?2)", params![thread_id.as_str(), due_at])
        .db()?;
    Ok(())
}

/// Deletes the reminder on `thread_id`, and the held row that could undo it, which could otherwise end a later one.
pub(crate) fn end_reminder(conn: &Connection, thread_id: &ThreadId) -> Result<()> {
    conn.execute(
        "DELETE FROM held_answers WHERE thread_id = ?1 AND json_extract(action_json, '$.kind') = 'reminder'",
        [thread_id.as_str()],
    )
    .db()?;
    conn.execute("DELETE FROM reminders WHERE thread_id = ?1", [thread_id.as_str()]).db()?;
    Ok(())
}

/// Ends the reminder on `thread_id` if it waits for a change. One with a time stands until then.
pub(crate) fn end_reminder_on_change(conn: &Connection, thread_id: &ThreadId) -> Result<()> {
    end_reminders_on_change(conn, "thread_id = ?1", [thread_id.as_str()])
}

/// Ends the reminders that wait for a change on the threads that `payload`, which `author_id` posts, is a new version
/// of: those with a spec for the same issue, or with the author's request for one of the same files.
pub(crate) fn end_reminders_on_older_versions(
    conn: &Connection,
    author_id: &str,
    payload: &AttachmentPayload,
) -> Result<()> {
    match payload {
        AttachmentPayload::SpecDraft { repo, issue, .. } => {
            end_reminders_on_change(conn, &format!("thread_id IN ({THREADS_WITH_SPEC})"), [repo, issue])
        }
        AttachmentPayload::FileRequest { files, .. } => files.iter().try_for_each(|file| {
            end_reminders_on_change(
                conn,
                "thread_id IN (SELECT a.thread_id FROM attachments a JOIN threads t ON t.id = a.thread_id,
                     json_each(a.payload_json, '$.files') f
                     WHERE a.kind = 'file_request' AND t.author_id = ?1 AND json_extract(f.value, '$.path') = ?2)",
                [author_id, &file.path],
            )
        }),
        AttachmentPayload::Poll { .. } | AttachmentPayload::Note { .. } => Ok(()),
    }
}

/// Ends each reminder that waits for a change and that the SQL condition `changed` picks from `reminders`.
fn end_reminders_on_change(conn: &Connection, changed: &str, params: impl Params) -> Result<()> {
    let mut stmt = conn.prepare(&format!("SELECT thread_id FROM reminders WHERE due_at IS NULL AND {changed}")).db()?;
    let threads = stmt.query_map(params, |r| r.get::<_, String>(0)).db()?.collect::<rusqlite::Result<Vec<_>>>().db()?;
    threads.iter().try_for_each(|thread| end_reminder(conn, &ThreadId::parse(thread)?))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use egregore_contracts::ids::{Cursor, ThreadId};
    use egregore_contracts::time::UndoTime;
    use egregore_divining_domain::{
        AttachmentPayload, AuthorRole, EngagementKind, HeldAction, HeldState, NewReply, NewSpec, NewVerdict,
        RankWeights, ReactionKind, ReactionTarget, RemindWhen, Reminder, RequestedFile, ThreadFilter, VerdictKind,
    };
    use jiff::tz::TimeZone;
    use proptest::prelude::*;
    use rusqlite::Connection;

    use crate::DiviningStore;
    use crate::tests::{new_database, post_by, thread_opened};

    const NOW: u64 = 10_000;
    const PERIOD: UndoTime = UndoTime { from_ms: NOW * 1000, length_ms: 8_000 };
    const HOUR: u64 = 3_600;
    const SERVITOR: &str = "servitor-1";

    fn post(store: &DiviningStore, author: &str, payload: Option<AttachmentPayload>) -> ThreadId {
        post_by(store, author, payload.into_iter().collect()).summary.id
    }

    fn files(paths: &[&str]) -> Option<AttachmentPayload> {
        let file = |path: &&str| RequestedFile { path: (*path).to_owned(), reason: "add dep".to_owned(), change: None };
        Some(AttachmentPayload::FileRequest { files: paths.iter().map(file).collect(), fingerprint: None })
    }

    fn spec(store: &DiviningStore, repo: &str, issue: &str) -> Option<AttachmentPayload> {
        let spec = NewSpec {
            repo: repo.to_owned(),
            issue: issue.to_owned(),
            episode: 0,
            commit_sha: String::new(),
            author_id: SERVITOR.to_owned(),
            body: "# Spec".to_owned(),
            created_at: 1_000,
        };
        // Skip `save_spec`, which takes no new revision while an earlier one is on the board.
        let id = format!("spec-{repo}-{issue}-{}", store.list_threads(None, ThreadFilter::All).expect("threads").len());
        store
            .conn
            .execute(
                "INSERT INTO specs (id, repo, issue, episode, revision, author_id, body, created_at)
                 VALUES (?1, ?2, ?3, 0, 1 + (SELECT COUNT(*) FROM specs WHERE repo = ?2 AND issue = ?3), ?4, ?5, 1000)",
                [&id, &spec.repo, &spec.issue, &spec.author_id, &spec.body],
            )
            .expect("save spec");
        Some(AttachmentPayload::SpecDraft {
            repo: spec.repo,
            issue: spec.issue,
            episode: 0,
            spec_id: id,
            revision: 1,
            spec_path: String::new(),
            commit_sha: String::new(),
        })
    }

    fn remind(store: &DiviningStore, thread: &ThreadId, when: RemindWhen) -> u64 {
        store.hold(&HeldAction::Reminder { thread_id: thread.clone(), when }, PERIOD).expect("remind")
    }

    /// Returns the reminder that stands on `thread` at `now`.
    fn reminder(store: &DiviningStore, thread: &ThreadId, now: u64) -> Option<Reminder> {
        let snapshots = store.load_rank_snapshots(None, ThreadFilter::All, 0, now).ok()?;
        snapshots.into_iter().find(|snapshot| snapshot.summary.id == *thread)?.reminder
    }

    fn reply_by(author: &str, role: AuthorRole, thread: &ThreadId) -> NewReply {
        NewReply {
            author_id: author.to_owned(),
            author_role: role,
            ..NewReply::by_operator(thread.clone(), "One more thing".to_owned(), NOW + 1)
        }
    }

    const ON_A_CHANGE: Option<Reminder> = Some(Reminder { due_at: None });

    #[test]
    fn a_reminder_stands_until_its_time_and_not_after() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, SERVITOR, None);
        let due_at = NOW + HOUR;

        // Execute
        remind(&store, &thread, RemindWhen::InAnHour);

        // Assert
        let read = [due_at - 1, due_at, due_at + 1].map(|now| reminder(&store, &thread, now));
        assert_eq!(read, [Some(Reminder { due_at: Some(due_at) }), None, None]);
    }

    #[test]
    fn a_restart_keeps_the_time_of_a_reminder() {
        // Setup
        let path = new_database("reminder-restart");
        let thread = {
            let store = DiviningStore::open(&path).expect("open");
            let thread = post(&store, SERVITOR, None);
            remind(&store, &thread, RemindWhen::TomorrowMorning);
            thread
        };

        // Execute
        let store = DiviningStore::open(&path).expect("open again");
        store.mark_not_applied("The daemon stopped before it applied this.").expect("mark");

        // Assert
        let due_at = RemindWhen::TomorrowMorning.due_at(NOW, &TimeZone::system()).expect("due");
        assert_eq!(reminder(&store, &thread, NOW), Some(Reminder { due_at }));
        assert_eq!(store.held_answers().expect("held"), []);
        drop(std::fs::remove_file(&path));
    }

    #[test]
    fn only_an_open_thread_takes_a_reminder() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let resolved = post(&store, SERVITOR, files(&["Cargo.toml"]));
        let attachment = store.get_thread(&resolved).expect("read").expect("thread").attachments[0].id.clone();
        store.submit_verdict(&NewVerdict::by_operator(attachment, VerdictKind::Approve, 2_000)).expect("verdict");
        let missing = ThreadId::parse("thr-99").expect("id");

        // Execute
        let refused = [resolved, missing]
            .map(|thread_id| store.hold(&HeldAction::Reminder { thread_id, when: RemindWhen::InAnHour }, PERIOD));

        // Assert
        assert!(refused.iter().all(Result::is_err), "{refused:?}");
        assert_eq!(store.held_answers().expect("held"), []);
    }

    #[test]
    fn undoing_a_reminder_ends_it_and_undoing_a_replaced_one_leaves_the_newer() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, SERVITOR, None);
        let first = remind(&store, &thread, RemindWhen::InAnHour);
        let second = remind(&store, &thread, RemindWhen::WhenSomethingChanges);
        let held: Vec<_> = store.held_answers().expect("held").iter().map(|held| (held.id, held.state)).collect();

        // Execute
        let undone_first = store.undo_held(first);
        let after_first = reminder(&store, &thread, NOW);
        store.undo_held(second).expect("undo");

        // Assert
        assert_eq!(held, [(second, HeldState::Applied)]);
        assert!(undone_first.is_err());
        assert_eq!((after_first, reminder(&store, &thread, NOW)), (ON_A_CHANGE, None));
    }

    #[test]
    fn a_reminder_outlasts_its_undo_time_and_removing_it_twice_ends_it_and_its_undo() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let [kept, removed] = [(); 2].map(|()| post(&store, SERVITOR, None));
        let applied = remind(&store, &kept, RemindWhen::InAnHour);
        let undoable = remind(&store, &removed, RemindWhen::InAnHour);

        // Execute
        store.apply_held(applied, PERIOD.until_ms()).expect("end the undo time");
        store.remove_reminder(&removed).expect("remove");
        store.remove_reminder(&removed).expect("remove what is not there");

        // Assert
        assert_eq!(reminder(&store, &kept, NOW), Some(Reminder { due_at: Some(NOW + HOUR) }));
        assert_eq!(reminder(&store, &removed, NOW), None);
        assert!(store.undo_held(undoable).is_err());
    }

    #[test]
    fn a_reply_of_another_author_ends_a_reminder_that_waits_for_a_change_and_the_operators_own_does_not() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, SERVITOR, None);
        remind(&store, &thread, RemindWhen::WhenSomethingChanges);
        let own = reply_by("operator", AuthorRole::Operator, &thread);
        let held_reply =
            HeldAction::Reply { thread_id: thread.clone(), parent_message_id: None, body: "Later".to_owned() };

        // Execute
        store.add_reply(&own).expect("own reply");
        let held = store.hold(&held_reply, PERIOD).expect("hold");
        store.apply_held(held, PERIOD.until_ms()).expect("apply");
        let after_own = reminder(&store, &thread, NOW);
        store.add_reply(&reply_by(SERVITOR, AuthorRole::Servitor, &thread)).expect("reply");

        // Assert
        assert_eq!((after_own, reminder(&store, &thread, NOW)), (ON_A_CHANGE, None));
        assert_eq!(store.held_answers().expect("held"), []);
    }

    #[test]
    fn a_new_request_for_the_same_file_by_the_same_author_ends_the_reminder_on_the_older_one() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let older = post(&store, SERVITOR, files(&["Cargo.toml", "Cargo.lock"]));
        remind(&store, &older, RemindWhen::WhenSomethingChanges);

        // Execute
        post(&store, "servitor-2", files(&["Cargo.lock"]));
        post(&store, SERVITOR, files(&["README.md"]));
        let after_others = reminder(&store, &older, NOW);
        post(&store, SERVITOR, files(&["deny.toml", "Cargo.lock"]));

        // Assert
        assert_eq!((after_others, reminder(&store, &older, NOW)), (ON_A_CHANGE, None));
    }

    #[test]
    fn a_new_spec_for_the_same_issue_ends_the_reminder_on_the_older_one() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let older = post(&store, SERVITOR, spec(&store, "acme/app", "#7"));
        remind(&store, &older, RemindWhen::WhenSomethingChanges);

        // Execute
        post(&store, SERVITOR, spec(&store, "acme/app", "#8"));
        post(&store, SERVITOR, spec(&store, "acme/other", "#7"));
        let after_others = reminder(&store, &older, NOW);
        post(&store, "aeon", spec(&store, "acme/app", "#7"));

        // Assert
        assert_eq!((after_others, reminder(&store, &older, NOW)), (ON_A_CHANGE, None));
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Work {
        Waits,
        GoesOn,
    }

    #[test]
    fn a_notice_that_a_mention_reached_no_agent_does_not_end_a_reminder_and_another_reply_by_the_factory_does() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, SERVITOR, None);
        remind(&store, &thread, RemindWhen::WhenSomethingChanges);
        let mention = NewReply::by_operator(thread.clone(), "@issue-77 look".to_owned(), NOW);
        let (mention, _) = store.add_reply(&mention).expect("mention");
        let by_factory = reply_by("egregore", AuthorRole::Factory, &thread);
        let notice = NewReply { parent_message_id: Some(mention.id), ..by_factory.clone() };

        // Execute
        store.add_reply(&notice).expect("notice");
        let after_notice = reminder(&store, &thread, NOW);
        store.add_reply(&by_factory).expect("reply");

        // Assert
        assert_eq!((after_notice, reminder(&store, &thread, NOW)), (ON_A_CHANGE, None));
    }

    /// Records whether work waits on `thread`, as read at `read_at`.
    fn record(store: &DiviningStore, thread: &ThreadId, work: Work, read_at: u64) {
        let blocking: BTreeSet<ThreadId> = (work == Work::Waits).then(|| thread.clone()).into_iter().collect();
        store.record_blocking_threads(&blocking, read_at).expect("record");
    }

    #[test]
    fn only_a_thread_that_starts_to_block_work_ends_its_reminder() {
        // Setup
        let histories: [(&[Work], &[Work], bool); 6] = [
            (&[Work::GoesOn], &[Work::Waits], true),
            (&[], &[Work::Waits], false),
            (&[Work::Waits], &[Work::Waits], false),
            (&[Work::Waits], &[Work::GoesOn], false),
            (&[Work::Waits], &[Work::GoesOn, Work::Waits], true),
            (&[Work::GoesOn], &[Work::GoesOn], false),
        ];

        // Execute
        let ended = histories.map(|(before, after, _)| {
            let store = DiviningStore::open_in_memory().expect("store");
            let thread = post(&store, SERVITOR, None);
            before.iter().for_each(|work| record(&store, &thread, *work, NOW));
            remind(&store, &thread, RemindWhen::WhenSomethingChanges);
            after.iter().for_each(|work| record(&store, &thread, *work, NOW));
            reminder(&store, &thread, NOW).is_none()
        });

        // Assert
        assert_eq!(ended, histories.map(|(_, _, expected)| expected));
    }

    #[test]
    fn a_thread_posted_after_the_work_was_read_is_not_judged_by_that_read() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, SERVITOR, None);
        let posted_at = 1_000;

        // Execute
        record(&store, &thread, Work::GoesOn, posted_at);
        remind(&store, &thread, RemindWhen::WhenSomethingChanges);
        record(&store, &thread, Work::Waits, NOW);

        // Assert
        assert_eq!(reminder(&store, &thread, NOW), ON_A_CHANGE);
    }

    #[test]
    fn a_change_of_rank_does_not_end_a_reminder() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, SERVITOR, None);
        remind(&store, &thread, RemindWhen::WhenSomethingChanges);
        let weights = RankWeights { recency_weight: 1.0, ..RankWeights::default() };

        // Execute
        let target = ReactionTarget::Thread(thread.clone());
        store.add_reaction(&target, "operator", ReactionKind::Pin, NOW).expect("pin");
        store.record_engagement(&[thread_opened(&thread, NOW)]).expect("open");
        store
            .conn
            .execute("UPDATE rank_weights SET weights_json = ?1", [serde_json::to_string(&weights).expect("encode")])
            .expect("change the weights");

        // Assert
        assert_eq!(reminder(&store, &thread, NOW + 100 * HOUR), ON_A_CHANGE);
    }

    #[derive(Debug, Clone, Copy)]
    enum Happens {
        Reply,
        SameFile,
        Blocks(Work),
        Pinned,
    }

    fn happens() -> impl Strategy<Value = Happens> {
        prop_oneof![
            Just(Happens::Reply),
            Just(Happens::SameFile),
            prop_oneof![Just(Work::Waits), Just(Work::GoesOn)].prop_map(Happens::Blocks),
            Just(Happens::Pinned),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn no_change_ends_a_reminder_that_has_a_time(changes in prop::collection::vec(happens(), 0..8)) {
            // Setup
            let store = DiviningStore::open_in_memory().expect("store");
            let thread = post(&store, SERVITOR, files(&["Cargo.toml"]));
            remind(&store, &thread, RemindWhen::InAnHour);

            // Execute
            for change in changes {
                match change {
                    Happens::Reply => {
                        store.add_reply(&reply_by(SERVITOR, AuthorRole::Servitor, &thread)).expect("reply");
                    }
                    Happens::SameFile => drop(post(&store, SERVITOR, files(&["Cargo.toml"]))),
                    Happens::Blocks(work) => record(&store, &thread, work, NOW),
                    Happens::Pinned => {
                        let target = ReactionTarget::Thread(thread.clone());
                        store.add_reaction(&target, "operator", ReactionKind::Pin, NOW).expect("pin");
                    }
                }
            }

            // Assert
            prop_assert_eq!(reminder(&store, &thread, NOW), Some(Reminder { due_at: Some(NOW + HOUR) }));
        }
    }

    #[test]
    fn a_snooze_becomes_a_reminder_that_waits_for_a_change_unless_its_thread_changed_since() {
        // Setup
        let path = new_database("snooze-migration");
        let (quiet, active, resolved) = {
            let store = DiviningStore::open(&path).expect("open");
            let [quiet, active, resolved] = [(); 3].map(|()| post(&store, SERVITOR, None));
            store.add_reply(&reply_by(SERVITOR, AuthorRole::Servitor, &active)).expect("reply");
            (quiet, active, resolved)
        };
        let old = Connection::open(&path).expect("raw connection");
        old.execute_batch(&format!(
            "PRAGMA foreign_keys = OFF;
             DROP TABLE held_answers;
             DROP TABLE reminders;
             ALTER TABLE threads DROP COLUMN blocks_work;
             CREATE TABLE held_answers (id INTEGER PRIMARY KEY AUTOINCREMENT, thread_id TEXT NOT NULL,
                 attachment_id TEXT, action_json TEXT NOT NULL, state TEXT NOT NULL,
                 reaction_id INTEGER REFERENCES reactions(id) ON DELETE SET NULL, reason TEXT NOT NULL DEFAULT '',
                 undo_until_ms INTEGER NOT NULL, undo_ms INTEGER NOT NULL);
             DROP TABLE reactions;
             CREATE TABLE reactions (id INTEGER PRIMARY KEY AUTOINCREMENT, target_kind TEXT NOT NULL, thread_id TEXT,
                 message_id TEXT, actor_id TEXT NOT NULL, kind TEXT NOT NULL, created_at INTEGER NOT NULL);
             UPDATE threads SET status = 'resolved' WHERE id = '{resolved}';
             INSERT INTO reactions (id, target_kind, thread_id, message_id, actor_id, kind, created_at) VALUES
                 (1, 'thread', '{quiet}', NULL, 'operator', 'snooze', 1000),
                 (2, 'thread', '{quiet}', NULL, 'operator', 'snooze', 2000),
                 (3, 'thread', '{active}', NULL, 'operator', 'snooze', 2000),
                 (4, 'thread', '{resolved}', NULL, 'operator', 'snooze', 2000),
                 (5, 'message', NULL, 'msg-1', 'operator', 'snooze', 2000),
                 (6, 'thread', '{active}', NULL, 'operator', 'pin', 2000);
             INSERT INTO held_answers (thread_id, action_json, state, reaction_id, undo_until_ms, undo_ms) VALUES
                 ('{quiet}', '{{\"kind\":\"reaction\",\"target\":{{\"thread\":\"{quiet}\"}},\"reaction\":\"snooze\"}}',
                  'applied', 2, 1, 1),
                 ('{active}', '{{\"kind\":\"reaction\",\"target\":{{\"thread\":\"{active}\"}},\"reaction\":\"pin\"}}',
                  'applied', 6, 1, 1);
             INSERT INTO attention_log (kind, high_frequency, created_at) VALUES ('thread_snoozed', 0, 2000);
             UPDATE rank_weights SET weights_json = json_set(weights_json, '$.snooze_penalty', 60.0, '$.pin_boost', 7.0);
             DELETE FROM schema_migrations WHERE component = 'divining' AND version >= 9;"
        ))
        .expect("make the older database");
        drop(old);

        // Execute
        let read = || {
            let store = DiviningStore::open(&path).expect("open the older database");
            let rows = |sql: &str| -> Vec<String> {
                let mut stmt = store.conn.prepare(sql).expect("prepare");
                stmt.query_map([], |r| r.get(0)).expect("query").collect::<rusqlite::Result<_>>().expect("rows")
            };
            let reminders = rows("SELECT thread_id || ' ' || COALESCE(due_at, 'change') FROM reminders");
            let reactions = rows("SELECT thread_id || ' ' || kind FROM reactions");
            let events = store.read_attention_since(Cursor::START, 10).expect("events");
            let events: Vec<_> = events.iter().map(|event| event.kind).collect();
            let held: Vec<_> = store.held_answers().expect("held").iter().map(|held| held.action.name()).collect();
            let version = rows("SELECT CAST(MAX(version) AS TEXT) FROM schema_migrations WHERE component = 'divining'");
            (reminders, reactions, events, held, version, store.active_weights().expect("weights").weights.pin_boost)
        };
        let upgraded = read();
        let again = read();

        // Assert
        let expected = (
            vec![format!("{quiet} change")],
            vec![format!("{active} pin")],
            vec![EngagementKind::ReminderSet],
            vec!["pin"],
            vec!["12".to_owned()],
            7.0,
        );
        assert_eq!(upgraded, expected);
        assert_eq!(again, expected);
        let store = DiviningStore::open(&path).expect("open");
        assert!(store.mark_not_applied("restarted").expect("mark").is_empty());
        drop(std::fs::remove_file(&path));
    }
}
