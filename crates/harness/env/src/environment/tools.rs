//! Builds launch flags that remove built-in tools on harnesses that support stripping them.

use egregore_harness_core::HarnessKind;
use egregore_harness_core::environment::ToolRestrictions;

use super::Word;

/// Returns the launch flags that remove `restrictions` on `harness`, or none when the list is empty or the harness
/// cannot remove tools.
///
/// On claude, `--disallowedTools` with a bare tool name takes the tool out of the model's context, which a
/// `permissions.deny` rule does not. The list is one comma-joined word: the flag is variadic, so separate words could
/// take in the next argument.
pub(super) fn removal_flags(restrictions: &ToolRestrictions, harness: HarnessKind) -> Vec<Word> {
    let removed = restrictions.for_harness(harness);
    let flag = match harness {
        HarnessKind::Claude => "--disallowedTools",
        HarnessKind::Pi => "--exclude-tools",
        HarnessKind::Antigravity => return Vec::new(),
    };
    if removed.is_empty() { Vec::new() } else { vec![Word::plain(flag), Word::Plain(removed.join(","))] }
}

#[cfg(test)]
mod tests {
    use egregore_harness_core::HarnessKind;
    use egregore_harness_core::environment::ToolRestrictions;

    use super::removal_flags;

    #[test]
    fn removal_flags_join_tools_for_claude_and_pi_and_skip_antigravity() {
        // Setup
        let restrictions = ToolRestrictions {
            claude: vec!["Edit".to_owned(), "NotebookEdit".to_owned()],
            pi: vec!["edit".to_owned()],
        };

        // Execute
        let claude = removal_flags(&restrictions, HarnessKind::Claude);
        let pi = removal_flags(&restrictions, HarnessKind::Pi);
        let agy = removal_flags(&restrictions, HarnessKind::Antigravity);
        let empty = removal_flags(&ToolRestrictions::default(), HarnessKind::Claude);

        // Assert
        let resolve = |words: Vec<super::Word>| {
            words.into_iter().map(|w| w.resolve(std::path::Path::new("/env"))).collect::<Vec<_>>()
        };
        assert_eq!(resolve(claude), ["--disallowedTools", "Edit,NotebookEdit"]);
        assert_eq!(resolve(pi), ["--exclude-tools", "edit"]);
        assert!(agy.is_empty());
        assert!(empty.is_empty());
    }
}
