//! Deterministic review triage rules, sign-off verification, and Markdown summary rendering.

use serde::Deserialize;

use crate::classifiers::ClassifierScore;
use crate::config::ProbabilityFloor;
use crate::error::{Error, Result};
use crate::github::{IssueEvent, PrReview};
use crate::labels::EgregoreLabel;

/// Deterministic reason a pull request is held for maintainer review.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HoldReason {
    pub reason: String,
    #[serde(default)]
    pub findings: Vec<String>,
}

/// Maintainer sign-off that passes review triage immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignOff {
    ApprovedByMaintainer,
    BypassedByMaintainer,
}

impl SignOff {
    /// Returns the human-readable check title for the sign-off.
    #[must_use]
    pub const fn verdict(self) -> &'static str {
        match self {
            Self::ApprovedByMaintainer => "Approved by the maintainer",
            Self::BypassedByMaintainer => "Bypassed by the maintainer",
        }
    }
}

/// GitHub check run conclusion produced by review triage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckConclusion {
    Success,
    ActionRequired,
}

impl CheckConclusion {
    /// Returns the GitHub API check run conclusion string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::ActionRequired => "action_required",
        }
    }
}

/// Jev summary metadata included in the Markdown check summary.
#[derive(Debug, Clone)]
pub struct ReviewJevSummary {
    pub model: String,
    pub input_tokens: u64,
    pub answers: Vec<ClassifierScore>,
}

/// Extracts the linked GitHub issue number from a PR body or branch name.
///
/// Checks PR body keywords (`Closes #N`, `Fixes #N`, `Resolves #N`) first, then falls back
/// to branch prefixes (`egregore/<N>-...`, `feature/<N>-...`, `fix/<N>-...`, `issue-<N>`).
#[must_use]
pub fn extract_issue_number(body: &str, head_ref: &str) -> Option<u64> {
    if let Some(number) = extract_issue_from_body(body) {
        return Some(number);
    }
    extract_issue_from_branch(head_ref)
}

fn extract_issue_from_body(body: &str) -> Option<u64> {
    let keywords = ["closes", "fixes", "resolves", "close", "fix", "resolve"];
    let mut tokens = body.split_whitespace().peekable();
    while let Some(token) = tokens.next() {
        let normalized = token.trim_end_matches(':');
        if keywords.iter().any(|kw| normalized.eq_ignore_ascii_case(kw))
            && let Some(next_token) = tokens.peek()
            && let Some(number) = parse_hash_issue_number(next_token)
        {
            return Some(number);
        }
    }
    None
}

fn parse_hash_issue_number(token: &str) -> Option<u64> {
    let trimmed = token.trim_start_matches('(').trim_end_matches([',', '.', ')', ';', ':']);
    let digits = trimmed.strip_prefix('#')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn extract_issue_from_branch(head_ref: &str) -> Option<u64> {
    let branch_tail = head_ref.rsplit('/').next().unwrap_or(head_ref);
    let candidate = branch_tail.strip_prefix("issue-").unwrap_or(branch_tail);
    let digits = candidate.split(['-', '_']).next()?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Returns whether the maintainer approved `head_sha` or applied `egregore:bypass` after the commit's CI run.
#[must_use]
pub fn maintainer_sign_off(
    maintainer: &str,
    head_sha: &str,
    reviews: &[PrReview],
    events: &[IssueEvent],
    labels: &[String],
    ci_created_at: Option<&str>,
) -> Option<SignOff> {
    let latest_review =
        reviews.iter().rfind(|r| r.author == maintainer && r.state != "COMMENTED" && r.state != "PENDING");
    if let Some(review) = latest_review
        && review.state == "APPROVED"
        && review.commit_id == head_sha
    {
        return Some(SignOff::ApprovedByMaintainer);
    }

    if labelled_after_push(EgregoreLabel::Bypass.name(), maintainer, labels, events, ci_created_at) {
        return Some(SignOff::BypassedByMaintainer);
    }

    None
}

/// Returns whether `label_name` is present on the PR and was added by `maintainer` after `ci_created_at`.
#[must_use]
pub fn labelled_after_push(
    label_name: &str,
    maintainer: &str,
    labels: &[String],
    events: &[IssueEvent],
    ci_created_at: Option<&str>,
) -> bool {
    let Some(pushed_at) = ci_created_at.filter(|s| !s.is_empty()) else {
        return false;
    };
    if !labels.iter().any(|l| l == label_name) {
        return false;
    }
    let latest_labelled = events
        .iter()
        .rfind(|event| {
            event.event == "labeled"
                && event.label.as_deref() == Some(label_name)
                && event.actor.as_deref() == Some(maintainer)
        })
        .map(|event| event.created_at.as_str());

    latest_labelled.is_some_and(|labelled_at| pushed_at < labelled_at)
}

/// Parses JSON-lines output emitted by a project's `review_rules_cmd`.
///
/// # Errors
///
/// Returns [`Error::RuleCommand`] if any non-empty stdout line is not a valid `HoldReason` JSON object.
pub fn parse_rule_command_output(stdout: &str) -> Result<Vec<HoldReason>> {
    let mut reasons = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let reason: HoldReason = serde_json::from_str(trimmed)
            .map_err(|err| Error::RuleCommand(format!("invalid JSON line `{trimmed}`: {err}")))?;
        reasons.push(reason);
    }
    Ok(reasons)
}

/// Renders the action-first Markdown summary posted to the `Review triage` check run.
#[must_use]
pub fn render_summary(
    verdict: &str,
    floor: ProbabilityFloor,
    reasons: &[HoldReason],
    jev: Option<&ReviewJevSummary>,
) -> String {
    let mut out = String::new();
    push_line(&mut out, &format!("## {verdict}"));
    out.push('\n');

    let bypass_note = "> **Override:** Approve the head commit or add the `egregore:bypass` label to merge anyway.";

    if let Some(jev) = jev {
        let failed: Vec<&ClassifierScore> = jev.answers.iter().filter(|a| !a.allowed).collect();
        let passed: Vec<&ClassifierScore> = jev.answers.iter().filter(|a| a.allowed).collect();
        let total = jev.answers.len();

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
            &format!("<summary>Full classifier breakdown ({} · {} tokens)</summary>\n", jev.model, jev.input_tokens),
        );
        push_line(&mut out, "| Status | Check | Question | Top answer | Merging | Breakdown |");
        push_line(&mut out, "|---|---|---|---|---|---|");
        for item in &jev.answers {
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

    use super::{
        HoldReason, ReviewJevSummary, SignOff, extract_issue_number, labelled_after_push, maintainer_sign_off,
        parse_rule_command_output, render_summary,
    };
    use crate::classifiers::{ClassifierDoubt, ClassifierScore};
    use crate::config::ProbabilityFloor;
    use crate::github::{IssueEvent, PrReview};

    #[test]
    fn extracts_issue_number_from_body_and_branch_names() {
        assert_eq!(extract_issue_number("Closes #42\n\nSummary", "egregore/99-other"), Some(42));
        assert_eq!(extract_issue_number("Fixes: #108.", "main"), Some(108));
        assert_eq!(extract_issue_number("No issue link", "egregore/17-add-sync"), Some(17));
        assert_eq!(extract_issue_number("No issue link", "feature/288-parse-sampling"), Some(288));
        assert_eq!(extract_issue_number("No issue link", "issue-55"), Some(55));
        assert_eq!(extract_issue_number("Nothing here", "cleanup"), None);
    }

    #[test]
    fn sign_off_requires_matching_head_approval_or_post_push_bypass() {
        let reviews = vec![
            PrReview { author: "xarillian".into(), state: "APPROVED".into(), commit_id: "oldsha".into() },
            PrReview { author: "xarillian".into(), state: "COMMENTED".into(), commit_id: "headsha".into() },
        ];
        let labels = vec!["egregore:bypass".into()];
        let stale_events = vec![IssueEvent {
            event: "labeled".into(),
            label: Some("egregore:bypass".into()),
            actor: Some("xarillian".into()),
            created_at: "2026-12-04T10:00:00Z".into(),
        }];

        assert_eq!(
            maintainer_sign_off("xarillian", "headsha", &reviews, &stale_events, &labels, Some("2026-12-04T10:05:00Z"),),
            None
        );

        let fresh_events = vec![IssueEvent {
            event: "labeled".into(),
            label: Some("egregore:bypass".into()),
            actor: Some("xarillian".into()),
            created_at: "2026-12-04T10:10:00Z".into(),
        }];
        assert_eq!(
            maintainer_sign_off("xarillian", "headsha", &reviews, &fresh_events, &labels, Some("2026-12-04T10:05:00Z"),),
            Some(SignOff::BypassedByMaintainer)
        );

        let approved =
            vec![PrReview { author: "xarillian".into(), state: "APPROVED".into(), commit_id: "headsha".into() }];
        assert_eq!(
            maintainer_sign_off("xarillian", "headsha", &approved, &[], &[], None),
            Some(SignOff::ApprovedByMaintainer)
        );
    }

    #[test]
    fn external_review_label_must_be_applied_by_maintainer_after_ci_start() {
        let labels = vec!["egregore:review".into()];
        let events = vec![IssueEvent {
            event: "labeled".into(),
            label: Some("egregore:review".into()),
            actor: Some("contributor".into()),
            created_at: "2026-12-04T12:00:00Z".into(),
        }];
        assert!(!labelled_after_push("egregore:review", "xarillian", &labels, &events, Some("2026-12-04T11:00:00Z")));
    }

    #[test]
    fn parses_rule_command_json_lines() {
        let stdout = "{\"reason\":\"adds panics\",\"findings\":[\"src/lib.rs:2\"]}\n\n";
        let reasons = parse_rule_command_output(stdout).expect("valid rule output");
        assert_eq!(reasons, vec![HoldReason { reason: "adds panics".into(), findings: vec!["src/lib.rs:2".into()] }]);
    }

    #[test]
    fn renders_jev_hold_summary_with_bypass_note_and_breakdown() {
        let summary = render_summary(
            "Requires maintainer review",
            ProbabilityFloor::default(),
            &[],
            Some(&ReviewJevSummary {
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
