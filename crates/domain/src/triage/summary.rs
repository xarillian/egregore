//! Action-first Markdown summary rendering for review triage check runs.

use crate::config::ProbabilityFloor;
use crate::triage::classifiers::ClassifierScore;
use crate::triage::review_rules::HoldReason;

/// Classifier summary metadata included in the Markdown check summary.
#[derive(Debug, Clone)]
pub struct ReviewClassifierSummary {
    pub model: String,
    pub input_tokens: u64,
    pub answers: Vec<ClassifierScore>,
}

/// Renders the action-first Markdown summary posted to the `Review triage` check run.
#[must_use]
pub fn render_summary(
    verdict: &str,
    floor: ProbabilityFloor,
    reasons: &[HoldReason],
    classifier: Option<&ReviewClassifierSummary>,
) -> String {
    let mut out = String::new();
    push_line(&mut out, &format!("## {verdict}"));
    out.push('\n');

    let bypass_note = "> **Override:** Approve the head commit or add the `egregore:bypass` label to merge anyway.";

    if let Some(summary) = classifier {
        let failed: Vec<&ClassifierScore> = summary.answers.iter().filter(|a| !a.allowed).collect();
        let passed: Vec<&ClassifierScore> = summary.answers.iter().filter(|a| a.allowed).collect();
        let total = summary.answers.len();

        if !failed.is_empty() {
            let noun = if total == 1 { "check" } else { "checks" };
            push_line(
                &mut out,
                &format!(
                    "**{} of {} {noun} fell below the {} merge threshold:**\n",
                    failed.len(),
                    total,
                    format_percent(floor.get())
                ),
            );
            for item in &failed {
                let doubt_note = match &item.doubt {
                    Some(doubt) => {
                        format!(" *(top concern: `{}` at {})*", doubt.choice, format_percent(doubt.probability))
                    }
                    None => String::new(),
                };
                push_line(
                    &mut out,
                    &format!(
                        "- **`{}`** - **{}** toward merging{doubt_note}",
                        item.name,
                        format_percent(item.merging_probability)
                    ),
                );
                if let Some(doubt) = &item.doubt
                    && !doubt.criteria.is_empty()
                {
                    push_line(&mut out, &format!("  > {}", doubt.criteria));
                }
            }
            out.push('\n');
        }

        if !passed.is_empty() {
            let parts: Vec<String> =
                passed.iter().map(|a| format!("`{}` ({})", a.name, format_percent(a.merging_probability))).collect();
            push_line(&mut out, &format!("**Passed:** {}\n", parts.join(" · ")));
        }

        if !failed.is_empty() {
            push_line(&mut out, &format!("{bypass_note}\n"));
        }

        push_line(&mut out, "<details>");
        push_line(
            &mut out,
            &format!(
                "<summary>Full classifier breakdown ({} · {} tokens)</summary>\n",
                summary.model, summary.input_tokens
            ),
        );
        push_line(&mut out, "| Status | Check | Question | Top answer | Merging | Breakdown |");
        push_line(&mut out, "|---|---|---|---|---|---|");
        for item in &summary.answers {
            let status = if item.allowed { "Pass" } else { "Hold" };
            let breakdown = format_breakdown(item);
            push_line(
                &mut out,
                &format!(
                    "| {status} | `{}` | {} | `{}` | {} | {breakdown} |",
                    item.name,
                    item.question,
                    item.choice,
                    format_percent(item.merging_probability)
                ),
            );
        }
        push_line(&mut out, "\n</details>");
    } else if !reasons.is_empty() {
        for item in reasons {
            push_line(&mut out, &format!("- **{}**", capitalize_first(&item.reason)));
            for finding in &item.findings {
                push_line(&mut out, &format!("  - {finding}"));
            }
        }
        push_line(&mut out, &format!("\n{bypass_note}"));
    }

    out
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

    use super::{ReviewClassifierSummary, render_summary};
    use crate::config::ProbabilityFloor;
    use crate::triage::classifiers::{ClassifierDoubt, ClassifierScore};

    #[test]
    fn renders_classifier_hold_summary_with_bypass_note_and_breakdown() {
        let summary = render_summary(
            "Requires maintainer review",
            ProbabilityFloor::default(),
            &[],
            Some(&ReviewClassifierSummary {
                model: "jev-1.14.0".into(),
                input_tokens: 1200,
                answers: vec![ClassifierScore {
                    name: "diff".into(),
                    question: "How far does `diff` depart?".into(),
                    choice: "different".into(),
                    merging_probability: 0.25,
                    merges_on: vec!["trivial".into(), "same_intent".into()],
                    probabilities: BTreeMap::from([("same_intent".into(), 0.25), ("different".into(), 0.75)]),
                    doubt: Some(ClassifierDoubt {
                        choice: "different".into(),
                        probability: 0.75,
                        criteria: "Changes something else.".into(),
                    }),
                    allowed: false,
                }],
            }),
        );
        assert!(summary.contains("1 of 1 check fell below the 80% merge threshold"));
        assert!(summary.contains("egregore:bypass"));
        assert!(summary.contains("| Hold | `diff` |"));
    }
}
