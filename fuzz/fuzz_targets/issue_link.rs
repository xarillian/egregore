//! Fuzzes the search for the issue a pull request closes. The first line is the branch and the rest is the body.

#![no_main]

use egregore_factory_rules::config::{TrackerConfig, TrackerKind};
use egregore_factory_rules::ports::IssueId;
use egregore_factory_rules::triage::review_rules::extract_issue_id;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    let (branch, body) = text.split_once('\n').unwrap_or((text, ""));
    for kind in [TrackerKind::GitHub, TrackerKind::GitLab, TrackerKind::Forgejo, TrackerKind::Linear] {
        let tracker = TrackerConfig { kind, team_key: Some("ENG".to_owned()), ..TrackerConfig::default() };
        let named = match extract_issue_id(body, branch, &tracker) {
            Some(IssueId::GitHub(number) | IssueId::GitLab(number) | IssueId::Forgejo(number)) => number.to_string(),
            Some(IssueId::Linear(key)) => key,
            None => continue,
        };
        assert!(text.to_ascii_uppercase().contains(&named), "{named} is not in the text");
    }
});
