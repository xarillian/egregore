//! Which submitted specs `egregore spec pending` lists: those whose issue waits for a verdict.

use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::work_state::WaitsOn;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    IssueId, NewStoredSpec, RepoId, SpecReview, SpecRuling, SpecStore, SpecVerdict, StateStore as _, StoredSpec,
    WaitObservation,
};
use egregore_factory_workflows::spec::{SpecReviewProject, pending_spec_reviews};

use crate::spec_store::MemorySpecStore;
use crate::world::TestResult;

/// Saves a spec for `issue` and records that the daemon saw its issue waiting for a verdict.
fn submit(specs: &MemorySpecStore, repo: &RepoId, issue: u64, at: u64) -> Result<StoredSpec> {
    specs.save_spec(&NewStoredSpec {
        repo: repo.clone(),
        issue: IssueId::GitHub(issue),
        episode: 0,
        commit_sha: "abc123".to_owned(),
        author_id: format!("spec-#{issue}"),
        body: "1. Plan.".to_owned(),
        created_at: at,
    })
}

fn reviews_waiting(ledger: &SqliteLedger, repo: &RepoId, issues: &[u64]) -> Result<()> {
    let waits: Vec<WaitObservation> = issues
        .iter()
        .map(|issue| WaitObservation {
            work: format!("#{issue}"),
            condition: "spec_with_aeon".to_owned(),
            waits_on: WaitsOn::Aeon,
            reason: "its spec waits for the aeon's review".to_owned(),
            until: None,
        })
        .collect();
    ledger.observe_waits(repo, &waits, 1_000).map(drop)
}

fn pending(ledger: &SqliteLedger, specs: &MemorySpecStore) -> Result<Vec<(IssueId, SpecReview)>> {
    let projects = [SpecReviewProject { repo: RepoId::parse("acme/app")?, tracker: TrackerKind::GitHub }];
    let reviews = pending_spec_reviews(ledger, specs, &projects)?;
    Ok(reviews.into_iter().map(|pending| (pending.spec.issue, pending.review)).collect())
}

#[test]
fn a_spec_is_pending_until_the_aeon_or_the_operator_rules_on_it() -> TestResult {
    // Setup
    let (ledger, specs) = (SqliteLedger::open_in_memory()?, MemorySpecStore::new());
    let repo = RepoId::parse("acme/app")?;
    submit(&specs, &repo, 7, 300)?;
    let for_the_operator = submit(&specs, &repo, 8, 200)?;
    let approved = submit(&specs, &repo, 9, 100)?;
    reviews_waiting(&ledger, &repo, &[7, 8, 9])?;

    // Execute
    specs.send_spec_to_operator(&for_the_operator, "aeon", "It changes the board.", 400)?;
    let ruling = SpecRuling { verdict: SpecVerdict::Approved, by: "aeon".to_owned(), reason: String::new(), at: 400 };
    specs.rule_on_spec(&approved, &ruling)?;
    let listed = pending(&ledger, &specs)?;

    // Assert
    assert_eq!(
        listed,
        [(IssueId::GitHub(8), SpecReview::WithOperator), (IssueId::GitHub(7), SpecReview::WithAeon)],
        "oldest first"
    );
    Ok(())
}

#[test]
fn a_spec_from_a_project_not_configured_is_not_shown() -> TestResult {
    // Setup
    let (ledger, specs) = (SqliteLedger::open_in_memory()?, MemorySpecStore::new());
    let other = RepoId::parse("acme/other")?;
    submit(&specs, &other, 7, 100)?;
    reviews_waiting(&ledger, &other, &[7])?;

    // Execute
    let listed = pending(&ledger, &specs)?;

    // Assert
    assert!(listed.is_empty(), "{listed:?}");
    Ok(())
}
