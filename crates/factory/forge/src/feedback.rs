//! The triage feedback comment egregore keeps on an issue, which each later verdict edits in place.

use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{SentBackBy, TriageFeedback};

/// The feedback of a passing verdict without a note. The note about open blockers opens with the same sentence.
pub(crate) const PASSED: &str = "Issue triage passed this issue.";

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

/// Returns the text of [`sent_back`] without the marker. A further line of a reason is indented, so that it stays in the
/// item of its reason.
pub(crate) fn sent_back_text(by: SentBackBy, action: &str, reasons: &[String]) -> String {
    let mut text = format!("{} {action}:\n", by.name());
    for reason in reasons {
        text.push_str("\n- ");
        text.push_str(&reason.replace('\n', "\n  "));
    }
    text
}

/// Reads the verdict that a comment of egregore states, written at `at`. Returns `None` for any other comment.
///
/// # Errors
///
/// Returns the error of `at`, which is asked only for a comment that states a verdict.
pub(crate) fn read_verdict(body: &str, at: impl FnOnce() -> Result<u64>) -> Result<Option<TriageFeedback>> {
    let text = body.strip_prefix(MARKER).map_or(body, |rest| rest.trim_start_matches(['\r', '\n']));
    if text.starts_with(PASSED) {
        return Ok(Some(TriageFeedback::Passed { at: at()? }));
    }
    let Some((by, reasons)) = read_sent_back(text) else { return Ok(None) };
    Ok(Some(TriageFeedback::SentBack { by, reasons, at: at()? }))
}

/// Reads who sent an issue back, and each reason, from what [`sent_back_text`] wrote.
fn read_sent_back(text: &str) -> Option<(SentBackBy, Vec<String>)> {
    let mut lines = text.split('\n');
    let opening = lines.next()?.trim_end();
    let by = [SentBackBy::IssueTriage, SentBackBy::SpecAgent]
        .into_iter()
        .find(|by| opening.strip_prefix(by.name()).is_some_and(|rest| rest.starts_with(' ') && rest.ends_with(':')))?;
    let mut reasons: Vec<String> = Vec::new();
    for line in lines {
        // Linear stores a list with `*` in place of `-`.
        if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            reasons.push(item.to_owned());
        } else if let (Some(further), Some(reason)) = (line.strip_prefix("  "), reasons.last_mut()) {
            reason.push('\n');
            reason.push_str(further);
        }
    }
    Some((by, reasons))
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::error::Error;
    use egregore_factory_rules::ports::{SentBackBy, TriageFeedback};
    use egregore_factory_rules::triage::blocker_note::blocker_note;
    use proptest::prelude::*;

    use super::{MARKER, PASSED, read_verdict, ready, sent_back, sent_back_text};

    fn read(body: &str) -> Option<TriageFeedback> {
        read_verdict(body, || Ok(900)).expect("a readable time")
    }

    proptest! {
        #[test]
        fn a_sent_back_comment_reads_back_as_who_sent_the_issue_back_and_each_reason(
            by in prop::sample::select(vec![SentBackBy::IssueTriage, SentBackBy::SpecAgent]),
            action in "[a-zA-Z`:.,-]{1,40}",
            reasons in prop::collection::vec("[a-zA-Zé*\\- \n]{0,30}", 0..4),
        ) {
            // Execute
            let marked = read(&sent_back(by, &action, &reasons));
            let unmarked = read(&sent_back_text(by, &action, &reasons));

            // Assert
            let written = Some(TriageFeedback::SentBack { by, reasons, at: 900 });
            prop_assert_eq!(&marked, &written);
            prop_assert_eq!(&unmarked, &written);
        }
    }

    #[test]
    fn a_list_that_linear_rewrote_with_stars_reads_the_same_and_the_text_after_it_is_no_reason() {
        // Setup
        let body = "Issue triage moved this issue back to Backlog:\n\n* no criteria\n* unbounded\n\nFix these.";

        // Execute
        let verdict = read(body);

        // Assert
        let reasons = vec!["no criteria".to_owned(), "unbounded".to_owned()];
        assert_eq!(verdict, Some(TriageFeedback::SentBack { by: SentBackBy::IssueTriage, reasons, at: 900 }));
    }

    #[test]
    fn a_pass_reads_back_with_and_without_the_marker_and_with_the_note_about_blockers() {
        // Setup
        let blocked = blocker_note(&["#87".to_owned()]).expect("a note");
        let bodies = [ready(PASSED), PASSED.to_owned(), ready(&blocked), blocked];

        // Execute
        let verdicts = bodies.map(|body| read(&body));

        // Assert
        assert_eq!(verdicts, [const { Some(TriageFeedback::Passed { at: 900 }) }; 4]);
    }

    #[test]
    fn a_comment_that_states_no_verdict_needs_no_readable_time() {
        // Setup
        let bodies = ["Issue triage was wrong here.", "- a list"];

        // Execute
        let verdicts = bodies.map(|body| read_verdict(body, || Err(Error::Forge("no time".to_owned()))).expect("read"));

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
}
