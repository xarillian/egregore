//! The one-line form of a [`ChangeEntry`].

use std::fmt;

use crate::ports::ChangeEntry;

/// Width the subject column pads to, so short subjects line up.
const SUBJECT_WIDTH: usize = 16;

/// Displays a change as `subject  field old → new (reason)`.
#[derive(Debug, Clone, Copy)]
pub struct ChangeLine<'a>(pub &'a ChangeEntry);

impl fmt::Display for ChangeLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let entry = self.0;
        write!(f, "{:<SUBJECT_WIDTH$} {}", entry.subject, entry.field)?;
        match (&entry.old, &entry.new) {
            (Some(old), Some(new)) => write!(f, " {} → {}", short(old), short(new))?,
            (None, Some(new)) => write!(f, ": {}", short(new))?,
            (Some(old), None) => write!(f, " ended: {}", short(old))?,
            (None, None) => {}
        }
        if let Some(reason) = &entry.reason {
            write!(f, " ({})", short(reason))?;
        }
        if let Some(repo) = &entry.repo {
            write!(f, " [{}]", repo.name)?;
        }
        Ok(())
    }
}

/// Returns the first seven characters of a commit SHA, and any other text on one line.
fn short(text: &str) -> String {
    if text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return text.chars().take(7).collect();
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::ChangeLine;
    use crate::ports::{ChangeEntry, RepoId};

    fn line(subject: &str, field: &str, old: Option<&str>, new: Option<&str>, reason: Option<&str>) -> String {
        let text = |value: Option<&str>| value.map(str::to_owned);
        let entry = ChangeEntry {
            repo: Some(RepoId::parse("acme/app").expect("repo")),
            subject: subject.to_owned(),
            field: field.to_owned(),
            old: text(old),
            new: text(new),
            reason: text(reason),
        };
        ChangeLine(&entry).to_string()
    }

    #[test]
    fn a_change_reads_as_its_subject_field_values_and_reason() {
        // Setup
        let head = "39c5e34f5854da1b58a979d181042b7575eda5a0";

        // Execute
        let moved = line("#42/ldthmrgp", "approval 7", Some("pending"), Some("approved"), Some("looks\nright"));
        let opened = line("PR 51", "state", None, Some("open"), Some("for #42"));
        let ended = line("list comments", "fault", Some("failed in 6 passes"), None, None);
        let pushed = line("PR 51", "head", Some(head), Some("short"), None);
        let worded = line("#42", "told", None, Some("a sentence of exactly forty characters.."), None);

        // Assert
        assert_eq!(moved, "#42/ldthmrgp     approval 7 pending → approved (looks right) [app]");
        assert_eq!(opened, "PR 51            state: open (for #42) [app]");
        assert_eq!(ended, "list comments    fault ended: failed in 6 passes [app]");
        assert_eq!(worded, "#42              told: a sentence of exactly forty characters.. [app]");
        assert_eq!(pushed, "PR 51            head 39c5e34 → short [app]");
    }
}
