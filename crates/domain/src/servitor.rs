//! Servitor names for the agents egregore launches. A servitor is a thought-form made for one task and named by a
//! sigil drawn from that task's statement of intent, here the title of its issue or pull request.

use std::collections::BTreeSet;

use crate::ports::IssueId;

const SIGIL_LETTERS: usize = 8;

/// Terminal name, `egregore.title` label and Herdr heading of one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Servitor {
    pub name: String,
    pub title: String,
    pub heading: String,
}

impl Servitor {
    /// Returns the servitor for an agent working `issue_id`, avoiding the names in `taken`.
    #[must_use]
    pub fn for_issue(issue_id: &IssueId, title: &str, taken: &BTreeSet<String>) -> Self {
        let key = issue_id.to_string();
        let fallback = key.trim_start_matches('#').to_ascii_lowercase();
        Self {
            name: unique_name(title, &fallback, taken),
            title: format!("{key}: {title}"),
            heading: format!("({key}) {title}"),
        }
    }

    /// Returns the servitor for an agent repairing pull request `number`, avoiding the names in `taken`.
    #[must_use]
    pub fn for_pull_request(number: u64, title: &str, taken: &BTreeSet<String>) -> Self {
        Self {
            name: unique_name(title, &format!("pr-{number}"), taken),
            title: format!("PR #{number}: {title}"),
            heading: format!("(PR #{number}) {title}"),
        }
    }
}

/// Returns the sigil of `title` as its consonants a to z, lowercased, each kept once, cut to eight.
#[must_use]
pub fn sigil(title: &str) -> String {
    let mut sigil = String::with_capacity(SIGIL_LETTERS);
    for letter in title.chars().map(|c| c.to_ascii_lowercase()).filter(is_consonant) {
        if sigil.len() == SIGIL_LETTERS {
            break;
        }
        if !sigil.contains(letter) {
            sigil.push(letter);
        }
    }
    sigil
}

fn is_consonant(letter: &char) -> bool {
    letter.is_ascii_lowercase() && !matches!(letter, 'a' | 'e' | 'i' | 'o' | 'u')
}

fn unique_name(title: &str, fallback: &str, taken: &BTreeSet<String>) -> String {
    let mut base = sigil(title);
    if base.is_empty() {
        fallback.clone_into(&mut base);
    }
    let mut name = base.clone();
    let mut suffix = 1_u32;
    while taken.contains(&name) {
        suffix = suffix.saturating_add(1);
        name = format!("{base}-{suffix}");
    }
    name
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{Servitor, sigil};
    use crate::ports::IssueId;

    #[test]
    fn a_sigil_keeps_the_first_eight_distinct_consonants_of_the_title() {
        assert_eq!(sigil("Support each tracker and forge feature the same way in every adapter"), "sprtchkn");
        assert_eq!(sigil("Log each daemon action with its time, target and reason"), "lgchdmnt");
    }

    #[test]
    fn a_title_without_consonants_names_the_agent_by_its_lowercased_issue_key() {
        let free = BTreeSet::new();

        assert_eq!(Servitor::for_issue(&IssueId::GitHub(112), "Aeiou 2026", &free).name, "112");
        assert_eq!(Servitor::for_issue(&IssueId::Linear("VCM-123".to_owned()), "Ai 4 U", &free).name, "vcm-123");
    }

    #[test]
    fn a_taken_name_gets_the_first_free_numbered_suffix() {
        let taken: BTreeSet<String> = ["lgchdmnt", "lgchdmnt-2"].map(str::to_owned).into();

        let servitor = Servitor::for_issue(&IssueId::GitHub(99), "Log each daemon action with its time", &taken);

        assert_eq!(servitor.name, "lgchdmnt-3");
    }

    #[test]
    fn the_title_label_carries_the_issue_key_or_pull_request_number_and_title() {
        let free = BTreeSet::new();

        assert_eq!(Servitor::for_issue(&IssueId::GitLab(112), "Adapter parity", &free).title, "#112: Adapter parity");
        assert_eq!(
            Servitor::for_issue(&IssueId::Linear("VCM-123".to_owned()), "Adapter parity", &free).title,
            "VCM-123: Adapter parity"
        );
        let repair = Servitor::for_pull_request(22, "Fix the stale suite", &free);
        assert_eq!((repair.name.as_str(), repair.title.as_str()), ("fxthsl", "PR #22: Fix the stale suite"));
    }

    #[test]
    fn the_heading_puts_the_issue_key_or_pull_request_number_in_parentheses_before_the_title() {
        let free = BTreeSet::new();
        let heading = |issue_id: IssueId| Servitor::for_issue(&issue_id, "Adapter parity", &free).heading;

        assert_eq!(heading(IssueId::GitHub(86)), "(#86) Adapter parity");
        assert_eq!(heading(IssueId::GitLab(112)), "(#112) Adapter parity");
        assert_eq!(heading(IssueId::Linear("VCM-123".to_owned())), "(VCM-123) Adapter parity");
        assert_eq!(
            Servitor::for_pull_request(22, "Fix the stale suite", &free).heading,
            "(PR #22) Fix the stale suite"
        );
    }

    #[test]
    fn a_pull_request_title_without_consonants_names_the_agent_after_the_pull_request() {
        assert_eq!(Servitor::for_pull_request(22, "...", &BTreeSet::new()).name, "pr-22");
    }
}

#[cfg(test)]
mod properties {
    use std::collections::BTreeSet;

    use proptest::prelude::*;

    use super::{Servitor, is_consonant, sigil};

    proptest! {
        #[test]
        fn a_sigil_holds_at_most_eight_distinct_consonants(title in any::<String>()) {
            let letters: Vec<char> = sigil(&title).chars().collect();
            let distinct: BTreeSet<char> = letters.iter().copied().collect();

            prop_assert!(letters.len() <= 8, "{letters:?}");
            prop_assert_eq!(distinct.len(), letters.len());
            prop_assert!(letters.iter().all(is_consonant), "{letters:?}");
        }

        #[test]
        fn a_sigil_is_the_first_distinct_consonants_of_the_title_in_order(title in "[a-zA-Z .,!-]{0,60}") {
            let mut expected = Vec::new();
            for letter in title.chars().map(|c| c.to_ascii_lowercase()).filter(is_consonant) {
                if !expected.contains(&letter) {
                    expected.push(letter);
                }
            }
            expected.truncate(8);

            prop_assert_eq!(sigil(&title), expected.into_iter().collect::<String>());
        }

        #[test]
        fn a_servitor_name_is_never_already_taken(
            number in any::<u64>(),
            title in "[a-zA-Z .]{0,30}",
            collisions in 0_u32..6,
            others in prop::collection::btree_set("[a-z-]{1,10}", 0..6),
        ) {
            let base = Servitor::for_pull_request(number, &title, &BTreeSet::new()).name;
            let mut taken = others;
            taken.insert(base.clone());
            taken.extend((2..=collisions + 1).map(|suffix| format!("{base}-{suffix}")));

            let name = Servitor::for_pull_request(number, &title, &taken).name;

            prop_assert!(!taken.contains(&name), "{name} is taken");
        }
    }
}
