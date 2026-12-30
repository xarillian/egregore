//! Thread tags: the author's, which only the author changes, and the board's, which nobody changes.

use egregore_contracts::error::{Error, Result};
use egregore_divining_domain::{ThreadId, ThreadSummary, validate_author_tags};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{DbResult, DiviningStore, write_transaction};

/// Who set a tag, as `thread_tags.set_by` records it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SetBy {
    Author,
    Board,
}

impl SetBy {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Author => "author",
            Self::Board => "board",
        }
    }
}

/// Adds `tags` to `thread_id`, keeping any it already has.
pub(crate) fn insert_tags(conn: &Connection, thread_id: &ThreadId, tags: &[String], set_by: SetBy) -> Result<()> {
    for tag in tags {
        conn.execute(
            "INSERT OR IGNORE INTO thread_tags (thread_id, tag, set_by) VALUES (?1, ?2, ?3)",
            params![thread_id.as_str(), tag, set_by.as_str()],
        )
        .db()?;
    }
    Ok(())
}

impl DiviningStore {
    /// Replaces the author's tags on `thread_id` with `tags`, leaving the board's tags in place.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the thread does not exist, `actor_id` did not start it, or a tag breaks the tag
    /// rules, and [`Error::Database`] on `SQLite` failure.
    pub fn set_tags(&self, thread_id: &ThreadId, actor_id: &str, tags: &[String]) -> Result<ThreadSummary> {
        validate_author_tags(tags)?;
        let tx = write_transaction(&self.conn)?;
        let author: Option<String> = tx
            .query_row("SELECT author_id FROM threads WHERE id = ?1", params![thread_id.as_str()], |r| r.get(0))
            .optional()
            .db()?;
        let author = author.ok_or_else(|| Error::Validation(format!("thread `{thread_id}` was not found")))?;
        if author != actor_id.trim() {
            return Err(Error::Validation(format!("only {author}, who started `{thread_id}`, can change its tags")));
        }
        tx.execute("DELETE FROM thread_tags WHERE thread_id = ?1 AND set_by = 'author'", params![thread_id.as_str()])
            .db()?;
        insert_tags(&tx, thread_id, tags, SetBy::Author)?;
        tx.commit().db()?;
        self.get_thread_summary(thread_id)?
            .ok_or_else(|| Error::Database(format!("thread `{thread_id}` missing after tagging")))
    }
}

#[cfg(test)]
mod tests {
    use egregore_divining_domain::{
        AttachmentPayload, AuthorRole, BoardId, NewAttachment, NewThread, RequestedFile, ThreadDetail, Urgency,
    };

    use crate::DiviningStore;
    use crate::tests::{new_database, while_another_connection_writes};

    fn post(store: &DiviningStore, tags: &[&str], attachments: Vec<NewAttachment>) -> ThreadDetail {
        store
            .post_thread(&NewThread {
                id: None,
                board_id: BoardId::parse("acme").expect("board"),
                author_id: "ldthmrgp".to_owned(),
                author_role: AuthorRole::Servitor,
                title: "CI on pull requests".to_owned(),
                body: String::new(),
                urgency: Urgency::Normal,
                parent_ref: None,
                attachments,
                tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
                created_at: 1_000,
            })
            .expect("post")
    }

    fn file_request() -> NewAttachment {
        let file = RequestedFile { path: ".github/ci.yml".to_owned(), reason: "run on PRs".to_owned(), change: None };
        NewAttachment { id: None, payload: AttachmentPayload::FileRequest { files: vec![file], fingerprint: None } }
    }

    #[test]
    fn a_file_request_carries_its_authors_tags_and_the_boards_approval_tag() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");

        // Execute
        let thread = post(&store, &["ci", "workflows"], vec![file_request()]);

        // Assert
        assert_eq!(thread.summary.tags, ["approval", "ci", "workflows"]);
    }

    #[test]
    fn only_the_author_retags_a_thread_and_the_approval_tag_stays() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, &["ci"], vec![file_request()]);
        let id = &thread.summary.id;

        // Execute
        let by_operator = store.set_tags(id, "xarillian", &["wontfix".to_owned()]);
        let by_author = store.set_tags(id, "ldthmrgp", &["flaky".to_owned()]).expect("retag");
        let dropping_approval = store.set_tags(id, "ldthmrgp", &["approval".to_owned()]);

        // Assert
        assert!(by_operator.is_err_and(|err| err.to_string().contains("only ldthmrgp")));
        assert_eq!(by_author.tags, ["approval", "flaky"]);
        assert!(dropping_approval.is_err());
    }

    #[test]
    fn tags_set_while_another_connection_writes_are_stored_after_it() {
        // Setup
        let path = new_database("busy-tags");
        let store = DiviningStore::open(&path).expect("store");
        let thread = post(&store, &["ci"], Vec::new());

        // Execute
        let tags = ["flaky".to_owned()];
        let tagged = while_another_connection_writes(&path, || store.set_tags(&thread.summary.id, "ldthmrgp", &tags));

        // Assert
        assert_eq!(tagged.expect("retag").tags, tags);
    }

    #[test]
    fn a_search_finds_a_thread_by_its_tag() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let thread = post(&store, &[], Vec::new());
        store.set_tags(&thread.summary.id, "ldthmrgp", &["flaky".to_owned()]).expect("retag");

        // Execute
        let found = store.search_threads("flaky", 10).expect("search");

        // Assert
        assert_eq!(found.iter().map(|t| t.id.clone()).collect::<Vec<_>>(), [thread.summary.id]);
    }
}
