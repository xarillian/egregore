//! Action-first Markdown summary rendering for the review triage job summary.

use std::iter;
use std::num::NonZeroUsize;

use crate::config::ProbabilityFloor;
use crate::triage::classifiers::ClassifierScore;
use crate::triage::review_rules::HoldReason;

/// Scores a decision model gave one set of review classifiers or lints, with the floor they were judged against.
#[derive(Debug, Clone)]
pub struct ReviewClassifierSummary {
    pub model: String,
    pub input_tokens: u64,
    pub floor: ProbabilityFloor,
    pub answers: Vec<ClassifierScore>,
}

/// Scores a decision model gave a change that passed the fixed rules, covering review classifiers and any lints.
#[derive(Debug, Clone)]
pub struct ReviewJudgement {
    pub classifiers: ReviewClassifierSummary,
    pub lints: Option<ReviewClassifierSummary>,
}

impl ReviewJudgement {
    /// Returns whether every classifier allows the change. Lints are feedback for the implementing agent and never
    /// hold it.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.classifiers.answers.iter().all(|score| score.allowed)
    }

    /// Returns the classifiers' summary, then the lints' when there are lints.
    pub fn summaries(&self) -> impl Iterator<Item = &ReviewClassifierSummary> {
        iter::once(&self.classifiers).chain(&self.lints)
    }

    fn groups(&self) -> impl Iterator<Item = (&'static Group, &ReviewClassifierSummary)> {
        iter::once((&CLASSIFIERS, &self.classifiers)).chain(self.lints.as_ref().map(|lints| (&LINTS, lints)))
    }
}

/// How the summary names one set of model-judged scores.
struct Group {
    noun: &'static str,
    /// What the floor is to this group, such as the merge threshold.
    floor: &'static str,
    /// Says what happens to the failing scores, after their list.
    consequence: Option<&'static str>,
    passed: &'static str,
    breakdown: &'static str,
    /// Status a failing score shows in the breakdown.
    failed: &'static str,
}

const CLASSIFIERS: Group = Group {
    noun: "check",
    floor: "merge threshold",
    consequence: None,
    passed: "Passed",
    breakdown: "classifier",
    failed: "Hold",
};
const LINTS: Group = Group {
    noun: "lint",
    floor: "lint floor",
    consequence: Some("> Lints never hold the merge. The implementing agent fixes what a failing lint names."),
    passed: "Lints passed",
    breakdown: "lint",
    failed: "Fail",
};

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
    judgement: Option<&ReviewJudgement>,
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
        for (group, summary) in judgement.groups() {
            push_scores(&mut out, group, summary);
        }
        if !judgement.passed() {
            push_line(&mut out, &format!("{APPROVAL_NOTE}\n"));
        }
        for (group, summary) in judgement.groups() {
            push_breakdown(&mut out, group, summary);
        }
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

/// Lists the scores under the floor with the model's top concern, then the ones that passed.
fn push_scores(out: &mut String, group: &Group, summary: &ReviewClassifierSummary) {
    let failed: Vec<&ClassifierScore> = summary.answers.iter().filter(|a| !a.allowed).collect();
    let passed: Vec<&ClassifierScore> = summary.answers.iter().filter(|a| a.allowed).collect();
    let total = summary.answers.len();

    if !failed.is_empty() {
        let noun = if total == 1 { group.noun.to_owned() } else { format!("{}s", group.noun) };
        push_line(
            out,
            &format!(
                "**{} of {total} {noun} fell below the {} {}:**\n",
                failed.len(),
                format_percent(summary.floor.get()),
                group.floor
            ),
        );
        for item in &failed {
            let doubt_note = match &item.doubt {
                Some(doubt) => format!(" *(top concern: `{}` at {})*", doubt.choice, format_percent(doubt.probability)),
                None => String::new(),
            };
            push_line(
                out,
                &format!(
                    "- **`{}`** - **{}** toward merging{doubt_note}",
                    item.name,
                    format_percent(item.merging_probability)
                ),
            );
            if let Some(doubt) = &item.doubt
                && !doubt.criteria.is_empty()
            {
                push_line(out, &format!("  > {}", doubt.criteria));
            }
        }
        out.push('\n');
        if let Some(consequence) = group.consequence {
            push_line(out, &format!("{consequence}\n"));
        }
    }

    if !passed.is_empty() {
        let parts: Vec<String> =
            passed.iter().map(|a| format!("`{}` ({})", a.name, format_percent(a.merging_probability))).collect();
        push_line(out, &format!("**{}:** {}\n", group.passed, parts.join(" · ")));
    }
}

/// Renders a collapsed table of every score with each choice's probability.
fn push_breakdown(out: &mut String, group: &Group, summary: &ReviewClassifierSummary) {
    push_line(out, "<details>");
    push_line(
        out,
        &format!(
            "<summary>Full {} breakdown ({} · {} tokens)</summary>\n",
            group.breakdown, summary.model, summary.input_tokens
        ),
    );
    push_line(out, "| Status | Check | Question | Top answer | Merging | Breakdown |");
    push_line(out, "|---|---|---|---|---|---|");
    for item in &summary.answers {
        let status = if item.allowed { "Pass" } else { group.failed };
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

    use super::{ALLOWED_BY_MARKER, ReviewClassifierSummary, ReviewJudgement, render_summary};
    use crate::config::ProbabilityFloor;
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
            allowed: true,
        }
    }

    fn holding(name: &str, merging_probability: f64) -> ClassifierScore {
        ClassifierScore { choice: "restates".into(), allowed: false, ..passing(name, merging_probability) }
    }

    fn scored(model: &str, floor: f64, answers: Vec<ClassifierScore>) -> ReviewClassifierSummary {
        ReviewClassifierSummary {
            model: model.into(),
            input_tokens: 1200,
            floor: ProbabilityFloor::new(floor).expect("floor"),
            answers,
        }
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
    fn renders_classifier_hold_summary_with_bypass_note_and_breakdown() {
        let mut held = holding("diff", 0.25);
        held.doubt = Some(ClassifierDoubt {
            choice: "restates".into(),
            probability: 0.75,
            criteria: "Changes something else.".into(),
        });
        let judgement = ReviewJudgement { classifiers: scored("jev-1.14.0", 0.8, vec![held]), lints: None };

        let summary = render_summary("Requires maintainer review", &[], Some(&judgement), NonZeroUsize::new(500), &[]);

        assert!(summary.contains("**1 of 1 check fell below the 80% merge threshold:**"), "{summary}");
        assert!(summary.contains("- **`diff`** - **25%** toward merging *(top concern: `restates` at 75%)*"));
        assert!(summary.contains("  > Changes something else."));
        assert!(summary.contains("Approve the head commit to merge anyway."));
        assert!(!summary.contains("egregore:bypass"));
        assert!(summary.contains("<summary>Full classifier breakdown (jev-1.14.0 · 1200 tokens)</summary>"));
        assert!(summary.contains("| Hold | `diff` |"));
        assert!(!summary.contains("lint"), "a repository without lints shows none: {summary}");
    }

    #[test]
    fn failing_lint_shows_under_its_own_floor_as_feedback_without_holding() {
        let judgement = ReviewJudgement {
            classifiers: scored("jev-1.14.0", 0.8, vec![passing("diff", 0.95)]),
            lints: Some(scored("jev-1.14.0", 0.9, vec![holding("lint:comments", 0.85), passing("lint:names", 0.93)])),
        };

        let summary = render_summary("May merge on its own", &[], Some(&judgement), NonZeroUsize::new(500), &[]);

        assert!(judgement.passed());
        assert!(summary.contains("**Passed:** `diff` (95%)"), "{summary}");
        assert!(summary.contains("**1 of 2 lints fell below the 90% lint floor:**"), "{summary}");
        assert!(summary.contains("- **`lint:comments`** - **85%** toward merging\n"), "{summary}");
        assert!(
            summary.contains("> Lints never hold the merge. The implementing agent fixes what a failing lint names.")
        );
        assert!(summary.contains("**Lints passed:** `lint:names` (93%)"), "{summary}");
        assert!(!summary.contains("egregore:bypass"), "{summary}");
        assert!(summary.contains("<summary>Full lint breakdown (jev-1.14.0 · 1200 tokens)</summary>"), "{summary}");
        assert!(summary.contains("| Fail | `lint:comments` |"), "{summary}");
        assert!(summary.contains("| Pass | `lint:names` |"), "{summary}");
    }

    #[test]
    fn single_failing_lint_is_counted_in_the_singular() {
        let judgement = ReviewJudgement {
            classifiers: scored("jev-1.14.0", 0.8, vec![passing("diff", 0.95)]),
            lints: Some(scored("jev-1.14.0", 0.8, vec![holding("lint:comments", 0.3)])),
        };

        let summary = render_summary("May merge on its own", &[], Some(&judgement), NonZeroUsize::new(500), &[]);

        assert!(summary.contains("**1 of 1 lint fell below the 80% lint floor:**"), "{summary}");
    }

    #[test]
    fn passing_classifiers_and_lints_need_no_bypass() {
        let judgement = ReviewJudgement {
            classifiers: scored("jev-1.14.0", 0.8, vec![passing("diff", 0.95)]),
            lints: Some(scored("jev-1.14.0", 0.8, vec![passing("lint:comments", 0.8)])),
        };

        let summary = render_summary("May merge on its own", &[], Some(&judgement), NonZeroUsize::new(500), &[]);

        assert!(judgement.passed());
        assert!(summary.contains("**Lints passed:** `lint:comments` (80%)"), "{summary}");
        assert!(!summary.contains("fell below"), "{summary}");
        assert!(!summary.contains("egregore:bypass"), "{summary}");
    }

    #[test]
    fn failing_classifier_fails_the_judgement_even_when_every_lint_passes() {
        let judgement = ReviewJudgement {
            classifiers: scored("jev-1.14.0", 0.8, vec![holding("diff", 0.5)]),
            lints: Some(scored("jev-1.14.0", 0.8, vec![passing("lint:comments", 0.9)])),
        };

        assert!(!judgement.passed());
    }
}
