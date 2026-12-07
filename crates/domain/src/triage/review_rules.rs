//! Deterministic review triage rules, issue reference parsing, and sign-off checks.

use serde::Deserialize;

use crate::config::{TrackerConfig, TrackerKind};
use crate::error::{Error, Result};
use crate::labels::EgregoreLabel;
use crate::ports::{IssueEvent, IssueId, PrReview};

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

/// Counts the lines a unified diff adds or removes, as a forge counts a pull request's additions and deletions.
///
/// Only lines inside hunks count, so a file header never does, even when a removed line itself starts with `--`.
#[must_use]
pub fn changed_lines(diff: &str) -> usize {
    let mut in_hunk = false;
    let mut count = 0;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        } else if line.starts_with("@@") {
            in_hunk = true;
        } else if in_hunk && (line.starts_with('+') || line.starts_with('-')) {
            count += 1;
        }
    }
    count
}

/// Extracts the linked issue ID from a PR body or branch name according to `tracker`.
#[must_use]
pub fn extract_issue_id(body: &str, head_ref: &str, tracker: &TrackerConfig) -> Option<IssueId> {
    match tracker.kind {
        TrackerKind::GitHub => extract_github_issue_id(body, head_ref).map(IssueId::GitHub),
        TrackerKind::GitLab => extract_github_issue_id(body, head_ref).map(IssueId::GitLab),
        TrackerKind::Linear => {
            let team_key = tracker.team_key.as_deref()?;
            extract_linear_issue_id(body, head_ref, team_key).map(IssueId::Linear)
        }
    }
}

fn extract_github_issue_id(body: &str, head_ref: &str) -> Option<u64> {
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

    let branch_tail = head_ref.rsplit('/').next().unwrap_or(head_ref);
    let candidate = branch_tail.strip_prefix("issue-").unwrap_or(branch_tail);
    let digits = candidate.split(['-', '_']).next()?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn parse_hash_issue_number(token: &str) -> Option<u64> {
    let trimmed = token.trim_start_matches('(').trim_end_matches([',', '.', ')', ';', ':']);
    let digits = trimmed.strip_prefix('#')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn extract_linear_issue_id(body: &str, head_ref: &str, team_key: &str) -> Option<String> {
    if let Some(found) = find_linear_key_in_text(body, team_key) {
        return Some(found);
    }
    find_linear_key_in_text(head_ref, team_key)
}

fn find_linear_key_in_text(text: &str, team_key: &str) -> Option<String> {
    let upper_prefix = format!("{}-", team_key.to_ascii_uppercase());
    for raw_token in text.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-') {
        let upper = raw_token.to_ascii_uppercase();
        if let Some(rest) = upper.strip_prefix(&upper_prefix) {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if !digits.is_empty() {
                return Some(format!("{upper_prefix}{digits}"));
            }
        }
    }
    None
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

#[cfg(test)]
mod tests {
    use super::{
        HoldReason, SignOff, changed_lines, extract_issue_id, labelled_after_push, maintainer_sign_off,
        parse_rule_command_output,
    };
    use crate::config::{TrackerConfig, TrackerKind};
    use crate::ports::{IssueEvent, IssueId, PrReview};

    #[test]
    fn changed_lines_counts_additions_and_removals_inside_hunks_only() {
        let diff = "diff --git a/x.sql b/x.sql\n--- a/x.sql\n+++ b/x.sql\n@@ -1,3 +1,3 @@\n context\n--- a removed SQL comment\n+-- an added SQL comment\n+select 1;\ndiff --git a/y b/y\nnew file mode 100644\n--- /dev/null\n+++ b/y\n@@ -0,0 +1 @@\n+y\n";

        assert_eq!(changed_lines(diff), 4);
    }

    #[test]
    fn changed_lines_of_an_empty_diff_is_zero() {
        assert_eq!(changed_lines(""), 0);
    }

    #[test]
    fn extracts_github_and_linear_issue_ids_from_body_and_branch() {
        let github = TrackerConfig::default();
        assert_eq!(extract_issue_id("Closes #42\n\nSummary", "egregore/99-other", &github), Some(IssueId::GitHub(42)));
        assert_eq!(extract_issue_id("No issue link", "egregore/17-add-sync", &github), Some(IssueId::GitHub(17)));
        assert_eq!(extract_issue_id("Nothing here", "cleanup", &github), None);

        let linear =
            TrackerConfig { kind: TrackerKind::Linear, team_key: Some("CHR".to_owned()), ..TrackerConfig::default() };
        assert_eq!(
            extract_issue_id("Closes [CHR-197](https://linear.app/x)", "feature/other", &linear),
            Some(IssueId::Linear("CHR-197".to_owned()))
        );
        assert_eq!(
            extract_issue_id("No body link", "feature/chr-42-fix-thing", &linear),
            Some(IssueId::Linear("CHR-42".to_owned()))
        );
        assert_eq!(extract_issue_id("No body link", "feature/other", &linear), None);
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
}
