//! Fixtures the adapters' unit tests share.

use egregore_factory_rules::ports::{Approval, HeadCi, Mergeability, OpenPullRequest, PullRequestOrigin};

/// Returns an open pull request from `head_ref` whose CI still runs.
pub(crate) fn open_pull_request(number: u64, head_ref: &str) -> OpenPullRequest {
    OpenPullRequest {
        opened_at: None,
        number,
        title: format!("Fix {number}"),
        head_sha: format!("sha-{number}"),
        head_ref: head_ref.to_owned(),
        base_ref: "main".to_owned(),
        labels: Vec::new(),
        ci: HeadCi::Unfinished,
        review_triage: None,
        lints: None,
        body: String::new(),
        label_actors: Vec::new(),
        mergeable: Mergeability::Clean,
        approval: Approval::None,
        origin: PullRequestOrigin::SameRepository,
        unresolved_threads: false,
    }
}
