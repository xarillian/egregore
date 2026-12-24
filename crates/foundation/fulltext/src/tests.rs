use proptest::prelude::*;
use rusqlite::Connection;

use super::{MATCH_NOTHING, websearch};

const DOCUMENTS: [&str; 5] = [
    "issue 352 is blocked on the merge queue",
    "the egregore.db file holds the board",
    "decision models rank the divining feed",
    "queue merge order is reversed here",
    "migrating the ledger keeps every run",
];

fn indexed_documents() -> Connection {
    let conn = Connection::open_in_memory().expect("open");
    conn.execute_batch("CREATE VIRTUAL TABLE docs USING fts5(body, tokenize = 'porter unicode61')").expect("create");
    for (id, body) in (1_i64..).zip(DOCUMENTS) {
        conn.execute("INSERT INTO docs (rowid, body) VALUES (?1, ?2)", (id, body)).expect("insert");
    }
    conn
}

fn matching(docs: &Connection, query: &str) -> rusqlite::Result<Vec<i64>> {
    let mut stmt = docs.prepare("SELECT rowid FROM docs WHERE docs MATCH ?1 ORDER BY rowid")?;
    stmt.query_map([websearch(query)], |row| row.get(0))?.collect()
}

#[test]
fn punctuated_words_match_as_phrases_instead_of_failing() {
    // Setup
    let docs = indexed_documents();

    // Execute
    let hyphenated = matching(&docs, "issue-352").expect("hyphenated");
    let dotted = matching(&docs, "egregore.db").expect("dotted");

    // Assert
    assert_eq!(hyphenated, vec![1]);
    assert_eq!(dotted, vec![2]);
}

#[test]
fn a_nul_separates_words_instead_of_ending_the_query() {
    // Setup
    let docs = indexed_documents();

    // Execute
    let bare = matching(&docs, "merge\0blocked").expect("bare");
    let quoted = matching(&docs, "\"merge\0queue\"").expect("quoted");

    // Assert
    assert_eq!(bare, vec![1]);
    assert_eq!(quoted, vec![1]);
}

#[test]
fn any_number_of_included_excluded_and_alternative_words_can_be_searched() {
    // Setup
    let docs = indexed_documents();
    let searches = [
        format!("merge {}", "-absent ".repeat(1000)),
        format!("merge {}-blocked", "-absent ".repeat(1000)),
        "merge ".repeat(1000),
        "merge or ".repeat(1000),
    ];

    // Execute
    let found = searches.map(|search| matching(&docs, &search).expect("search"));

    // Assert
    assert_eq!(found, [vec![1, 4], vec![4], vec![1, 4], vec![1, 4]]);
}

#[test]
fn every_word_must_match() {
    // Setup
    let docs = indexed_documents();

    // Execute
    let found = matching(&docs, "merge blocked").expect("search");

    // Assert
    assert_eq!(found, vec![1]);
}

#[test]
fn quoted_words_match_only_in_their_order() {
    // Setup
    let docs = indexed_documents();

    // Execute
    let loose = matching(&docs, "merge queue").expect("loose");
    let phrase = matching(&docs, "\"merge queue\"").expect("phrase");
    let reversed = matching(&docs, "\"queue merge\"").expect("reversed");

    // Assert
    assert_eq!(loose, vec![1, 4]);
    assert_eq!(phrase, vec![1]);
    assert_eq!(reversed, vec![4]);
}

#[test]
fn or_matches_either_side_in_any_case() {
    // Setup
    let docs = indexed_documents();

    // Execute
    let lower = matching(&docs, "blocked or divining").expect("lower");
    let upper = matching(&docs, "blocked OR divining").expect("upper");

    // Assert
    assert_eq!(lower, vec![1, 3]);
    assert_eq!(upper, vec![1, 3]);
}

#[test]
fn a_leading_dash_excludes_words_and_phrases() {
    // Setup
    let docs = indexed_documents();

    // Execute
    let without_word = matching(&docs, "merge -blocked").expect("word");
    let without_phrase = matching(&docs, "-\"merge queue\" queue").expect("phrase");

    // Assert
    assert_eq!(without_word, vec![4]);
    assert_eq!(without_phrase, vec![4]);
}

#[test]
fn a_trailing_star_matches_longer_tokens() {
    // Setup
    let docs = indexed_documents();

    // Execute
    let prefix = matching(&docs, "egreg*").expect("prefix");
    let whole = matching(&docs, "egreg").expect("whole");

    // Assert
    assert_eq!(prefix, vec![2]);
    assert!(whole.is_empty());
}

#[test]
fn a_query_that_only_excludes_matches_nothing() {
    // Setup
    let docs = indexed_documents();

    // Execute
    let expression = websearch("-blocked");
    let found = matching(&docs, "-blocked").expect("search");

    // Assert
    assert_eq!(expression, MATCH_NOTHING);
    assert!(found.is_empty());
}

#[test]
fn a_side_of_or_that_only_excludes_is_dropped() {
    // Setup
    let docs = indexed_documents();

    // Execute
    let found = matching(&docs, "-blocked or divining").expect("search");

    // Assert
    assert_eq!(found, vec![3]);
}

#[test]
fn stray_operators_and_an_unclosed_quote_still_search() {
    // Setup
    let docs = indexed_documents();

    // Execute
    let stray = matching(&docs, "or merge - or").expect("stray");
    let unclosed = matching(&docs, "\"merge queue").expect("unclosed");

    // Assert
    assert_eq!(stray, vec![1, 4]);
    assert_eq!(unclosed, vec![1]);
}

fn query_text() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        Just(" ".to_owned()),
        Just("or".to_owned()),
        Just("OR".to_owned()),
        Just("AND".to_owned()),
        Just("NOT".to_owned()),
        Just("NEAR".to_owned()),
        Just("-".to_owned()),
        Just("\"".to_owned()),
        Just("*".to_owned()),
        Just("(".to_owned()),
        Just(")".to_owned()),
        Just(":".to_owned()),
        Just("^".to_owned()),
        "[a-z0-9.+-]{1,6}",
        any::<String>(),
    ];
    prop::collection::vec(piece, 0..10).prop_map(|pieces| pieces.concat())
}

proptest! {
    #[test]
    fn fts5_accepts_the_expression_for_any_input(input in query_text()) {
        // Setup
        let docs = indexed_documents();

        // Execute
        let outcome = matching(&docs, &input);

        // Assert
        prop_assert!(outcome.is_ok(), "{input:?} became {:?}: {outcome:?}", websearch(&input));
    }
}
