//! Servitor naming helpers for factory agents, using the shared sigil derivation from `egregore-contracts`.

use std::collections::BTreeSet;

use egregore_contracts::sigil::sigil;
use egregore_factory_rules::ports::IssueId;

/// Terminal name, `egregore.title` label, and Herdr heading of one factory agent.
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

    /// Returns the servitor for review `number` of the change for `issue_id`, avoiding the names in `taken`.
    #[must_use]
    pub fn for_review(issue_id: &IssueId, number: u32, title: &str, taken: &BTreeSet<String>) -> Self {
        Self {
            name: numbered_name(&format!("{}-review-{number}", issue_id.worktree_slug()), taken),
            title: format!("{issue_id} review {number}: {title}"),
            heading: format!("({issue_id} review {number}) {title}"),
        }
    }
}

fn unique_name(title: &str, fallback: &str, taken: &BTreeSet<String>) -> String {
    let base = sigil(title);
    numbered_name(if base.is_empty() { fallback } else { &base }, taken)
}

/// Returns `base`, with the first number that makes it free when it is in `taken`.
fn numbered_name(base: &str, taken: &BTreeSet<String>) -> String {
    let mut name = base.to_owned();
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

    use egregore_factory_rules::ports::IssueId;

    use super::Servitor;

    #[test]
    fn a_taken_name_gets_the_first_free_numbered_suffix() {
        // Setup
        let taken: BTreeSet<String> = ["lgchdmnt", "lgchdmnt-2"].map(str::to_owned).into();

        // Execute
        let servitor = Servitor::for_issue(&IssueId::GitHub(99), "Log each daemon action with its time", &taken);

        // Assert
        assert_eq!(servitor.name, "lgchdmnt-3");
        assert_eq!(servitor.title, "#99: Log each daemon action with its time");
        assert_eq!(servitor.heading, "(#99) Log each daemon action with its time");
    }

    #[test]
    fn a_title_without_consonants_falls_back_to_the_lowercased_issue_key() {
        // Setup
        let free = BTreeSet::new();

        // Execute
        let numbered = Servitor::for_issue(&IssueId::GitHub(112), "Aeiou 2026", &free);
        let keyed = Servitor::for_issue(&IssueId::Linear("VCM-123".to_owned()), "Ai 4 U", &free);

        // Assert
        assert_eq!(numbered.name, "112");
        assert_eq!(keyed.name, "vcm-123");
    }
}
