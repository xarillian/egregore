//! Deterministic readiness checks for GitHub issues prior to classifier evaluation.

use crate::labels::EgregoreLabel;

/// GitHub Issue Type classification used to distinguish code issues from non-code decisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueType {
    Feature,
    Enhancement,
    Bug,
    Decision,
    Docs,
    Research,
    Other(String),
}

impl IssueType {
    /// Parses a GitHub Issue Type name case-insensitively.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        if name.eq_ignore_ascii_case("feature") {
            Self::Feature
        } else if name.eq_ignore_ascii_case("enhancement") {
            Self::Enhancement
        } else if name.eq_ignore_ascii_case("bug") {
            Self::Bug
        } else if name.eq_ignore_ascii_case("decision") {
            Self::Decision
        } else if name.eq_ignore_ascii_case("docs") {
            Self::Docs
        } else if name.eq_ignore_ascii_case("research") {
            Self::Research
        } else {
            Self::Other(name.to_owned())
        }
    }

    /// Returns whether this issue type produces decisions or findings instead of implementation PRs.
    #[must_use]
    pub const fn is_non_code(&self) -> bool {
        matches!(self, Self::Decision | Self::Research)
    }

    /// Returns the display name for this issue type.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Feature => "Feature",
            Self::Enhancement => "Enhancement",
            Self::Bug => "Bug",
            Self::Decision => "Decision",
            Self::Docs => "Docs",
            Self::Research => "Research",
            Self::Other(name) => name.as_str(),
        }
    }
}

/// Minimal GitHub issue snapshot evaluated by fixed readiness rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueSnapshot {
    pub labels: Vec<String>,
    pub issue_type: Option<IssueType>,
    pub body: Option<String>,
}

/// Returns all fixed-rule failure reasons preventing an issue from passing readiness triage.
#[must_use]
pub fn check_issue(issue: &IssueSnapshot) -> Vec<String> {
    let mut reasons = Vec::new();
    let triage_label = EgregoreLabel::Triage.name();

    if !issue.labels.iter().any(|label| label == triage_label) {
        reasons.push(format!("does not carry the `{triage_label}` label"));
    }

    if let Some(issue_type) = &issue.issue_type
        && issue_type.is_non_code()
    {
        reasons.push(format!("has issue type {}, which does not produce a pull request", issue_type.as_str()));
    }

    let entries = open_entries(issue.body.as_deref().unwrap_or(""));
    if !entries.is_empty() {
        let noun = if entries.len() == 1 { "entry" } else { "entries" };
        reasons.push(format!("has {} {noun} under Open", entries.len()));
    }

    reasons
}

/// Returns every non-blank line inside any Markdown `Open` section in `body`.
///
/// An `Open` section begins at a Markdown ATX heading whose first word is `open`
/// (case-insensitive) and ends at the next Markdown heading, a `<details` tag, or `+++`.
#[must_use]
pub fn open_entries(body: &str) -> Vec<&str> {
    let mut entries = Vec::new();
    let mut inside_open = false;

    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(heading_text) = parse_markdown_heading(trimmed) {
            inside_open = is_open_heading(heading_text);
        } else if starts_collapsible_block(trimmed) {
            inside_open = false;
        } else if inside_open && !trimmed.is_empty() {
            entries.push(trimmed);
        }
    }

    entries
}

fn parse_markdown_heading(trimmed_line: &str) -> Option<&str> {
    let without_hashes = trimmed_line.trim_start_matches('#');
    let hash_count = trimmed_line.len().saturating_sub(without_hashes.len());
    if !(1..=6).contains(&hash_count) {
        return None;
    }
    let after_space = without_hashes.strip_prefix(char::is_whitespace)?;
    let heading_text = after_space.trim_end().trim_end_matches('#').trim();
    if heading_text.is_empty() { None } else { Some(heading_text) }
}

fn is_open_heading(heading_text: &str) -> bool {
    heading_text
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .next()
        .is_some_and(|first_word| first_word.eq_ignore_ascii_case("open"))
}

fn starts_collapsible_block(trimmed_line: &str) -> bool {
    let details_prefix = b"<details";
    let starts_with_details = trimmed_line
        .as_bytes()
        .get(..details_prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(details_prefix));
    starts_with_details || trimmed_line.starts_with("+++")
}

#[cfg(test)]
mod tests {
    use super::{IssueSnapshot, IssueType, check_issue};

    const READY_BODY: &str = "\
# Description

Deny `clippy::exit`.

# Acceptance Criteria

AC1. `cargo xtask clippy` refuses `std::process::exit`.

<details>
<summary>Notes for Agents</summary>

- Add it to `[workspace.lints.clippy]`.

</details>";

    fn snapshot(body: Option<&str>, labels: &[&str], issue_type: Option<IssueType>) -> IssueSnapshot {
        IssueSnapshot {
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
            issue_type,
            body: body.map(str::to_owned),
        }
    }

    #[test]
    fn ready_issue_with_triage_label_and_no_open_entries_passes() {
        let issue = snapshot(Some(READY_BODY), &["egregore:triage", "p2"], Some(IssueType::Enhancement));
        assert!(check_issue(&issue).is_empty());
    }

    #[test]
    fn empty_open_section_before_details_passes() {
        let body = READY_BODY.replace("<details>", "## Open\n\n<details>");
        let issue = snapshot(Some(&body), &["egregore:triage"], Some(IssueType::Feature));
        assert!(check_issue(&issue).is_empty());
    }

    #[test]
    fn word_open_inside_notes_for_agents_passes() {
        let body = READY_BODY.replace("- Add it", "- Open `Cargo.toml` and add it");
        let issue = snapshot(Some(&body), &["egregore:triage"], Some(IssueType::Feature));
        assert!(check_issue(&issue).is_empty());
    }

    #[test]
    fn issue_without_body_passes_fixed_rules() {
        let issue = snapshot(None, &["egregore:triage"], None);
        assert!(check_issue(&issue).is_empty());
    }

    #[test]
    fn entries_under_open_are_counted_until_details_or_next_heading() {
        let before_details =
            READY_BODY.replace("<details>", "## Open\n\n* Which lint level.\n* Whether tests may exit.\n\n<details>");
        let issue = snapshot(Some(&before_details), &["egregore:triage"], Some(IssueType::Feature));
        assert_eq!(check_issue(&issue), vec!["has 2 entries under Open"]);

        let before_heading = READY_BODY
            .replace("# Acceptance Criteria", "### Open questions ###\n\n* Which lint level.\n\n# Acceptance Criteria");
        let heading_issue = snapshot(Some(&before_heading), &["egregore:triage"], Some(IssueType::Feature));
        assert_eq!(check_issue(&heading_issue), vec!["has 1 entry under Open"]);
    }

    #[test]
    fn opened_heading_does_not_count_as_open() {
        let body = format!("{READY_BODY}\n\n## Opened follow-ups\n\n- Issue #12");
        let issue = snapshot(Some(&body), &["egregore:triage"], Some(IssueType::Feature));
        assert!(check_issue(&issue).is_empty());
    }

    #[test]
    fn missing_triage_label_and_non_code_issue_types_are_refused() {
        let decision = snapshot(Some(READY_BODY), &[], Some(IssueType::Decision));
        assert_eq!(
            check_issue(&decision),
            vec![
                "does not carry the `egregore:triage` label",
                "has issue type Decision, which does not produce a pull request",
            ]
        );

        let research = snapshot(Some(READY_BODY), &["egregore:triage"], Some(IssueType::Research));
        assert_eq!(check_issue(&research), vec!["has issue type Research, which does not produce a pull request"]);
    }
}
