//! Who may move an issue past issue triage by applying a label.

use crate::labels::EgregoreLabel;

const SKIPPED_NOTE: &str = "The maintainer skipped issue triage with `egregore:bypass`, so this issue moved straight to `egregore:implementation`.";

/// A label applied to an issue, who applied it, and who maintains the repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedLabel<'a> {
    pub label: EgregoreLabel,
    pub sender: &'a str,
    pub maintainer: &'a str,
}

impl AppliedLabel<'_> {
    /// Returns whether the maintainer applied the label. GitHub logins ignore case.
    #[must_use]
    pub fn by_maintainer(&self) -> bool {
        self.sender.eq_ignore_ascii_case(self.maintainer)
    }
}

/// What egregore does about a label applied to an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LabelGate {
    /// The issue skips triage and moves to `egregore:implementation`, with `note` as the record.
    SkipTriage { note: String },
    /// The applied label comes back off, with `note` saying why.
    Refuse { note: String },
    /// The label stays as applied.
    Allow,
}

/// Decides what egregore does about `applied`.
///
/// Only the maintainer skips issue triage with `egregore:bypass`. Anyone else's `egregore:bypass` or
/// `egregore:implementation` would skip triage too, so egregore refuses it.
#[must_use]
pub fn gate_issue_label(applied: AppliedLabel<'_>) -> LabelGate {
    match applied.label {
        EgregoreLabel::Bypass if applied.by_maintainer() => LabelGate::SkipTriage { note: SKIPPED_NOTE.to_owned() },
        EgregoreLabel::Bypass => LabelGate::Refuse {
            note: format!(
                "Only the maintainer skips issue triage, so egregore removed the `egregore:bypass` label `{}` applied.",
                applied.sender
            ),
        },
        EgregoreLabel::Implementation if !applied.by_maintainer() => LabelGate::Refuse {
            note: format!(
                "Issues reach `egregore:implementation` through `egregore:triage`, so egregore removed the \
                 `egregore:implementation` label `{}` applied.",
                applied.sender
            ),
        },
        EgregoreLabel::Implementation
        | EgregoreLabel::Triage
        | EgregoreLabel::UnderSpecified
        | EgregoreLabel::InProgress
        | EgregoreLabel::Review => LabelGate::Allow,
    }
}

#[cfg(test)]
mod tests {
    use super::{AppliedLabel, LabelGate, gate_issue_label};
    use crate::labels::EgregoreLabel;

    fn applied(label: EgregoreLabel, sender: &str) -> LabelGate {
        gate_issue_label(AppliedLabel { label, sender, maintainer: "xarillian" })
    }

    fn refusal_note(gate: LabelGate) -> String {
        let LabelGate::Refuse { note } = gate else { panic!("expected a refusal, got {gate:?}") };
        note
    }

    #[test]
    fn maintainer_bypass_skips_triage_and_says_so() {
        let gate = applied(EgregoreLabel::Bypass, "xarillian");

        assert!(matches!(gate, LabelGate::SkipTriage { note } if note.contains("maintainer skipped issue triage")));
    }

    #[test]
    fn maintainer_login_matches_whatever_its_case() {
        let gate = applied(EgregoreLabel::Bypass, "Xarillian");

        assert!(matches!(gate, LabelGate::SkipTriage { .. }));
    }

    #[test]
    fn anyone_elses_bypass_is_refused_naming_them() {
        let note = refusal_note(applied(EgregoreLabel::Bypass, "mallory"));

        assert!(note.contains("Only the maintainer skips issue triage"), "{note}");
        assert!(note.contains("`mallory`"), "{note}");
    }

    #[test]
    fn anyone_elses_implementation_label_is_refused_pointing_at_triage() {
        let note = refusal_note(applied(EgregoreLabel::Implementation, "mallory"));

        assert!(note.contains("through `egregore:triage`"), "{note}");
        assert!(note.contains("`mallory`"), "{note}");
    }

    #[test]
    fn maintainer_implementation_label_stays() {
        assert_eq!(applied(EgregoreLabel::Implementation, "xarillian"), LabelGate::Allow);
    }

    #[test]
    fn other_labels_stay_whoever_applies_them() {
        assert_eq!(applied(EgregoreLabel::Triage, "mallory"), LabelGate::Allow);
    }
}
