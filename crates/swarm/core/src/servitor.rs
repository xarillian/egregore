//! Servitor names for swarm agents, derived from a task's title as an eight-consonant sigil.

use std::collections::BTreeSet;

pub use egregore_contracts::sigil::sigil;

/// Terminal name, `egregore.title` label, and Herdr heading of one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Servitor {
    pub name: String,
    pub title: String,
    pub heading: String,
}

impl Servitor {
    /// Returns the servitor for an agent working an opaque `work_key`, avoiding the names in `taken`.
    #[must_use]
    pub fn for_work(work_key: &str, title: &str, taken: &BTreeSet<String>) -> Self {
        let fallback = work_key.trim_start_matches('#').to_ascii_lowercase();
        Self {
            name: unique_name(title, &fallback, taken),
            title: format!("{work_key}: {title}"),
            heading: format!("({work_key}) {title}"),
        }
    }

    /// Returns the servitor for a labelled task (such as `PR #22`), using `fallback` when the title has no consonants.
    #[must_use]
    pub fn for_labelled(label: &str, fallback: &str, title: &str, taken: &BTreeSet<String>) -> Self {
        Self {
            name: unique_name(title, fallback, taken),
            title: format!("{label}: {title}"),
            heading: format!("({label}) {title}"),
        }
    }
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

    #[test]
    fn a_sigil_keeps_the_first_eight_distinct_consonants_of_the_title() {
        // Setup & Execute
        let first = sigil("Support each tracker and forge feature the same way in every adapter");
        let second = sigil("Log each daemon action with its time, target and reason");

        // Assert
        assert_eq!(first, "sprtchkn");
        assert_eq!(second, "lgchdmnt");
    }

    #[test]
    fn a_taken_name_gets_the_first_free_numbered_suffix() {
        // Setup
        let taken: BTreeSet<String> = ["lgchdmnt", "lgchdmnt-2"].map(str::to_owned).into();

        // Execute
        let servitor = Servitor::for_work("#99", "Log each daemon action with its time", &taken);

        // Assert
        assert_eq!(servitor.name, "lgchdmnt-3");
        assert_eq!(servitor.title, "#99: Log each daemon action with its time");
        assert_eq!(servitor.heading, "(#99) Log each daemon action with its time");
    }

    #[test]
    fn a_title_without_consonants_falls_back_to_the_lowercased_work_key() {
        // Setup
        let free = BTreeSet::new();

        // Execute
        let numbered = Servitor::for_work("#112", "Aeiou 2026", &free);
        let keyed = Servitor::for_work("VCM-123", "Ai 4 U", &free);

        // Assert
        assert_eq!(numbered.name, "112");
        assert_eq!(keyed.name, "vcm-123");
    }
}

#[cfg(test)]
mod properties {
    use std::collections::BTreeSet;

    use proptest::prelude::*;

    use super::Servitor;

    proptest! {
        #[test]
        fn a_servitor_never_gets_a_taken_name(
            number in any::<u64>(),
            title in "[a-zA-Z .]{0,30}",
            collisions in 0_u32..6,
            others in prop::collection::btree_set("[a-z-]{1,10}", 0..6),
        ) {
            // Setup
            let work_key = format!("#{number}");
            let base = Servitor::for_work(&work_key, &title, &BTreeSet::new()).name;
            let mut taken = others;
            taken.insert(base.clone());
            taken.extend((2..=collisions + 1).map(|suffix| format!("{base}-{suffix}")));

            // Execute
            let name = Servitor::for_work(&work_key, &title, &taken).name;

            // Assert
            prop_assert!(!name.is_empty());
            prop_assert!(!taken.contains(&name), "{name} is taken");
        }
    }
}
