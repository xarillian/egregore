//! Text helpers that the factory's messages, statuses, and log lines share.

/// Returns `text` on one line, with one space for each run of whitespace.
#[must_use]
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Returns a Markdown code fence longer than any run of backticks in `text`, so `text` cannot close it.
#[must_use]
pub fn fence_for(text: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            run = run.saturating_add(1);
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(longest.saturating_add(1).max(3))
}
