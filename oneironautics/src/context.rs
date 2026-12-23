//! The instructions a starting session gets for using memory.

use std::path::Path;

const INSTRUCTIONS: &str = include_str!("prompts/MEMORY_INSTRUCTIONS.md");

/// Returns the instructions, naming `project` as the one the session works in.
#[must_use]
pub fn session_context(project: &Path) -> String {
    INSTRUCTIONS.trim().replace("{{project}}", &project.to_string_lossy())
}
