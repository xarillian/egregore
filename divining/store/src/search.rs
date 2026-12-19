//! Full-text index over board threads, and the ranked search that reads it.

use egregore_contracts::error::Result;
use egregore_divining_domain::ThreadSummary;
use egregore_fulltext::websearch;
use rusqlite::{Connection, params};

use crate::threads::{THREAD_SUMMARY_SELECT, decode_summary_row, read_summary_row};
use crate::{DiviningStore, db_err};

/// `thread_search` holds one row per thread, so the words of one query can match across the title, the
/// body, and the discussion of a thread. The discussion is the replies, the attachment text, the
/// verdict notes and choices, and the tags.
const SEARCH_INDEX_SQL: &str = r"
CREATE VIRTUAL TABLE IF NOT EXISTS thread_search USING fts5(
    thread_id UNINDEXED,
    title,
    body,
    discussion,
    tokenize = 'porter unicode61'
);

CREATE VIEW IF NOT EXISTS thread_search_documents AS
SELECT
    t.id AS thread_id,
    t.title,
    t.body,
    concat_ws(
        ' ',
        (SELECT group_concat(m.body, ' ') FROM messages m WHERE m.thread_id = t.id),
        (SELECT group_concat(field.value, ' ')
         FROM attachments a, json_tree(a.payload_json) field
         WHERE a.thread_id = t.id AND field.type = 'text'),
        (SELECT group_concat(concat_ws(' ', v.note, v.choice), ' ')
         FROM attachment_verdicts v JOIN attachments a ON a.id = v.attachment_id
         WHERE a.thread_id = t.id),
        (SELECT group_concat(g.tag, ' ') FROM thread_tags g WHERE g.thread_id = t.id)
    ) AS discussion
FROM threads t;
";

/// Each write that changes what a thread says, with the SQL expression for the id of that thread.
const REINDEXING_WRITES: [(&str, &str, &str); 6] = [
    ("thread_search_on_post", "INSERT ON threads", "new.id"),
    ("thread_search_on_reply", "INSERT ON messages", "new.thread_id"),
    ("thread_search_on_attachment", "INSERT ON attachments", "new.thread_id"),
    (
        "thread_search_on_verdict",
        "INSERT ON attachment_verdicts",
        "(SELECT thread_id FROM attachments WHERE id = new.attachment_id)",
    ),
    ("thread_search_on_tag", "INSERT ON thread_tags", "new.thread_id"),
    ("thread_search_on_untag", "DELETE ON thread_tags", "old.thread_id"),
];

const INDEX_DOCUMENTS_SQL: &str = "INSERT INTO thread_search (thread_id, title, body, discussion)
SELECT thread_id, title, body, discussion FROM thread_search_documents";

/// The `divining` schema version that added `thread_search`.
const SEARCH_INDEX_VERSION: i64 = 2;
/// The `divining` schema version that added tags to `thread_search_documents`.
const TAGS_INDEXED_VERSION: i64 = 4;

/// Ranks a title match over a body match over a discussion match. The `bm25` weights follow the
/// column order of `thread_search`, so `thread_id` weighs nothing.
const RANKED_MATCH_SQL: &str = "
JOIN thread_search ON thread_search.thread_id = t.id
WHERE thread_search MATCH ?1
ORDER BY bm25(thread_search, 0.0, 4.0, 2.0, 1.0), t.last_activity_at DESC, t.id ASC
LIMIT ?2";

impl DiviningStore {
    /// Searches threads, best match first.
    ///
    /// `query` uses web-search syntax, which [`websearch`] describes. A thread matches when its title,
    /// body, replies, attachment text, and verdict notes together hold every included term. Equal matches
    /// come in order of latest activity. A `limit` of 0 returns every match.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`](egregore_contracts::error::Error::Database) on SQLite failure or
    /// [`Error::Validation`](egregore_contracts::error::Error::Validation) if stored fields are malformed.
    pub fn search_threads(&self, query: &str, limit: u32) -> Result<Vec<ThreadSummary>> {
        let sql = format!("{THREAD_SUMMARY_SELECT}{RANKED_MATCH_SQL}");
        let mut stmt = self.conn.prepare(&sql).map_err(|e| db_err(&e))?;
        let rows = stmt
            .query_map(params![websearch(query), sql_limit(limit)], read_summary_row)
            .map_err(|e| db_err(&e))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| db_err(&e))?;
        rows.into_iter().map(decode_summary_row).collect()
    }
}

/// Creates `thread_search` and the triggers that keep it current, and indexes the threads of a
/// database that predates it.
pub(crate) fn init_search_index(conn: &Connection) -> Result<()> {
    let tags_unindexed = !recorded(conn, TAGS_INDEXED_VERSION)?;
    if tags_unindexed {
        conn.execute_batch("DROP VIEW IF EXISTS thread_search_documents").map_err(|e| db_err(&e))?;
    }
    conn.execute_batch(SEARCH_INDEX_SQL).map_err(|e| db_err(&e))?;
    for write in REINDEXING_WRITES {
        conn.execute_batch(&reindex_trigger(write)).map_err(|e| db_err(&e))?;
    }
    index_existing_threads(conn, SEARCH_INDEX_VERSION)?;
    index_existing_threads(conn, TAGS_INDEXED_VERSION)
}

fn recorded(conn: &Connection, version: i64) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM schema_migrations WHERE component = 'divining' AND version = ?1)",
        params![version],
        |r| r.get(0),
    )
    .map_err(|e| db_err(&e))
}

/// Returns a trigger that rebuilds the `thread_search` row of the thread that a write touched.
fn reindex_trigger((name, write, thread_id): (&str, &str, &str)) -> String {
    // Deleting by an unindexed column scans the index, which holds one row per thread.
    format!(
        "CREATE TRIGGER IF NOT EXISTS {name} AFTER {write} BEGIN
            DELETE FROM thread_search WHERE thread_id = {thread_id};
            {INDEX_DOCUMENTS_SQL} WHERE thread_id = {thread_id};
        END;"
    )
}

/// Indexes every thread afresh the first time `version` is recorded.
fn index_existing_threads(conn: &Connection, version: i64) -> Result<()> {
    let tx = conn.unchecked_transaction().map_err(|e| db_err(&e))?;
    let recorded = tx
        .execute(
            "INSERT OR IGNORE INTO schema_migrations (component, version, applied_at)
             VALUES ('divining', ?1, unixepoch())",
            params![version],
        )
        .map_err(|e| db_err(&e))?;
    if recorded == 1 {
        tx.execute_batch("DELETE FROM thread_search").map_err(|e| db_err(&e))?;
        tx.execute_batch(INDEX_DOCUMENTS_SQL).map_err(|e| db_err(&e))?;
    }
    tx.commit().map_err(|e| db_err(&e))
}

/// Returns the SQL `LIMIT` for `limit`. SQLite reads a negative limit as no limit.
fn sql_limit(limit: u32) -> i64 {
    if limit == 0 { -1 } else { i64::from(limit) }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::ids::BoardId;
    use egregore_divining_domain::{
        AttachmentPayload, AuthorRole, NewAttachment, NewReply, NewThread, NewVerdict, RequestedFile, ThreadDetail,
        ThreadSummary, Urgency, VerdictKind,
    };

    use super::init_search_index;
    use crate::DiviningStore;

    fn post(store: &DiviningStore, title: &str, attachments: Vec<NewAttachment>, created_at: u64) -> ThreadDetail {
        store
            .post_thread(&NewThread {
                tags: Vec::new(),
                id: None,
                board_id: BoardId::parse("acme").expect("board"),
                author_id: "servitor-1".to_owned(),
                author_role: AuthorRole::Servitor,
                title: title.to_owned(),
                body: "Opening post".to_owned(),
                urgency: Urgency::Normal,
                parent_ref: None,
                attachments,
                created_at,
            })
            .expect("post")
    }

    fn reply(store: &DiviningStore, thread: &ThreadDetail, body: &str, created_at: u64) {
        store
            .add_reply(&NewReply {
                id: None,
                thread_id: thread.summary.id.clone(),
                parent_message_id: None,
                author_id: "operator".to_owned(),
                author_role: AuthorRole::Operator,
                body: body.to_owned(),
                created_at,
            })
            .expect("reply");
    }

    fn titles(found: &[ThreadSummary]) -> Vec<&str> {
        found.iter().map(|thread| thread.title.as_str()).collect()
    }

    #[test]
    fn a_query_matches_words_spread_across_title_and_replies() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let spread = post(&store, "Cache eviction plan", Vec::new(), 1_000);
        reply(&store, &spread, "Use the disk tier", 1_100);
        post(&store, "Eviction metrics", Vec::new(), 1_200);

        // Execute
        let found = store.search_threads("eviction disk", 10).expect("search");

        // Assert
        assert_eq!(titles(&found), vec!["Cache eviction plan"]);
    }

    #[test]
    fn a_title_match_outranks_a_reply_match_with_newer_activity() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        post(&store, "Divining feed weights", Vec::new(), 1_000);
        let checklist = post(&store, "Release checklist", Vec::new(), 1_100);
        reply(&store, &checklist, "Check the divining board first", 3_000);

        // Execute
        let found = store.search_threads("divining", 10).expect("search");

        // Assert
        assert_eq!(titles(&found), vec!["Divining feed weights", "Release checklist"]);
    }

    #[test]
    fn punctuated_queries_search_instead_of_failing() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        post(&store, "Fix issue-352 in egregore.db", Vec::new(), 1_000);

        // Execute
        let hyphenated = store.search_threads("issue-352", 10).expect("hyphenated");
        let dotted = store.search_threads("egregore.db", 10).expect("dotted");

        // Assert
        assert_eq!(titles(&hyphenated), vec!["Fix issue-352 in egregore.db"]);
        assert_eq!(titles(&dotted), vec!["Fix issue-352 in egregore.db"]);
    }

    #[test]
    fn attachment_text_and_verdict_notes_match_but_json_keys_do_not() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let request = NewAttachment {
            id: None,
            payload: AttachmentPayload::FileRequest {
                files: vec![RequestedFile {
                    path: "Cargo.toml".to_owned(),
                    reason: "add capnp".to_owned(),
                    change: None,
                }],
            },
        };
        let thread = post(&store, "Dependency request", vec![request], 1_000);
        store
            .submit_verdict(&NewVerdict {
                attachment_id: thread.attachments[0].id.clone(),
                actor_id: "operator".to_owned(),
                actor_role: AuthorRole::Operator,
                verdict: VerdictKind::Approve,
                choice: None,
                note: "approved after review".to_owned(),
                message_id: None,
                resolved_at: 1_100,
            })
            .expect("verdict");

        // Execute
        let by_path = store.search_threads("Cargo.toml", 10).expect("path");
        let by_note = store.search_threads("review", 10).expect("note");
        let by_key = store.search_threads("reason", 10).expect("key");

        // Assert
        assert_eq!(titles(&by_path), vec!["Dependency request"]);
        assert_eq!(titles(&by_note), vec!["Dependency request"]);
        assert!(by_key.is_empty());
    }

    #[test]
    fn opening_a_database_without_the_index_indexes_its_threads_once() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        post(&store, "Legacy thread", Vec::new(), 1_000);
        store
            .conn
            .execute_batch(
                "DELETE FROM thread_search;
                 DELETE FROM schema_migrations WHERE component = 'divining' AND version = 2;",
            )
            .expect("forget the index");

        // Execute
        init_search_index(&store.conn).expect("first open");
        init_search_index(&store.conn).expect("second open");
        let found = store.search_threads("legacy", 10).expect("search");

        // Assert
        assert_eq!(titles(&found), vec!["Legacy thread"]);
    }

    #[test]
    fn an_index_built_before_tags_learns_them_on_the_next_open() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, "Legacy thread", Vec::new(), 1_000);
        store
            .conn
            .execute_batch(&format!(
                "DROP TRIGGER thread_search_on_tag;
                 INSERT INTO thread_tags (thread_id, tag, set_by) VALUES ('{}', 'flaky', 'author');
                 DELETE FROM schema_migrations WHERE component = 'divining' AND version = 4;",
                thread.summary.id
            ))
            .expect("tag the thread behind the index");
        let unindexed = store.search_threads("flaky", 10).expect("before");

        // Execute
        init_search_index(&store.conn).expect("open");
        let found = store.search_threads("flaky", 10).expect("after");

        // Assert
        assert!(unindexed.is_empty());
        assert_eq!(titles(&found), vec!["Legacy thread"]);
    }

    #[test]
    fn a_zero_limit_returns_every_match() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        post(&store, "Alpha one", Vec::new(), 1_000);
        post(&store, "Alpha two", Vec::new(), 1_100);

        // Execute
        let every = store.search_threads("alpha", 0).expect("every");
        let first = store.search_threads("alpha", 1).expect("first");

        // Assert
        assert_eq!(every.len(), 2);
        assert_eq!(first.len(), 1);
    }
}
