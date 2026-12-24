//! Instructions Egregore gives a session about its environment: how to start Herdr sub-agents, and when to record a snag.

use egregore_harness_core::HarnessKind;

const HERDR_INSTRUCTIONS: &str = include_str!("prompts/herdr_instructions.md");
/// The text that asks a session to judge whether a failed tool call is a snag.
pub const MENDING_NUDGE: &str = include_str!("prompts/mending_nudge.md");

/// Returns the Herdr instructions, with sub-agent examples that start `harness`.
#[must_use]
pub fn herdr_instructions(harness: HarnessKind) -> String {
    let (program, program_with_model) = match harness {
        HarnessKind::Claude => {
            ("claude", "claude --model <fable|opus|sonnet|haiku> --effort <low|medium|high|xhigh|max>")
        }
        HarnessKind::Antigravity => ("agy -i", "agy --model <model> --effort <low|medium|high|xhigh|max> -i"),
        HarnessKind::Pi => ("pi", "pi --model <model> --thinking <low|medium|high|xhigh|max>"),
    };
    HERDR_INSTRUCTIONS.replace("{{program}}", program).replace("{{program_with_model}}", program_with_model)
}

#[cfg(test)]
mod tests {
    use egregore_harness_core::HarnessKind;

    use super::herdr_instructions;

    #[test]
    fn the_herdr_instructions_address_the_agents_own_terminal_and_start_the_harness() {
        // Setup
        let starts = ["claude \"", "agy -i \"", "pi \""];

        // Execute
        let texts = HarnessKind::ALL.map(herdr_instructions);

        // Assert
        for (text, start) in texts.iter().zip(starts) {
            assert!(text.contains("hc send $HC_TERMINAL_ID"), "{text}");
            assert!(text.contains(&format!("/path/to/repo {start}")), "{text}");
            assert!(text.contains("`hc --help`") && text.contains("`hc ls`"), "{text}");
            assert!(!text.contains("{{"), "{text}");
        }
    }
}
