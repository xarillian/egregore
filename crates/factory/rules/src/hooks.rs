//! Conventional Commits validation and `humanize` PR body checks.

use crate::attribution::attribution_lines;
use crate::config::TrackerConfig;
use crate::model_attribution::ModelAttribution;
use crate::templates::FoundTemplate;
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

/// What a pull request body is checked against, beside the rules that hold for every project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyRules {
    /// The pull request template in use. The body needs each of its headings.
    pub template: FoundTemplate,
    /// Whether the body may carry model attribution.
    pub attribution: ModelAttribution,
}

/// Validates a pull request body against the headings and attribution that `rules` asks for and mechanical `humanize`
/// rules.
#[must_use]
pub fn validate_pr_body(body: &str, head_ref: &str, tracker: &TrackerConfig, rules: &BodyRules) -> HookVerdict {
    let mut violations = Vec::new();

    if extract_issue_id(body, head_ref, tracker).is_none() {
        violations.push("PR body or branch must reference a tracked issue (for example `Closes #12`)".to_owned());
    }

    let missing = missing_headings(body, rules.template.text());
    let source = rules.template.source();
    violations.extend(missing.iter().map(|heading| format!("PR body is missing the heading `{heading}` of {source}")));
    if !missing.is_empty() {
        violations
            .push("Run `egregore template show pull-request` to read the template, and keep its headings".to_owned());
    }

    let written = without_headings_of(body, rules.template.text());
    if written.contains('\u{2014}') {
        violations.push("PR body contains an em dash; use a period or comma instead".to_owned());
    }
    if written.contains(['\u{201C}', '\u{201D}', '\u{2018}', '\u{2019}']) {
        violations.push("PR body contains curly quotes; use straight quotes only".to_owned());
    }

    let prose = strip_code_spans_and_blocks(&written);
    for word in BANNED_AI_WORDS {
        if contains_word_case_insensitive(&prose, word) {
            violations.push(format!("PR body contains banned AI phrase `{word}`"));
        }
    }
    for breadcrumb in DEAD_BREADCRUMBS {
        if written.contains(breadcrumb) {
            violations.push(format!("PR body references ephemeral breadcrumb `{breadcrumb}`"));
        }
    }
    if rules.attribution == ModelAttribution::Refused {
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

/// Returns the headings of `template` that `body` lacks, once each, comparing names without regard to case or level.
fn missing_headings<'a>(body: &str, template: &'a str) -> Vec<&'a str> {
    let mut present = markdown_headings(body);
    let mut missing = Vec::new();
    for heading in markdown_headings(template) {
        if !present.iter().any(|name| name.eq_ignore_ascii_case(heading)) {
            present.push(heading);
            missing.push(heading);
        }
    }
    missing
}

/// Returns `body` without the headings that `template` has. The body must keep those as the project wrote them, so the
/// `humanize` rules do not apply to them.
fn without_headings_of(body: &str, template: &str) -> String {
    let kept = markdown_headings(template);
    let is_kept = |line: &str| {
        heading_in(line.trim()).is_some_and(|heading| kept.iter().any(|name| name.eq_ignore_ascii_case(heading)))
    };
    body.lines().filter(|line| !is_kept(line)).collect::<Vec<_>>().join("\n")
}

/// Text in which `#` starts no heading.
enum Unrendered<'a> {
    /// A code block, which a line of at least as many of the same characters closes.
    Fence(&'a str),
    /// An HTML comment that starts a line, which the line holding `-->` closes.
    Comment,
}

impl Unrendered<'_> {
    fn opened_by(line: &str) -> Option<Unrendered<'_>> {
        let line = without_list_markers(line);
        if line.starts_with("<!--") {
            return (!line.contains("-->")).then_some(Unrendered::Comment);
        }
        opening_fence(line).map(Unrendered::Fence)
    }

    fn is_closed_by(&self, line: &str) -> bool {
        match self {
            Self::Fence(opening) => closes_fence(line, opening),
            Self::Comment => line.contains("-->"),
        }
    }
}

/// Returns `line` without the list markers it starts with, such as `- ` or `2. `, behind which a code block can open.
fn without_list_markers(line: &str) -> &str {
    let mut rest = line;
    while let Some(item) = rest
        .strip_prefix(['-', '*', '+'])
        .or_else(|| rest.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix(['.', ')']))
        .filter(|item| item.starts_with([' ', '\t']))
    {
        rest = item.trim_start();
    }
    rest
}

/// Returns the fence that opens a code block on `line`. Backticks after a fence of backticks make the line inline code.
pub(crate) fn opening_fence(line: &str) -> Option<&str> {
    fence_of(line).filter(|fence| fence.starts_with('~') || !line.trim_start_matches('`').contains('`'))
}

/// Returns whether `line` closes the code block that the fence `opening` opened.
pub(crate) fn closes_fence(line: &str, opening: &str) -> bool {
    fence_of(line).is_some_and(|fence| fence.starts_with(opening) && fence == line)
}

/// Returns the run of at least three backticks or tildes that `line` starts with.
fn fence_of(line: &str) -> Option<&str> {
    ['`', '~']
        .into_iter()
        .filter_map(|mark| line.strip_suffix(line.trim_start_matches(mark)))
        .find(|run| run.len() >= 3)
}

/// Returns the text of each `#` heading in `markdown`, in order, without the comments that end a heading. Skips code
/// blocks and HTML comments.
fn markdown_headings(markdown: &str) -> Vec<&str> {
    let mut headings = Vec::new();
    let mut unrendered: Option<Unrendered<'_>> = None;
    for line in markdown.lines().map(str::trim) {
        if let Some(block) = &unrendered {
            if block.is_closed_by(line) {
                unrendered = None;
            }
            continue;
        }
        unrendered = Unrendered::opened_by(line);
        headings.extend(heading_in(line));
    }
    headings
}

/// Returns the text of the `#` heading that `line` is, without a comment that ends it.
fn heading_in(line: &str) -> Option<&str> {
    parse_markdown_heading(line.split_once("<!--").map_or(line, |(before, _)| before.trim_end()))
}

fn strip_code_spans_and_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut open_fence: Option<&str> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(opening) = open_fence {
            if closes_fence(trimmed, opening) {
                open_fence = None;
            }
            continue;
        }
        if let Some(opening) = opening_fence(without_list_markers(trimmed)) {
            open_fence = Some(opening);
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
    use std::fs;

    use proptest::prelude::*;

    use super::{
        BodyRules, HookVerdict, missing_headings, validate_commit_attribution, validate_commit_message,
        validate_pr_body,
    };
    use crate::config::{ForgeKind, TrackerConfig};
    use crate::model_attribution::ModelAttribution;
    use crate::templates::{FoundTemplate, PULL_REQUEST, TemplateScope};

    const TEMPLATE: &str = "# Description\n## Divergences\n# Reversion\n";

    /// Returns `text` as the pull request template of a GitHub project.
    fn project_template(label: &str, text: &str) -> FoundTemplate {
        let checkout = std::env::temp_dir().join(format!("egregore-body-{label}-{}", std::process::id()));
        fs::create_dir_all(&checkout).expect("checkout");
        fs::write(checkout.join("pull_request_template.md"), text).expect("template");
        let scope = TemplateScope {
            checkout: checkout.clone(),
            main_checkout: checkout.clone(),
            forge: ForgeKind::GitHub,
            machine_dir: None,
        };
        let found = PULL_REQUEST.find(&scope).expect("template");
        drop(fs::remove_dir_all(&checkout));
        found
    }

    fn rules(label: &str, attribution: ModelAttribution) -> BodyRules {
        BodyRules { template: project_template(label, TEMPLATE), attribution }
    }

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
        let rules = rules("structure", ModelAttribution::Refused);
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
        let accepted = validate_pr_body(good, "egregore/42-cleanup", &tracker, &rules);
        let refused = bad_bodies.map(|body| validate_pr_body(&body, "egregore/42-cleanup", &tracker, &rules));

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
        let rules = rules("footer", ModelAttribution::Refused);
        let clean = "Closes #42\n\n# Description\nAdd cleanup.\n\n## Divergences\nNone.\n\n# Reversion\nRevert.\n";
        let signed = format!("{clean}\n_Generated by [Claude Code](https://claude.ai/code)_\n");

        // Execute
        let accepted = validate_pr_body(clean, "egregore/42-cleanup", &tracker, &rules);
        let refused = validate_pr_body(&signed, "egregore/42-cleanup", &tracker, &rules);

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
        let rules = rules("allowed", ModelAttribution::Allowed);
        let trailer = "Co-Authored-By: Claude <noreply@anthropic.com>";
        let body = format!(
            "Closes #42\n\n# Description\nAdd cleanup.\n\n## Divergences\nNone.\n\n# Reversion\nRevert.\n\n{trailer}\n"
        );
        let message = format!("feat: add hooks\n\n{trailer}\n");
        let unconventional = format!("Add hooks\n\n{trailer}\n");
        let unstructured = format!("Closes #42\n\n{trailer}\n");

        // Execute
        let commit = validate_commit_message(&message, ModelAttribution::Allowed);
        let description = validate_pr_body(&body, "egregore/42-cleanup", &tracker, &rules);
        let bad_header = validate_commit_message(&unconventional, ModelAttribution::Allowed);
        let bad_body = validate_pr_body(&unstructured, "egregore/42-cleanup", &tracker, &rules);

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

    #[test]
    fn a_refusal_names_each_missing_heading_its_template_and_how_to_read_it() {
        // Setup
        let shipped = BodyRules { template: PULL_REQUEST.as_shipped(), attribution: ModelAttribution::Refused };
        let template = project_template("missing", "# Why\n# Risks\n# Risks\n");
        let own = BodyRules { template: template.clone(), attribution: ModelAttribution::Refused };
        let body = "Closes #42\n\n## why\nIt was slow.\n";

        // Execute
        let refused =
            [&shipped, &own].map(|rules| match validate_pr_body(body, "", &TrackerConfig::default(), rules) {
                HookVerdict::Refuse(reason) => reason,
                HookVerdict::Allow | HookVerdict::AllowWithNotice(_) => String::new(),
            });

        // Assert
        assert!(refused[0].contains("the heading `Description` of the template that egregore ships"), "{}", refused[0]);
        assert_eq!(
            refused[1],
            format!(
                "PR validation failed:\n- PR body is missing the heading `Risks` of {}\n- Run `egregore template show \
                 pull-request` to read the template, and keep its headings",
                template.source()
            )
        );
    }

    #[test]
    fn a_heading_of_the_template_may_hold_what_the_humanize_rules_refuse_elsewhere() {
        // Setup
        let template = "# What\u{2019}s changed \u{2014} and why\n";
        let rules =
            BodyRules { template: project_template("typography", template), attribution: ModelAttribution::Refused };
        let bodies = ["It was slow.", "It\u{2019}s fast \u{2014} now.", "# What\u{2019}s next"]
            .map(|text| format!("Closes #42\n\n{template}\n{text}\n"));

        // Execute
        let verdicts = bodies.map(|body| validate_pr_body(&body, "", &TrackerConfig::default(), &rules));

        // Assert
        assert_eq!(verdicts[0], HookVerdict::Allow);
        assert!(verdicts[1..].iter().all(|verdict| matches!(verdict, HookVerdict::Refuse(_))), "{verdicts:?}");
    }

    #[test]
    fn headings_in_code_blocks_and_html_comments_are_neither_required_nor_counted() {
        // Setup
        let unrendered = [
            "```sh\n# Install\n```",
            "````\n```\n# Install\n````",
            "~~~\n```\n# Install\n~~~",
            "<!-- # Install -->",
            "- ```sh\n  # Install\n  ```",
            "2. - ~~~\n     # Install\n     ~~~",
            "<!--\n# Install\n-->",
        ];
        let rendered = ["# Install <!-- how -->", "```inline``` code\n# Install", "`<!--` opens nothing\n# Install"];

        // Execute
        let required = unrendered.map(|text| missing_headings("", &format!("{text}\n# Why\n")).join(", "));
        let counted = unrendered.map(|text| missing_headings(text, "# Install").len());
        let present = rendered.map(|text| missing_headings(text, "# Install").len());

        // Assert
        assert_eq!(required, ["Why"; 7]);
        assert_eq!((counted, present), ([1; 7], [0; 3]));
    }

    proptest! {
        #[test]
        fn a_body_with_the_headings_of_a_template_in_any_order_lacks_none(
            headings in proptest::collection::vec("#{1,6} [A-Za-z0-9`<&-][A-Za-z0-9 `<!&#-]{0,12}", 0..6)
                .prop_shuffle()
                .prop_flat_map(|headings| (Just(headings.clone()), Just(headings).prop_shuffle())),
        ) {
            // Setup
            let (template, body) = (headings.0.join("\ntext\n"), headings.1.join("\n\n"));

            // Execute
            let missing = missing_headings(&body, &template);

            // Assert
            prop_assert_eq!(missing, Vec::<&str>::new());
        }
    }
}
