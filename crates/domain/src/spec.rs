//! The spec section a spec agent writes at the bottom of an issue description, in the tracker's collapsible syntax, and
//! the names of the Markdown files a spec lands in when a project keeps its specs there.

use crate::ports::IssueId;

const SPEC_FILE_EXTENSION: &str = ".md";
const SPEC_FILE_SLUG_CHARS: usize = 60;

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

/// Collapsible block syntax an issue tracker renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Collapsible {
    /// `<details><summary>` blocks, as GitHub and GitLab render them.
    Details,
    /// `+++ Title` blocks, as Linear renders them.
    Linear,
}

/// Marks where the spec text starts inside a `<details>` section, so a rewrite never mistakes a `<details>` block the
/// spec itself holds for the section's end.
const SPEC_START: &str = "<!-- egregore:spec -->";
const SPEC_END: &str = "<!-- /egregore:spec -->";
const LINEAR_OPENING: &str = "+++ Spec";
const LINEAR_CLOSING: &str = "+++";
/// Linear writes a collapsible section as `+++` through its API and as `>>>` through some of its other surfaces, so a
/// spec section a maintainer edited elsewhere may come back in either form.
const LINEAR_FENCES: [&str; 2] = ["+++", ">>>"];

/// Returns `description` with its spec section holding `spec`: the existing section rewritten in place, or a new
/// section appended at the bottom. Everything outside the section stays as it was.
#[must_use]
pub fn with_spec(description: &str, spec: &str, syntax: Collapsible) -> String {
    let spec = spec.trim();
    match syntax {
        Collapsible::Details => with_details_spec(description, spec),
        Collapsible::Linear => with_linear_spec(description, spec),
    }
}

fn with_details_spec(description: &str, spec: &str) -> String {
    let inner = format!("{SPEC_START}\n\n{spec}\n\n{SPEC_END}");
    let existing = description
        .rsplit_once(SPEC_START)
        .and_then(|(before, rest)| rest.split_once(SPEC_END).map(|(_, after)| (before, after)));
    match existing {
        Some((before, after)) => format!("{before}{inner}{after}"),
        None => append(description, &format!("<details><summary>Spec</summary>\n\n{inner}\n\n</details>\n")),
    }
}

fn with_linear_spec(description: &str, spec: &str) -> String {
    let head = format!("{LINEAR_OPENING}\n\n{spec}\n\n");
    let lines: Vec<&str> = description.split_inclusive('\n').collect();
    let Some((opening, closing)) = linear_section(&lines) else {
        return append(description, &format!("{head}{LINEAR_CLOSING}\n"));
    };
    let before: String = lines.iter().take(opening).copied().collect();
    let line_break = lines.get(closing).filter(|line| line.ends_with('\n')).map_or("", |_| "\n");
    let after: String = lines.iter().skip(closing + 1).copied().collect();
    format!("{before}{head}{LINEAR_CLOSING}{line_break}{after}")
}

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

/// Extracts the trimmed spec body from `description`, if a spec section is present.
#[must_use]
pub fn extract_spec(description: &str) -> Option<String> {
    if let Some((_, rest)) = description.rsplit_once(SPEC_START)
        && let Some((body, _)) = rest.split_once(SPEC_END)
    {
        let trimmed = body.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    let lines: Vec<&str> = description.split_inclusive('\n').collect();
    let (opening, closing) = linear_section(&lines)?;
    let body: String = lines[opening + 1..closing].concat();
    let trimmed = body.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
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

fn append(description: &str, section: &str) -> String {
    let body = description.trim_end();
    if body.is_empty() { section.to_owned() } else { format!("{body}\n\n{section}") }
}

#[cfg(test)]
mod tests {
    use super::{Collapsible, check_spec_alignment, extract_spec, is_spec_file_of, spec_file_name, with_spec};
    use crate::ports::IssueId;
    use crate::triage::issue_rules::open_entries;

    #[test]
    fn a_spec_file_is_named_by_date_lowercased_issue_key_and_title_slug() {
        let linear = IssueId::Linear("VCM-435".to_owned());

        assert_eq!(
            spec_file_name("2026-12-10", &linear, "Count a text's characters"),
            "2026-12-10-vcm-435-count-a-texts-characters.md"
        );
        assert_eq!(
            spec_file_name("2026-12-10", &IssueId::GitHub(21), "Add: a flag!"),
            "2026-12-10-issue-21-add-a-flag.md"
        );
        assert_eq!(spec_file_name("2026-12-10", &IssueId::GitHub(21), "???"), "2026-12-10-issue-21.md");
    }

    #[test]
    fn a_long_title_is_cut_at_a_word_boundary() {
        let title = "word ".repeat(30);

        let name = spec_file_name("2026-12-10", &IssueId::GitHub(1), &title);

        assert!(name.len() <= "2026-12-10-issue-1-.md".len() + 60, "{name}");
        assert!(name.ends_with("-word.md"), "{name}");
    }

    #[test]
    fn a_spec_file_belongs_to_the_issue_named_in_it_whatever_its_date_and_slug() {
        let issue = IssueId::GitHub(2);

        assert!(is_spec_file_of("2026-12-10-issue-2-add-a-flag.md", &issue));
        assert!(is_spec_file_of("2026-11-01-issue-2.md", &issue));
        assert!(!is_spec_file_of("2026-12-10-issue-21-add-a-flag.md", &issue), "issue 21 is another issue");
        assert!(!is_spec_file_of("2026-12-10-issue-2-add-a-flag.txt", &issue));
        assert!(!is_spec_file_of("notes-issue-2-add-a-flag.md", &issue));
    }

    const DESCRIPTION: &str = "# Description\n\nAdd a flag.\n\n## Open\n";

    #[test]
    fn a_first_spec_lands_in_a_collapsed_details_section_at_the_bottom() {
        let specced = with_spec(DESCRIPTION, "1. Change `config.rs`.\n", Collapsible::Details);

        assert_eq!(
            specced,
            "# Description\n\nAdd a flag.\n\n## Open\n\n<details><summary>Spec</summary>\n\n<!-- egregore:spec -->\n\n1. \
             Change `config.rs`.\n\n<!-- /egregore:spec -->\n\n</details>\n"
        );
        assert!(open_entries(&specced).is_empty(), "issue triage reads no open question in the spec");
    }

    #[test]
    fn a_second_spec_replaces_the_first_and_keeps_text_on_both_sides() {
        let first = with_spec(DESCRIPTION, "Old plan with <details>nested</details>.", Collapsible::Details);
        let edited = format!("{first}\nA note the maintainer added after the spec.\n");

        let second = with_spec(&edited, "New plan.", Collapsible::Details);

        assert_eq!(second.matches("<summary>Spec</summary>").count(), 1, "{second}");
        assert!(!second.contains("Old plan"), "{second}");
        assert!(second.contains("<!-- egregore:spec -->\n\nNew plan.\n\n<!-- /egregore:spec -->"), "{second}");
        assert!(second.starts_with(DESCRIPTION.trim_end()), "{second}");
        assert!(second.ends_with("</details>\n\nA note the maintainer added after the spec.\n"), "{second}");
    }

    #[test]
    fn linear_gets_a_plus_block_that_a_second_spec_rewrites_in_place() {
        let first = with_spec("Bounded work.", "Old plan.", Collapsible::Linear);
        assert_eq!(first, "Bounded work.\n\n+++ Spec\n\nOld plan.\n\n+++\n");
        let open = with_spec("## Open\n", "Old plan.", Collapsible::Linear);
        assert!(open_entries(&open).is_empty(), "issue triage stops at +++");

        let edited = format!("+++ Notes\nKeep me.\n+++\n\n{first}Trailing line.");
        let second = with_spec(&edited, "New plan.", Collapsible::Linear);

        assert_eq!(second, "+++ Notes\nKeep me.\n+++\n\nBounded work.\n\n+++ Spec\n\nNew plan.\n\n+++\nTrailing line.");
    }

    #[test]
    fn a_spec_section_linear_stored_with_angle_fences_is_rewritten_in_place() {
        let stored = "Bounded work.\n\n>>> Spec\n\nOld plan.\n\n>>>\nTrailing line.";

        let rewritten = with_spec(stored, "New plan.", Collapsible::Linear);

        assert_eq!(rewritten, "Bounded work.\n\n+++ Spec\n\nNew plan.\n\n+++\nTrailing line.");
    }

    #[test]
    fn an_empty_description_holds_only_the_spec_section() {
        assert_eq!(with_spec("  \n", "Plan.", Collapsible::Linear), "+++ Spec\n\nPlan.\n\n+++\n");
    }

    #[test]
    fn extracts_spec_from_details_and_linear_sections() {
        let details = with_spec("Issue body", "1. Step one.", Collapsible::Details);
        assert_eq!(extract_spec(&details).as_deref(), Some("1. Step one."));

        let linear = with_spec("Issue body", "2. Step two.", Collapsible::Linear);
        assert_eq!(extract_spec(&linear).as_deref(), Some("2. Step two."));

        assert_eq!(extract_spec("No spec here"), None);
    }

    #[test]
    fn check_spec_alignment_finds_missing_ac_ids_and_decided_bullets() {
        let body = "\
## Acceptance Criteria
AC1. Do first thing.
AC1a. Fallback model.
AC2. Do second thing.

## Decided
- Use SQLite.
- Keep it simple.
";
        let full_body = with_spec(body, "Covers AC1 and AC2.", Collapsible::Details);
        let spec = extract_spec(&full_body).expect("spec");
        let report = check_spec_alignment(&full_body, &spec);
        assert_eq!(report.acceptance_criteria, vec!["AC1", "AC1a", "AC2"]);
        assert_eq!(report.missing_criteria, vec!["AC1a"]);
        assert_eq!(report.decided_items, vec!["Use SQLite.", "Keep it simple."]);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::{Collapsible, extract_spec, with_spec};

    /// Text that can hold neither a spec marker nor a `+++` or `>>>` fence line.
    fn plain_text() -> impl Strategy<Value = String> {
        "[a-zA-Z0-9 #.\n-]{0,120}"
    }

    fn spec_text() -> impl Strategy<Value = String> {
        "[ \n]{0,3}[a-z][a-zA-Z0-9 #.\n-]{0,120}"
    }

    fn syntax() -> impl Strategy<Value = Collapsible> {
        prop_oneof![Just(Collapsible::Details), Just(Collapsible::Linear)]
    }

    proptest! {
        #[test]
        fn extract_spec_reads_back_the_trimmed_spec_with_spec_wrote(
            description in plain_text(),
            spec in spec_text(),
            syntax in syntax(),
        ) {
            let specced = with_spec(&description, &spec, syntax);

            prop_assert_eq!(extract_spec(&specced), Some(spec.trim().to_owned()));
        }

        #[test]
        fn a_second_spec_replaces_the_first_instead_of_adding_a_section(
            description in plain_text(),
            first in spec_text(),
            second in spec_text(),
            syntax in syntax(),
        ) {
            let rewritten = with_spec(&with_spec(&description, &first, syntax), &second, syntax);

            prop_assert_eq!(rewritten, with_spec(&description, &second, syntax));
        }

        #[test]
        fn the_description_before_the_spec_section_survives(
            description in plain_text(),
            spec in spec_text(),
            syntax in syntax(),
        ) {
            let specced = with_spec(&description, &spec, syntax);

            prop_assert!(specced.starts_with(description.trim_end()), "{specced:?}");
        }
    }
}
