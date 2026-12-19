//! Herdr sub-agent instructions appended to every launched agent environment.

const HERDR_INSTRUCTIONS: &str = include_str!("prompts/herdr_instructions.md");

/// Returns the Herdr instructions, with sub-agent examples that start `program`.
pub(super) fn herdr_instructions(program: &str) -> String {
    HERDR_INSTRUCTIONS.replace("{{program}}", program)
}

#[cfg(test)]
mod tests {
    use super::herdr_instructions;

    #[test]
    fn the_herdr_instructions_address_the_agents_own_terminal_and_start_the_harness() {
        // Setup
        let program = "agy -i";

        // Execute
        let text = herdr_instructions(program);

        // Assert
        assert!(text.contains("hc send $HC_TERMINAL_ID"), "{text}");
        assert!(text.contains("agy -i \""), "{text}");
        assert!(!text.contains("{{"), "{text}");
    }
}
