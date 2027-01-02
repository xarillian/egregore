#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! SQLite WAL persistence layer for `divining` tables in `egregore.db`, including FK-safe reactions,
//! versioned factory issue specs, active rank weights, append-only attention log, cursor-based thread
//! events, and legacy migration.

mod attention;
mod cursors;
mod held;
mod learning;
mod metrics;
mod migrate;
mod questions;
mod reads;
mod reminders;
mod schema;
mod search;
mod specs;
mod tags;
mod threads;
mod weights;
mod work_reactions;

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_contracts::error::{Error, Result};
use egregore_contracts::xdg::xdg_path;
use rusqlite::{Connection, Transaction, TransactionBehavior};

pub use held::{Application, BoardWrite};
pub use metrics::{GivenAnswer, SpecVerdictGiven};
pub use migrate::{MigrationReport, migrate_from_connection, migrate_from_legacy_ledger};

/// Persistent SQLite store backing the `divining` subsystem in WAL mode.
pub struct DiviningStore {
    pub(crate) conn: Connection,
}

impl fmt::Debug for DiviningStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiviningStore").finish_non_exhaustive()
    }
}

impl DiviningStore {
    /// Opens or initializes `egregore.db` (`divining` tables) at `path` in WAL mode with foreign keys enabled.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if parent directories cannot be created or [`Error::Database`] on SQLite failure.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).db()?;
        schema::init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Opens an in-memory `divining` database for tests.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().db()?;
        schema::init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Returns the default XDG path (`$XDG_DATA_HOME/egregore/egregore.db`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if both `XDG_DATA_HOME` and `HOME` are unset.
    pub fn default_path() -> Result<PathBuf> {
        xdg_path("XDG_DATA_HOME", &[".local", "share"], "egregore.db", "the egregore database")
    }
}

/// Converts a `SQLite` failure into [`Error::Database`].
pub(crate) trait DbResult<T> {
    fn db(self) -> Result<T>;
}

impl<T> DbResult<T> for rusqlite::Result<T> {
    fn db(self) -> Result<T> {
        self.map_err(|err| Error::Database(err.to_string()))
    }
}

/// Begins a transaction that holds the write lock from its start. One that reads first and then writes fails as busy,
/// without waiting, when another connection writes in between.
pub(crate) fn write_transaction(conn: &Connection) -> Result<Transaction<'_>> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate).db()
}

/// Returns the SQL `LIMIT` for `limit`, where 0 asks for every row. `SQLite` reads a negative limit as no limit.
pub(crate) fn sql_limit(limit: u32) -> i64 {
    if limit == 0 { -1 } else { i64::from(limit) }
}

pub(crate) fn to_i64(value: u64, field: &str) -> Result<i64> {
    i64::try_from(value).map_err(|err| Error::Validation(format!("{field} out of i64 range: {err}")))
}

pub(crate) fn to_u64(value: i64, field: &str) -> Result<u64> {
    u64::try_from(value).map_err(|err| Error::Database(format!("negative or invalid {field}: {err}")))
}

pub(crate) fn to_u32(value: i64, field: &str) -> Result<u32> {
    u32::try_from(value).map_err(|err| Error::Database(format!("negative or out-of-range {field}: {err}")))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use egregore_contracts::ids::{BoardId, Cursor, Seq, ThreadId};
    use egregore_contracts::{SpecReview, SpecRuling, SpecVerdict};
    use egregore_divining_domain::{
        AttachmentId, AttachmentPayload, AuthorRole, EngagementKind, NewAttachment, NewEngagementEvent, NewReply,
        NewSpec, NewThread, NewVerdict, ParentKind, ParentRef, RankWeights, ReactionKind, ReactionTarget,
        RequestedFile, ThreadDetail, ThreadEvent, ThreadEventBody, ThreadFilter, ThreadStatus, Urgency, VerdictKind,
    };
    use egregore_test_support::TempDatabase;
    use rusqlite::Connection;

    use super::{DiviningStore, migrate_from_connection};

    pub(crate) fn new_database(name: &str) -> TempDatabase {
        TempDatabase::new(name).expect("directory")
    }

    /// Posts a thread of the servitor `author` that carries `attachments`.
    pub(crate) fn post_by(store: &DiviningStore, author: &str, attachments: Vec<AttachmentPayload>) -> ThreadDetail {
        let thread = NewThread {
            id: None,
            board_id: BoardId::parse("acme").expect("board"),
            author_id: author.to_owned(),
            author_role: AuthorRole::Servitor,
            title: "Bump ureq?".to_owned(),
            body: String::new(),
            urgency: Urgency::Normal,
            parent_ref: None,
            attachments: attachments.into_iter().map(|payload| NewAttachment { id: None, payload }).collect(),
            tags: Vec::new(),
            created_at: 1_000,
        };
        store.post_thread(&thread).expect("post thread")
    }

    pub(crate) fn thread_opened(thread: &ThreadId, created_at: u64) -> NewEngagementEvent {
        NewEngagementEvent {
            kind: EngagementKind::ThreadOpened,
            thread_id: Some(thread.clone()),
            board_id: None,
            dwell_ms: 0,
            metadata_json: "{}".to_owned(),
            created_at,
        }
    }

    fn sample_thread(store: &DiviningStore, board: &str, title: &str) -> egregore_divining_domain::ThreadDetail {
        store
            .post_thread(&NewThread {
                tags: Vec::new(),
                id: None,
                board_id: BoardId::parse(board).expect("board"),
                author_id: "servitor-1".to_owned(),
                author_role: AuthorRole::Servitor,
                title: title.to_owned(),
                body: "Context body".to_owned(),
                urgency: Urgency::Blocking,
                parent_ref: Some(ParentRef::issue("acme/app", "#42")),
                attachments: vec![NewAttachment {
                    id: None,
                    payload: AttachmentPayload::FileRequest {
                        files: vec![RequestedFile {
                            path: "Cargo.toml".to_owned(),
                            reason: "add dep".to_owned(),
                            change: None,
                        }],
                        fingerprint: None,
                    },
                }],
                created_at: 1_000,
            })
            .expect("post thread")
    }

    #[test]
    fn rows_written_under_the_maintainer_role_read_back_as_the_operator() {
        // Setup
        let path = new_database("role-rename");
        let thread_id = {
            let store = DiviningStore::open(&path).expect("open");
            let thread = sample_thread(&store, "general", "Bump ureq?");
            let old = Connection::open(&path).expect("raw connection");
            old.execute("UPDATE threads SET author_role = 'maintainer'", []).expect("write the old role");
            thread.summary.id
        };

        // Execute
        let reopened = DiviningStore::open(&path).expect("reopen");

        // Assert
        let thread = reopened.get_thread(&thread_id).expect("read").expect("thread");
        assert_eq!(thread.summary.author_role, AuthorRole::Operator);
    }

    #[test]
    fn a_thread_keeps_what_its_reference_names_in_every_read() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let name = "acme/app#7".to_owned();
        let kinds = [Some(ParentKind::Issue), Some(ParentKind::PullRequest), None];
        let references = kinds.map(|kind| Some(ParentRef { name: name.clone(), kind })).into_iter().chain([None]);

        for parent_ref in references {
            // Execute
            let request =
                NewThread { title: "Zebra".to_owned(), parent_ref: parent_ref.clone(), ..aeon_thread(Vec::new()) };
            let id = store.post_thread(&request).expect("post").summary.id;
            let listed = store.list_threads(Some(&request.board_id), ThreadFilter::All).expect("list");
            let found = store.search_threads("zebra", 10).expect("search");

            // Assert
            assert_eq!(store.get_thread(&id).expect("read").expect("thread").summary.parent_ref, parent_ref);
            for threads in [listed, found] {
                let read = threads.into_iter().find(|thread| thread.id == id).expect("the posted thread");
                assert_eq!(read.parent_ref, parent_ref);
            }
        }
    }

    #[test]
    fn a_reference_from_before_kinds_keeps_its_text_and_has_no_kind_however_often_the_database_opens() {
        // Setup
        let path = new_database("parent-kind");
        let store = DiviningStore::open(&path).expect("open");
        let thread = sample_thread(&store, "general", "Bump ureq?").summary.id;
        drop(store);
        Connection::open(&path)
            .expect("raw connection")
            .execute_batch(
                "ALTER TABLE threads DROP COLUMN parent_kind;
                 DELETE FROM schema_migrations WHERE component = 'divining' AND version >= 11;",
            )
            .expect("make the older database");

        for _ in 0..2 {
            // Execute
            let upgraded = DiviningStore::open(&path).expect("open again");

            // Assert
            let read = upgraded.get_thread(&thread).expect("read").expect("thread").summary.parent_ref;
            assert_eq!(read, Some(ParentRef { name: "acme/app#42".to_owned(), kind: None }));
        }
    }

    #[test]
    fn an_older_database_loses_the_tables_nothing_uses_now() {
        // Setup
        let path = new_database("external-links");
        {
            drop(DiviningStore::open(&path).expect("open"));
            let old = Connection::open(&path).expect("raw connection");
            old.execute_batch(
                "CREATE TABLE external_links (thread_id TEXT, bridge TEXT);
                 CREATE TABLE attention_checkpoints (consumer TEXT PRIMARY KEY, last_seq INTEGER, updated_at INTEGER);
                 CREATE TABLE weight_proposals (id TEXT PRIMARY KEY);
                 DELETE FROM schema_migrations WHERE component = 'divining' AND version >= 4;",
            )
            .expect("recreate the old tables");
        }

        // Execute
        drop(DiviningStore::open(&path).expect("reopen"));

        // Assert
        let conn = Connection::open(&path).expect("raw connection");
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE name IN ('external_links', 'attention_checkpoints', 'weight_proposals')",
                [],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(tables, 0);
    }

    #[test]
    fn an_older_database_keeps_its_approved_weights_and_counts_the_events_behind_every_ruling() {
        // Setup
        let path = new_database("weight-proposals");
        let approved = RankWeights { urgency_urgent: 99.0, ..RankWeights::default() };
        {
            drop(DiviningStore::open(&path).expect("open"));
            let old = Connection::open(&path).expect("raw connection");
            old.execute_batch(
                "DROP TABLE rank_weights;
                 CREATE TABLE rank_weights (id INTEGER PRIMARY KEY AUTOINCREMENT, weights_json TEXT NOT NULL,
                     active INTEGER NOT NULL CHECK(active IN (0, 1)), source_proposal_id TEXT,
                     activated_at INTEGER NOT NULL);
                 CREATE TABLE weight_proposals (id TEXT PRIMARY KEY, proposer_id TEXT NOT NULL,
                     weights_json TEXT NOT NULL, rationale TEXT NOT NULL DEFAULT '', based_on_seq INTEGER NOT NULL,
                     status TEXT NOT NULL DEFAULT 'pending', created_at INTEGER NOT NULL, resolved_at INTEGER);
                 INSERT INTO weight_proposals VALUES
                     ('wp-1', 'divining', '{}', 'approved reason', 7, 'approved', 100, 110),
                     ('wp-2', 'divining', '{}', 'rejected reason', 9, 'rejected', 200, 210),
                     ('wp-3', 'divining', '{}', 'pending reason', 12, 'pending', 300, NULL);
                 DELETE FROM schema_migrations WHERE component = 'divining' AND version >= 7;",
            )
            .expect("recreate the old tables");
            old.execute(
                "INSERT INTO rank_weights (weights_json, active, source_proposal_id, activated_at)
                 VALUES (?1, 1, 'wp-1', 110)",
                [serde_json::to_string(&approved).expect("encode")],
            )
            .expect("seed the approved weights");
        }

        // Execute
        drop(DiviningStore::open(&path).expect("upgrade"));
        let active = DiviningStore::open(&path).expect("open again").active_weights().expect("weights");

        // Assert
        assert_eq!(active.weights, approved);
        assert_eq!(active.rationale, "approved reason");
        assert_eq!((active.based_on_seq, active.activated_at, active.learned_at), (Seq::new(9), 110, 110));
    }

    #[test]
    fn a_database_from_before_thread_posted_events_accepts_them_and_keeps_counting() {
        // Setup
        let path = new_database("thread-posted");
        let reply_seq = {
            let store = DiviningStore::open(&path).expect("open");
            let thread = sample_thread(&store, "general", "Bump ureq?");
            let reply = NewReply {
                id: None,
                thread_id: thread.summary.id,
                parent_message_id: None,
                author_id: "operator".to_owned(),
                author_role: AuthorRole::Operator,
                body: "Yes".to_owned(),
                created_at: 1_005,
            };
            let (_reply, seq) = store.add_reply(&reply).expect("reply");
            let old = Connection::open(&path).expect("raw connection");
            old.execute_batch(
                "CREATE TABLE old_events (
                     seq INTEGER PRIMARY KEY AUTOINCREMENT,
                     thread_id TEXT NOT NULL REFERENCES threads(id),
                     event_kind TEXT NOT NULL CHECK(event_kind IN ('reply_posted', 'attachment_resolved')),
                     message_id TEXT REFERENCES messages(id),
                     attachment_id TEXT REFERENCES attachments(id),
                     created_at INTEGER NOT NULL
                 );
                 INSERT INTO old_events SELECT * FROM thread_events WHERE event_kind != 'thread_posted';
                 DROP TABLE thread_events;
                 ALTER TABLE old_events RENAME TO thread_events;
                 UPDATE sqlite_sequence SET seq = 7 WHERE name = 'thread_events';",
            )
            .expect("write the old table");
            seq
        };

        // Execute
        let reopened = DiviningStore::open(&path).expect("reopen");
        let posted = sample_thread(&reopened, "general", "Rename the crate?");

        // Assert
        let events = reopened.events_since(Cursor::START, 0).expect("events");
        let seqs: Vec<(u64, bool)> = events
            .iter()
            .map(|event| {
                (
                    event.seq.value(),
                    matches!(&event.body, ThreadEventBody::ThreadPosted(t) if t.id == posted.summary.id),
                )
            })
            .collect();
        assert_eq!(seqs, [(reply_seq.value(), false), (8, true)]);
    }

    #[test]
    fn reactions_table_enforces_mutually_exclusive_foreign_keys() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = sample_thread(&store, "acme", "Need dep");
        let (reply, _seq) = store
            .add_reply(&NewReply {
                id: None,
                thread_id: thread.summary.id.clone(),
                parent_message_id: None,
                author_id: "operator".to_owned(),
                author_role: AuthorRole::Operator,
                body: "Looks fine".to_owned(),
                created_at: 1_010,
            })
            .expect("reply");

        // Execute
        let valid_thread = store.add_reaction(
            &ReactionTarget::Thread(thread.summary.id.clone()),
            "operator",
            ReactionKind::Pin,
            1_020,
        );
        let valid_message =
            store.add_reaction(&ReactionTarget::Message(reply.id.clone()), "operator", ReactionKind::Upvote, 1_021);
        let both_set = store.conn.execute(
            "INSERT INTO reactions (target_kind, thread_id, message_id, actor_id, kind, created_at)
             VALUES ('thread', ?1, ?2, 'operator', 'upvote', 1022)",
            rusqlite::params![thread.summary.id.as_str(), reply.id.as_str()],
        );
        let missing_fk = store.conn.execute(
            "INSERT INTO reactions (target_kind, thread_id, message_id, actor_id, kind, created_at)
             VALUES ('thread', 'nonexistent', NULL, 'operator', 'upvote', 1023)",
            [],
        );

        // Assert
        assert!(valid_thread.is_ok());
        assert!(valid_message.is_ok());
        assert!(both_set.is_err());
        assert!(missing_fk.is_err());
    }

    #[test]
    fn the_aeon_cannot_approve_a_file_request_and_the_operator_can() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = sample_thread(&store, "acme", "Approve Cargo.toml");
        let approval = |actor_role| NewVerdict {
            attachment_id: thread.attachments[0].id.clone(),
            actor_id: "someone".to_owned(),
            actor_role,
            verdict: VerdictKind::Approve,
            choice: None,
            note: String::new(),
            message_id: None,
            resolved_at: 1_010,
        };

        // Execute
        let by_aeon = store.submit_verdict(&approval(AuthorRole::Aeon));
        let by_operator = store.submit_verdict(&approval(AuthorRole::Operator));

        // Assert
        assert!(by_aeon.is_err_and(|err| err.to_string().contains("only the operator")));
        assert!(by_operator.is_ok());
    }

    #[test]
    fn verdict_resolves_thread_and_records_ordered_subscription_events() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = sample_thread(&store, "acme", "Approve Cargo.toml");
        let att_id = thread.attachments[0].id.clone();

        // Execute
        let (_reply, reply_seq) = store
            .add_reply(&NewReply {
                id: None,
                thread_id: thread.summary.id.clone(),
                parent_message_id: None,
                author_id: "operator".to_owned(),
                author_role: AuthorRole::Operator,
                body: "Checking now".to_owned(),
                created_at: 1_005,
            })
            .expect("reply");
        let verdict = store
            .submit_verdict(&NewVerdict {
                attachment_id: att_id,
                actor_id: "operator".to_owned(),
                actor_role: AuthorRole::Operator,
                verdict: VerdictKind::Approve,
                choice: None,
                note: "go ahead".to_owned(),
                message_id: None,
                resolved_at: 1_010,
            })
            .expect("verdict");
        let events = store.events_since(Cursor::START, 10).expect("events");
        let after_reply = store.verdicts_since(Cursor::after(reply_seq), 10).expect("verdicts");
        store.ack_subscription("factory", verdict.seq, 1_015).expect("ack");
        let updated = store.get_thread(&thread.summary.id).expect("get").expect("present");

        // Assert
        assert_eq!(events.len(), 3);
        assert!(matches!(&events[0].body, ThreadEventBody::ThreadPosted(posted) if posted.id == thread.summary.id));
        assert!(matches!(events[1].body, ThreadEventBody::ReplyPosted(_)));
        assert!(matches!(events[2].body, ThreadEventBody::AttachmentResolved(_)));
        assert_eq!(after_reply, vec![(thread.summary.id.clone(), verdict.clone())]);
        assert_eq!(store.subscription_checkpoint("factory").expect("cp"), Cursor::after(verdict.seq));
        assert_eq!(updated.summary.status, ThreadStatus::Resolved);
        assert_eq!(updated.summary.unresolved_attachments, 0);
        assert!(store.list_threads(None, ThreadFilter::OpenOnly).expect("open").is_empty());
    }

    #[test]
    fn opening_or_answering_a_thread_reads_it_and_a_later_agent_reply_does_not() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = sample_thread(&store, "general", "Bump ureq?");
        let id = thread.summary.id.clone();
        let reply = |author_role: AuthorRole, created_at: u64| NewReply {
            id: None,
            thread_id: id.clone(),
            parent_message_id: None,
            author_id: "someone".to_owned(),
            author_role,
            body: "More".to_owned(),
            created_at,
        };

        // Execute
        let before = store.operator_reads().expect("reads").get(&id).copied();
        store.record_engagement(&[thread_opened(&id, 1_010)]).expect("open");
        let after_opening = store.operator_reads().expect("reads").get(&id).copied();
        store.add_reply(&reply(AuthorRole::Servitor, 1_020)).expect("agent reply");
        let after_agent = store.operator_reads().expect("reads").get(&id).copied();
        store.add_reply(&reply(AuthorRole::Operator, 1_030)).expect("operator reply");
        let after_answer = store.operator_reads().expect("reads").get(&id).copied();

        // Assert
        assert_eq!((before, after_opening, after_agent, after_answer), (None, Some(1_010), Some(1_010), Some(1_030)));
    }

    fn engagement(kind: EngagementKind, thread: &ThreadId, board: &str) -> NewEngagementEvent {
        NewEngagementEvent {
            kind,
            thread_id: Some(thread.clone()),
            board_id: Some(BoardId::parse(board).expect("board")),
            dwell_ms: 0,
            metadata_json: "{}".to_owned(),
            created_at: 100,
        }
    }

    #[test]
    fn attention_signals_tally_the_last_30_days_by_thread_board_and_author() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let opened = sample_thread(&store, "acme", "Opened twice").summary.id;
        let skipped = sample_thread(&store, "other", "Skipped once").summary.id;
        store
            .record_engagement(&[
                NewEngagementEvent { created_at: 99, ..engagement(EngagementKind::ThreadOpened, &opened, "acme") },
                engagement(EngagementKind::ThreadOpened, &opened, "acme"),
                engagement(EngagementKind::ThreadOpened, &opened, "acme"),
                engagement(EngagementKind::ScrollSkip, &skipped, "other"),
                engagement(EngagementKind::FeedImpression, &skipped, "other"),
            ])
            .expect("record");

        // Execute
        let signals = store.attention_signals(100 + crate::attention::ATTENTION_RETENTION_SECS).expect("signals");

        // Assert
        assert_eq!(signals.thread_opens, BTreeMap::from([(opened, 2)]));
        assert_eq!(signals.thread_skips, BTreeMap::from([(skipped, 1)]));
        assert_eq!(
            signals.board_affinity,
            BTreeMap::from([
                (BoardId::parse("acme").expect("board"), 2.0),
                (BoardId::parse("other").expect("board"), -0.5)
            ])
        );
        assert_eq!(signals.author_affinity, BTreeMap::from([("servitor-1".to_owned(), 1.5)]));
    }

    #[test]
    fn an_engagement_recorded_without_a_board_counts_for_the_board_of_its_thread() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let opened = sample_thread(&store, "acme", "Opened").summary.id;
        let without_board =
            NewEngagementEvent { board_id: None, ..engagement(EngagementKind::ThreadOpened, &opened, "acme") };

        // Execute
        store.record_engagement(&[without_board]).expect("record");

        // Assert
        let events = store.read_attention_since(Cursor::START, 10).expect("events");
        assert_eq!(events[0].board_id, Some(BoardId::parse("acme").expect("board")));
    }

    #[test]
    fn attention_log_prunes_only_old_high_frequency_rows() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let batch = vec![
            NewEngagementEvent {
                kind: EngagementKind::FeedImpression,
                thread_id: None,
                board_id: None,
                dwell_ms: 0,
                metadata_json: "{}".to_owned(),
                created_at: 100,
            },
            NewEngagementEvent {
                kind: EngagementKind::ThreadOpened,
                thread_id: None,
                board_id: None,
                dwell_ms: 0,
                metadata_json: "{}".to_owned(),
                created_at: 101,
            },
            NewEngagementEvent {
                kind: EngagementKind::ScrollSkip,
                thread_id: None,
                board_id: None,
                dwell_ms: 0,
                metadata_json: "{}".to_owned(),
                created_at: 500,
            },
        ];
        let last_seq = store.record_engagement(&batch).expect("record");

        // Execute
        let pruned = store.prune_high_frequency_attention(400 + 2_592_000).expect("prune");
        let remaining = store.read_attention_since(Cursor::START, 10).expect("remaining");

        // Assert
        assert_eq!(last_seq, Seq::new(3));
        assert_eq!(pruned, 1);
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining[0].kind, EngagementKind::ThreadOpened);
        assert_eq!(remaining[1].kind, EngagementKind::ScrollSkip);
    }

    #[test]
    fn migrates_legacy_tables_idempotently() {
        // Setup
        let legacy = Connection::open_in_memory().expect("legacy db");
        legacy
            .execute_batch(
                "CREATE TABLE decisions (
                    id INTEGER PRIMARY KEY,
                    repo TEXT NOT NULL,
                    tracker_kind TEXT NOT NULL,
                    issue TEXT NOT NULL,
                    terminal TEXT NOT NULL,
                    question TEXT NOT NULL,
                    why TEXT NOT NULL,
                    options_json TEXT NOT NULL,
                    recommendation TEXT NOT NULL,
                    context TEXT NOT NULL,
                    files_json TEXT NOT NULL,
                    asked_at INTEGER NOT NULL,
                    answer TEXT,
                    answered_at INTEGER,
                    delivery TEXT
                );
                CREATE TABLE decision_notifications (
                    decision_id INTEGER NOT NULL,
                    channel TEXT NOT NULL,
                    external_channel_id TEXT NOT NULL,
                    external_message_id TEXT NOT NULL
                );
                CREATE TABLE notification_cursors (
                    channel TEXT NOT NULL,
                    external_channel_id TEXT NOT NULL,
                    cursor TEXT NOT NULL
                );
                CREATE TABLE spec_reviews (
                    repo TEXT NOT NULL,
                    issue TEXT NOT NULL,
                    episode INTEGER NOT NULL,
                    outcome TEXT NOT NULL,
                    reviewed_at INTEGER NOT NULL
                );
                INSERT INTO decisions VALUES (
                    7, 'acme/app', 'github', '42', 't1', 'Which mode?', 'Needed now',
                    '[\"A\",\"B\"]', 'A', 'bg', '[]', 1000, 'A', 1050, 'delivered'
                );
                INSERT INTO decisions VALUES (
                    8, 'acme/app', 'github', '43', 't2', 'Approve file?', '',
                    '[\"Approve\",\"Refuse\"]', '', '', '[{\"path\":\"x.rs\",\"reason\":\"fix\"}]',
                    1060, NULL, NULL, NULL
                );
                INSERT INTO decision_notifications VALUES (7, 'discord', 'chan-1', 'msg-7');
                INSERT INTO notification_cursors VALUES ('discord', 'chan-1', 'msg-7');
                INSERT INTO spec_reviews VALUES ('acme/app', '42', 1, 'approved', 1100);",
            )
            .expect("seed legacy");
        let target = DiviningStore::open_in_memory().expect("target");

        // Execute
        let first = migrate_from_connection(&legacy, &target).expect("first migrate");
        let second = migrate_from_connection(&legacy, &target).expect("second migrate");
        let threads = target.list_threads(None, ThreadFilter::All).expect("threads");

        // Assert
        assert_eq!(first.decisions_migrated, 2);
        assert_eq!(first.decisions_skipped, 0);
        assert_eq!(first.spec_reviews_migrated, 1);

        assert_eq!(second.decisions_migrated, 0);
        assert_eq!(second.decisions_skipped, 2);
        assert_eq!(second.spec_reviews_migrated, 0);
        assert_eq!(second.spec_reviews_skipped, 1);

        assert_eq!(threads.len(), 3);
    }

    #[test]
    fn specs_version_revisions_and_revise_spec_draft_attachments() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let v1 = store.save_spec(&new_spec("# Spec v1")).expect("save v1");
        let v2 = store.save_spec(&NewSpec { created_at: 110, ..new_spec("# Spec v2") }).expect("save v2");
        let thread = store
            .post_thread(&NewThread {
                tags: Vec::new(),
                id: None,
                board_id: BoardId::parse("acme-app").expect("board"),
                author_id: "spec-42".to_owned(),
                author_role: AuthorRole::Servitor,
                title: "Spec draft #42".to_owned(),
                body: v2.body.clone(),
                urgency: Urgency::Blocking,
                parent_ref: Some(ParentRef::issue("acme/app", "#42")),
                attachments: vec![NewAttachment {
                    id: None,
                    payload: AttachmentPayload::SpecDraft {
                        repo: "acme/app".to_owned(),
                        issue: "#42".to_owned(),
                        episode: 1,
                        spec_id: v2.id.clone(),
                        revision: v2.revision,
                        spec_path: String::new(),
                        commit_sha: "abc123".to_owned(),
                    },
                }],
                created_at: 120,
            })
            .expect("post draft");

        // Execute
        let (v3, verdict) = store
            .revise_spec_attachment(
                &thread.attachments[0].id,
                "operator",
                AuthorRole::Operator,
                "# Spec v3 revised",
                "tightened scope",
                130,
            )
            .expect("revise");
        let by_id = store.get_spec(&v1.id).expect("get v1").expect("present");
        let latest_ep = store.latest_spec("acme/app", "#42", Some(1)).expect("latest ep").expect("present");
        let latest_any = store.latest_spec("acme/app", "#42", None).expect("latest any").expect("present");

        // Assert
        assert_eq!(v1.revision, 1);
        assert_eq!(v2.revision, 2);
        assert_eq!(v3.revision, 3);
        assert_eq!(verdict.verdict, VerdictKind::Revise);
        assert_eq!(by_id.body, "# Spec v1");
        assert_eq!(latest_ep.id, v3.id);
        assert_eq!(latest_any.body, "# Spec v3 revised");
        assert_eq!(verdict_of(&store, &v3.id), Some((SpecVerdict::Approved, "tightened scope".to_owned())));
    }

    fn new_spec(body: &str) -> NewSpec {
        NewSpec {
            repo: "acme/app".to_owned(),
            issue: "#42".to_owned(),
            episode: 1,
            commit_sha: "abc123".to_owned(),
            author_id: "spec-42".to_owned(),
            body: body.to_owned(),
            created_at: 100,
        }
    }

    fn save_spec(store: &DiviningStore, body: &str) -> String {
        store.save_spec(&new_spec(body)).expect("save").id
    }

    /// Returns what `write` returns when it starts while another connection holds the write lock of `path`.
    pub(crate) fn while_another_connection_writes<T>(path: &std::path::Path, write: impl FnOnce() -> T) -> T {
        while_another_connection_runs(path, "", write)
    }

    /// Returns what `write` returns when it starts after another connection ran `sql` and before it commits.
    pub(crate) fn while_another_connection_runs<T>(path: &std::path::Path, sql: &str, write: impl FnOnce() -> T) -> T {
        let other = Connection::open(path).expect("other connection");
        other.execute_batch(&format!("BEGIN IMMEDIATE; {sql}")).expect("take the write lock");
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            other.execute_batch("COMMIT").expect("release the write lock");
        });
        let written = write();
        release.join().expect("release");
        written
    }

    #[test]
    fn a_spec_saved_while_another_connection_writes_waits_for_it() {
        // Setup
        let path = new_database("busy-save");
        let store = DiviningStore::open(&path).expect("open");

        // Execute
        let saved = while_another_connection_writes(&path, || save_spec(&store, "# Spec"));

        // Assert
        assert_eq!(store.get_spec(&saved).expect("read").expect("spec").body, "# Spec");
    }

    #[test]
    fn a_spec_ruled_on_while_another_connection_writes_waits_for_it() {
        // Setup
        let path = new_database("busy-rule");
        let store = DiviningStore::open(&path).expect("open");
        let spec = save_spec(&store, "# Spec");
        let denial = ruling(SpecVerdict::Denied, "AC2 is missing.");

        // Execute
        let ruled = while_another_connection_writes(&path, || store.rule_on_spec(&spec, &denial));

        // Assert
        ruled.expect("rule");
        assert_eq!(verdict_of(&store, &spec), Some((SpecVerdict::Denied, "AC2 is missing.".to_owned())));
    }

    #[test]
    fn a_spec_that_another_connection_puts_on_the_board_at_the_same_moment_is_posted_once() {
        // Setup
        let path = new_database("busy-post");
        let store = DiviningStore::open(&path).expect("open");
        let spec = save_spec(&store, "# Spec");
        store.post_thread(&aeon_thread(Vec::new())).expect("a thread that names the board");
        let same_spec = format!(
            "INSERT INTO threads (id, board_id, author_id, author_role, title, body, status, urgency,
                                  created_at, updated_at, last_activity_at)
             SELECT 'thr-2', board_id, author_id, author_role, title, body, status, urgency, 130, 130, 130 FROM threads;
             INSERT INTO attachments (id, thread_id, kind, payload_json)
             VALUES ('thr-2-att-1', 'thr-2', 'spec_draft', '{{\"spec_id\": \"{spec}\"}}');"
        );

        // Execute
        let posted = while_another_connection_runs(&path, &same_spec, || store.post_thread(&spec_thread(&spec)));

        // Assert
        let refusal = posted.expect_err("the spec is on the board").to_string();
        assert!(refusal.contains("already waits for the operator"), "{refusal}");
    }

    #[test]
    fn a_spec_withdrawn_from_the_board_takes_no_verdict() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let spec = save_spec(&store, "# Spec");
        let thread = store.post_thread(&spec_thread(&spec)).expect("post");
        let approval = NewVerdict::by_operator(thread.attachments[0].id.clone(), VerdictKind::Approve, 300);

        // Execute
        store.resolve_with_reply(&withdrawal(&thread.summary.id)).expect("withdraw");
        let approved = store.submit_verdict(&approval);

        // Assert
        assert!(approved.is_err_and(|refusal| refusal.to_string().contains("no longer open")));
        assert_eq!(verdict_of(&store, &spec), None);
    }

    #[test]
    fn a_spec_that_the_operator_approved_before_its_withdrawal_takes_no_reply() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let spec = save_spec(&store, "# Spec");
        let thread = store.post_thread(&spec_thread(&spec)).expect("post");
        let approval = NewVerdict::by_operator(thread.attachments[0].id.clone(), VerdictKind::Approve, 150);
        store.submit_verdict(&approval).expect("approve");
        let approved = store.get_thread(&thread.summary.id).expect("read").expect("thread");

        // Execute
        store.resolve_with_reply(&withdrawal(&thread.summary.id)).expect("withdraw");

        // Assert
        let withdrawn = store.get_thread(&thread.summary.id).expect("read").expect("thread");
        assert_eq!(withdrawn, approved);
        assert_eq!(withdrawn.summary.status, ThreadStatus::Resolved);
    }

    fn withdrawal(thread: &ThreadId) -> NewReply {
        NewReply {
            author_id: "egregore".to_owned(),
            author_role: AuthorRole::Factory,
            ..NewReply::by_operator(thread.clone(), "The issue closed.".to_owned(), 200)
        }
    }

    fn verdict_of(store: &DiviningStore, spec: &str) -> Option<(SpecVerdict, String)> {
        match store.spec_review(spec).expect("review") {
            SpecReview::Ruled(ruling) => Some((ruling.verdict, ruling.reason)),
            SpecReview::WithAeon | SpecReview::WithOperator => None,
        }
    }

    fn ruling(verdict: SpecVerdict, reason: &str) -> SpecRuling {
        SpecRuling { verdict, by: "aeon".to_owned(), reason: reason.to_owned(), at: 200 }
    }

    fn aeon_thread(attachments: Vec<NewAttachment>) -> NewThread {
        NewThread {
            tags: Vec::new(),
            id: None,
            board_id: BoardId::parse("acme-app").expect("board"),
            author_id: "aeon".to_owned(),
            author_role: AuthorRole::Aeon,
            title: "Spec for #42".to_owned(),
            body: String::new(),
            urgency: Urgency::Normal,
            parent_ref: None,
            attachments,
            created_at: 120,
        }
    }

    fn spec_thread(spec: &str) -> NewThread {
        let payload = AttachmentPayload::SpecDraft {
            repo: "acme/app".to_owned(),
            issue: "#42".to_owned(),
            episode: 1,
            spec_id: spec.to_owned(),
            revision: 1,
            spec_path: String::new(),
            commit_sha: String::new(),
        };
        aeon_thread(vec![NewAttachment { id: None, payload }])
    }

    #[test]
    fn a_spec_revision_takes_one_ruling_and_a_denial_needs_a_reason() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let first = save_spec(&store, "First");
        let waiting = store.spec_review(&first).expect("review");

        // Execute
        let silent = store.rule_on_spec(&first, &ruling(SpecVerdict::Denied, " "));
        store.rule_on_spec(&first, &ruling(SpecVerdict::Denied, "AC2 is missing.")).expect("deny");
        let again = store.rule_on_spec(&first, &ruling(SpecVerdict::Approved, ""));

        // Assert
        assert_eq!(waiting, SpecReview::WithAeon);
        assert!(silent.is_err_and(|err| err.to_string().contains("reason")));
        assert!(again.is_err_and(|err| err.to_string().contains("aeon already denied")));
        assert_eq!(verdict_of(&store, &first), Some((SpecVerdict::Denied, "AC2 is missing.".to_owned())));
    }

    #[test]
    fn a_newer_revision_waits_again_and_ends_the_review_of_the_one_before() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let first = save_spec(&store, "First");
        let second = save_spec(&store, "Second");

        // Execute
        let stale = store.rule_on_spec(&first, &ruling(SpecVerdict::Approved, ""));
        let stale_post = store.post_thread(&spec_thread(&first));

        // Assert
        assert!(stale.is_err_and(|err| err.to_string().contains("replaced")));
        assert!(stale_post.is_err());
        assert_eq!(store.spec_review(&second).expect("review"), SpecReview::WithAeon);
    }

    #[test]
    fn a_spec_on_the_board_takes_no_new_revision_until_the_operator_rules_on_it() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let spec = save_spec(&store, "First");
        let thread = store.post_thread(&spec_thread(&spec)).expect("post");
        let denial = NewVerdict {
            note: "Keep the old flag.".to_owned(),
            ..NewVerdict::by_operator(thread.attachments[0].id.clone(), VerdictKind::Refuse, 300)
        };

        // Execute
        let while_waiting = store.save_spec(&new_spec("Second"));
        store.submit_verdict(&denial).expect("verdict");
        let once_denied = store.save_spec(&new_spec("Second")).expect("save");

        // Assert
        assert!(while_waiting.is_err_and(|err| err.to_string().contains("waits for the operator")));
        assert_eq!(once_denied.revision, 2);
    }

    #[test]
    fn only_the_operators_verdict_settles_a_spec_on_the_board() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let spec = save_spec(&store, "First");
        let thread = store.post_thread(&spec_thread(&spec)).expect("post");

        // Execute
        let by_aeon = store.rule_on_spec(&spec, &ruling(SpecVerdict::Approved, ""));
        let twice = store.post_thread(&spec_thread(&spec));
        let waiting = store.spec_review(&spec).expect("review");
        let denial = NewVerdict {
            note: "Keep the old flag.".to_owned(),
            ..NewVerdict::by_operator(thread.attachments[0].id.clone(), VerdictKind::Refuse, 300)
        };
        let silent = store.submit_verdict(&NewVerdict { note: String::new(), ..denial.clone() });
        let aeon_verdict = store.submit_verdict(&NewVerdict { actor_role: AuthorRole::Aeon, ..denial.clone() });
        store.submit_verdict(&denial).expect("verdict");

        // Assert
        assert!(by_aeon.is_err_and(|err| err.to_string().contains("operator")));
        assert!(aeon_verdict.is_err_and(|err| err.to_string().contains("only the operator")));
        assert!(twice.is_err());
        assert_eq!(waiting, SpecReview::WithOperator);
        assert!(silent.is_err_and(|err| err.to_string().contains("reason")));
        assert_eq!(verdict_of(&store, &spec), Some((SpecVerdict::Denied, "Keep the old flag.".to_owned())));
    }

    #[test]
    fn a_revise_verdict_without_the_edited_spec_is_refused_and_the_spec_keeps_waiting() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let spec = save_spec(&store, "First");
        let thread = store.post_thread(&spec_thread(&spec)).expect("post");
        let revise = NewVerdict::by_operator(thread.attachments[0].id.clone(), VerdictKind::Revise, 300);

        // Execute
        let plain = store.submit_verdict(&revise);

        // Assert
        assert!(plain.is_err_and(|err| err.to_string().contains("needs the edited spec")));
        assert_eq!(store.spec_review(&spec).expect("review"), SpecReview::WithOperator);
    }

    #[test]
    fn an_edited_spec_whose_draft_already_has_a_verdict_is_not_saved() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let spec = save_spec(&store, "First");
        let thread = store.post_thread(&spec_thread(&spec)).expect("post");
        let draft = &thread.attachments[0].id;
        store.submit_verdict(&NewVerdict::by_operator(draft.clone(), VerdictKind::Approve, 300)).expect("approve");

        // Execute
        let late = store.revise_spec_attachment(draft, "operator", AuthorRole::Operator, "Edited", "", 400);

        // Assert
        assert!(late.is_err_and(|err| err.to_string().contains("already has a verdict")));
        assert_eq!(store.latest_spec("acme/app", "#42", None).expect("latest").map(|latest| latest.id), Some(spec));
    }

    #[test]
    fn an_upgrade_approves_reviewed_specs_and_returns_the_others_to_the_aeon() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let reviewed = save_spec(&store, "Reviewed");
        let thread = store.post_thread(&spec_thread(&reviewed)).expect("post");
        let approve = NewVerdict::by_operator(thread.attachments[0].id.clone(), VerdictKind::Approve, 300);
        store.submit_verdict(&approve).expect("verdict");
        store.conn.execute("UPDATE specs SET issue = '#41'", []).expect("other issue");
        let update = "UPDATE attachments SET payload_json = json_set(payload_json, '$.issue', '#41')";
        store.conn.execute(update, []).expect("other issue");
        let unreviewed = save_spec(&store, "Unreviewed");
        store.post_thread(&spec_thread(&unreviewed)).expect("post");
        for column in ["verdict_by", "verdict_reason", "verdict_at", "verdict"] {
            store.conn.execute(&format!("ALTER TABLE specs DROP COLUMN {column}"), []).expect("earlier schema");
        }

        // Execute
        crate::schema::init_schema(&store.conn).expect("upgrade");

        // Assert
        assert_eq!(verdict_of(&store, &reviewed).map(|(verdict, _)| verdict), Some(SpecVerdict::Approved));
        assert_eq!(store.spec_review(&unreviewed).expect("review"), SpecReview::WithAeon);
    }

    #[test]
    fn a_spec_with_a_blank_repo_issue_author_or_body_is_refused() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let blank = || " ".to_owned();
        let incomplete = [
            NewSpec { repo: blank(), ..new_spec("# Spec") },
            NewSpec { issue: blank(), ..new_spec("# Spec") },
            NewSpec { author_id: blank(), ..new_spec("# Spec") },
            new_spec(" "),
        ];

        // Execute
        let saved: Vec<&NewSpec> = incomplete.iter().filter(|spec| store.save_spec(spec).is_ok()).collect();

        // Assert
        assert_eq!(saved, Vec::<&NewSpec>::new());
        assert_eq!(store.latest_spec("acme/app", "#42", None).expect("read"), None);
    }

    fn post_notes(store: &DiviningStore, count: usize) -> ThreadDetail {
        let payload = AttachmentPayload::Note { text: "Read this".to_owned(), context: String::new() };
        store.post_thread(&aeon_thread(vec![NewAttachment { id: None, payload }; count])).expect("post")
    }

    #[test]
    fn a_verdict_reads_the_thread_for_the_operator_only_when_the_operator_gives_it() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let [by_operator, by_aeon] = [post_notes(&store, 1), post_notes(&store, 1)];
        let ack =
            |thread: &ThreadDetail| NewVerdict::by_operator(thread.attachments[0].id.clone(), VerdictKind::Ack, 300);

        // Execute
        store.submit_verdict(&ack(&by_operator)).expect("operator verdict");
        store
            .submit_verdict(&NewVerdict { actor_id: "aeon".to_owned(), actor_role: AuthorRole::Aeon, ..ack(&by_aeon) })
            .expect("aeon verdict");

        // Assert
        assert_eq!(store.operator_reads().expect("reads"), BTreeMap::from([(by_operator.summary.id, 300)]));
    }

    #[test]
    fn a_thread_stays_open_until_each_of_its_attachments_has_a_verdict() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post_notes(&store, 2);

        // Execute
        let after_each = [(0, 300), (1, 310)].map(|(index, at)| {
            let ack = NewVerdict::by_operator(thread.attachments[index].id.clone(), VerdictKind::Ack, at);
            store.submit_verdict(&ack).expect("verdict");
            let summary = store.get_thread_summary(&thread.summary.id).expect("read").expect("thread");
            (summary.status, summary.unresolved_attachments, summary.last_activity_at)
        });

        // Assert
        assert_eq!(after_each, [(ThreadStatus::Open, 1, 300), (ThreadStatus::Resolved, 0, 310)]);
    }

    #[test]
    fn an_attachment_leads_to_its_thread_and_an_unknown_one_to_none() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post_notes(&store, 1);
        let unknown = AttachmentId::parse("att-99").expect("id");

        // Execute
        let found = store.attachment_thread_id(&thread.attachments[0].id).expect("read");
        let missing = store.attachment_thread_id(&unknown).expect("read");

        // Assert
        assert_eq!((found, missing), (Some(thread.summary.id), None));
    }

    #[test]
    fn a_reply_to_a_thread_that_does_not_exist_is_refused_by_name() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let nowhere = ThreadId::parse("thr-99").expect("id");

        // Execute
        let replied = store.add_reply(&NewReply::by_operator(nowhere, "Yes".to_owned(), 100));

        // Assert
        assert!(replied.is_err_and(|err| err.to_string().contains("no thread thr-99")));
    }

    #[test]
    fn load_rank_snapshots_populates_flags_recent_replies_and_operator_mentions() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("open");
        store.ensure_board("acme", "Acme", "Acme board", 10).expect("board");
        let plain = store
            .post_thread(&NewThread {
                id: None,
                board_id: BoardId::parse("acme").expect("bid"),
                author_id: "servitor-1".to_owned(),
                author_role: AuthorRole::Servitor,
                title: "Plain title".to_owned(),
                body: "Plain body".to_owned(),
                urgency: Urgency::Normal,
                tags: Vec::new(),
                parent_ref: None,
                attachments: vec![],
                created_at: 100,
            })
            .expect("plain");
        let body_mention = store
            .post_thread(&NewThread {
                id: None,
                board_id: BoardId::parse("acme").expect("bid"),
                author_id: "servitor-1".to_owned(),
                author_role: AuthorRole::Servitor,
                title: "Body ping".to_owned(),
                body: "Need @operator review".to_owned(),
                urgency: Urgency::Normal,
                tags: Vec::new(),
                parent_ref: None,
                attachments: vec![],
                created_at: 110,
            })
            .expect("body mention");
        let title_mention = store
            .post_thread(&NewThread {
                id: None,
                board_id: BoardId::parse("acme").expect("bid"),
                author_id: "servitor-1".to_owned(),
                author_role: AuthorRole::Servitor,
                title: "Heads up @operator".to_owned(),
                body: "No ping in body".to_owned(),
                urgency: Urgency::Normal,
                tags: Vec::new(),
                parent_ref: None,
                attachments: vec![],
                created_at: 120,
            })
            .expect("title mention");
        let with_att = store
            .post_thread(&NewThread {
                id: None,
                board_id: BoardId::parse("acme").expect("bid"),
                author_id: "servitor-1".to_owned(),
                author_role: AuthorRole::Servitor,
                title: "Attachment".to_owned(),
                body: "Plain".to_owned(),
                urgency: Urgency::Normal,
                tags: Vec::new(),
                parent_ref: None,
                attachments: vec![NewAttachment {
                    id: None,
                    payload: AttachmentPayload::Note { text: "Check".to_owned(), context: String::new() },
                }],
                created_at: 130,
            })
            .expect("att");

        store
            .add_reply(&NewReply {
                id: None,
                thread_id: plain.summary.id.clone(),
                parent_message_id: None,
                author_id: "a".to_owned(),
                author_role: AuthorRole::Servitor,
                body: "old".to_owned(),
                created_at: 150,
            })
            .expect("old reply");
        store
            .add_reply(&NewReply {
                id: None,
                thread_id: plain.summary.id.clone(),
                parent_message_id: None,
                author_id: "a".to_owned(),
                author_role: AuthorRole::Servitor,
                body: "recent".to_owned(),
                created_at: 250,
            })
            .expect("recent reply");
        store
            .add_reaction(&ReactionTarget::Thread(plain.summary.id.clone()), "op", ReactionKind::Pin, 260)
            .expect("pin");
        store
            .add_reaction(&ReactionTarget::Thread(body_mention.summary.id.clone()), "op", ReactionKind::Dismiss, 261)
            .expect("dismiss");

        // Execute
        let snapshots = store.load_rank_snapshots(None, ThreadFilter::All, 200, 300).expect("snapshots");
        let by_id =
            |id: &egregore_contracts::ids::ThreadId| snapshots.iter().find(|s| &s.summary.id == id).expect("present");
        let s_plain = by_id(&plain.summary.id);
        let s_body = by_id(&body_mention.summary.id);
        let s_title = by_id(&title_mention.summary.id);
        let s_att = by_id(&with_att.summary.id);

        // Assert
        assert_eq!(s_plain.recent_reply_count, 1);
        assert_eq!(s_plain.pinned, egregore_divining_rank::FlagState::Present);
        assert_eq!(s_plain.dismissed_at, None);
        assert_eq!(s_plain.reminder, None);
        assert_eq!(s_plain.unresolved_mention, egregore_divining_rank::FlagState::Absent);
        assert_eq!(s_body.dismissed_at, Some(261));
        assert_eq!(s_body.unresolved_mention, egregore_divining_rank::FlagState::Present);
        assert_eq!(s_title.unresolved_mention, egregore_divining_rank::FlagState::Present);
        assert_eq!(s_att.unresolved_mention, egregore_divining_rank::FlagState::Present);
        assert!(format!("{store:?}").contains("DiviningStore"));
    }

    #[test]
    fn migrate_from_connection_handles_missing_optional_columns_and_is_idempotent() {
        // Setup
        let legacy = rusqlite::Connection::open_in_memory().expect("legacy");
        legacy
            .execute_batch(
                "CREATE TABLE decisions (
                    id INTEGER PRIMARY KEY,
                    repo TEXT NOT NULL,
                    issue TEXT NOT NULL,
                    terminal TEXT NOT NULL,
                    question TEXT NOT NULL,
                    options_json TEXT NOT NULL,
                    recommendation TEXT NOT NULL,
                    context TEXT NOT NULL,
                    asked_at INTEGER NOT NULL,
                    answer TEXT,
                    answered_at INTEGER
                );
                INSERT INTO decisions (id, repo, issue, terminal, question, options_json, recommendation, context, asked_at, answer, answered_at)
                VALUES
                    (1, 'acme/app.v2', '#10', 'aeon', 'Pick one?', '[\"A\",\"B\"]', 'A', 'ctx', 1000, 'A', 1010),
                    (2, 'acme/app.v2', '#11', '', 'Check note', '[]', '', 'note ctx', 1020, NULL, NULL);
                CREATE TABLE spec_reviews (
                    repo TEXT NOT NULL,
                    issue TEXT NOT NULL,
                    episode INTEGER NOT NULL,
                    outcome TEXT NOT NULL,
                    reviewed_at INTEGER NOT NULL
                );
                INSERT INTO spec_reviews VALUES ('acme/app.v2', '#12', 1, 'revised', 1030);",
            )
            .expect("seed legacy");
        let target = DiviningStore::open_in_memory().expect("target");

        // Execute
        let first = crate::migrate::migrate_from_connection(&legacy, &target).expect("first");
        let second = crate::migrate::migrate_from_connection(&legacy, &target).expect("second");
        let d1 = target
            .get_thread(&egregore_contracts::ids::ThreadId::parse("legacy-decision-1").expect("id"))
            .expect("d1")
            .expect("some");
        let d2 = target
            .get_thread(&egregore_contracts::ids::ThreadId::parse("legacy-decision-2").expect("id"))
            .expect("d2")
            .expect("some");
        let s1 = target
            .get_thread(&egregore_contracts::ids::ThreadId::parse("legacy-spec-acme-app-v2--12-1").expect("id"))
            .expect("s1")
            .expect("some");

        // Assert
        assert_eq!(first.decisions_migrated, 2);
        assert_eq!(first.decisions_skipped, 0);
        assert_eq!(first.spec_reviews_migrated, 1);
        assert_eq!(first.spec_reviews_skipped, 0);
        assert_eq!(second.decisions_migrated, 0);
        assert_eq!(second.decisions_skipped, 2);
        assert_eq!(second.spec_reviews_migrated, 0);
        assert_eq!(second.spec_reviews_skipped, 1);
        assert_eq!(d1.summary.board_id.as_str(), "acme-app-v2");
        assert_eq!(d1.summary.author_role, AuthorRole::Aeon);
        assert_eq!(d2.summary.title, "Check note");
        assert_eq!(d2.summary.author_id, "legacy");
        assert_eq!(s1.attachments[0].verdict.as_ref().map(|v| v.verdict), Some(VerdictKind::Revise));
    }

    fn say(store: &DiviningStore, on: &ThreadId, role: AuthorRole, body: &str) {
        let reply = NewReply {
            id: None,
            thread_id: on.clone(),
            parent_message_id: None,
            author_id: role.as_str().to_owned(),
            author_role: role,
            body: body.to_owned(),
            created_at: 1_005,
        };
        store.add_reply(&reply).expect("reply");
    }

    fn replies(events: Vec<ThreadEvent>) -> Vec<String> {
        let body = |event: ThreadEvent| match event.body {
            ThreadEventBody::ReplyPosted(reply) => Some(reply.body),
            ThreadEventBody::ThreadPosted(_) | ThreadEventBody::AttachmentResolved(_) => None,
        };
        events.into_iter().filter_map(body).collect()
    }

    #[test]
    fn only_the_operators_replies_with_an_at_sign_name_agents() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = sample_thread(&store, "general", "Bump ureq?").summary.id;

        // Execute
        say(&store, &thread, AuthorRole::Operator, "@aeon first");
        say(&store, &thread, AuthorRole::Operator, "No one");
        for role in [AuthorRole::Servitor, AuthorRole::Aeon, AuthorRole::Archon, AuthorRole::Factory] {
            say(&store, &thread, role, "@issue-5 from an agent");
        }
        say(&store, &thread, AuthorRole::Operator, "@issue-5 last");

        // Assert
        let naming = replies(store.operator_replies_naming_agents().expect("replies"));
        assert_eq!(naming, ["@aeon first", "@issue-5 last"]);
    }

    #[test]
    fn an_upgrade_to_mentions_leaves_out_the_replies_from_before_it_once() {
        // Setup
        let path = new_database("mentions-upgrade");
        let store = DiviningStore::open(&path).expect("open");
        let thread = sample_thread(&store, "general", "Bump ureq?").summary.id;
        say(&store, &thread, AuthorRole::Operator, "@issue-5 before");
        drop(store);
        Connection::open(&path)
            .expect("raw connection")
            .execute_batch(
                "DELETE FROM subscription_checkpoints WHERE consumer = 'mentions';
                 DELETE FROM schema_migrations WHERE component = 'divining' AND version >= 10;",
            )
            .expect("make the older database");

        // Execute
        let upgraded = DiviningStore::open(&path).expect("upgrade");
        say(&upgraded, &thread, AuthorRole::Operator, "@issue-5 after");
        let opened_again = DiviningStore::open(&path).expect("open again");

        // Assert
        assert_eq!(replies(opened_again.operator_replies_naming_agents().expect("replies")), ["@issue-5 after"]);
    }

    #[test]
    fn a_reply_by_the_factory_to_a_message_is_no_answer_to_the_threads_author_and_any_other_one_is() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = sample_thread(&store, "general", "Bump ureq?").summary.id;
        let mention = NewReply::by_operator(thread.clone(), "@issue-77 look".to_owned(), 1_004);
        let (mention, _) = store.add_reply(&mention).expect("reply");

        // Execute
        let notice = NewReply {
            id: None,
            thread_id: thread.clone(),
            parent_message_id: Some(mention.id),
            author_id: "egregore".to_owned(),
            author_role: AuthorRole::Factory,
            body: "No agent is working on #77. The next one gets this reply.".to_owned(),
            created_at: 1_005,
        };
        store.add_reply(&notice).expect("notice");
        say(&store, &thread, AuthorRole::Factory, "The issue closed.");
        say(&store, &thread, AuthorRole::System, "Wrote the approved file.");

        // Assert
        let answers = store.answers_to("servitor-1", Cursor::START).expect("answers");
        assert_eq!(replies(answers), ["@issue-77 look", "The issue closed.", "Wrote the approved file."]);
    }
}
