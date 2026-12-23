//! The triage feedback comment egregore keeps on an issue, which each later verdict edits in place.

use egregore_factory_rules::ports::SentBackBy;

/// Marks egregore's feedback comment, so a later verdict finds and edits it instead of posting another.
pub(crate) const MARKER: &str = "<!-- egregore:triage-feedback -->";

/// Returns the feedback comment for a passing verdict's `note`.
pub(crate) fn ready(note: &str) -> String {
    format!("{MARKER}\n{note}")
}

/// Returns the feedback comment saying that `by` sent the issue back, what `action` it took, and each of `reasons`.
pub(crate) fn sent_back(by: SentBackBy, action: &str, reasons: &[String]) -> String {
    let mut body = format!("{MARKER}\n{} {action}:\n", by.name());
    for reason in reasons {
        body.push_str("\n- ");
        body.push_str(reason);
    }
    body
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::ports::SentBackBy;

    use super::{MARKER, ready, sent_back};

    #[test]
    fn a_sent_back_comment_opens_with_the_marker_and_lists_each_reason() {
        // Setup
        let reasons = ["no acceptance criteria".to_owned(), "scope is unbounded".to_owned()];

        // Execute
        let body = sent_back(SentBackBy::IssueTriage, "moved this issue back", &reasons);

        // Assert
        let by = SentBackBy::IssueTriage.name();
        assert_eq!(
            body,
            format!("{MARKER}\n{by} moved this issue back:\n\n- no acceptance criteria\n- scope is unbounded")
        );
    }

    #[test]
    fn a_ready_comment_puts_the_note_under_the_marker() {
        // Setup
        let note = "Ready to build.";

        // Execute
        let body = ready(note);

        // Assert
        assert_eq!(body, format!("{MARKER}\nReady to build."));
    }
}
