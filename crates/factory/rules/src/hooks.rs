//! Conventional Commits validation and `humanize` PR body checks.

use crate::attribution::attribution_lines;
use crate::config::TrackerConfig;
use crate::model_attribution::ModelAttribution;
use crate::triage::issue_rules::parse_markdown_heading;
use crate::triage::review_rules::extract_issue_id;

pub use egregore_contracts::HookVerdict;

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

/// The line git writes above the diff it shows in the editor, after its comment character. Git drops everything from
/// that line down.
const SCISSORS: &str = " ------------------------ >8 ------------------------";

/// Refuses a commit message that carries model attribution, naming each line, unless `attribution` allows it. Ignores
/// everything from git's scissors line down, where `git commit -v` puts the diff. Checks nothing else.
#[must_use]
pub fn validate_commit_attribution(message: &str, attribution: ModelAttribution) -> HookVerdict {
    if attribution == ModelAttribution::Allowed {
        return HookVerdict::Allow;
    }
    let committed: Vec<&str> = message
        .lines()
        .zip(message.lines().skip(1).chain([""]))
        .take_while(|(line, next)| !is_scissors(line, next))
        .map(|(line, _)| line)
        .collect();
    let committed = committed.join("\n");
    let attributed = attribution_lines(&committed);
    if attributed.is_empty() {
        return HookVerdict::Allow;
    }
    let lines: Vec<String> = attributed.iter().map(|line| format!("`{line}`")).collect();
    HookVerdict::Refuse(format!("commit message carries model attribution: {}", lines.join(", ")))
}

/// Returns whether `line` is git's scissors line: a comment prefix of any `core.commentString`, then the dashes, with
/// another comment line as `next`, as git writes it.
fn is_scissors(line: &str, next: &str) -> bool {
    line.strip_suffix(SCISSORS)
        .filter(|comment| !comment.is_empty() && !comment.contains(char::is_whitespace))
        .is_some_and(|comment| next.starts_with(comment))
}

/// Validates a commit message against Conventional Commits rules, and refuses model attribution unless `attribution`
/// allows it.
#[must_use]
pub fn validate_commit_message(message: &str, attribution: ModelAttribution) -> HookVerdict {
    let Some(header) = message.lines().find(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
    else {
        return HookVerdict::Refuse("commit message must not be empty".to_owned());
    };

    let refusal = validate_commit_attribution(message, attribution);
    if refusal != HookVerdict::Allow {
        return refusal;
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
/// attribution unless `attribution` allows it.
#[must_use]
pub fn validate_pr_body(
    body: &str,
    head_ref: &str,
    tracker: &TrackerConfig,
    attribution: ModelAttribution,
) -> HookVerdict {
    let mut violations = Vec::new();

    if extract_issue_id(body, head_ref, tracker).is_none() {
        violations.push("PR body or branch must reference a tracked issue (for example `Closes #12`)".to_owned());
    }

    for required in ["description", "divergences", "reversion"] {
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
    if attribution == ModelAttribution::Refused {
        for line in attribution_lines(body) {
            violations.push(format!("PR body carries model attribution: `{line}`"));
        }
    }

    if violations.is_empty() {
        HookVerdict::Allow
    } else {
        HookVerdict::Refuse(format!("PR validation failed:\n- {}", violations.join("\n- ")))
    }
}

fn has_markdown_heading(body: &str, expected: &str) -> bool {
    body.lines().any(|line| parse_markdown_heading(line.trim()).is_some_and(|text| text.eq_ignore_ascii_case(expected)))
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
    use super::{HookVerdict, validate_commit_attribution, validate_commit_message, validate_pr_body};
    use crate::config::TrackerConfig;
    use crate::model_attribution::ModelAttribution;

    fn refusing_attribution(message: &str) -> HookVerdict {
        validate_commit_message(message, ModelAttribution::Refused)
    }

    #[test]
    fn commit_validation_accepts_conventional_commits_and_rejects_bad_headers() {
        assert_eq!(refusing_attribution("feat(cli): add hooks subcommand"), HookVerdict::Allow);
        assert_eq!(refusing_attribution("fix!: prevent panic on empty diff"), HookVerdict::Allow);
        assert_eq!(refusing_attribution("Merge pull request #12 from x/y"), HookVerdict::Allow);

        assert!(matches!(refusing_attribution("Add feature"), HookVerdict::Refuse(_)));
        assert!(matches!(refusing_attribution("feat: Uppercase subject"), HookVerdict::Refuse(_)));
        assert!(matches!(refusing_attribution("feat: ends with period."), HookVerdict::Refuse(_)));
        assert!(matches!(refusing_attribution("wip: unknown type"), HookVerdict::Refuse(_)));
    }

    #[test]
    fn pr_validation_checks_issue_headings_and_humanize_rules() {
        // Setup
        let tracker = TrackerConfig::default();
        let good = "\
Closes #42

# Description
Add local worktree cleanup to the daemon loop.

## Divergences
None.

# Reversion
Revert the merge commit.
";
        let bad_bodies = [
            good.replace("loop.", "loop\u{2014}cleanly."),
            good.replace("Add", "Crucial enhancement to leverage"),
            good.replace("## Divergences\nNone.\n", ""),
            good.replace("# Reversion\nRevert the merge commit.\n", ""),
        ];

        // Execute
        let accepted = validate_pr_body(good, "egregore/42-cleanup", &tracker, ModelAttribution::Refused);
        let refused =
            bad_bodies.map(|body| validate_pr_body(&body, "egregore/42-cleanup", &tracker, ModelAttribution::Refused));

        // Assert
        assert_eq!(accepted, HookVerdict::Allow);
        for verdict in refused {
            assert!(matches!(verdict, HookVerdict::Refuse(_)), "{verdict:?}");
        }
    }

    #[test]
    fn commit_with_claude_code_attribution_is_refused_naming_each_line() {
        let message = "feat(cli): add hooks subcommand\n\n\
                       🤖 Generated with [Claude Code](https://claude.com/claude-code)\n\n\
                       Co-Authored-By: Claude <noreply@anthropic.com>\n";

        assert_eq!(
            refusing_attribution(message),
            HookVerdict::Refuse(
                "commit message carries model attribution: `🤖 Generated with [Claude Code](https://claude.com/claude-code)`, \
                 `Co-Authored-By: Claude <noreply@anthropic.com>`"
                    .to_owned()
            )
        );
        assert_eq!(
            refusing_attribution("feat(cli): add hooks subcommand\n\nCo-Authored-By: Ada <ada@example.com>\n"),
            HookVerdict::Allow
        );
    }

    #[test]
    fn pr_body_with_claude_code_footer_is_refused_naming_the_line() {
        // Setup
        let tracker = TrackerConfig::default();
        let clean = "Closes #42\n\n# Description\nAdd cleanup.\n\n## Divergences\nNone.\n\n# Reversion\nRevert.\n";
        let signed = format!("{clean}\n_Generated by [Claude Code](https://claude.ai/code)_\n");

        // Execute
        let accepted = validate_pr_body(clean, "egregore/42-cleanup", &tracker, ModelAttribution::Refused);
        let refused = validate_pr_body(&signed, "egregore/42-cleanup", &tracker, ModelAttribution::Refused);

        // Assert
        assert_eq!(accepted, HookVerdict::Allow);
        assert_eq!(
            refused,
            HookVerdict::Refuse(
                "PR validation failed:\n- PR body carries model attribution: `_Generated by [Claude Code](https://claude.ai/code)_`"
                    .to_owned()
            )
        );
    }

    #[test]
    fn allowed_attribution_passes_commits_and_descriptions_that_still_answer_every_other_rule() {
        // Setup
        let tracker = TrackerConfig::default();
        let trailer = "Co-Authored-By: Claude <noreply@anthropic.com>";
        let body = format!(
            "Closes #42\n\n# Description\nAdd cleanup.\n\n## Divergences\nNone.\n\n# Reversion\nRevert.\n\n{trailer}\n"
        );
        let message = format!("feat: add hooks\n\n{trailer}\n");
        let unconventional = format!("Add hooks\n\n{trailer}\n");
        let unstructured = format!("Closes #42\n\n{trailer}\n");

        // Execute
        let commit = validate_commit_message(&message, ModelAttribution::Allowed);
        let description = validate_pr_body(&body, "egregore/42-cleanup", &tracker, ModelAttribution::Allowed);
        let bad_header = validate_commit_message(&unconventional, ModelAttribution::Allowed);
        let bad_body = validate_pr_body(&unstructured, "egregore/42-cleanup", &tracker, ModelAttribution::Allowed);

        // Assert
        assert_eq!((commit, description), (HookVerdict::Allow, HookVerdict::Allow));
        assert!(matches!(bad_header, HookVerdict::Refuse(_)), "{bad_header:?}");
        assert!(matches!(bad_body, HookVerdict::Refuse(_)), "{bad_body:?}");
    }

    #[test]
    fn attribution_is_checked_above_gits_scissors_line_and_not_below_it() {
        // Setup
        let trailer = "Co-Authored-By: Claude <noreply@anthropic.com>";
        let scissors = "# ------------------------ >8 ------------------------";
        let in_the_diff = format!("Add a test\n\n{scissors}\n# Do not modify.\n+{trailer}\n");
        let in_the_message = format!("Add a test\n\n{trailer}\n{scissors}\n# Do not modify.\n+diff\n");
        let after_a_lone_scissors_line = format!("Add a test\n\n{scissors}\n{trailer}\n");
        let after_bare_dashes = format!("Add a test\n\n{}\n{trailer}\n", scissors.trim_start_matches('#'));

        // Execute
        let below = validate_commit_attribution(&in_the_diff, ModelAttribution::Refused);
        let above = validate_commit_attribution(&in_the_message, ModelAttribution::Refused);
        let kept_by_git = [after_a_lone_scissors_line, after_bare_dashes]
            .map(|message| validate_commit_attribution(&message, ModelAttribution::Refused));

        // Assert
        assert_eq!(below, HookVerdict::Allow);
        assert!(matches!(above, HookVerdict::Refuse(reason) if reason.contains(trailer)));
        for verdict in kept_by_git {
            assert!(matches!(&verdict, HookVerdict::Refuse(reason) if reason.contains(trailer)), "{verdict:?}");
        }
    }
}
