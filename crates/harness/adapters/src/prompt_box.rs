//! Reads what a person has typed into a harness's prompt box and not sent, from the terminal's screen.

use egregore_harness_core::HarnessKind;

/// How a rule above or below the prompt box starts.
const RULE: &str = "────";

/// Returns the draft in the prompt box of `harness` on `screen`, which is empty when nobody typed anything. Returns
/// `None` when the screen shows no prompt box, as when the harness asks a question in its place.
#[must_use]
pub fn draft_on_screen(harness: HarnessKind, screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let mut rules = lines.iter().enumerate().rev().filter(|(_, line)| line.trim_start().starts_with(RULE));
    let (below, _) = rules.next()?;
    let (above, _) = rules.next()?;
    let typed = lines.get(above + 1..below)?.join("\n");
    let typed = typed.trim();
    let draft = match harness {
        HarnessKind::Claude => typed.strip_prefix('❯')?,
        HarnessKind::Antigravity => typed.strip_prefix('>')?,
        HarnessKind::Pi => typed,
    }
    .trim();
    Some(if is_placeholder(harness, draft) { String::new() } else { draft.to_owned() })
}

/// Returns whether `text` is what `harness` shows in an empty prompt box.
fn is_placeholder(harness: HarnessKind, text: &str) -> bool {
    match harness {
        HarnessKind::Claude => text.starts_with("Try \""),
        HarnessKind::Antigravity => text.starts_with("Auto mode:"),
        HarnessKind::Pi => false,
    }
}

#[cfg(test)]
mod tests {
    use egregore_harness_core::HarnessKind::{self, Antigravity, Claude, Pi};

    use super::draft_on_screen;

    /// Returns a screen that ends with `typed` in a prompt box, as a harness draws it below its last answer.
    fn screen(typed: &str) -> String {
        format!("● Done.\n────────────\nan older box\n────────────\n{typed}\n────────────\n  auto mode on\n")
    }

    #[test]
    fn a_draft_is_what_the_last_prompt_box_holds_without_the_harnesss_own_marker_and_hint() {
        // Setup: the harness, what its box shows, and the draft.
        let cases: [(HarnessKind, &str, &str); 9] = [
            (Claude, "❯\u{a0}", ""),
            (Claude, "❯ Try \"fix lint errors\"", ""),
            (Claude, "❯ look at #12\n  and then #13", "look at #12\n  and then #13"),
            (Antigravity, ">", ""),
            (Antigravity, "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)", ""),
            (Antigravity, "> look at #12", "look at #12"),
            (Pi, "", ""),
            (Pi, "look at #12", "look at #12"),
            (Pi, "> quoted", "> quoted"),
        ];

        for (harness, typed, expected) in cases {
            // Execute
            let draft = draft_on_screen(harness, &screen(typed));

            // Assert
            assert_eq!(draft.as_deref(), Some(expected), "{harness:?}: {typed}");
        }
    }

    #[test]
    fn a_screen_with_a_question_in_place_of_the_prompt_box_has_no_draft_to_read() {
        // Setup
        let question = "────────────\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n";
        let boxed_question = screen("Do you trust the files in this folder?\n❯ 1. Yes");

        // Execute
        let drafts = [question, "", boxed_question.as_str()].map(|screen| draft_on_screen(Claude, screen));

        // Assert
        assert_eq!(drafts, [None, None, None]);
    }
}
