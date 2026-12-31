//! The note issue triage leaves on a passing issue that still waits on open blockers.

/// How the triage feedback of a passing issue opens, and the whole of it when nothing blocks the issue.
pub const PASSED: &str = "Issue triage passed this issue.";

/// Returns the triage feedback for a passing issue with `open_blockers`, or `None` when nothing blocks it.
///
/// Triage passes an issue on its text alone, so the note is the only place a passing issue says why pickup waits.
#[must_use]
pub fn blocker_note(open_blockers: &[String]) -> Option<String> {
    let (waits_on, once) = match open_blockers {
        [] => return None,
        [_] => ("this open blocker", "it closes"),
        _ => ("these open blockers", "they all close"),
    };
    let mut note = format!("{PASSED} It waits on {waits_on}:\n");
    for blocker in open_blockers {
        note.push_str("\n- ");
        note.push_str(blocker);
    }
    note.push_str(&format!("\n\nThe daemon starts the issue once {once}."));
    Some(note)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unblocked_issue_gets_no_note() {
        assert_eq!(blocker_note(&[]), None);
    }

    #[test]
    fn one_blocker_is_named_and_the_issue_starts_once_it_closes() {
        let note = blocker_note(&["#87".to_owned()]);

        assert_eq!(
            note.as_deref(),
            Some(
                "Issue triage passed this issue. It waits on this open blocker:\n\n- #87\n\nThe daemon starts the issue once it closes."
            )
        );
    }

    #[test]
    fn several_blockers_are_each_named_and_the_issue_starts_once_they_all_close() {
        let note = blocker_note(&["#87".to_owned(), "acme/lib#47".to_owned()]);

        assert_eq!(
            note.as_deref(),
            Some(
                "Issue triage passed this issue. It waits on these open blockers:\n\n- #87\n- acme/lib#47\n\nThe daemon starts the issue once they all close."
            )
        );
    }
}
