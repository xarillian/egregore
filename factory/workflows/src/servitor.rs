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
