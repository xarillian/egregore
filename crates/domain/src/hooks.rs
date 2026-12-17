//! Agent hook types, Conventional Commits validation, and `humanize` PR body checks.

use crate::attribution::attribution_lines;
use crate::config::TrackerConfig;
use crate::triage::review_rules::extract_issue_id;

/// Coding-agent harness supported by `egregore hook`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessKind {
    Claude,
    Antigravity,
    Pi,
}

impl HarnessKind {
    /// Returns the name of the harness's tool that runs a shell command.
    #[must_use]
    pub const fn shell_tool(self) -> &'static str {
        match self {
            Self::Claude => "Bash",
            Self::Antigravity => "run_command",
            Self::Pi => "bash",
        }
    }
}

/// Lifecycle hook event triggered by a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    Start,
    Guard,
    Preflight,
    CommitMsg,
    Stop,
    /// Checks a tool call for secrets before it runs.
    Secrets,
    /// Replaces a shell command's output with a filtered copy after it runs.
    Filter,
}

/// Result of evaluating a hook rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookVerdict {
    Allow,
    /// Allows the action and shows the agent a message it should read, such as advisory lint results.
    AllowWithNotice(String),
    Refuse(String),
}

const COMMIT_TYPES: [&str; 11] =
    ["feat", "fix", "refactor", "perf", "test", "docs", "build", "ci", "style", "revert", "chore"];

const BANNED_AI_WORDS: [&str; 18] = [
    "additionally",
    "crucial",
    "delve",
    "enduring",
    "enhance",
    "fostering",
    "garner",
    "interplay",
    "intricate",
    "pivotal",
    "showcase",
    "tapestry",
    "testament",
    "underscore",
    "vibrant",
    "utilize",
    "leverage",
    "facilitate",
];

const DEAD_BREADCRUMBS: [&str; 3] = ["scratchpad/", "TODO.md", "handoff.md"];

/// Validates a commit message against Conventional Commits rules and refuses model attribution.
#[must_use]
pub fn validate_commit_message(message: &str) -> HookVerdict {
    let Some(header) = message.lines().find(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
    else {
        return HookVerdict::Refuse("commit message must not be empty".to_owned());
    };

    let attributed = attribution_lines(message);
    if !attributed.is_empty() {
        let lines: Vec<String> = attributed.iter().map(|line| format!("`{line}`")).collect();
        return HookVerdict::Refuse(format!("commit message carries model attribution: {}", lines.join(", ")));
    }

    if header.starts_with("Merge ") || header.starts_with("Revert \"") {
        return HookVerdict::Allow;
    }

    let Some((prefix, raw_subject)) = header.split_once(": ") else {
        return HookVerdict::Refuse(format!(
            "commit header `{header}` must match `type(scope): subject` (missing `: `)"
        ));
    };

    let prefix_without_bang = prefix.strip_suffix('!').unwrap_or(prefix);
    let commit_type = if let Some((ty, scope_rest)) = prefix_without_bang.split_once('(') {
        let Some(scope) = scope_rest.strip_suffix(')') else {
            return HookVerdict::Refuse(format!("commit header `{header}` has unclosed `(scope)`"));
        };
        if scope.trim().is_empty() {
            return HookVerdict::Refuse("commit scope inside `(...)` must not be empty".to_owned());
        }
        ty
    } else {
        prefix_without_bang
    };

    if !COMMIT_TYPES.contains(&commit_type) {
        return HookVerdict::Refuse(format!("commit type `{commit_type}` must be one of: {}", COMMIT_TYPES.join(", ")));
    }

    let subject = raw_subject.trim_end();
    if subject.is_empty() {
        return HookVerdict::Refuse("commit subject after `: ` must not be empty".to_owned());
    }
    if subject.chars().count() > 72 {
        return HookVerdict::Refuse(format!(
            "commit subject exceeds 72 characters ({} chars)",
            subject.chars().count()
        ));
    }
    if subject.chars().next().is_some_and(|ch| ch.is_ascii_uppercase()) {
        return HookVerdict::Refuse("commit subject must start with a lowercase letter".to_owned());
    }
    if subject.ends_with('.') {
        return HookVerdict::Refuse("commit subject must not end with a period".to_owned());
    }

    HookVerdict::Allow
}

/// Validates a pull request body against `pr-authoring` structure and mechanical `humanize` rules, and refuses model
/// attribution.
#[must_use]
pub fn validate_pr_body(body: &str, head_ref: &str, tracker: &TrackerConfig) -> HookVerdict {
    let mut violations = Vec::new();

    if extract_issue_id(body, head_ref, tracker).is_none() {
        violations.push("PR body or branch must reference a tracked issue (for example `Closes #12`)".to_owned());
    }

    for required in ["description", "differences from the issue", "reversion"] {
        if !has_markdown_heading(body, required) {
            violations.push(format!("PR body is missing required `{required}` section heading"));
        }
    }

    if body.contains('\u{2014}') {
        violations.push("PR body contains an em dash; use a period or comma instead".to_owned());
    }
    if body.contains(['\u{201C}', '\u{201D}', '\u{2018}', '\u{2019}']) {
        violations.push("PR body contains curly quotes; use straight quotes only".to_owned());
    }

    let prose = strip_code_spans_and_blocks(body);
    for word in BANNED_AI_WORDS {
        if contains_word_case_insensitive(&prose, word) {
            violations.push(format!("PR body contains banned AI phrase `{word}`"));
        }
    }
    for breadcrumb in DEAD_BREADCRUMBS {
        if body.contains(breadcrumb) {
            violations.push(format!("PR body references ephemeral breadcrumb `{breadcrumb}`"));
        }
    }
    for line in attribution_lines(body) {
        violations.push(format!("PR body carries model attribution: `{line}`"));
    }

    if violations.is_empty() {
        HookVerdict::Allow
    } else {
        HookVerdict::Refuse(format!("PR validation failed:\n- {}", violations.join("\n- ")))
    }
}

fn has_markdown_heading(body: &str, expected_lower: &str) -> bool {
    body.lines().any(|line| {
        let trimmed = line.trim();
        let after_hashes = trimmed.trim_start_matches('#');
        let count = trimmed.len().saturating_sub(after_hashes.len());
        (1..=6).contains(&count)
            && after_hashes.starts_with(char::is_whitespace)
            && after_hashes.trim().eq_ignore_ascii_case(expected_lower)
    })
}

fn strip_code_spans_and_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut in_inline = false;
        for ch in line.chars() {
            if ch == '`' {
                in_inline = !in_inline;
                out.push(' ');
            } else if in_inline {
                out.push(' ');
            } else {
                out.push(ch);
            }
        }
        out.push('\n');
    }
    out
}

fn contains_word_case_insensitive(text: &str, target_lower: &str) -> bool {
    text.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_').any(|word| word.eq_ignore_ascii_case(target_lower))
}

#[cfg(test)]
mod tests {
    use super::{HookVerdict, validate_commit_message, validate_pr_body};
    use crate::config::TrackerConfig;

    #[test]
    fn commit_validation_accepts_conventional_commits_and_rejects_bad_headers() {
        assert_eq!(validate_commit_message("feat(cli): add hooks subcommand"), HookVerdict::Allow);
        assert_eq!(validate_commit_message("fix!: prevent panic on empty diff"), HookVerdict::Allow);
        assert_eq!(validate_commit_message("Merge pull request #12 from x/y"), HookVerdict::Allow);

        assert!(matches!(validate_commit_message("Add feature"), HookVerdict::Refuse(_)));
        assert!(matches!(validate_commit_message("feat: Uppercase subject"), HookVerdict::Refuse(_)));
        assert!(matches!(validate_commit_message("feat: ends with period."), HookVerdict::Refuse(_)));
        assert!(matches!(validate_commit_message("wip: unknown type"), HookVerdict::Refuse(_)));
    }

    #[test]
    fn pr_validation_checks_issue_headings_and_humanize_rules() {
        let tracker = TrackerConfig::default();
        let good = "\
Closes #42

# Description
Add local worktree cleanup to the daemon loop.

## Differences from the issue
None.

# Reversion
Revert the merge commit.
";
        assert_eq!(validate_pr_body(good, "egregore/42-cleanup", &tracker), HookVerdict::Allow);

        let bad_em_dash = good.replace("loop.", "loop\u{2014}cleanly.");
        assert!(matches!(validate_pr_body(&bad_em_dash, "egregore/42-cleanup", &tracker), HookVerdict::Refuse(_)));

        let bad_ai = good.replace("Add", "Crucial enhancement to leverage");
        assert!(matches!(validate_pr_body(&bad_ai, "egregore/42-cleanup", &tracker), HookVerdict::Refuse(_)));

        let missing_heading = good.replace("# Reversion\nRevert the merge commit.\n", "");
        assert!(matches!(validate_pr_body(&missing_heading, "egregore/42-cleanup", &tracker), HookVerdict::Refuse(_)));
    }

    #[test]
    fn commit_with_claude_code_attribution_is_refused_naming_each_line() {
        let message = "feat(cli): add hooks subcommand\n\n\
                       🤖 Generated with [Claude Code](https://claude.com/claude-code)\n\n\
                       Co-Authored-By: Claude <noreply@anthropic.com>\n";

        assert_eq!(
            validate_commit_message(message),
            HookVerdict::Refuse(
                "commit message carries model attribution: `🤖 Generated with [Claude Code](https://claude.com/claude-code)`, \
                 `Co-Authored-By: Claude <noreply@anthropic.com>`"
                    .to_owned()
            )
        );
        assert_eq!(
            validate_commit_message("feat(cli): add hooks subcommand\n\nCo-Authored-By: Ada <ada@example.com>\n"),
            HookVerdict::Allow
        );
    }

    #[test]
    fn pr_body_with_claude_code_footer_is_refused_naming_the_line() {
        let tracker = TrackerConfig::default();
        let clean = "Closes #42\n\n# Description\nAdd cleanup.\n\n## Differences from the issue\nNone.\n\n# Reversion\nRevert.\n";
        let signed = format!("{clean}\n_Generated by [Claude Code](https://claude.ai/code)_\n");

        assert_eq!(validate_pr_body(clean, "egregore/42-cleanup", &tracker), HookVerdict::Allow);
        assert_eq!(
            validate_pr_body(&signed, "egregore/42-cleanup", &tracker),
            HookVerdict::Refuse(
                "PR validation failed:\n- PR body carries model attribution: `_Generated by [Claude Code](https://claude.ai/code)_`"
                    .to_owned()
            )
        );
    }
}
