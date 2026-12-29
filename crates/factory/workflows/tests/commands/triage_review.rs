//! What `egregore triage review` publishes and records for a hold and a pass.

use std::io;

use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{CodeForge as _, LedgerStore as _, RuleRunner};
use egregore_factory_rules::triage::review_rules::HoldReason;
use egregore_factory_workflows::triage::review::{ReviewDecision, ReviewDeps, decide_review, run_review_triage};

use crate::fixtures::{Change, Checkout, Model, PullRequest, UNTOUCHED, input, posted};

const DIFF_CLASSIFIER: &str =
    "instructions: Does the diff match the issue?\ncriteria:\n  same: Yes.\n  other: No.\nmerges_on: [same]\n";
const RISK_CLASSIFIER: &str =
    "instructions: Is the change safe?\ncriteria:\n  safe: Yes.\n  other: No.\nmerges_on: [safe]\n";
const DOUBTING_RISK: Model = Model(&[("diff", "same", 0.9), ("risk", "safe", 0.1)]);
const SATISFIED: Model = Model(&[("diff", "same", 0.9), ("risk", "safe", 0.9)]);

struct NoRules;

impl RuleRunner for NoRules {
    fn run_review_rules(&self, _: &std::path::Path, _: &[String], _: &str, _: &str) -> Result<Vec<HoldReason>> {
        Err(Error::RuleCommand("this project names no rule command".to_owned()))
    }
}

fn project() -> io::Result<Checkout> {
    let files = [
        (".agents/egregore.toml", "[review]\nmin_probability = 0.8\n"),
        (".agents/classifiers/review/diff.yml", DIFF_CLASSIFIER),
        (".agents/classifiers/review/risk.yml", RISK_CLASSIFIER),
    ];
    Checkout::with(&files)
}

/// The status a review of `pr` posts, the classifiers its ledger records as holding, and the lines a dry run prints.
type Reviewed = (Option<(String, String)>, Option<Vec<String>>, Vec<String>);

fn review(pr: PullRequest, model: Model) -> Result<Reviewed> {
    let (checkout, forge) = (project()?, pr.serve()?);
    let adapter = forge.adapter()?;
    let ledger = SqliteLedger::open_in_memory()?;
    let deps = ReviewDeps {
        forge: &adapter,
        tracker: &adapter,
        classifier: Ok(Some(&model)),
        git: &Change::default(),
        rules: &NoRules,
        ledger: Some(&ledger),
    };
    let input = input(&checkout, "workflow_dispatch");
    let config = ProjectConfig::load_from_repo(&checkout.0)?;
    let ReviewDecision::Decided { verdict, .. } = decide_review(&deps, &input, &config)? else {
        return Err(Error::Validation("the review reached no verdict".to_owned()));
    };
    run_review_triage(&deps, &input)?;
    let held = ledger.held_classifiers_for_sha(adapter.repo_id(), 42, "head")?;
    Ok((forge.status("Review triage"), held, verdict.lines()))
}

#[test]
fn classifier_that_doubts_a_change_holds_it_by_name_and_is_recorded() {
    // Execute
    let (status, held, lines) = review(UNTOUCHED, DOUBTING_RISK).expect("review");

    // Assert
    assert_eq!(status, posted("failure", "Requires maintainer review: Classifier held risk"));
    assert_eq!(held, Some(vec!["risk".to_owned()]));
    let [rules, diff, risk, verdict] = lines.as_slice() else { panic!("four lines, got {lines:?}") };
    assert!(rules.starts_with("[PASS] fixed rules"), "{rules}");
    assert!(diff.starts_with("[PASS] diff") && diff.ends_with("same; passing choices 0.90"), "{diff}");
    assert!(risk.starts_with("[FAIL] risk") && risk.ends_with("safe; passing choices 0.10, needs 0.80"), "{risk}");
    assert_eq!(verdict, "Verdict: Requires maintainer review");
}

#[test]
fn change_merges_on_its_own_only_after_ci_passed() {
    // Setup
    let failed_ci = PullRequest { ci_conclusion: "failure", ..UNTOUCHED };

    // Execute
    let (passed, ..) = review(UNTOUCHED, SATISFIED).expect("passing CI");
    let (held, ..) = review(failed_ci, SATISFIED).expect("failed CI");

    // Assert
    assert_eq!(passed, posted("success", "May merge on its own"));
    assert_eq!(held, posted("failure", "Requires maintainer review: CI has not passed"));
}
