//! The spec section a spec agent writes at the bottom of an issue description, in the tracker's collapsible syntax.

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

fn append(description: &str, section: &str) -> String {
    let body = description.trim_end();
    if body.is_empty() { section.to_owned() } else { format!("{body}\n\n{section}") }
}

#[cfg(test)]
mod tests {
    use super::{Collapsible, with_spec};
    use crate::triage::issue_rules::open_entries;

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
}
