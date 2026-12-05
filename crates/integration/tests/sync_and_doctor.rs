mod support;

use std::path::{Path, PathBuf};

use egregore_adapters::github::GitHubAdapter;
use egregore_domain::ports::RepoId;
use egregore_engine::doctor::{CheckStatus, run_doctor};
use egregore_engine::sync::{sync_labels, write_workflow_stubs};
use support::{ClassifierSet, MockServer, TempRepo, write_standard_classifiers};

#[test]
fn sync_labels_creates_missing_updates_mismatched_and_skips_matching() {
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/xarillian/egregore/labels?per_page=100") => (
            200,
            serde_json::json!([
                {
                    "name": "egregore:triage",
                    "color": "ffffff",
                    "description": "Issue is ready for an agent to triage."
                },
                {
                    "name": "p0",
                    "color": "000000",
                    "description": "Old description"
                }
            ])
            .to_string(),
        ),
        ("POST", "/repos/xarillian/egregore/labels") => (201, "{}".to_owned()),
        ("PATCH", "/repos/xarillian/egregore/labels/p0") => (200, "{}".to_owned()),
        _ => (404, "{}".to_owned()),
    })
    .expect("mock server");

    let forge = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore").expect("repo"),
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "tok",
    );
    let report = sync_labels(&forge).expect("sync");

    assert_eq!(report.unchanged_labels, vec!["egregore:triage"]);
    assert_eq!(report.updated_labels, vec!["p0"]);
    assert_eq!(report.created_labels.len(), 9);
}

#[test]
fn write_workflow_stubs_generates_reusable_workflow_callers() {
    let repo = TempRepo::new("sync-stubs").expect("temp repo");
    let written = write_workflow_stubs(&repo.path, "v0.1.0").expect("write stubs");
    assert_eq!(written.len(), 3);

    let review_stub = std::fs::read_to_string(repo.path.join(".github/workflows/egregore-review-triage.yml"))
        .expect("read review stub");
    assert!(review_stub.contains("xarillian/egregore/.github/workflows/review-triage.yml@v0.1.0"));
    assert!(review_stub.contains("egregore:bypass"));
}

#[test]
fn doctor_passes_on_egregore_repo_and_flags_uncovered_guardrails() {
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let self_findings = run_doctor(&workspace_root);
    assert!(
        self_findings.iter().all(|f| f.status == CheckStatus::Pass),
        "expected self doctor pass, got: {self_findings:?}"
    );

    let broken = TempRepo::new("doctor-fail").expect("temp repo");
    write_standard_classifiers(&broken, ClassifierSet::IssuesAndReview).expect("classifiers");
    broken.write(".agents/guardrails", ".agents/classifiers/\n").expect("write guardrails");
    let findings = run_doctor(&broken.path);
    let coverage = findings.iter().find(|f| f.check == "guardrail-coverage").expect("coverage finding");
    assert_eq!(coverage.status, CheckStatus::Fail);
    assert!(coverage.detail.contains(".agents/protected"));
}
