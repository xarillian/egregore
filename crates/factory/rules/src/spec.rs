//! Alignment checks of a spec against its issue description.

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

/// Acceptance criteria of an issue, those its spec leaves out, and the bullets under `## Decided`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpecCheckReport {
    pub acceptance_criteria: Vec<String>,
    pub missing_criteria: Vec<String>,
    pub decided_items: Vec<String>,
}

/// Finds the acceptance criteria identifiers (`AC<n>[a-z]`) of `issue_body` that `spec` never names, and lists the
/// `## Decided` bullets without checking them. Ignores a spec section inside `issue_body`.
#[must_use]
pub fn check_spec_alignment(issue_body: &str, spec: &str) -> SpecCheckReport {
    let body_without_spec = strip_spec_section(issue_body);
    let acceptance_criteria = extract_ac_ids(&body_without_spec);
    let spec = spec.to_ascii_lowercase();
    let missing_criteria =
        acceptance_criteria.iter().filter(|ac| !contains_token(&spec, &ac.to_ascii_lowercase())).cloned().collect();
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

/// Returns whether `token`, an alphanumeric word, stands as a whole word in `haystack`. Overlapping matches need not be
/// tried: one starts inside an earlier match, right after an alphanumeric byte of it, so it is never a whole word.
fn contains_token(haystack: &str, token: &str) -> bool {
    let alphanumeric_at = |index: Option<usize>| {
        index.and_then(|index| haystack.as_bytes().get(index)).is_some_and(u8::is_ascii_alphanumeric)
    };
    haystack
        .match_indices(token)
        .any(|(start, _)| !alphanumeric_at(start.checked_sub(1)) && !alphanumeric_at(Some(start + token.len())))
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
    use super::check_spec_alignment;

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

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::check_spec_alignment;

    proptest! {
        #[test]
        fn the_missing_criteria_are_exactly_those_the_spec_leaves_out(
            criteria in prop::collection::btree_map("AC[1-9][0-9]?[a-c]?", any::<bool>(), 0..8),
        ) {
            // Setup
            let body: String = criteria.keys().map(|id| format!("{id}. Do it.\n")).collect();
            let named = |named: bool| criteria.iter().filter(move |(_, in_spec)| **in_spec == named).map(|(id, _)| id.clone());
            let spec = named(true).collect::<Vec<_>>().join(", ");

            // Execute
            let report = check_spec_alignment(&body, &spec);

            // Assert
            prop_assert_eq!(report.acceptance_criteria, criteria.keys().cloned().collect::<Vec<_>>());
            prop_assert_eq!(report.missing_criteria, named(false).collect::<Vec<_>>());
        }
    }
}
