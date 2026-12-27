//! The review slash commands an implementing agent runs before it opens a pull request, from `[review]`.

use super::ReviewConfig;
use crate::labels::Priority;

impl ReviewConfig {
    /// Returns the review slash commands for an implementing prompt, swapping the `/code-review` level to `xhigh`
    /// when `priority` or any label in `labels` matches `thorough_priorities`.
    #[must_use]
    pub fn effective_passes(&self, priority: Priority, labels: &[String]) -> Vec<String> {
        if !self.is_thorough(priority, labels) {
            return self.passes.clone();
        }
        self.passes.iter().map(|pass| upgrade_review_pass(pass)).collect()
    }

    fn is_thorough(&self, priority: Priority, labels: &[String]) -> bool {
        let prio_name = priority.name();
        self.thorough_priorities.iter().any(|target| {
            let trimmed = target.trim();
            !trimmed.is_empty()
                && (prio_name.is_some_and(|p| p.eq_ignore_ascii_case(trimmed))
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

/// Returns the passes `[review] passes` defaults to.
pub(super) fn default_passes() -> Vec<String> {
    vec!["/simplify".to_owned(), "/code-review medium".to_owned()]
}

/// Returns the priorities `[review] thorough_priorities` defaults to.
pub(super) fn default_thorough_priorities() -> Vec<String> {
    vec!["p0".to_owned()]
}

#[cfg(test)]
mod tests {
    use crate::config::ReviewConfig;
    use crate::labels::Priority;

    #[test]
    fn a_thorough_priority_or_label_upgrades_code_review_to_xhigh() {
        // Setup
        let review = ReviewConfig::default();

        // Execute
        let ordinary = review.effective_passes(Priority::P1, &[]);
        let by_priority = review.effective_passes(Priority::P0, &[]);
        let by_label = review.effective_passes(Priority::Unset, &["p0".to_owned()]);

        // Assert
        assert_eq!(ordinary, ["/simplify", "/code-review medium"]);
        assert_eq!(by_priority, ["/simplify", "/code-review xhigh"]);
        assert_eq!(by_label, ["/simplify", "/code-review xhigh"]);
    }

    #[test]
    fn an_upgrade_keeps_the_flags_of_code_review_and_leaves_other_commands_alone() {
        // Setup
        let passes = ["/code-review --fix", "/code-review medium --fix", "/code-review", "/audit high"];
        let review = ReviewConfig { passes: passes.map(str::to_owned).to_vec(), ..ReviewConfig::default() };

        // Execute
        let upgraded = review.effective_passes(Priority::P0, &[]);

        // Assert
        assert_eq!(
            upgraded,
            ["/code-review xhigh --fix", "/code-review xhigh --fix", "/code-review xhigh", "/audit high"]
        );
    }
}
