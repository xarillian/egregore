//! What a reported snag is known by, and what the issue it files is called.

use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::ports::{RepoId, SnagInput, SnagKind};
use egregore_factory_workflows::snags::{report_snag, snag_fingerprint};
use egregore_test_support::http::{MockHttpServer, MockResponse};

#[test]
fn reports_that_differ_only_in_spacing_and_case_are_one_snag_and_any_other_difference_makes_another() {
    // Setup
    let reported = (SnagKind::Repair, "acme/app", "cargo is not on PATH");
    let same = (SnagKind::Repair, " Acme/App ", "Cargo is  not\non PATH ");
    let others = [
        (SnagKind::Improvement, "acme/app", "cargo is not on PATH"),
        (SnagKind::Repair, "acme/site", "cargo is not on PATH"),
        (SnagKind::Repair, "acme/app", "node is not on PATH"),
    ];

    // Execute
    let fingerprint = |(kind, repo, summary)| snag_fingerprint(kind, repo, summary);
    let (first, again, different) = (fingerprint(reported), fingerprint(same), others.map(fingerprint));

    // Assert
    assert_eq!(again, first);
    assert!(!different.contains(&first), "{different:?}");
}

#[test]
fn the_issue_of_a_snag_has_the_summary_on_one_line_and_cut_to_72_characters_as_its_title() {
    // Setup
    let gitlab = MockHttpServer::with_responses([MockResponse::json(201, r#"{"iid":7}"#)]).expect("mock GitLab");
    let repo = RepoId::parse("acme/app").expect("repo");
    let tracker = GitLabAdapter::with_api_base(repo, gitlab.base_url(), "tok");
    let snag = SnagInput {
        kind: SnagKind::Repair,
        repo: "acme/app".to_owned(),
        model: "claude-sonnet".to_owned(),
        summary: "cargo is not on PATH\nin shells that the daemon launches, so every build step of the agent fails"
            .to_owned(),
        hypothesis: None,
    };

    // Execute
    report_snag(&SqliteLedger::open_in_memory().expect("ledger"), Some(&tracker), &snag).expect("snag");

    // Assert
    let filed: serde_json::Value = serde_json::from_str(&gitlab.requests()[0].body).expect("the filed issue");
    assert_eq!(
        filed["title"],
        "[self-repair] cargo is not on PATH in shells that the daemon launches, so every bui..."
    );
}
