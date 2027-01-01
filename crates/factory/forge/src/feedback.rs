//! The triage feedback comment egregore keeps on an issue, which each later verdict edits in place.

use egregore_factory_rules::ports::{FeedbackVerdict, SentBackBy};
use egregore_factory_rules::triage::blocker_note::PASSED;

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
    let further_line = match by {
        // Indent it, so that it stays in the item of its reason.
        SentBackBy::IssueTriage => "\n  ",
        // The reason of a spec agent ends in its signature, which stands below the list.
        SentBackBy::SpecAgent => "\n",
    };
    let mut text = format!("{} {action}:\n", by.name());
    for reason in reasons {
        text.push_str("\n- ");
        text.push_str(&reason.replace('\n', further_line));
    }
    text
}

/// Reads the verdict that a comment of egregore states. Returns `None` for any other comment.
pub(crate) fn read_verdict(body: &str) -> Option<FeedbackVerdict> {
    let text = body.strip_prefix(MARKER).map_or(body, |rest| rest.trim_start_matches(['\r', '\n']));
    if text.starts_with(PASSED) {
        return Some(FeedbackVerdict::Passed);
    }
    let mut lines = text.split('\n');
    let opening = lines.next()?.trim_end();
    let by = [SentBackBy::IssueTriage, SentBackBy::SpecAgent]
        .into_iter()
        .find(|by| opening.strip_prefix(by.name()).is_some_and(|rest| rest.starts_with(' ') && rest.ends_with(':')))?;
    let mut reasons: Vec<String> = Vec::new();
    for line in lines {
        let line = line.strip_suffix('\r').unwrap_or(line);
        // Linear stores a list with `*` in place of `-`.
        if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            reasons.push(item.to_owned());
        } else if let (Some(further), Some(reason)) = (line.strip_prefix("  "), reasons.last_mut()) {
            reason.push('\n');
            reason.push_str(further);
        }
    }
    Some(FeedbackVerdict::SentBack { by, reasons })
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::ports::{FeedbackVerdict, SentBackBy};
    use egregore_factory_rules::triage::blocker_note::{PASSED, blocker_note};
    use proptest::prelude::*;

    use super::{MARKER, read_verdict, ready, sent_back, sent_back_text};

    proptest! {
        #[test]
        fn a_comment_of_issue_triage_that_sends_an_issue_back_reads_back_with_each_reason(
            action in "[a-zA-Z`:.,-]{1,40}",
            reasons in prop::collection::vec("[a-zA-Zé*\\- \n]{0,30}", 0..4),
        ) {
            // Setup
            let by = SentBackBy::IssueTriage;

            // Execute
            let marked = read_verdict(&sent_back(by, &action, &reasons));
            let unmarked = read_verdict(&sent_back_text(by, &action, &reasons));

            // Assert
            let written = Some(FeedbackVerdict::SentBack { by, reasons });
            prop_assert_eq!(&marked, &written);
            prop_assert_eq!(&unmarked, &written);
        }
    }

    #[test]
    fn the_signature_of_a_spec_agent_stands_below_the_list_and_is_no_reason() {
        // Setup
        let by = SentBackBy::SpecAgent;
        let signed = "The flag has no name.\n\nWritten by opus.".to_owned();

        // Execute
        let body = sent_back(by, "moved this issue back", &[signed]);

        // Assert
        assert!(body.ends_with("\n\n- The flag has no name.\n\nWritten by opus."), "{body}");
        let reasons = vec!["The flag has no name.".to_owned()];
        assert_eq!(read_verdict(&body), Some(FeedbackVerdict::SentBack { by, reasons }));
    }

    #[test]
    fn a_list_that_linear_rewrote_with_stars_reads_the_same_and_the_text_after_it_is_no_reason() {
        // Setup
        let body = "Issue triage moved this issue back to Backlog:\n\n* no criteria\n* unbounded\n\nFix these.";

        // Execute
        let verdict = read_verdict(body);

        // Assert
        let reasons = vec!["no criteria".to_owned(), "unbounded".to_owned()];
        assert_eq!(verdict, Some(FeedbackVerdict::SentBack { by: SentBackBy::IssueTriage, reasons }));
    }

    #[test]
    fn a_pass_reads_back_with_and_without_the_marker_and_with_the_note_about_blockers() {
        // Setup
        let blocked = blocker_note(&["#87".to_owned()]).expect("a note");
        let bodies = [ready(PASSED), PASSED.to_owned(), ready(&blocked), blocked];

        // Execute
        let verdicts = bodies.map(|body| read_verdict(&body));

        // Assert
        assert_eq!(verdicts, [const { Some(FeedbackVerdict::Passed) }; 4]);
    }

    #[test]
    fn a_comment_of_anyone_else_states_no_verdict() {
        // Setup
        let bodies = ["Issue triage was wrong here.", "- a list"];

        // Execute
        let verdicts = bodies.map(read_verdict);

        // Assert
        assert_eq!(verdicts, [None, None]);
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

    #[test]
    fn a_sent_back_comment_with_crlf_line_endings_reads_back_without_carriage_returns() {
        // Setup
        let body = format!(
            "{MARKER}\r\nIssue triage moved this issue back:\r\n\r\n- missing criteria\r\n  second line\r\n* unbounded\r\n"
        );

        // Execute
        let verdict = read_verdict(&body);

        // Assert
        let reasons = vec!["missing criteria\nsecond line".to_owned(), "unbounded".to_owned()];
        assert_eq!(verdict, Some(FeedbackVerdict::SentBack { by: SentBackBy::IssueTriage, reasons }));
    }
}
