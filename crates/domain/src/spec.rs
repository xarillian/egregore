//! Worktree spec file names, worktree path resolution, and alignment checks against issue descriptions.

use std::path::{Path, PathBuf};

use crate::ports::IssueId;

const SPEC_FILE_EXTENSION: &str = ".md";
const SPEC_FILE_SLUG_CHARS: usize = 60;

/// Returns the path of `issue`'s managed worktree under `main_checkout`.
#[must_use]
pub fn issue_worktree(main_checkout: &Path, issue: &IssueId) -> PathBuf {
    main_checkout.join(".agents").join("worktrees").join(issue.worktree_slug())
}

/// Names the file holding `issue`'s spec: `<date>-<issue key>-<slug of title>.md`, all lowercase, such as
/// `2026-12-10-vcm-435-count-a-texts-characters.md`. `date` is `YYYY-MM-DD`.
#[must_use]
pub fn spec_file_name(date: &str, issue: &IssueId, title: &str) -> String {
    let key = issue.worktree_slug();
    match slug(title) {
        slug if slug.is_empty() => format!("{date}-{key}{SPEC_FILE_EXTENSION}"),
        slug => format!("{date}-{key}-{slug}{SPEC_FILE_EXTENSION}"),
    }
}

/// Returns whether `file_name` is a spec file of `issue`, whatever date and title slug it was named with.
#[must_use]
pub fn is_spec_file_of(file_name: &str, issue: &IssueId) -> bool {
    let Some(stem) = file_name.strip_suffix(SPEC_FILE_EXTENSION) else {
        return false;
    };
    let after_date = stem.get(..10).filter(|date| is_iso_date(date)).and_then(|_| stem.get(10..)?.strip_prefix('-'));
    after_date
        .and_then(|rest| rest.strip_prefix(issue.worktree_slug().as_str()))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

fn is_iso_date(text: &str) -> bool {
    text.bytes()
        .enumerate()
        .all(|(index, byte)| if matches!(index, 4 | 7) { byte == b'-' } else { byte.is_ascii_digit() })
}

/// Lowercases `title` into hyphen-joined ASCII words, cut at a word boundary to keep file names short. An apostrophe
/// joins its word, so "text's" becomes `texts`.
fn slug(title: &str) -> String {
    let words: Vec<String> = title
        .replace(['\'', '\u{2019}'], "")
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let mut slug = String::new();
    for word in words {
        let joined = if slug.is_empty() { word.len() } else { slug.len() + 1 + word.len() };
        if joined > SPEC_FILE_SLUG_CHARS && !slug.is_empty() {
            break;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&word);
    }
    slug.truncate(SPEC_FILE_SLUG_CHARS);
    slug
}

/// Marks where a legacy spec section starts inside a `<details>` block.
const SPEC_START: &str = "<!-- egregore:spec -->";
const SPEC_END: &str = "<!-- /egregore:spec -->";
/// Linear writes a collapsible section as `+++` through its API and as `>>>` through some of its other surfaces, so a
/// legacy spec section may appear in either form.
const LINEAR_FENCES: [&str; 2] = ["+++", ">>>"];

/// Finds the last `+++ Spec` (or `>>> Spec`) line and the line closing it with the same fence.
fn linear_section(lines: &[&str]) -> Option<(usize, usize)> {
    let (opening, fence) = lines.iter().enumerate().rev().find_map(|(index, line)| {
        let fence =
            LINEAR_FENCES.into_iter().find(|fence| line.trim().strip_prefix(fence).map(str::trim) == Some("Spec"))?;
        Some((index, fence))
    })?;
    let closing = lines.iter().skip(opening + 1).position(|line| line.trim() == fence)? + opening + 1;
    Some((opening, closing))
}

/// Result of checking a spec against the issue's acceptance criteria and `## Decided` section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpecCheckReport {
    pub acceptance_criteria: Vec<String>,
    pub missing_criteria: Vec<String>,
    pub decided_items: Vec<String>,
}

/// Checks `spec` against the acceptance criteria identifiers (`AC<n>[a-z]`) and `## Decided` bullets in
/// `issue_body` (excluding the spec section itself).
#[must_use]
pub fn check_spec_alignment(issue_body: &str, spec: &str) -> SpecCheckReport {
    let body_without_spec = strip_spec_section(issue_body);
    let acceptance_criteria = extract_ac_ids(&body_without_spec);
    let missing_criteria = acceptance_criteria.iter().filter(|ac| !contains_token_ci(spec, ac)).cloned().collect();
    let decided_items = extract_decided_items(&body_without_spec);
    SpecCheckReport { acceptance_criteria, missing_criteria, decided_items }
}

fn strip_spec_section(description: &str) -> String {
    if let Some((before, rest)) = description.rsplit_once("<details><summary>Spec</summary>")
        && let Some((_, after)) = rest.split_once("</details>")
    {
        return format!("{before}\n{after}");
    }
    if let Some((before, rest)) = description.rsplit_once(SPEC_START)
        && let Some((_, after)) = rest.split_once(SPEC_END)
    {
        return format!("{before}\n{after}");
    }
    let lines: Vec<&str> = description.split_inclusive('\n').collect();
    if let Some((opening, closing)) = linear_section(&lines) {
        let before: String = lines.iter().take(opening).copied().collect();
        let after: String = lines.iter().skip(closing + 1).copied().collect();
        return format!("{before}\n{after}");
    }
    description.to_owned()
}

fn extract_ac_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let at_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if at_boundary && bytes.get(i..i + 2) == Some(b"AC") {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 2 {
                if j < bytes.len() && bytes[j].is_ascii_lowercase() {
                    j += 1;
                }
                let end_boundary = j == bytes.len() || !bytes[j].is_ascii_alphanumeric();
                if end_boundary && let Some(id) = text.get(i..j) {
                    let owned = id.to_owned();
                    if !ids.contains(&owned) {
                        ids.push(owned);
                    }
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }
    ids
}

fn contains_token_ci(haystack: &str, token: &str) -> bool {
    let hay_lower = haystack.to_ascii_lowercase();
    let tok_lower = token.to_ascii_lowercase();
    let hbytes = hay_lower.as_bytes();
    let tlen = tok_lower.len();
    let mut offset = 0usize;
    while let Some(pos) = hay_lower.get(offset..).and_then(|slice| slice.find(&tok_lower)) {
        let start = offset + pos;
        let end = start + tlen;
        let left_ok = start == 0 || !hbytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == hbytes.len() || !hbytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn extract_decided_items(text: &str) -> Vec<String> {
    let mut in_decided = false;
    let mut items = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") {
            in_decided = trimmed.eq_ignore_ascii_case("## Decided");
            continue;
        }
        if !in_decided {
            continue;
        }
        if let Some(item) =
            trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")).or_else(|| trimmed.strip_prefix("• "))
        {
            let clean = item.trim();
            if !clean.is_empty() {
                items.push(clean.to_owned());
            }
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{check_spec_alignment, is_spec_file_of, issue_worktree, spec_file_name};
    use crate::ports::IssueId;

    #[test]
    fn issue_worktree_resolves_under_agents_worktrees_by_slug() {
        // Setup
        let main = Path::new("/repo");

        // Execute
        let github = issue_worktree(main, &IssueId::GitHub(42));
        let linear = issue_worktree(main, &IssueId::Linear("ENG-7".to_owned()));

        // Assert
        assert_eq!(github, PathBuf::from("/repo/.agents/worktrees/issue-42"));
        assert_eq!(linear, PathBuf::from("/repo/.agents/worktrees/eng-7"));
    }

    #[test]
    fn a_spec_file_is_named_by_date_lowercased_issue_key_and_title_slug() {
        // Setup
        let linear = IssueId::Linear("VCM-435".to_owned());
        let github = IssueId::GitHub(21);

        // Execute
        let linear_name = spec_file_name("2026-12-10", &linear, "Count a text's characters");
        let github_name = spec_file_name("2026-12-10", &github, "Add: a flag!");
        let fallback_name = spec_file_name("2026-12-10", &github, "???");

        // Assert
        assert_eq!(linear_name, "2026-12-10-vcm-435-count-a-texts-characters.md");
        assert_eq!(github_name, "2026-12-10-issue-21-add-a-flag.md");
        assert_eq!(fallback_name, "2026-12-10-issue-21.md");
    }

    #[test]
    fn a_long_title_is_cut_at_a_word_boundary() {
        // Setup
        let title = "word ".repeat(30);

        // Execute
        let name = spec_file_name("2026-12-10", &IssueId::GitHub(1), &title);

        // Assert
        assert!(name.len() <= "2026-12-10-issue-1-.md".len() + 60, "{name}");
        assert!(name.ends_with("-word.md"), "{name}");
    }

    #[test]
    fn a_spec_file_belongs_to_the_issue_named_in_it_whatever_its_date_and_slug() {
        // Setup
        let issue = IssueId::GitHub(2);

        // Execute / Assert
        assert!(is_spec_file_of("2026-12-10-issue-2-add-a-flag.md", &issue));
        assert!(is_spec_file_of("2026-11-01-issue-2.md", &issue));
        assert!(!is_spec_file_of("2026-12-10-issue-21-add-a-flag.md", &issue), "issue 21 is another issue");
        assert!(!is_spec_file_of("2026-12-10-issue-2-add-a-flag.txt", &issue));
        assert!(!is_spec_file_of("notes-issue-2-add-a-flag.md", &issue));
    }

    #[test]
    fn check_spec_alignment_finds_missing_ac_ids_and_ignores_legacy_spec_blocks() {
        // Setup
        let details_body = "\
## Acceptance Criteria
AC1. Do first thing.
AC1a. Fallback model.
AC2. Do second thing.

## Decided
- Use SQLite.
- Keep it simple.

<details><summary>Spec</summary>

<!-- egregore:spec -->

Covers AC99.

## Decided
- Ignore legacy decided item.

<!-- /egregore:spec -->

</details>
";
        let linear_body = "\
## Acceptance Criteria
AC1. Do first thing.

+++ Spec

AC88.

## Decided
- Ignore linear legacy decided item.

+++
";
        let spec = "Covers AC1 and AC2.";

        // Execute
        let details_report = check_spec_alignment(details_body, spec);
        let linear_report = check_spec_alignment(linear_body, spec);

        // Assert
        assert_eq!(details_report.acceptance_criteria, vec!["AC1", "AC1a", "AC2"]);
        assert_eq!(details_report.missing_criteria, vec!["AC1a"]);
        assert_eq!(details_report.decided_items, vec!["Use SQLite.", "Keep it simple."]);
        assert_eq!(linear_report.acceptance_criteria, vec!["AC1"]);
        assert!(linear_report.missing_criteria.is_empty());
        assert!(linear_report.decided_items.is_empty());
    }
}
