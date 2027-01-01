//! Session roles read from the kickoff prompt that opens a transcript.

/// Role of a session the daemon did not launch, or whose first message names no known launch.
pub const OTHER: &str = "other";

/// Agent of an [`OTHER`] session that egregore started.
pub const BESPOKE: &str = "bespoke";

/// Agent of every other [`OTHER`] session. That includes a session whose origin the log does not know, because egregore
/// marks the ones it starts.
pub const OUTSIDE: &str = "outside";

/// Role of the factory aeon.
pub const AEON: &str = "aeon";

/// Role of an implementing agent.
pub const IMPLEMENT: &str = "implement";

/// What precedes the archon's name in the role of an archon's session.
const ARCHON_PREFIX: &str = "archon:";

/// Wrapper Antigravity puts around user input.
const USER_REQUEST_TAG: &str = "<USER_REQUEST>";

/// Heading that opens the aeon prompt. Older Antigravity and Pi sessions hold it inside their first message.
const AEON_HEADING: &str = "# Egregore Aeon";

/// Previous heading kept for recognizing older demiurge transcripts.
const LEGACY_DEMIURGE_HEADING: &str = "# Egregore Demiurge";

/// First-line prefixes of the daemon's launch prompts (`crates/factory/workflows/src/prompts/`) and their roles.
const KICKOFF_ROLES: [(&str, &str); 8] = [
    ("# Spec ", "spec"),
    ("# Implement ", IMPLEMENT),
    ("# Review ", "reviewer"),
    ("# Repair Failed CI", "ci-repair"),
    ("# Answer Review Triage", "ci-repair"),
    ("# Continue the Repair", "ci-repair"),
    ("# Resolve Conflicts", "conflict-repair"),
    ("# Answer comments on", "comment-handover"),
];

/// Returns the role of a session that belongs to the archon `name`.
#[must_use]
pub fn archon_role(name: &str) -> String {
    format!("{ARCHON_PREFIX}{name}")
}

/// Returns the archon that `role` names, or `None` for any other role.
#[must_use]
pub fn archon_of(role: &str) -> Option<&str> {
    role.strip_prefix(ARCHON_PREFIX)
}

/// Returns the role named by a session's first user message, after a leading `<USER_REQUEST>` wrapper.
///
/// The first line selects a launch role. Otherwise a line `# Egregore Aeon` (or legacy `# Egregore Demiurge`)
/// anywhere in the text selects `aeon`, and any other text is `other`.
#[must_use]
pub fn role_of(first_user_text: &str) -> &'static str {
    let text = first_user_text.trim_start();
    let text = text.strip_prefix(USER_REQUEST_TAG).map_or(text, str::trim_start);
    let first_line = text.lines().next().unwrap_or("");
    if let Some((_, role)) = KICKOFF_ROLES.iter().find(|(prefix, _)| first_line.starts_with(prefix)) {
        return role;
    }
    if text.lines().any(|line| matches!(line.trim_end(), AEON_HEADING | LEGACY_DEMIURGE_HEADING)) {
        return AEON;
    }
    OTHER
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_of_maps_each_kickoff_heading() {
        // Setup
        let prompts = [
            "# Spec 415 (x/y)\n\nbody",
            "# Implement #415 (x/y)\n",
            "# Review #415 (x/y)\n",
            "# Repair Failed CI on PR #1 (x/y)",
            "# Answer Review Triage on PR #1 (x/y)",
            "# Continue the Repair of PR #1 (x/y)",
            "# Resolve Conflicts on PR #2 (x/y)",
            "# Answer comments on PR #3 (x/y)",
        ];

        // Execute
        let roles: Vec<&str> = prompts.iter().map(|p| role_of(p)).collect();

        // Assert
        assert_eq!(
            roles,
            [
                "spec",
                "implement",
                "reviewer",
                "ci-repair",
                "ci-repair",
                "ci-repair",
                "conflict-repair",
                "comment-handover"
            ]
        );
    }

    #[test]
    fn role_of_strips_user_request_wrapper_and_blank_lines() {
        // Setup
        let wrapped = "<USER_REQUEST>\n# Spec 415 (x/y)\n</USER_REQUEST>";
        let padded = "\n\n  # Implement 415 (x/y)";

        // Execute
        let roles = (role_of(wrapped), role_of(padded));

        // Assert
        assert_eq!(roles, ("spec", "implement"));
    }

    #[test]
    fn role_of_ignores_a_user_request_wrapper_quoted_later() {
        // Setup
        let text = "# Implement 415 (x/y)\n\nThe wrapper looks like <USER_REQUEST>\nfoo\n</USER_REQUEST>.";

        // Execute
        let role = role_of(text);

        // Assert
        assert_eq!(role, "implement");
    }

    #[test]
    fn role_of_returns_other_for_unknown_text() {
        // Setup
        let text = "Check latency\n# Implement later";

        // Execute
        let role = role_of(text);

        // Assert
        assert_eq!(role, OTHER);
    }

    #[test]
    fn role_of_finds_aeon_and_legacy_demiurge_headings_after_other_text() {
        // Setup
        let aeon = "Wait for the operator.\n\n# Egregore Aeon\n\nYou are the factory aeon.";
        let legacy = "Wait for the operator.\n\n# Egregore Demiurge\n\nYou are the factory demiurge.";

        // Execute
        let roles = (role_of(aeon), role_of(legacy));

        // Assert
        assert_eq!(roles, (AEON, AEON));
    }
}
