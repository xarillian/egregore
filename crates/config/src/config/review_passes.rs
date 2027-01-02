//! The self-review steps an implementing agent does before it opens a pull request, from `[review]`.

use super::ReviewConfig;
use crate::labels::LabelNames;

/// The self-review steps of each harness, from `[review.passes]`. A step is a slash command or an instruction in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewPasses {
    pub claude: Vec<String>,
    pub antigravity: Vec<String>,
    pub pi: Vec<String>,
}

impl ReviewPasses {
    pub(crate) const CLAUDE: &str = "claude";
    pub(crate) const ANTIGRAVITY: &str = "antigravity";
    pub(crate) const PI: &str = "pi";

    /// Returns the steps of the harness named `harness`, or none for a harness without a key.
    #[must_use]
    pub fn of(&self, harness: &str) -> &[String] {
        match harness {
            Self::CLAUDE => &self.claude,
            Self::ANTIGRAVITY => &self.antigravity,
            Self::PI => &self.pi,
            _ => &[],
        }
    }
}

impl Default for ReviewPasses {
    fn default() -> Self {
        Self { claude: default_commands(), antigravity: default_instructions(), pi: default_instructions() }
    }
}

/// Returns whether a self-review step is a slash command, and not an instruction in words.
#[must_use]
pub fn is_slash_command(step: &str) -> bool {
    step.starts_with('/')
}

impl ReviewConfig {
    /// Returns the self-review steps for an implementing prompt on `harness`, or none while self-review is off. For
    /// Claude Code, swaps the `/code-review` level to `xhigh` when `priority`, the name of the issue's priority, or any
    /// label in `labels` matches `thorough_priorities`.
    #[must_use]
    pub fn effective_passes(&self, harness: &str, priority: Option<&str>, labels: &[String]) -> Vec<String> {
        if !self.self_review {
            return Vec::new();
        }
        let passes = self.passes.of(harness);
        if harness != ReviewPasses::CLAUDE || !self.is_thorough(priority, labels) {
            return passes.to_vec();
        }
        passes.iter().map(|pass| upgrade_review_pass(pass)).collect()
    }

    fn is_thorough(&self, priority: Option<&str>, labels: &[String]) -> bool {
        self.thorough_priorities.iter().any(|target| {
            let trimmed = target.trim();
            !trimmed.is_empty()
                && (priority.is_some_and(|p| p.eq_ignore_ascii_case(trimmed))
                    || labels.iter().any(|l| l.eq_ignore_ascii_case(trimmed)))
        })
    }
}

fn upgrade_review_pass(pass: &str) -> String {
    let tokens: Vec<&str> = pass.split_whitespace().collect();
    match tokens.as_slice() {
        ["/code-review", level, rest @ ..] if is_review_level(level) => at_xhigh(rest),
        ["/code-review", rest @ ..] => at_xhigh(rest),
        _ => pass.to_owned(),
    }
}

fn at_xhigh(arguments: &[&str]) -> String {
    [&["/code-review", "xhigh"], arguments].concat().join(" ")
}

fn is_review_level(token: &str) -> bool {
    matches!(token.to_ascii_lowercase().as_str(), "low" | "medium" | "high" | "xhigh" | "max" | "ultra")
}

/// Returns the steps `[review.passes] claude` defaults to.
pub(super) fn default_commands() -> Vec<String> {
    vec!["/simplify".to_owned(), "/code-review medium".to_owned()]
}

/// Returns the steps that `[review.passes]` defaults to for a harness without Claude Code's review commands.
pub(super) fn default_instructions() -> Vec<String> {
    vec!["Remove duplicated and unneeded code from the change.".to_owned(), "Review the change for bugs.".to_owned()]
}

/// Returns what `[review] thorough_priorities` defaults to: the highest priority of `names`.
pub(super) fn default_thorough_priorities(names: &LabelNames) -> Vec<String> {
    names.priorities().first().cloned().into_iter().collect()
}

#[cfg(test)]
mod tests {
    use crate::config::ReviewConfig;

    #[test]
    fn a_thorough_priority_or_label_upgrades_code_review_to_xhigh() {
        // Setup
        let review = ReviewConfig::default();

        // Execute
        let ordinary = review.effective_passes("claude", Some("p1"), &[]);
        let by_priority = review.effective_passes("claude", Some("p0"), &[]);
        let by_label = review.effective_passes("claude", None, &["p0".to_owned()]);

        // Assert
        assert_eq!(ordinary, ["/simplify", "/code-review medium"]);
        assert_eq!(by_priority, ["/simplify", "/code-review xhigh"]);
        assert_eq!(by_label, ["/simplify", "/code-review xhigh"]);
    }

    #[test]
    fn a_thorough_priority_changes_no_instruction_in_words_and_no_step_of_another_harness() {
        // Setup
        let mut review = ReviewConfig::default();
        review.passes.claude = vec!["Think high".to_owned()];
        review.passes.pi = vec!["Think high".to_owned(), "/code-review medium".to_owned()];

        // Execute
        let [claude, pi] = ["claude", "pi"].map(|harness| review.effective_passes(harness, Some("p0"), &[]));

        // Assert
        assert_eq!(claude, ["Think high"]);
        assert_eq!(pi, ["Think high", "/code-review medium"]);
    }

    #[test]
    fn an_upgrade_keeps_the_flags_of_code_review_and_leaves_other_commands_alone() {
        // Setup
        let mut review = ReviewConfig::default();
        review.passes.claude = ["/code-review --fix", "/code-review medium --fix", "/code-review", "/audit high"]
            .map(str::to_owned)
            .to_vec();

        // Execute
        let upgraded = review.effective_passes("claude", Some("p0"), &[]);

        // Assert
        assert_eq!(
            upgraded,
            ["/code-review xhigh --fix", "/code-review xhigh --fix", "/code-review xhigh", "/audit high"]
        );
    }
}
