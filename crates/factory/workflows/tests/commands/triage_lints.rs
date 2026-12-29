//! `egregore triage lints`, from the event that starts the job to the status it posts.

use std::io;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::ClassifierBackend;
use egregore_factory_workflows::triage::lints::{LintTriageDeps, LintTriageOutcome, run_lint_triage};
use egregore_factory_workflows::triage::review::{CommitSource, ReviewTriageInput};

use crate::fixtures::{Change, Checkout, Comments, Forge, Model, Origin, PullRequest, UNTOUCHED, input, posted};

const COMMENTS: &str =
    "instructions: Does a comment restate the code?\ncriteria:\n  clean: No.\n  other: Yes.\nmerges_on: [clean]\n";
const NAMES: &str =
    "instructions: Do names say what things are?\ncriteria:\n  clear: Yes.\n  other: No.\nmerges_on: [clear]\n";
const PASSING: Model = Model(&[("comments", "clean", 0.9), ("names", "clear", 0.9)]);
const COMMENTS_DOUBTED: Model = Model(&[("comments", "clean", 0.3), ("names", "clear", 0.9)]);

fn project(manifest: &str) -> io::Result<Checkout> {
    let files = [
        (".agents/egregore.toml", manifest),
        (".agents/lints/comments.yml", COMMENTS),
        (".agents/lints/names.yml", NAMES),
    ];
    Checkout::with(&files)
}

fn run(forge: &Forge, git: &Change, model: Model, input: &ReviewTriageInput) -> Result<LintTriageOutcome> {
    let adapter = forge.adapter()?;
    let model = std::cell::Cell::new(Some(model));
    let connect = move |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> {
        Ok(model.take().map(|model| -> Box<dyn ClassifierBackend> { Box::new(model) }))
    };
    run_lint_triage(&LintTriageDeps { forge: &adapter, git, connect: &connect }, input)
}

/// Runs the job a dispatch starts for `pr` under `manifest`, and returns the mock forge and what the run said.
fn dispatch(manifest: &str, pr: PullRequest, model: Model) -> Result<(Forge, String)> {
    let (checkout, forge) = (project(manifest)?, pr.serve()?);
    let outcome = run(&forge, &Change::default(), model, &input(&checkout, "workflow_dispatch"))?;
    Ok((forge, outcome.to_string()))
}

#[test]
fn failed_lints_are_reported_before_the_status_fails_and_the_run_says_so() {
    // Execute
    let (forge, said) = dispatch("", UNTOUCHED, COMMENTS_DOUBTED).expect("dispatch");

    // Assert
    assert_eq!(forge.status("Lints"), posted("failure", "Lints failed: comments"));
    assert_eq!(forge.written(), ["POST issues/42/comments", "POST statuses/head"]);
    let report = forge.comment().expect("report");
    assert!(report.starts_with("<!-- egregore:lints head -->"), "{report}");
    assert!(report.contains("Does a comment restate the code?"), "{report}");
    assert!(said.contains("Lints failed: comments"), "{said}");
}

#[test]
fn passing_lints_write_no_report_but_update_the_one_an_earlier_head_left() {
    // Setup
    let earlier = PullRequest {
        comments: r#"[{"id":7,"body":"<!-- egregore:lints old -->","user":{"login":"github-actions[bot]"}}]"#,
        ..UNTOUCHED
    };

    // Execute
    let (fresh, _) = dispatch("", UNTOUCHED, PASSING).expect("dispatch");
    let (updated, _) = dispatch("", earlier, PASSING).expect("dispatch");

    // Assert
    assert_eq!(fresh.status("Lints"), posted("success", "Lints pass"));
    assert_eq!(fresh.written(), ["POST statuses/head"]);
    assert_eq!(updated.written(), ["PATCH issues/comments/7", "POST statuses/head"]);
}

#[test]
fn change_no_lint_judges_passes() {
    // Execute
    let (forge, _) = dispatch("[lint]\nexclude = [\"src/\"]\n", UNTOUCHED, COMMENTS_DOUBTED).expect("dispatch");

    // Assert
    assert_eq!(forge.status("Lints"), posted("success", "No lint applies to this change"));
}

#[test]
fn report_the_forge_refuses_leaves_the_status_posted_and_fails_the_job() {
    // Setup
    let refusing = PullRequest { posting: Comments::Refused, ..UNTOUCHED };
    let (checkout, forge) = (project("").expect("checkout"), refusing.serve().expect("forge"));

    // Execute
    let outcome = run(&forge, &Change::default(), COMMENTS_DOUBTED, &input(&checkout, "workflow_dispatch"));

    // Assert
    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(forge.status("Lints"), posted("failure", "Lints failed: comments"));
}

#[test]
fn model_that_cannot_be_built_fails_the_status_naming_why() {
    // Setup
    let (checkout, forge) = (project("").expect("checkout"), UNTOUCHED.serve().expect("forge"));
    let adapter = forge.adapter().expect("adapter");
    let connect =
        |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> { Err(Error::Config("no key".to_owned())) };

    // Execute
    let deps = LintTriageDeps { forge: &adapter, git: &Change::default(), connect: &connect };
    let outcome = run_lint_triage(&deps, &input(&checkout, "workflow_dispatch"));

    // Assert
    assert!(outcome.is_err(), "{outcome:?}");
    let failed = "The decision model could not answer: Configuration error: no key";
    assert_eq!(forge.status("Lints"), posted("failure", failed));
}

#[test]
fn lints_wait_for_ci_except_in_a_gitlab_pipeline_of_their_own() {
    // Setup
    let failed_ci = PullRequest { ci_conclusion: "failure", ..UNTOUCHED };

    // Execute
    let (github, said) = dispatch("", failed_ci, PASSING).expect("dispatch");
    let (gitlab, _) = dispatch("[forge]\nkind = \"gitlab\"\n", failed_ci, PASSING).expect("dispatch");

    // Assert
    assert!(github.written().is_empty(), "{:?}", github.written());
    assert_eq!(said, "CI has not passed, so the lints wait");
    assert_eq!(gitlab.status("Lints"), posted("success", "Lints pass"));
}

#[test]
fn fork_is_judged_only_after_the_maintainer_labels_it_past_its_latest_push() {
    // Setup
    let fork = PullRequest { origin: Origin::Fork, ..UNTOUCHED };
    let labelled = PullRequest {
        labels: &["egregore:review"],
        events: r#"[{"event":"labeled","actor":{"login":"maintainer"},"label":{"name":"egregore:review"},
                     "created_at":"2026-12-04T11:00:00Z"}]"#,
        ..fork
    };

    // Execute
    let (unlabelled, _) = dispatch("", fork, PASSING).expect("dispatch");
    let (allowed, _) = dispatch("", labelled, PASSING).expect("dispatch");

    // Assert
    assert!(unlabelled.written().is_empty(), "{:?}", unlabelled.written());
    assert_eq!(allowed.status("Lints"), posted("success", "Lints pass"));
}

#[test]
fn head_the_maintainer_approved_passes_whatever_the_model_would_say() {
    // Setup
    let approved = PullRequest {
        reviews: r#"[{"user":{"login":"maintainer"},"state":"APPROVED","commit_id":"head"}]"#,
        ci_conclusion: "failure",
        ..UNTOUCHED
    };

    // Execute
    let (forge, _) = dispatch("", approved, COMMENTS_DOUBTED).expect("dispatch");

    // Assert
    assert_eq!(forge.status("Lints"), posted("success", "Approved by the maintainer"));
}

#[test]
fn run_finished_for_a_commit_judges_its_pull_request_or_nothing_once_the_head_moved() {
    // Setup
    let (checkout, current, moved) =
        (project("").expect("checkout"), UNTOUCHED.serve().expect("forge"), UNTOUCHED.serve().expect("forge"));
    let finished = |head: &str| ReviewTriageInput {
        pr_number: None,
        head_sha: Some(head.to_owned()),
        ..input(&checkout, "workflow_run")
    };

    // Execute
    run(&current, &Change::default(), PASSING, &finished("head")).expect("current head");
    run(&moved, &Change::default(), PASSING, &finished("older")).expect("moved head");

    // Assert
    assert_eq!(current.status("Lints"), posted("success", "Lints pass"));
    assert!(moved.written().is_empty(), "{:?}", moved.written());
}

#[test]
fn commits_are_fetched_only_when_the_checkout_may_lack_them() {
    // Setup
    let checkout = project("").expect("checkout");
    let (local, fetching) = (Change::default(), Change::default());
    let from_origin =
        ReviewTriageInput { commit_source: CommitSource::FetchOrigin, ..input(&checkout, "workflow_dispatch") };

    // Execute
    run(&UNTOUCHED.serve().expect("forge"), &local, PASSING, &input(&checkout, "workflow_dispatch")).expect("local");
    run(&UNTOUCHED.serve().expect("forge"), &fetching, PASSING, &from_origin).expect("fetching");

    // Assert
    assert_eq!((local.fetched.into_inner(), fetching.fetched.into_inner()), (Vec::new(), vec![42]));
}

#[test]
fn project_that_runs_no_lint_in_ci_publishes_nothing() {
    // Execute
    let (forge, _) = dispatch("[lint]\nrun = \"before\"\n", UNTOUCHED, COMMENTS_DOUBTED).expect("dispatch");

    // Assert
    assert!(forge.written().is_empty(), "{:?}", forge.written());
}
