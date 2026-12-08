//! Deterministic review triage rules, issue reference parsing, and sign-off checks.

use serde::Deserialize;

use crate::attribution::attribution_lines;
use crate::config::{TrackerConfig, TrackerKind};
use crate::error::{Error, Result};
use crate::labels::EgregoreLabel;
use crate::ports::{CommitMessage, IssueEvent, IssueId, PrReview};

/// Name of the review triage commit status and GitHub workflow.
pub const REVIEW_TRIAGE: &str = "Review triage";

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

/// Review triage's conclusion on a pull request's head commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckConclusion {
    Success,
    ActionRequired,
}

impl CheckConclusion {
    /// Returns the conclusion as the ledger and the command line name it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::ActionRequired => "action_required",
        }
    }
}

/// Extracts the linked issue ID from a PR body or branch name according to `tracker`.
#[must_use]
pub fn extract_issue_id(body: &str, head_ref: &str, tracker: &TrackerConfig) -> Option<IssueId> {
    match tracker.kind {
        TrackerKind::GitHub => linked_issue_number(body, head_ref).map(IssueId::GitHub),
        TrackerKind::GitLab => linked_issue_number(body, head_ref).map(IssueId::GitLab),
        TrackerKind::Linear => {
            let team_key = tracker.team_key.as_deref()?;
            extract_linear_issue_id(body, head_ref, team_key).map(IssueId::Linear)
        }
    }
}

/// Returns the GitHub or GitLab issue number a pull request closes, from a `Closes #N` keyword in `body` or else from
/// `head_ref`, such as `egregore/issue-N`.
#[must_use]
pub fn linked_issue_number(body: &str, head_ref: &str) -> Option<u64> {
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

/// Returns whether the maintainer approved `head_sha` or keeps `egregore:bypass` on the pull request.
#[must_use]
pub fn maintainer_sign_off(
    maintainer: &str,
    head_sha: &str,
    reviews: &[PrReview],
    events: &[IssueEvent],
    labels: &[String],
) -> Option<SignOff> {
    let latest_review =
        reviews.iter().rfind(|r| r.author == maintainer && r.state != "COMMENTED" && r.state != "PENDING");
    if let Some(review) = latest_review
        && review.state == "APPROVED"
        && review.commit_id == head_sha
    {
        return Some(SignOff::ApprovedByMaintainer);
    }

    if bypassed_by_maintainer(maintainer, labels, events) {
        return Some(SignOff::BypassedByMaintainer);
    }

    None
}

/// Returns whether `egregore:bypass` is on the pull request and the maintainer added it most recently.
///
/// The bypass outlives new commits on purpose: the maintainer ends it by removing the label.
fn bypassed_by_maintainer(maintainer: &str, labels: &[String], events: &[IssueEvent]) -> bool {
    let bypass = EgregoreLabel::Bypass.name();
    labels.iter().any(|label| label == bypass)
        && events
            .iter()
            .rfind(|event| event.event == "labeled" && event.label.as_deref() == Some(bypass))
            .is_some_and(|event| event.actor.as_deref() == Some(maintainer))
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

/// Holds a change when any of its commits or its description attributes it to a model, naming each line that does.
///
/// Catches attribution in commits made with hooks skipped, which the `commit-msg` hook never saw.
#[must_use]
pub fn model_attribution_hold(commits: &[CommitMessage], description: &str) -> Option<HoldReason> {
    let in_commits = commits.iter().flat_map(|commit| {
        attribution_lines(&commit.message).into_iter().map(|line| format!("commit {}: {line}", commit.sha))
    });
    let in_description = attribution_lines(description).into_iter().map(|line| format!("description: {line}"));
    let findings: Vec<String> = in_commits.chain(in_description).collect();
    (!findings.is_empty()).then(|| HoldReason { reason: "carries model attribution".to_owned(), findings })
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
        HoldReason, SignOff, extract_issue_id, labelled_after_push, maintainer_sign_off, model_attribution_hold,
        parse_rule_command_output,
    };
    use crate::config::{TrackerConfig, TrackerKind};
    use crate::ports::{CommitMessage, IssueEvent, IssueId, PrReview};

    fn commit(sha: &str, message: &str) -> CommitMessage {
        CommitMessage { sha: sha.to_owned(), message: message.to_owned() }
    }

    #[test]
    fn attribution_in_any_commit_or_the_description_holds_naming_where_it_is() {
        let commits = [
            commit("1111111", "feat: add hooks"),
            commit("2222222", "fix: guard paths\n\nCo-Authored-By: Claude <noreply@anthropic.com>\n"),
        ];
        let description = "Closes #53\n\n🤖 Generated with [Claude Code](https://claude.com/claude-code)\n";

        assert_eq!(
            model_attribution_hold(&commits, description),
            Some(HoldReason {
                reason: "carries model attribution".to_owned(),
                findings: vec![
                    "commit 2222222: Co-Authored-By: Claude <noreply@anthropic.com>".to_owned(),
                    "description: 🤖 Generated with [Claude Code](https://claude.com/claude-code)".to_owned(),
                ],
            })
        );
    }

    #[test]
    fn change_without_attribution_is_not_held() {
        let commits = [commit("1111111", "feat: add hooks\n\nCo-Authored-By: Ada <ada@example.com>\n")];

        assert_eq!(model_attribution_hold(&commits, "Closes #53\n\n# Description\nAdd hooks.\n"), None);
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

    fn label_event(event: &str, actor: &str, created_at: &str) -> IssueEvent {
        IssueEvent {
            event: event.to_owned(),
            label: Some("egregore:bypass".to_owned()),
            actor: Some(actor.to_owned()),
            created_at: created_at.to_owned(),
        }
    }

    fn review(state: &str, commit_id: &str) -> PrReview {
        PrReview { author: "xarillian".to_owned(), state: state.to_owned(), commit_id: commit_id.to_owned() }
    }

    #[test]
    fn approval_of_the_head_commit_signs_off() {
        let reviews = [review("APPROVED", "headsha")];

        assert_eq!(
            maintainer_sign_off("xarillian", "headsha", &reviews, &[], &[]),
            Some(SignOff::ApprovedByMaintainer)
        );
    }

    #[test]
    fn approval_of_an_older_commit_does_not_sign_off() {
        let reviews = [review("APPROVED", "oldsha"), review("COMMENTED", "headsha")];

        assert_eq!(maintainer_sign_off("xarillian", "headsha", &reviews, &[], &[]), None);
    }

    #[test]
    fn bypass_added_before_newer_commits_still_signs_off() {
        let reviews = [review("APPROVED", "oldsha")];
        let labels = ["egregore:bypass".to_owned()];
        let events = [label_event("labeled", "xarillian", "2026-12-04T10:00:00Z")];

        assert_eq!(
            maintainer_sign_off("xarillian", "headsha", &reviews, &events, &labels),
            Some(SignOff::BypassedByMaintainer)
        );
    }

    #[test]
    fn removed_bypass_does_not_sign_off() {
        let events = [
            label_event("labeled", "xarillian", "2026-12-04T10:00:00Z"),
            label_event("unlabeled", "xarillian", "2026-12-04T11:00:00Z"),
        ];

        assert_eq!(maintainer_sign_off("xarillian", "headsha", &[], &events, &[]), None);
    }

    #[test]
    fn bypass_added_by_someone_else_does_not_sign_off() {
        let labels = ["egregore:bypass".to_owned()];
        let events = [label_event("labeled", "contributor", "2026-12-04T10:00:00Z")];

        assert_eq!(maintainer_sign_off("xarillian", "headsha", &[], &events, &labels), None);
    }

    #[test]
    fn bypass_re_added_by_someone_else_after_the_maintainer_does_not_sign_off() {
        let labels = ["egregore:bypass".to_owned()];
        let events = [
            label_event("labeled", "xarillian", "2026-12-04T10:00:00Z"),
            label_event("unlabeled", "contributor", "2026-12-04T11:00:00Z"),
            label_event("labeled", "contributor", "2026-12-04T12:00:00Z"),
        ];

        assert_eq!(maintainer_sign_off("xarillian", "headsha", &[], &events, &labels), None);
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
