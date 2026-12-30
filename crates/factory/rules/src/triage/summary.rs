//! Action-first Markdown summary rendering for the review triage job summary.

use std::iter;
use std::num::NonZeroUsize;

use crate::config::{ReviewResult, ThresholdResult};
use crate::triage::classifiers::ClassifierScore;
use crate::triage::review_rules::HoldReason;

/// Scores a decision model gave the review classifiers for a change that passed the fixed rules.
#[derive(Debug, Clone)]
pub struct ReviewClassifierSummary {
    pub model: String,
    pub input_tokens: u64,
    pub answers: Vec<ClassifierScore>,
}

impl ReviewClassifierSummary {
    /// Returns the strictest result among the scores.
    #[must_use]
    pub fn result(&self) -> ReviewResult {
        ReviewResult::strictest(self.answers.iter().map(|score| score.result))
    }

    /// Returns whether every classifier allows the change.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.result() == ReviewResult::Pass
    }
}

/// Tells a reader that `max_diff_lines = 0` held nothing for its size, rather than that the change was under a limit.
pub const SIZE_LIMIT_OFF: &str = "Size limit off: max_diff_lines = 0 holds no change for its size.";

/// Heads the attribution lines that the pull request body's marker let through review triage.
pub const ALLOWED_BY_MARKER: &str = "Model attribution allowed by the marker in the pull request body:";

/// Heads the attribution lines that the session's setting let through a working-tree dry run.
pub const ALLOWED_BY_SETTING: &str = "Model attribution allowed by this session's `model_attribution` setting:";

/// Returns `heading` and then a bullet for each line of model attribution in `allowed`, or nothing when there is none.
#[must_use]
pub fn attribution_note(heading: &str, allowed: &[String]) -> Vec<String> {
    if allowed.is_empty() {
        return Vec::new();
    }
    iter::once(heading.to_owned()).chain(allowed.iter().map(|line| format!("- {line}"))).collect()
}

const APPROVAL_NOTE: &str = "> **Override:** Approve the head commit to merge anyway.";

/// Renders the action-first Markdown summary review triage writes to its job summary.
///
/// `size_limit` is the project's `max_diff_lines`. Without one, the summary says the size limit is off.
/// `allowed_attribution` names each line of model attribution that the pull request body's marker let through.
#[must_use]
pub fn render_summary(
    verdict: &str,
    reasons: &[HoldReason],
    judgement: Option<&ReviewClassifierSummary>,
    size_limit: Option<NonZeroUsize>,
    allowed_attribution: &[String],
) -> String {
    let mut out = String::new();
    push_line(&mut out, &format!("## {verdict}"));
    out.push('\n');
    if size_limit.is_none() {
        push_line(&mut out, &format!("> {SIZE_LIMIT_OFF}\n"));
    }
    if let Some((heading, bullets)) = attribution_note(ALLOWED_BY_MARKER, allowed_attribution).split_first() {
        push_line(&mut out, &format!("{heading}\n\n{}\n", bullets.join("\n")));
    }

    if let Some(judgement) = judgement {
        push_scores(&mut out, judgement);
        if !judgement.passed() {
            push_line(&mut out, &format!("{APPROVAL_NOTE}\n"));
        }
        push_breakdown(&mut out, judgement);
    } else if !reasons.is_empty() {
        for item in reasons {
            push_line(&mut out, &format!("- **{}**", capitalize_first(&item.reason)));
            for finding in &item.findings {
                push_line(&mut out, &format!("  - {finding}"));
            }
        }
        push_line(&mut out, &format!("\n{APPROVAL_NOTE}"));
    }

    out
}

/// Lists the scores that did not pass with the model's top concern, then the ones that passed.
fn push_scores(out: &mut String, summary: &ReviewClassifierSummary) {
    let failed: Vec<&ClassifierScore> = summary.answers.iter().filter(|a| a.result != ReviewResult::Pass).collect();
    let passed: Vec<&ClassifierScore> = summary.answers.iter().filter(|a| a.result == ReviewResult::Pass).collect();
    let total = summary.answers.len();

    if !failed.is_empty() {
        let noun = if total == 1 { "check" } else { "checks" };
        push_line(out, &format!("**{} of {total} {noun} did not pass:**\n", failed.len()));
        for item in &failed {
            let doubt_note = match &item.doubt {
                Some(doubt) => format!(" *(top concern: `{}` at {})*", doubt.choice, format_percent(doubt.probability)),
                None => String::new(),
            };
            push_line(
                out,
                &format!(
                    "- **`{}`** - **{}** toward merging{}{doubt_note}",
                    item.name,
                    format_percent(item.merging_probability),
                    item.unmet_floor.map_or_else(String::new, |floor| format!(", needs {}", format_percent(floor)))
                ),
            );
            if let Some(doubt) = &item.doubt
                && !doubt.criteria.is_empty()
            {
                push_line(out, &format!("  > {}", doubt.criteria));
            }
        }
        out.push('\n');
    }

    if !passed.is_empty() {
        let parts: Vec<String> =
            passed.iter().map(|a| format!("`{}` ({})", a.name, format_percent(a.merging_probability))).collect();
        push_line(out, &format!("**Passed:** {}\n", parts.join(" · ")));
    }
}

/// Renders a collapsed table of every score with each choice's probability.
fn push_breakdown(out: &mut String, summary: &ReviewClassifierSummary) {
    push_line(out, "<details>");
    push_line(
        out,
        &format!(
            "<summary>Full classifier breakdown ({} · {} tokens)</summary>\n",
            summary.model, summary.input_tokens
        ),
    );
    push_line(out, "| Status | Check | Question | Top answer | Merging | Breakdown |");
    push_line(out, "|---|---|---|---|---|---|");
    for item in &summary.answers {
        let status = result_label(item.result);
        let breakdown = format_breakdown(item);
        push_line(
            out,
            &format!(
                "| {status} | `{}` | {} | `{}` | {} | {breakdown} |",
                item.name,
                item.question,
                item.choice,
                format_percent(item.merging_probability)
            ),
        );
    }
    push_line(out, "\n</details>");
}

const fn result_label(result: ReviewResult) -> &'static str {
    match result {
        ReviewResult::Pass => "Pass",
        ReviewResult::Fix => "Fix",
        ReviewResult::Hold => "Hold",
    }
}

fn push_line(out: &mut String, line: &str) {
    out.push_str(line);
    out.push('\n');
}

fn format_breakdown(score: &ClassifierScore) -> String {
    let mut entries: Vec<(&String, &f64)> = score.probabilities.iter().collect();
    entries.sort_by(|(_, a), (_, b)| b.total_cmp(a));
    entries
        .into_iter()
        .map(|(choice, prob)| {
            let pct = format_percent(*prob);
            if score.merges_on.iter().any(|m| m == choice) {
                format!("**{choice} {pct}**")
            } else {
                format!("{choice} {pct}")
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn format_percent(value: f64) -> String {
    let rounded = (value * 100.0).round();
    format!("{rounded:.0}%")
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;

    use super::{ALLOWED_BY_MARKER, ReviewClassifierSummary, render_summary};
    use crate::config::ReviewResult;
    use crate::triage::classifiers::{ClassifierDoubt, ClassifierScore};

    fn passing(name: &str, merging_probability: f64) -> ClassifierScore {
        ClassifierScore {
            name: name.into(),
            question: format!("Does `{name}` hold?"),
            choice: "clean".into(),
            merging_probability,
            merges_on: vec!["clean".into()],
            probabilities: BTreeMap::from([
                ("clean".into(), merging_probability),
                ("restates".into(), 1.0 - merging_probability),
            ]),
            doubt: None,
            unmet_floor: (merging_probability < 0.8).then_some(0.8),
            result: ReviewResult::Pass,
        }
    }

    fn failing(name: &str, merging_probability: f64, result: ReviewResult) -> ClassifierScore {
        ClassifierScore { choice: "restates".into(), result, ..passing(name, merging_probability) }
    }

    fn scored(model: &str, answers: Vec<ClassifierScore>) -> ReviewClassifierSummary {
        ReviewClassifierSummary { model: model.into(), input_tokens: 1200, answers }
    }

    #[test]
    fn a_summary_names_each_attribution_line_the_marker_let_through_and_otherwise_says_nothing_of_the_marker() {
        // Setup
        let allowed = ["commit 1111111: Co-Authored-By: Claude".to_owned(), "description: Generated".to_owned()];

        // Execute
        let named = render_summary("Passed", &[], None, NonZeroUsize::new(1), &allowed);
        let without = render_summary("Passed", &[], None, NonZeroUsize::new(1), &[]);

        // Assert
        let note =
            format!("{ALLOWED_BY_MARKER}\n\n- commit 1111111: Co-Authored-By: Claude\n- description: Generated\n\n");
        assert!(named.contains(&note), "{named}");
        assert!(!without.contains(ALLOWED_BY_MARKER), "{without}");
    }

    #[test]
    fn summary_without_a_size_limit_says_the_limit_is_off() {
        let note = "> Size limit off: max_diff_lines = 0 holds no change for its size.";

        let off = render_summary("May merge on its own", &[], None, None, &[]);
        let limited = render_summary("May merge on its own", &[], None, NonZeroUsize::new(500), &[]);

        assert!(off.starts_with(&format!("## May merge on its own\n\n{note}\n")), "{off}");
        assert!(!limited.contains("Size limit off"), "{limited}");
    }

    #[test]
    fn a_summary_lists_passing_rules_apart_and_offers_an_approval_only_when_a_rule_did_not_pass() {
        // Setup
        let all_pass = scored("jev-1.14.0", vec![passing("diff", 0.95)]);
        let one_sent_back = scored("jev-1.14.0", vec![passing("diff", 0.95), failing("scope", 0.6, ReviewResult::Fix)]);

        // Execute
        let [clean, mixed] = [&all_pass, &one_sent_back]
            .map(|judgement| render_summary("Verdict", &[], Some(judgement), NonZeroUsize::new(500), &[]));

        // Assert
        assert!(!clean.contains("Approve the head commit"), "{clean}");
        assert!(mixed.contains("Approve the head commit"), "{mixed}");
        assert!(mixed.contains("**1 of 2 checks did not pass:**"), "{mixed}");
        assert!(mixed.contains("**Passed:** `diff` (95%)\n"), "{mixed}");
    }

    #[test]
    fn renders_classifier_hold_summary_with_bypass_note_and_breakdown() {
        let mut held = failing("diff", 0.25, ReviewResult::Hold);
        held.doubt = Some(ClassifierDoubt {
            choice: "restates".into(),
            probability: 0.75,
            criteria: "Changes something else.".into(),
        });
        let judgement = scored("jev-1.14.0", vec![held]);

        let summary = render_summary("Requires maintainer review", &[], Some(&judgement), NonZeroUsize::new(500), &[]);

        assert!(summary.contains("**1 of 1 check did not pass:**"), "{summary}");
        assert!(
            summary.contains("- **`diff`** - **25%** toward merging, needs 80% *(top concern: `restates` at 75%)*")
        );
        assert!(summary.contains("  > Changes something else."));
        assert!(summary.contains("Approve the head commit to merge anyway."));
        assert!(!summary.contains("egregore:bypass"));
        assert!(summary.contains("<summary>Full classifier breakdown (jev-1.14.0 · 1200 tokens)</summary>"));
        assert!(summary.contains("| Hold | `diff` |"));
    }
}
