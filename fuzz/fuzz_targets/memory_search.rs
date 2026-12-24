//! Fuzzes the translation of a memory search into an FTS5 query.

#![no_main]

use egregore_fulltext::websearch;
use libfuzzer_sys::fuzz_target;
use rusqlite::Connection;

thread_local! {
    static DOCUMENTS: Connection = {
        let documents = Connection::open_in_memory().expect("open a database");
        documents.execute_batch("CREATE VIRTUAL TABLE docs USING fts5(body)").expect("create the table");
        documents
    };
}

fuzz_target!(|search: &str| {
    let query = websearch(search);
    DOCUMENTS.with(|documents| {
        let mut statement = documents.prepare_cached("SELECT count(*) FROM docs WHERE docs MATCH ?1").expect("prepare");
        let found: rusqlite::Result<i64> = statement.query_row([&query], |row| row.get(0));
        assert!(found.is_ok(), "FTS5 refuses {query:?}: {found:?}");
    });
});
