//! Declared harness environment configuration and decoupled launch environment specs.

use std::path::PathBuf;

pub use egregore_contracts::declared_env::{
    ANTIGRAVITY_HOOKS, AntigravityEnvironment, COMMANDS, CONTEXT_FILES, ClaudeEnvironment, DeclaredEnvironment,
    DeclaredPath, EXCLUDE_SKILLS, EmbeddedSkill, EmbeddedSkillFile, McpServer, PI_EXTENSIONS, PathKind, PiEnvironment,
    SKILLS, existing_manifest_path, is_machine_path, profile_skills, resolve_manifest_path,
};

use crate::{HarnessKind, HookEvent};

/// Whether Claude Code code-intelligence plugins are detected from the repository's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeIntelligence {
    Enabled,
    Disabled,
}

/// Built-in tools removed on harnesses that support stripping them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolRestrictions {
    pub claude: Vec<String>,
    pub pi: Vec<String>,
}

impl ToolRestrictions {
    /// Returns the tools removed for `harness`.
    #[must_use]
    pub fn for_harness(&self, harness: HarnessKind) -> &[String] {
        match harness {
            HarnessKind::Claude => &self.claude,
            HarnessKind::Pi => &self.pi,
            HarnessKind::Antigravity => &[],
        }
    }
}

/// Whether an agent can start subagents of its own in Herdr. A servitor's sandbox hides Herdr, so it is told nothing
/// about `hc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subagents {
    Herdr,
    Unavailable,
}

/// When a harness compacts a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compaction {
    /// At this many context tokens.
    At(u64),
}

impl Compaction {
    /// Returns the value of Claude Code's `--autocompact` flag. Claude Code caps a value above the model's window at
    /// the window.
    #[must_use]
    pub fn claude_autocompact(self) -> String {
        match self {
            Self::At(tokens) => tokens.to_string(),
        }
    }

    /// Returns the environment assignment that sets where agy compacts.
    #[must_use]
    pub fn agy_override(self) -> String {
        let limit = match self {
            Self::At(tokens) => tokens.to_string(),
        };
        format!("AGY_CLI_AUTO_COMPACT_OVERRIDE={limit}")
    }
}

/// Complete, role-agnostic specification for preparing a harness environment directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentSpec {
    pub scope_label: String,
    pub profile_label: String,
    pub repo_root: Option<PathBuf>,
    pub declared: DeclaredEnvironment,
    pub baseline_skills: Vec<EmbeddedSkill>,
    pub hook_events: Vec<HookEvent>,
    pub removed_tools: ToolRestrictions,
    pub code_intelligence: CodeIntelligence,
    pub subagents: Subagents,
    pub compaction: Compaction,
    /// What the agent is told about its limits, or `None` when it has none.
    pub limits: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::Compaction;

    #[test]
    fn a_compaction_limit_has_the_form_that_claude_and_agy_read() {
        // Setup
        let compaction = Compaction::At(250_000);

        // Execute
        let (claude, agy) = (compaction.claude_autocompact(), compaction.agy_override());

        // Assert
        assert_eq!(claude, "250000");
        assert_eq!(agy, "AGY_CLI_AUTO_COMPACT_OVERRIDE=250000");
    }
}
