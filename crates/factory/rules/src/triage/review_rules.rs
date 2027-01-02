//! Deterministic review triage rules, issue reference parsing, and sign-off checks.

pub use egregore_contracts::git::{HoldReason, parse_rule_command_output};

use crate::attribution::attribution_lines;
use crate::config::{TrackerConfig, TrackerKind};
use crate::model_attribution::ModelAttribution;
use crate::ports::{
    CommitMessage, ISSUE_SLUG_PREFIX, IssueEvent, IssueId, PrReview, PullRequest, PullRequestOrigin, StatusVerdict,
};

/// Name of the review triage commit status and GitHub workflow.
pub const REVIEW_TRIAGE: &str = "Review triage";

/// Name of the workflow that runs review triage and the lints. Its runs judge a pull request rather than build it.
pub const TRIAGE_WORKFLOW_NAME: &str = "Egregore";

/// Maintainer sign-off that passes review triage immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignOff {
    ApprovedByMaintainer,
}

impl SignOff {
    /// Returns the human-readable check title for the sign-off.
    #[must_use]
    pub const fn verdict(self) -> &'static str {
        match self {
            Self::ApprovedByMaintainer => "Approved by the maintainer",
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

/// Heads the verdict on a change that review triage sends back to its agent. The verdict concludes `action_required`, so
/// a daemon that does not know the heading holds the change for the maintainer.
pub const SENT_BACK_TO_AGENT: &str = "Sent back to the agent";

/// Returns whether `verdict`, a `Review triage` status, sends its change back to the agent.
#[must_use]
pub fn is_sent_back(verdict: &StatusVerdict) -> bool {
    verdict.failed() && verdict.description.starts_with(SENT_BACK_TO_AGENT)
}

/// Returns the rules that a verdict which [`is_sent_back`] names, each with the answer the decision model leaned to.
#[must_use]
pub fn sent_back_findings(verdict: &StatusVerdict) -> &str {
    let findings = verdict.description.strip_prefix(SENT_BACK_TO_AGENT).unwrap_or(&verdict.description);
    findings.trim_start_matches(": ")
}

/// Extracts the linked issue ID from a PR body or branch name according to `tracker`.
#[must_use]
pub fn extract_issue_id(body: &str, head_ref: &str, tracker: &TrackerConfig) -> Option<IssueId> {
    match tracker.kind {
        TrackerKind::GitHub | TrackerKind::GitLab | TrackerKind::Forgejo => {
            IssueId::from_number(tracker.kind, linked_issue_number(body, head_ref)?)
        }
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
    if let Some(number) = closed_reference(body, parse_hash_issue_number) {
        return Some(number);
    }

    let branch_tail = head_ref.rsplit('/').next().unwrap_or(head_ref);
    let candidate = branch_tail.strip_prefix(ISSUE_SLUG_PREFIX).unwrap_or(branch_tail);
    parse_digits(candidate.split(['-', '_']).next()?)
}

/// Returns the first issue `parse` reads from the word after a closing keyword in `body`.
fn closed_reference<T>(body: &str, parse: impl Fn(&str) -> Option<T>) -> Option<T> {
    let keywords = ["closes", "fixes", "resolves", "close", "fix", "resolve"];
    let words = body.split_whitespace();
    words.clone().zip(words.skip(1)).find_map(|(word, next)| {
        let word = word.trim_end_matches(':');
        keywords.iter().any(|keyword| word.eq_ignore_ascii_case(keyword)).then(|| parse(next)).flatten()
    })
}

fn parse_hash_issue_number(token: &str) -> Option<u64> {
    let trimmed = token.trim_start_matches('(').trim_end_matches([',', '.', ')', ';', ':']);
    parse_digits(trimmed.strip_prefix('#')?)
}

/// Parses a run of ASCII digits, refusing the leading `+` that `str::parse` accepts.
fn parse_digits(digits: &str) -> Option<u64> {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn extract_linear_issue_id(body: &str, head_ref: &str, team_key: &str) -> Option<String> {
    closed_reference(body, |word| find_linear_key_in_text(word, team_key))
        .or_else(|| find_linear_key_in_text(head_ref, team_key))
        .or_else(|| find_linear_key_in_text(body, team_key))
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

/// Returns whether the maintainer approved `head_sha`.
///
/// Only an `APPROVED` review by `maintainer` (case-insensitive) on the exact `head_sha` signs off. Retired labels such
/// as `egregore:bypass` sign off nothing.
#[must_use]
pub fn maintainer_sign_off(maintainer: &str, head_sha: &str, reviews: &[PrReview]) -> Option<SignOff> {
    let latest_review = reviews
        .iter()
        .rfind(|r| r.author.eq_ignore_ascii_case(maintainer) && r.state != "COMMENTED" && r.state != "PENDING");
    if let Some(review) = latest_review
        && review.state == "APPROVED"
        && review.commit_id == head_sha
    {
        return Some(SignOff::ApprovedByMaintainer);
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
                && event.actor.as_deref().is_some_and(|actor| actor.eq_ignore_ascii_case(maintainer))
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

/// Returns the model attribution the marker in `pr`'s body allows. A fork's marker allows nothing, since anyone can
/// type it into the description of their own pull request.
#[must_use]
pub fn marked_attribution(pr: &PullRequest) -> ModelAttribution {
    match pr.origin {
        PullRequestOrigin::SameRepository => ModelAttribution::in_body(&pr.body),
        PullRequestOrigin::Fork => ModelAttribution::Refused,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        HoldReason, SignOff, extract_issue_id, labelled_after_push, maintainer_sign_off, marked_attribution,
        model_attribution_hold, parse_rule_command_output,
    };
    use crate::config::{TrackerConfig, TrackerKind};
    use crate::model_attribution::ModelAttribution;
    use crate::ports::{CommitMessage, IssueEvent, IssueId, PrReview, PullRequest, PullRequestOrigin};

    fn marked(origin: PullRequestOrigin) -> PullRequest {
        PullRequest {
            node_id: String::new(),
            number: 1,
            title: String::new(),
            body: ModelAttribution::Allowed.mark_body("Closes #53"),
            head_sha: String::new(),
            head_ref: String::new(),
            base_ref: String::new(),
            base_sha: String::new(),
            author: String::new(),
            origin,
            labels: Vec::new(),
            auto_merge_enabled: false,
        }
    }

    #[test]
    fn a_marker_allows_attribution_only_on_a_pull_request_from_the_same_repository() {
        // Setup
        let pull_requests = [PullRequestOrigin::SameRepository, PullRequestOrigin::Fork].map(marked);

        // Execute
        let allowed = pull_requests.each_ref().map(marked_attribution);

        // Assert
        assert_eq!(allowed, [ModelAttribution::Allowed, ModelAttribution::Refused]);
    }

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
        assert_eq!(
            extract_issue_id("Builds on CHR-12. Closes CHR-197.", "feature/chr-42-fix", &linear),
            Some(IssueId::Linear("CHR-197".to_owned()))
        );
        assert_eq!(
            extract_issue_id("Builds on CHR-12.", "feature/chr-42-fix", &linear),
            Some(IssueId::Linear("CHR-42".to_owned()))
        );
        assert_eq!(
            extract_issue_id("For CHR-12.", "feature/other", &linear),
            Some(IssueId::Linear("CHR-12".to_owned()))
        );
    }

    fn review(state: &str, commit_id: &str) -> PrReview {
        PrReview { author: "xarillian".to_owned(), state: state.to_owned(), commit_id: commit_id.to_owned() }
    }

    #[test]
    fn approval_of_the_head_commit_signs_off() {
        let reviews = [review("APPROVED", "headsha")];

        assert_eq!(maintainer_sign_off("xarillian", "headsha", &reviews), Some(SignOff::ApprovedByMaintainer));
        assert_eq!(maintainer_sign_off("Xarillian", "headsha", &reviews), Some(SignOff::ApprovedByMaintainer));
    }

    #[test]
    fn approval_of_an_older_commit_does_not_sign_off() {
        let reviews = [review("APPROVED", "oldsha"), review("COMMENTED", "headsha")];

        assert_eq!(maintainer_sign_off("xarillian", "headsha", &reviews), None);
    }

    #[test]
    fn only_the_maintainers_own_approval_signs_off() {
        assert_eq!(maintainer_sign_off("xarillian", "headsha", &[]), None);
        let non_owner = [PrReview {
            author: "egregore-servitor[bot]".to_owned(),
            state: "APPROVED".to_owned(),
            commit_id: "headsha".to_owned(),
        }];
        assert_eq!(maintainer_sign_off("xarillian", "headsha", &non_owner), None);
    }

    #[test]
    fn external_review_label_must_be_applied_by_maintainer_after_ci_start() {
        // Setup
        let labels = vec!["egregore:review".into()];
        let other = vec![IssueEvent {
            event: "labeled".into(),
            label: Some("egregore:review".into()),
            actor: Some("contributor".into()),
            created_at: "2026-12-04T12:00:00Z".into(),
        }];
        let maintainer_mixed_case = vec![IssueEvent {
            event: "labeled".into(),
            label: Some("egregore:review".into()),
            actor: Some("Xarillian".into()),
            created_at: "2026-12-04T12:00:00Z".into(),
        }];

        // Execute
        let by_other =
            labelled_after_push("egregore:review", "xarillian", &labels, &other, Some("2026-12-04T11:00:00Z"));
        let by_maintainer = labelled_after_push(
            "egregore:review",
            "xarillian",
            &labels,
            &maintainer_mixed_case,
            Some("2026-12-04T11:00:00Z"),
        );

        // Assert
        assert!(!by_other);
        assert!(by_maintainer);
    }

    #[test]
    fn parses_rule_command_json_lines() {
        let stdout = "{\"reason\":\"adds panics\",\"findings\":[\"src/lib.rs:2\"]}\n\n";
        let reasons = parse_rule_command_output(stdout).expect("valid rule output");
        assert_eq!(reasons, vec![HoldReason { reason: "adds panics".into(), findings: vec!["src/lib.rs:2".into()] }]);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::linked_issue_number;
    use crate::ports::IssueId;

    proptest! {
        #[test]
        fn a_closing_keyword_links_its_issue_from_anywhere_in_the_body(
            before in "([a-z]{1,8}[ \\n]){0,6}",
            keyword in prop::sample::select(vec!["Closes", "closes:", "FIXES", "Resolve", "fix"]),
            number in any::<u64>(),
            after in "[.,;:)]?( [a-z]{1,8}){0,6}",
            branch in "[a-z]{1,8}/[0-9]{1,4}-[a-z]{1,8}",
        ) {
            // Setup
            let body = format!("{before}{keyword} #{number}{after}");

            // Execute
            let linked = linked_issue_number(&body, &branch);

            // Assert
            prop_assert_eq!(linked, Some(number));
        }

        #[test]
        fn a_daemon_branch_links_its_issue_when_the_body_names_none(number in any::<u64>(), body in "([a-z]{1,8} ){0,6}") {
            // Setup
            let branch = IssueId::GitHub(number).issue_branch();

            // Execute
            let linked = linked_issue_number(&body, &branch);

            // Assert
            prop_assert_eq!(linked, Some(number));
        }
    }
}
