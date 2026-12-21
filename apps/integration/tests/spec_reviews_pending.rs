//! Which submitted specs `egregore spec pending` lists: those waiting inside their review window.

mod support;

use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{IssueId, LedgerStore, RepoId, SpecReviewOutcome, SpecStore};
use egregore_factory_workflows::spec::{SpecReviewProject, pending_spec_reviews};

const WINDOW_MINUTES: u64 = 30;

fn request_review(ledger: &SqliteLedger, issue: u64, episode: u64, at: u64) -> Result<()> {
    let key = EffectKey {
        kind: EffectKind::SpecReviewRequest,
        subject: format!("acme/app {issue}"),
        event: format!("episode {episode}"),
    };
    ledger.record_effect(&key, at)
}

fn waiting(ledger: &SqliteLedger, specs: &dyn SpecStore, now: u64) -> Result<Vec<(IssueId, u64)>> {
    let projects = [SpecReviewProject {
        repo: RepoId::parse("acme/app")?,
        tracker: TrackerKind::GitHub,
        window_minutes: WINDOW_MINUTES,
    }];
    Ok(pending_spec_reviews(ledger, specs, &projects, now)?
        .iter()
        .map(|review| (review.issue.clone(), review.closes_at_epoch_secs))
        .collect())
}

#[test]
fn a_submitted_spec_waits_until_it_is_reviewed_or_its_window_closes() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let specs = support::spec_store::MemorySpecStore::new();
    request_review(&ledger, 7, 0, 1_000).expect("request review");
    request_review(&ledger, 8, 0, 1_000).expect("request review");

    // Execute / Assert
    assert_eq!(
        waiting(&ledger, &specs, 1_500).expect("pending"),
        [(IssueId::GitHub(7), 2_800), (IssueId::GitHub(8), 2_800)]
    );

    specs
        .record_spec_verdict(
            &RepoId::parse("acme/app").expect("repo"),
            &IssueId::GitHub(7),
            0,
            SpecReviewOutcome::Approved,
            1_600,
        )
        .expect("review");
    assert_eq!(waiting(&ledger, &specs, 1_700).expect("pending"), [(IssueId::GitHub(8), 2_800)]);

    assert!(
        waiting(&ledger, &specs, 2_800).expect("pending").is_empty(),
        "the hand-over goes ahead once the window closes"
    );
}

#[test]
fn a_request_from_a_project_not_configured_is_not_shown() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let specs = support::spec_store::MemorySpecStore::new();
    let key = EffectKey {
        kind: EffectKind::SpecReviewRequest,
        subject: "acme/other 7".to_owned(),
        event: "episode 0".to_owned(),
    };
    ledger.record_effect(&key, 1_000).expect("request review");

    // Execute / Assert
    assert!(waiting(&ledger, &specs, 1_500).expect("pending").is_empty());
}
