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
    format!("{MARKER}\n{}", sent_back_text(by, action, reasons))
}

/// Returns the text of [`sent_back`] without the marker.
pub(crate) fn sent_back_text(by: SentBackBy, action: &str, reasons: &[String]) -> String {
    let mut text = format!("{} {action}:\n", by.name());
    for reason in reasons {
        text.push_str("\n- ");
        text.push_str(reason);
    }
    text
}

/// Reads who sent an issue back, and the first line of each reason, from a comment that [`sent_back`] or
/// [`sent_back_text`] wrote. Returns `None` for any other comment.
pub(crate) fn read_sent_back(body: &str) -> Option<(SentBackBy, Vec<String>)> {
    let text = body.strip_prefix(MARKER).map_or(body, |rest| rest.trim_start_matches(['\r', '\n']));
    let mut lines = text.split('\n');
    let opening = lines.next()?.trim_end();
    let by = [SentBackBy::IssueTriage, SentBackBy::SpecAgent]
        .into_iter()
        .find(|by| opening.strip_prefix(by.name()).is_some_and(|rest| rest.starts_with(' ') && rest.ends_with(':')))?;
    // Linear stores a list with `*` in place of `-`.
    let item = |line: &str| line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).map(str::to_owned);
    let reasons = lines.filter_map(item).collect();
    Some((by, reasons))
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::ports::SentBackBy;
    use proptest::prelude::*;

    use super::{MARKER, read_sent_back, ready, sent_back, sent_back_text};

    proptest! {
        #[test]
        fn a_sent_back_comment_reads_back_as_who_sent_the_issue_back_and_each_reason(
            by in prop::sample::select(vec![SentBackBy::IssueTriage, SentBackBy::SpecAgent]),
            action in "[a-zA-Z`:.,-]{1,40}",
            reasons in prop::collection::vec("[a-z*\\- ]{0,30}", 0..4),
        ) {
            // Execute
            let marked = read_sent_back(&sent_back(by, &action, &reasons));
            let unmarked = read_sent_back(&sent_back_text(by, &action, &reasons));

            // Assert
            prop_assert_eq!(marked, Some((by, reasons.clone())));
            prop_assert_eq!(unmarked, Some((by, reasons)));
        }
    }

    #[test]
    fn a_list_that_linear_rewrote_with_stars_reads_the_same_and_the_text_after_it_is_no_reason() {
        // Setup
        let body = "Issue triage moved this issue back to Backlog:\n\n* no criteria\n* unbounded\n\nFix these.";

        // Execute
        let read = read_sent_back(body);

        // Assert
        let reasons = vec!["no criteria".to_owned(), "unbounded".to_owned()];
        assert_eq!(read, Some((SentBackBy::IssueTriage, reasons)));
    }

    #[test]
    fn a_ready_note_and_a_comment_of_anyone_else_send_nothing_back() {
        // Setup
        let bodies = [ready("Ready to build."), "Issue triage was wrong here.".to_owned(), "- a list".to_owned()];

        // Execute
        let read = bodies.map(|body| read_sent_back(&body));

        // Assert
        assert_eq!(read, [None, None, None]);
    }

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
