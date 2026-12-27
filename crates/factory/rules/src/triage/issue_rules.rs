//! Deterministic readiness checks for issues prior to classifier evaluation.

use crate::ports::{IssueReadinessState, TrackerIssue};

/// Issue type classification used to separate code tasks from decisions or research.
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
    /// Every type egregore names, as opposed to [`Self::Other`].
    const KNOWN: [Self; 6] = [Self::Feature, Self::Enhancement, Self::Bug, Self::Decision, Self::Docs, Self::Research];

    /// Parses an issue type or label name case-insensitively.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        Self::KNOWN
            .into_iter()
            .find(|known| known.as_str().eq_ignore_ascii_case(name))
            .unwrap_or_else(|| Self::Other(name.to_owned()))
    }

    /// Returns the type named by the first of `labels` that names a known one.
    #[must_use]
    pub fn from_labels(labels: &[String]) -> Option<Self> {
        labels.iter().map(|label| Self::from_name(label)).find(|parsed| !matches!(parsed, Self::Other(_)))
    }

    /// Returns whether this issue type produces decisions or findings instead of implementation PRs.
    const fn is_non_code(&self) -> bool {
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

/// Returns all fixed-rule failure reasons preventing `issue` from passing readiness triage.
#[must_use]
pub fn check_issue(issue: &TrackerIssue) -> Vec<String> {
    let mut reasons = Vec::new();

    if let IssueReadinessState::Other(state_description) = &issue.readiness_state {
        reasons.push(state_description.clone());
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
/// (case-insensitive) and ends at the next Markdown heading, a `<details` tag, or a Linear collapsible line
/// (`+++` or `>>>`, which Linear writes depending on where the description was edited).
#[must_use]
pub fn open_entries(body: &str) -> Vec<&str> {
    let mut entries = Vec::new();
    let mut inside_open = false;
    let mut fence = CodeFence::default();

    for line in body.lines() {
        let trimmed = line.trim();
        let is_code = fence.holds(trimmed);
        if !is_code && let Some(heading_text) = parse_markdown_heading(trimmed) {
            inside_open = is_open_heading(heading_text);
        } else if !is_code && starts_collapsible_block(trimmed) {
            inside_open = false;
        } else if inside_open && !trimmed.is_empty() {
            entries.push(trimmed);
        }
    }

    entries
}

/// Tracks which lines of a Markdown text belong to a fenced code block.
#[derive(Debug, Default)]
pub(crate) struct CodeFence {
    marker: Option<&'static str>,
}

impl CodeFence {
    /// Reads the next line and returns whether it is part of a code block, whose opening and closing fences count too.
    pub(crate) fn holds(&mut self, trimmed_line: &str) -> bool {
        match self.marker {
            Some(marker) => {
                if trimmed_line.starts_with(marker) {
                    self.marker = None;
                }
                true
            }
            None => {
                self.marker = ["```", "~~~"].into_iter().find(|marker| trimmed_line.starts_with(marker));
                self.marker.is_some()
            }
        }
    }
}

/// Returns the text of the ATX heading on `trimmed_line`, without its opening and closing `#` runs, or `None` when
/// the line is no heading or an empty one.
pub(crate) fn parse_markdown_heading(trimmed_line: &str) -> Option<&str> {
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
    starts_with_details || trimmed_line.starts_with("+++") || trimmed_line.starts_with(">>>")
}

#[cfg(test)]
mod tests {
    use super::{IssueType, check_issue, open_entries};
    use crate::ports::{IssueId, IssueReadinessState, TrackerIssue};

    const READY_BODY: &str = "\
# Description

Deny `clippy::exit`.

# Acceptance Criteria

AC1. `cargo xtask clippy` refuses `std::process::exit`.

<details>
<summary>Notes for Agents</summary>

- Add it to `[workspace.lints.clippy]`.

</details>";

    fn snapshot(
        body: Option<&str>,
        readiness_state: IssueReadinessState,
        issue_type: Option<IssueType>,
    ) -> TrackerIssue {
        TrackerIssue {
            id: IssueId::GitHub(1),
            title: "Test issue".to_owned(),
            body: body.map(str::to_owned),
            readiness_state,
            labels: Vec::new(),
            issue_type,
            comments: Vec::new(),
            open_blockers: Vec::new(),
        }
    }

    #[test]
    fn an_issues_type_is_the_first_label_that_names_one() {
        // Setup
        let labels = ["p1", "bug", "Feature"].map(str::to_owned);

        // Execute
        let issue_type = IssueType::from_labels(&labels);
        let untyped = IssueType::from_labels(&labels[..1]);

        // Assert
        assert_eq!((issue_type, untyped), (Some(IssueType::Bug), None));
    }

    #[test]
    fn ready_issue_with_no_open_entries_passes() {
        let issue = snapshot(Some(READY_BODY), IssueReadinessState::ReadyForTriage, Some(IssueType::Enhancement));
        assert!(check_issue(&issue).is_empty());
    }

    #[test]
    fn empty_open_section_before_details_and_plus_passes() {
        let body = READY_BODY.replace("<details>", "## Open\n\n<details>");
        let issue = snapshot(Some(&body), IssueReadinessState::ReadyForTriage, Some(IssueType::Feature));
        assert!(check_issue(&issue).is_empty());

        for linear_body in [
            "## Open\n\n+++ Notes for Agents\n- Open `Cargo.toml`\n+++",
            "## Open\n\n>>> Spec\n- Open `Cargo.toml`\n>>>",
        ] {
            let linear_issue =
                snapshot(Some(linear_body), IssueReadinessState::ReadyForTriage, Some(IssueType::Feature));
            assert!(check_issue(&linear_issue).is_empty(), "{linear_body}");
        }
    }

    #[test]
    fn entries_under_open_are_counted_until_details_or_next_heading() {
        let before_details =
            READY_BODY.replace("<details>", "## Open\n\n* Which lint level.\n* Whether tests may exit.\n\n<details>");
        let issue = snapshot(Some(&before_details), IssueReadinessState::ReadyForTriage, Some(IssueType::Feature));
        assert_eq!(check_issue(&issue), vec!["has 2 entries under Open"]);

        let before_heading = READY_BODY
            .replace("# Acceptance Criteria", "### Open questions ###\n\n* Which lint level.\n\n# Acceptance Criteria");
        let heading_issue =
            snapshot(Some(&before_heading), IssueReadinessState::ReadyForTriage, Some(IssueType::Feature));
        assert_eq!(check_issue(&heading_issue), vec!["has 1 entry under Open"]);
    }

    #[test]
    fn a_comment_in_a_fenced_code_block_is_not_a_heading() {
        // Setup
        let sample = "\n\n~~~sh\n# Open the log file\ntail daemon.log\n~~~\n";
        let ready = format!("{READY_BODY}{sample}");
        let undecided = "## Open\n\n```sh\n# Which of these?\n```\n- Pick one.\n";

        // Execute
        let (none, some) = (open_entries(&ready), open_entries(undecided));

        // Assert
        assert!(none.is_empty(), "{none:?}");
        assert_eq!(some, ["```sh", "# Which of these?", "```", "- Pick one."]);
    }

    #[test]
    fn opened_heading_does_not_count_as_open() {
        let body = format!("{READY_BODY}\n\n## Opened follow-ups\n\n- Issue #12");
        let issue = snapshot(Some(&body), IssueReadinessState::ReadyForTriage, Some(IssueType::Feature));
        assert!(check_issue(&issue).is_empty());
    }

    #[test]
    fn unready_state_and_non_code_issue_types_are_refused() {
        let decision = snapshot(
            Some(READY_BODY),
            IssueReadinessState::Other("is in Todo, not Queued".to_owned()),
            Some(IssueType::Decision),
        );
        assert_eq!(
            check_issue(&decision),
            vec!["is in Todo, not Queued", "has issue type Decision, which does not produce a pull request",]
        );

        let research = snapshot(Some(READY_BODY), IssueReadinessState::ReadyForTriage, Some(IssueType::Research));
        assert_eq!(check_issue(&research), vec!["has issue type Research, which does not produce a pull request"]);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::open_entries;

    /// A heading's text and the non-blank lines under it.
    fn section() -> impl Strategy<Value = (String, Vec<String>)> {
        let heading = prop::sample::select(vec!["Open", "open questions", "OPEN:", "Opened", "Decided", "Reopen"]);
        (heading.prop_map(str::to_owned), prop::collection::vec("[a-z*-][a-z ]{0,10}[a-z?]", 0..4))
    }

    proptest! {
        #[test]
        fn exactly_the_lines_under_open_headings_are_entries(
            sections in prop::collection::vec((1_usize..=6, section()), 0..6),
        ) {
            // Setup
            let body: String = sections
                .iter()
                .map(|(level, (heading, lines))| format!("{} {heading}\n\n{}\n\n", "#".repeat(*level), lines.join("\n")))
                .collect();

            // Execute
            let entries = open_entries(&body);

            // Assert
            let expected: Vec<&str> = sections
                .iter()
                .filter(|(_, (heading, _))| ["Open", "open questions", "OPEN:"].contains(&heading.as_str()))
                .flat_map(|(_, (_, lines))| lines.iter().map(String::as_str))
                .collect();
            prop_assert_eq!(entries, expected);
        }
    }
}
