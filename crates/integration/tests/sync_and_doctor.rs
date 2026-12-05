mod support;

use std::path::{Path, PathBuf};

use egregore_adapters::github::GitHubAdapter;
use egregore_domain::config::ProjectConfig;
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
    let written = write_workflow_stubs(&repo.path, "v0.1.0", "Triage").expect("write stubs");
    assert_eq!(written.len(), 1);
    assert!(written[0].ends_with(".github/workflows/egregore.yml"));

    let stub = std::fs::read_to_string(repo.path.join(".github/workflows/egregore.yml")).expect("read workflow stub");
    let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(&stub).expect("valid workflow yaml");
    let jobs = parsed.get("jobs").expect("jobs key");
    assert!(jobs.get("issue-triage").is_some(), "missing issue-triage job: {stub}");
    assert!(jobs.get("review-triage").is_some(), "missing review-triage job: {stub}");
    assert!(stub.contains("xarillian/egregore/.github/workflows/issue-triage.yml@v0.1.0"));
    assert!(stub.contains("xarillian/egregore/.github/workflows/review-triage.yml@v0.1.0"));
    assert!(stub.contains("egregore:triage"));
    assert!(stub.contains("egregore:bypass"));
}

fn stub_triage_environments(manifest: &str) -> Result<Vec<serde_yaml_ng::Value>, Box<dyn std::error::Error>> {
    let repo = TempRepo::new("sync-environment")?;
    repo.write(".agents/egregore.toml", manifest)?;
    let config = ProjectConfig::load_from_repo(&repo.path)?;

    write_workflow_stubs(&repo.path, "main", &config.triage.environment)?;

    let stub = std::fs::read_to_string(repo.path.join(".github/workflows/egregore.yml"))?;
    let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(&stub)?;
    Ok(["issue-triage", "review-triage"]
        .iter()
        .map(|job| parsed["jobs"][*job]["with"]["environment"].clone())
        .collect())
}

#[test]
fn workflow_stub_passes_the_manifest_triage_environment_to_both_jobs() {
    let environments = stub_triage_environments("[triage]\nenvironment = \"Classifier Keys\"\n").expect("stub renders");

    assert_eq!(environments, vec![serde_yaml_ng::Value::from("Classifier Keys"); 2]);
}

#[test]
fn workflow_stub_defaults_to_the_triage_environment_without_a_manifest_name() {
    let environments = stub_triage_environments("default_branch = \"main\"\n").expect("stub renders");

    assert_eq!(environments, vec![serde_yaml_ng::Value::from("Triage"); 2]);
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
