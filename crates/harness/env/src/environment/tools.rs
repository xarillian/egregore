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
