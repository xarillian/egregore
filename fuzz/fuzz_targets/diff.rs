//! Fuzzes the line counts of a unified diff.

#![no_main]

use egregore_contracts::git::{ChangeDiff, changed_lines};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|diff: &str| {
    assert!(changed_lines(diff) <= diff.lines().count());

    let change = ChangeDiff { authored: diff.to_owned(), generated: Vec::new() };
    let whole = change.size(&[]);
    let without_docs = change.size(&["docs/".to_owned(), "**/*.lock".to_owned()]);
    assert_eq!(whole.code, whole.all);
    assert_eq!(without_docs.all, whole.all);
    assert!(without_docs.code <= whole.all);
});
