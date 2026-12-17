//! The built-in tools a role loses, on the harnesses that can remove them.
//!
//! The spec agent writes a spec, not code, so it loses the tools that change a file in place. It keeps `Write` and
//! the shell, which write the spec file and run `egregore spec submit`. agy has no verified way to remove a tool, so
//! it gets none.

use egregore_domain::daemon::roles::Role;

use super::{Harness, Word};

/// Returns the built-in tools `role` does not get on `harness`, as the harness names them.
const fn removed_tools(role: Role, harness: Harness) -> &'static [&'static str] {
    match (role, harness) {
        (Role::Spec, Harness::Claude) => &["Edit", "NotebookEdit"],
        (Role::Spec, Harness::Pi) => &["edit"],
        (Role::Spec, Harness::Antigravity) | (Role::Implementation | Role::Demiurge, _) => &[],
    }
}

/// Returns the launch flags that remove the tools `role` does not get on `harness`, or none when it keeps them all.
///
/// On claude, `--disallowedTools` with a bare tool name takes the tool out of the model's context, which a
/// `permissions.deny` rule does not. The list is one comma-joined word: the flag is variadic, so separate words could
/// take in the next argument.
pub(super) fn removal_flags(role: Role, harness: Harness) -> Vec<Word> {
    let removed = removed_tools(role, harness);
    let flag = match harness {
        Harness::Claude => "--disallowedTools",
        Harness::Pi => "--exclude-tools",
        Harness::Antigravity => return Vec::new(),
    };
    if removed.is_empty() { Vec::new() } else { vec![Word::plain(flag), Word::Plain(removed.join(","))] }
}

#[cfg(test)]
mod tests {
    use egregore_domain::daemon::roles::Role;

    use super::removed_tools;
    use crate::environment::Harness;

    #[test]
    fn only_the_spec_role_loses_tools_and_only_on_claude_and_pi() {
        // Setup
        let expected: [(Role, Harness, &[&str]); 9] = [
            (Role::Spec, Harness::Claude, &["Edit", "NotebookEdit"]),
            (Role::Spec, Harness::Pi, &["edit"]),
            (Role::Spec, Harness::Antigravity, &[]),
            (Role::Implementation, Harness::Claude, &[]),
            (Role::Implementation, Harness::Pi, &[]),
            (Role::Implementation, Harness::Antigravity, &[]),
            (Role::Demiurge, Harness::Claude, &[]),
            (Role::Demiurge, Harness::Pi, &[]),
            (Role::Demiurge, Harness::Antigravity, &[]),
        ];

        for (role, harness, tools) in expected {
            // Execute
            let removed = removed_tools(role, harness);

            // Assert
            assert_eq!(removed, tools, "{} on {harness:?}", role.as_str());
        }
    }
}
