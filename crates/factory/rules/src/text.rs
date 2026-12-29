//! Text helpers that the factory's messages, statuses, and log lines share.

/// Returns `text` on one line, with one space for each run of whitespace.
#[must_use]
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
