//! Alignment checks of a spec against its issue description.

/// Acceptance criteria of an issue, those its spec leaves out, and the bullets under `## Decided`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpecCheckReport {
    pub acceptance_criteria: Vec<String>,
    pub missing_criteria: Vec<String>,
    pub decided_items: Vec<String>,
}

/// Finds the acceptance criteria identifiers (`AC<n>[a-z]`) of `issue_body` that `spec` never names, and lists the
/// `## Decided` bullets without checking them.
#[must_use]
pub fn check_spec_alignment(issue_body: &str, spec: &str) -> SpecCheckReport {
    let acceptance_criteria = extract_ac_ids(issue_body);
    let spec = spec.to_ascii_lowercase();
    let missing_criteria =
        acceptance_criteria.iter().filter(|ac| !contains_token(&spec, &ac.to_ascii_lowercase())).cloned().collect();
    let decided_items = extract_decided_items(issue_body);
    SpecCheckReport { acceptance_criteria, missing_criteria, decided_items }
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
    fn a_spec_is_checked_against_the_criteria_and_decided_items_of_its_issue() {
        // Setup
        let issue = "\
## Acceptance Criteria
AC1. Do first thing.
AC1a. Fallback model.
AC2. Do second thing.

## Decided
- Use SQLite.
- Keep it simple.
";

        // Execute
        let report = check_spec_alignment(issue, "Covers AC1 and AC2.");

        // Assert
        assert_eq!(report.acceptance_criteria, ["AC1", "AC1a", "AC2"]);
        assert_eq!(report.missing_criteria, ["AC1a"]);
        assert_eq!(report.decided_items, ["Use SQLite.", "Keep it simple."]);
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
