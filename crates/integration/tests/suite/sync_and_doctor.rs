use std::io;

use std::path::{Path, PathBuf};

use crate::support::TestResult;
use crate::support::{
    COMMENTS_LINT, ClassifierSet, MockServer, TempRepo, create_executable_script, write_standard_classifiers,
};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_rules::archon_checks::CheckedArchons;
use egregore_factory_rules::config::{ClassifierBackendKind, ProjectConfig, TrackerKind};
use egregore_factory_rules::config::{ForgeKind, ManifestDefaults};
use egregore_factory_rules::daemon::{DaemonConfig, Identity};
use egregore_factory_rules::decision::DecisionConfig;
use egregore_factory_rules::environment::AgentsConfig;
use egregore_factory_rules::ports::CodeForge;
use egregore_factory_rules::ports::RepoId;
use egregore_factory_workflows::diagnose::{
    AgentIdentityCheck, CheckStatus, DoctorFinding, LinearIdentityMode, check_agent_identity, check_archons,
    check_decision_models, check_github_token, run_doctor,
};
use egregore_factory_workflows::merge_rule::StatusPoster;
use egregore_factory_workflows::sync::{sync_labels, write_workflow_stubs};

#[test]
fn github_sync_labels_creates_missing_updates_mismatched_and_writes_no_stage_label() {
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
    let report =
        sync_labels(&forge, TrackerKind::GitHub, &egregore_factory_rules::labels::LabelNames::default()).expect("sync");

    assert!(report.unchanged_labels.is_empty(), "{:?}", report.unchanged_labels);
    assert_eq!(report.updated_labels, vec!["p0"]);
    assert_eq!(report.created_labels.len(), 6);
    assert!(report.created_labels.iter().any(|name| name == "duplicate"), "{:?}", report.created_labels);
    let touched: Vec<String> =
        server.requests().into_iter().filter(|req| req.method != "GET").map(|req| req.body).collect();
    for retired in ["egregore:triage", "egregore:implementation", "egregore:in-progress", "egregore:awaiting-decision"]
    {
        assert!(!touched.iter().any(|body| body.contains(retired)), "sync wrote {retired}: {touched:?}");
    }
    let created: Vec<serde_json::Value> = server
        .requests()
        .into_iter()
        .filter(|req| req.method == "POST")
        .filter_map(|req| serde_json::from_str(&req.body).ok())
        .collect();
    let duplicate = serde_json::json!({
        "name": "duplicate",
        "color": "cfd3d7",
        "description": "Issue was already solved on the default branch and closed without new work."
    });
    assert!(created.contains(&duplicate), "{created:?}");
}

#[test]
fn write_workflow_stubs_generates_reusable_workflow_callers() {
    let repo = TempRepo::new("sync-stubs").expect("temp repo");
    let written = write_workflow_stubs(&repo.path, ForgeKind::GitHub, "v0.1.0", "Triage").expect("write stubs");
    assert_eq!(written.len(), 1);
    assert!(written[0].ends_with(".github/workflows/egregore.yml"));

    let stub = std::fs::read_to_string(repo.path.join(".github/workflows/egregore.yml")).expect("read workflow stub");
    let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(&stub).expect("valid workflow yaml");
    let jobs = parsed.get("jobs").expect("jobs key");
    assert!(jobs.get("review-triage").is_some(), "missing review-triage job: {stub}");
    assert!(jobs.get("issue-triage").is_none(), "the daemon triages issues, so no workflow does: {stub}");
    assert!(parsed["on"].get("issues").is_none(), "no issue event should start a workflow: {stub}");
    assert!(stub.contains("xarillian/egregore/.github/workflows/review-triage.yml@v0.1.0"));
    assert!(!stub.contains("issue-triage.yml"));
    assert!(!stub.contains("egregore:triage"));
    assert!(!stub.contains("egregore:bypass"));
}

fn stub_triage_environments(manifest: &str) -> Result<Vec<serde_yaml_ng::Value>, Box<dyn std::error::Error>> {
    let repo = TempRepo::new("sync-environment")?;
    repo.write(".agents/egregore.toml", manifest)?;
    let config = ProjectConfig::load_from_repo(&repo.path)?;

    write_workflow_stubs(&repo.path, ForgeKind::GitHub, "main", &config.triage.environment)?;

    let stub = std::fs::read_to_string(repo.path.join(".github/workflows/egregore.yml"))?;
    let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(&stub)?;
    let jobs = parsed["jobs"].as_mapping().ok_or("the workflow stub has no jobs")?;
    Ok(jobs.values().map(|job| job["with"]["environment"].clone()).collect())
}

#[test]
fn workflow_stub_passes_the_manifest_triage_environment_to_review_triage() {
    let environments = stub_triage_environments("[triage]\nenvironment = \"Classifier Keys\"\n").expect("stub renders");

    assert_eq!(environments, vec![serde_yaml_ng::Value::from("Classifier Keys")]);
}

#[test]
fn workflow_stub_defaults_to_the_triage_environment_without_a_manifest_name() {
    let environments = stub_triage_environments("default_branch = \"main\"\n").expect("stub renders");

    assert_eq!(environments, vec![serde_yaml_ng::Value::from("Triage")]);
}

#[test]
fn doctor_passes_on_egregore_repo_and_flags_uncovered_guardrails() {
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let self_findings = run_doctor(
        &workspace_root,
        Err("offline"),
        &AgentsConfig::new(),
        &ManifestDefaults::default(),
        StatusPoster::Unknown,
    );
    assert!(
        self_findings.iter().all(|f| f.status != CheckStatus::Fail),
        "expected self doctor pass, got: {self_findings:?}"
    );

    let broken = TempRepo::new("doctor-fail").expect("temp repo");
    write_standard_classifiers(&broken, ClassifierSet::IssuesAndReview).expect("classifiers");
    broken.write(".agents/guardrails", ".agents/classifiers/\n").expect("write guardrails");
    let findings = run_doctor(
        &broken.path,
        Err("offline"),
        &AgentsConfig::new(),
        &ManifestDefaults::default(),
        StatusPoster::Unknown,
    );
    let coverage = findings.iter().find(|f| f.check == "guardrail-coverage").expect("coverage finding");
    assert_eq!(coverage.status, CheckStatus::Fail);
    assert!(coverage.detail.contains(".agents/protected"));
}

/// Runs doctor offline on a standard repository adjusted by `arrange`, returning the named finding.
fn doctor_finding(check: &str, arrange: impl FnOnce(&TempRepo) -> io::Result<()>) -> Option<DoctorFinding> {
    let repo = TempRepo::new("doctor-lints").ok()?;
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview).ok()?;
    arrange(&repo).ok()?;
    run_doctor(&repo.path, Err("offline"), &AgentsConfig::new(), &ManifestDefaults::default(), StatusPoster::Unknown)
        .into_iter()
        .find(|f| f.check == check)
}

fn pickup_finding(manifest: &'static str) -> Option<DoctorFinding> {
    doctor_finding("pickup", |repo| repo.write(".agents/egregore.toml", manifest))
}

#[test]
fn doctor_fails_the_pickup_check_naming_the_section_a_manifest_lacks() {
    let finding = pickup_finding("default_branch = \"main\"\n").expect("pickup finding");

    assert_eq!(finding.status, CheckStatus::Fail);
    assert!(finding.detail.contains("no [pickup] section"), "{}", finding.detail);
}

#[test]
fn doctor_prints_the_pickup_filter_in_force() {
    let finding = pickup_finding("[pickup]\nlabels = [\"agent\"]\n").expect("pickup finding");

    assert_eq!(
        (finding.status, finding.detail.as_str()),
        (
            CheckStatus::Pass,
            "assignee @daemon (the account the daemon logs in as), @maintainer or nobody; labels all of [agent]; \
             claimed issues stay listed"
        )
    );
}

#[test]
fn doctor_reports_where_the_spec_stage_puts_its_specs() {
    let default = doctor_finding("spec", |_| Ok(())).expect("spec finding");
    let custom = doctor_finding("spec", |repo| {
        repo.write(
            ".agents/egregore.toml",
            "default_branch = \"main\"\n\n[spec]\nenabled = true\ndir = \"docs/specs\"\n",
        )
    })
    .expect("spec finding");

    assert_eq!(
        (default.status, default.detail.as_str()),
        (CheckStatus::Pass, "disabled, with specs stored in egregore.db")
    );
    assert_eq!(
        (custom.status, custom.detail.as_str()),
        (CheckStatus::Pass, "enabled, with specs stored in egregore.db")
    );
}

#[test]
fn doctor_fails_the_manifest_check_for_removed_spec_destination_or_blank_dir() {
    let removed = doctor_finding("manifest", |repo| {
        repo.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[spec]\ndestination = \"both\"\n")
    })
    .expect("manifest finding");
    let blank_dir = doctor_finding("manifest", |repo| {
        repo.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[spec]\ndir = \" \"\n")
    })
    .expect("manifest finding");

    assert_eq!(removed.status, CheckStatus::Fail);
    assert!(
        removed.detail.contains("spec.destination") && removed.detail.contains("egregore config migrate"),
        "{}",
        removed.detail
    );
    assert_eq!(blank_dir.status, CheckStatus::Fail);
    assert!(blank_dir.detail.contains("spec.dir must not be empty"), "{}", blank_dir.detail);
}

#[test]
fn doctor_passes_an_unfiltered_project_and_says_so() {
    let finding = pickup_finding("[pickup]\nunfiltered = true\n").expect("pickup finding");

    assert_eq!(finding.status, CheckStatus::Pass);
    assert!(finding.detail.starts_with("unfiltered: every issue the tracker lists"), "{}", finding.detail);
}

#[test]
fn doctor_warns_about_a_role_with_no_agents_table_unless_it_says_no_context() {
    let unconfigured = doctor_finding("agents.spec", |_| Ok(())).expect("agents.spec finding");
    let silenced = doctor_finding("agents.spec", |repo| {
        repo.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[agents.spec]\nno_context = true\n")
    })
    .expect("agents.spec finding");

    assert_eq!(unconfigured.status, CheckStatus::Warn);
    assert!(unconfigured.detail.contains("only the baseline"), "{}", unconfigured.detail);
    assert_eq!(silenced.status, CheckStatus::Pass);
}

#[test]
fn doctor_warns_about_a_role_whose_skill_is_missing() {
    let finding = doctor_finding("agents.implementation", |repo| {
        repo.write("skills/present/SKILL.md", "---\nname: present\n---\n")?;
        repo.write(
            ".agents/egregore.toml",
            "default_branch = \"main\"\n\n[agents.implementation]\nskills = [\"skills/present\", \"skills/absent\"]\n",
        )
    })
    .expect("agents.implementation finding");

    assert_eq!(finding.status, CheckStatus::Warn);
    assert!(
        finding.detail.contains("skills lists skills/absent") && !finding.detail.contains("skills/present"),
        "{}",
        finding.detail
    );
}

#[test]
fn doctor_reports_the_size_limit_and_passes_when_it_is_off() {
    let limited = doctor_finding("size-limit", |_| Ok(())).expect("size-limit finding");
    let off = doctor_finding("size-limit", |repo| {
        repo.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[review]\nmax_diff_lines = 0\n")
    })
    .expect("size-limit finding");

    assert_eq!((limited.status, limited.detail.as_str()), (CheckStatus::Pass, "500 code lines"));
    assert_eq!((off.status, off.detail.as_str()), (CheckStatus::Pass, "off (max_diff_lines = 0)"));
}

/// Returns the named finding from doctor run offline on a standard repository whose `[tracker]` table is `tracker`.
fn tracker_finding(check: &str, tracker: &str) -> Option<DoctorFinding> {
    let manifest = format!("default_branch = \"main\"\n\n[tracker]\n{tracker}");
    doctor_finding(check, |repo| repo.write(".agents/egregore.toml", &manifest))
}

#[test]
fn doctor_fails_a_linear_tracker_without_a_maintainer() {
    let maintainer = tracker_finding("tracker:maintainer", "kind = \"linear\"\nteam_key = \"OPS\"\n").expect("finding");

    assert_eq!(maintainer.status, CheckStatus::Fail);
    assert!(maintainer.detail.contains("tracker.maintainer"), "{}", maintainer.detail);
}

#[test]
fn doctor_passes_a_linear_tracker_with_a_maintainer() {
    let tracker = "kind = \"linear\"\nteam_key = \"OPS\"\nmaintainer = \"austin@example.com\"\n";

    let maintainer = tracker_finding("tracker:maintainer", tracker).expect("maintainer finding");

    assert_eq!((maintainer.status, maintainer.detail.as_str()), (CheckStatus::Pass, "austin@example.com"));
}

#[test]
fn doctor_fails_a_github_tracker_without_a_maintainer() {
    let maintainer = tracker_finding("tracker:maintainer", "kind = \"github\"\n").expect("maintainer finding");

    assert_eq!(maintainer.status, CheckStatus::Fail);
}

fn write_lint(repo: &TempRepo, yaml: &str) -> io::Result<()> {
    repo.write(".agents/lints/comments.yml", yaml)
}

#[test]
fn doctor_passes_a_repository_without_lints() {
    let finding = doctor_finding("lints", |_| Ok(())).expect("lints finding");

    assert_eq!(finding.status, CheckStatus::Pass);
    assert_eq!(finding.detail, "no lint in .agents/lints/, so `egregore lint` has nothing to judge");
}

#[test]
fn doctor_counts_valid_lints() {
    let finding = doctor_finding("lints", |repo| write_lint(repo, COMMENTS_LINT)).expect("lints finding");

    assert_eq!(finding.status, CheckStatus::Pass);
    assert_eq!(finding.detail, "validated 1 lint(s)");
}

#[test]
fn doctor_fails_an_invalid_lint() {
    let broken = "instructions: Restates?\ncriteria:\n  clean: No.\nmerges_on: [missing]\n";

    let finding = doctor_finding("lints", |repo| write_lint(repo, broken)).expect("lints finding");

    assert_eq!(finding.status, CheckStatus::Fail);
    assert!(finding.detail.contains("lists `missing` in `merges_on`"), "{}", finding.detail);
}

#[test]
fn doctor_fails_lints_that_no_decision_model_can_judge() {
    let finding = doctor_finding("lints", |repo| {
        write_lint(repo, COMMENTS_LINT)?;
        repo.write(".agents/egregore.toml", "[classifier]\nbackend = \"none\"\n")
    })
    .expect("lints finding");

    assert_eq!(finding.status, CheckStatus::Fail);
    assert!(finding.detail.contains("backend is `none`"), "{}", finding.detail);
}

#[test]
fn guardrails_must_cover_lints_once_a_repository_has_them() {
    let uncovered = doctor_finding("guardrail-coverage", |repo| write_lint(repo, COMMENTS_LINT)).expect("coverage");
    let covered = doctor_finding("guardrail-coverage", |repo| {
        write_lint(repo, COMMENTS_LINT)?;
        repo.write(
            ".agents/guardrails",
            ".agents/classifiers/\n.agents/lints/\n.agents/guardrails\n.agents/protected\n.agents/egregore.toml\n.github/workflows/\n",
        )
    })
    .expect("coverage");

    assert_eq!(uncovered.status, CheckStatus::Fail);
    assert_eq!(uncovered.detail, "guardrails do not cover: .agents/lints/rubric.yml");
    assert_eq!(covered.status, CheckStatus::Pass);
}

#[test]
fn guardrails_need_not_cover_lints_a_repository_does_not_have() {
    let finding = doctor_finding("guardrail-coverage", |_| Ok(())).expect("coverage");

    assert_eq!(finding.status, CheckStatus::Pass);
}

#[test]
fn guardrails_must_cover_archons_once_a_repository_has_them() {
    // Setup
    let archon = |repo: &TempRepo| repo.write(".agents/archons/docs.toml", "effort = \"low\"\n");
    let patterns = format!("{AGENTS_GUARDRAILS}.github/workflows/\n");

    // Execute
    let uncovered = doctor_finding("guardrail-coverage", |repo| {
        archon(repo)?;
        repo.write(".agents/guardrails", &patterns)
    })
    .expect("coverage");
    let covered = doctor_finding("guardrail-coverage", |repo| {
        archon(repo)?;
        repo.write(".agents/guardrails", &format!("{patterns}.agents/archons/\n"))
    })
    .expect("coverage");
    let unneeded = doctor_finding("guardrail-coverage", |repo| repo.write(".agents/guardrails", &patterns));

    // Assert
    assert_eq!(uncovered.status, CheckStatus::Fail);
    assert_eq!(uncovered.detail, "guardrails do not cover: .agents/archons/archon.toml, .agents/archons/archon.md");
    assert_eq!(covered.status, CheckStatus::Pass);
    assert_eq!(unneeded.expect("coverage").status, CheckStatus::Pass);
}

#[test]
fn doctor_reports_each_archon_with_its_place_and_first_model_and_each_file_that_does_not_load() {
    // Setup
    let repo = TempRepo::new("doctor-archons").expect("temp repo");
    let config = repo.path.join("config.toml");
    let machine = format!(
        "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\ndefault_model = \"opus\"\n\
         [archons.herald]\n[projects.\"acme/app\"]\npath = {:?}\n\
         [agents.acme__app__gone]\nskills = []\n",
        repo.path
    );
    repo.write("archons/smith.toml", "harness = \"claude\"\nmodel = \"sonnet\"\n").expect("machine archon");
    repo.write("archons/broken.toml", "moddel = \"sonnet\"\n").expect("broken archon");
    repo.write(".agents/archons/docs.toml", "effort = \"low\"\n").expect("project archon");
    repo.write(".agents/archons/greedy.toml", "swarm_grants = [\"observe\"]\n").expect("unapproved archon");

    // Execute
    let findings = check_archons(&CheckedArchons::read(&config, &machine));

    // Assert
    let found = |check: &str| findings.iter().find(|finding| finding.check == check).expect(check);
    let passes = [
        ("archon:herald", "[archons.herald]".to_owned(), "claude/opus"),
        ("archon:smith", repo.path.join("archons/smith.toml").display().to_string(), "claude/sonnet"),
        ("archon:acme__app__docs", repo.path.join(".agents/archons/docs.toml").display().to_string(), "claude/opus"),
    ];
    for (check, place, model) in passes {
        assert_eq!(found(check).status, CheckStatus::Pass);
        assert_eq!(found(check).detail, format!("{place}, first model {model}"));
    }
    for (check, file) in [("archon:broken", "archons/broken.toml"), ("archon:greedy", ".agents/archons/greedy.toml")] {
        assert_eq!(found(check).status, CheckStatus::Fail);
        assert!(found(check).detail.contains(file), "{}", found(check).detail);
    }
    assert_eq!(found("archon:acme__app__gone").status, CheckStatus::Warn);
}

const AGENTS_GUARDRAILS: &str = ".agents/protected\n.agents/classifiers/\n.agents/egregore.toml\n";

fn guardrail_coverage(manifest: &str, ci_guardrail: &str) -> Option<DoctorFinding> {
    let repo = TempRepo::new("doctor-coverage").ok()?;
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview).ok()?;
    repo.write(".agents/egregore.toml", manifest).ok()?;
    repo.write(".agents/guardrails", &format!("{AGENTS_GUARDRAILS}{ci_guardrail}\n")).ok()?;
    run_doctor(&repo.path, Err("offline"), &AgentsConfig::new(), &ManifestDefaults::default(), StatusPoster::Unknown)
        .into_iter()
        .find(|f| f.check == "guardrail-coverage")
}

#[test]
fn github_project_must_guard_its_egregore_workflow() {
    let guarded = guardrail_coverage("", ".github/workflows/").expect("finding");
    let unguarded = guardrail_coverage("", ".gitlab-ci.yml").expect("finding");

    assert_eq!(guarded.status, CheckStatus::Pass);
    assert_eq!(
        guarded.detail,
        "guardrails cover protected list, classifiers, manifest, and CI entry point .github/workflows/egregore.yml"
    );
    assert_eq!(unguarded.status, CheckStatus::Fail);
    assert_eq!(unguarded.detail, "guardrails do not cover: .github/workflows/egregore.yml");
}

#[test]
fn gitlab_project_must_guard_its_gitlab_ci_file_and_not_a_github_workflow() {
    let gitlab = "[forge]\nkind = \"gitlab\"\n";

    let guarded = guardrail_coverage(gitlab, ".gitlab-ci.yml").expect("finding");
    let unguarded = guardrail_coverage(gitlab, ".github/workflows/").expect("finding");

    assert_eq!(guarded.status, CheckStatus::Pass);
    assert_eq!(
        guarded.detail,
        "guardrails cover protected list, classifiers, manifest, and CI entry point .gitlab-ci.yml"
    );
    assert_eq!(unguarded.status, CheckStatus::Fail);
    assert_eq!(unguarded.detail, "guardrails do not cover: .gitlab-ci.yml");
}

#[test]
fn unreadable_manifest_skips_the_ci_entry_point_instead_of_guessing_a_forge() {
    let finding = guardrail_coverage("[forge]\nkind = \"bitbucket\"\n", "").expect("finding");

    assert_eq!(finding.status, CheckStatus::Pass);
    assert_eq!(finding.detail, "guardrails cover protected list, classifiers, and manifest; CI entry point unknown");
}

const SECRET_VALUE: &str = "sk-live-never-print-me";

/// Serves GitHub environments: `Triage` holds `secrets`, and every other environment is missing.
fn environment_server(secrets: &'static [&'static str]) -> io::Result<MockServer> {
    MockServer::start(move |req| match req.path.as_str() {
        "/repos/xarillian/egregore/environments/Triage/secrets?per_page=100" => {
            let listed: Vec<serde_json::Value> = secrets
                .iter()
                .map(|name| serde_json::json!({ "name": name, "value": SECRET_VALUE, "updated_at": "2026-12-01T00:00:00Z" }))
                .collect();
            (200, serde_json::json!({ "total_count": listed.len(), "secrets": listed }).to_string())
        }
        _ => (404, serde_json::json!({ "message": "Not Found" }).to_string()),
    })
}

fn triage_secrets_finding(manifest: &str, forge: Result<&GitHubAdapter, &str>) -> Option<DoctorFinding> {
    let repo = TempRepo::new("doctor-secrets").ok()?;
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview).ok()?;
    repo.write(".agents/egregore.toml", &format!("{manifest}\n[review]\nruns = \"ci\"\n")).ok()?;
    let forge = forge.map(|github| -> &dyn egregore_factory_rules::ports::CodeForge { github });
    run_doctor(&repo.path, forge, &AgentsConfig::new(), &ManifestDefaults::default(), StatusPoster::Unknown)
        .into_iter()
        .find(|f| f.check == "triage-secrets")
}

fn github_at(base_url: &str) -> egregore_factory_rules::error::Result<GitHubAdapter> {
    Ok(GitHubAdapter::with_urls(RepoId::parse("xarillian/egregore")?, base_url, format!("{base_url}/graphql"), "tok"))
}

#[test]
fn doctor_fails_when_the_triage_environment_does_not_exist() {
    let server = environment_server(&["TYPESAFE_API_KEY"]).expect("github mock");
    let github = github_at(&server.base_url).expect("adapter");

    let finding = triage_secrets_finding("[triage]\nenvironment = \"Keys\"\n", Ok(&github)).expect("finding");

    assert_eq!(finding.status, CheckStatus::Fail);
    assert!(finding.detail.contains("`Keys` does not exist"), "{}", finding.detail);
}

#[test]
fn doctor_fails_naming_a_missing_secret_and_passes_when_it_is_there() {
    let empty = environment_server(&["LINEAR_API_KEY"]).expect("github mock");
    let stocked = environment_server(&["TYPESAFE_API_KEY"]).expect("github mock");
    let (empty_github, stocked_github) =
        (github_at(&empty.base_url).expect("adapter"), github_at(&stocked.base_url).expect("adapter"));

    let missing = triage_secrets_finding("", Ok(&empty_github)).expect("finding");
    let present = triage_secrets_finding("", Ok(&stocked_github)).expect("finding");

    assert_eq!(missing.status, CheckStatus::Fail);
    assert!(missing.detail.contains("missing TYPESAFE_API_KEY"), "{}", missing.detail);
    assert_eq!(present.status, CheckStatus::Pass);
    assert!(!present.detail.contains(SECRET_VALUE), "secret value printed: {}", present.detail);
    assert!(!missing.detail.contains(SECRET_VALUE), "secret value printed: {}", missing.detail);
}

#[test]
fn doctor_skips_with_a_reason_when_the_forge_cannot_be_read() {
    let unreachable = github_at("http://127.0.0.1:1").expect("adapter");

    let no_token = triage_secrets_finding("", Err("GH_TOKEN or GITHUB_TOKEN must be set")).expect("finding");
    let no_network = triage_secrets_finding("", Ok(&unreachable)).expect("finding");

    assert_eq!(no_token.status, CheckStatus::Skip);
    assert!(no_token.detail.contains("GH_TOKEN"), "{}", no_token.detail);
    assert_eq!(no_network.status, CheckStatus::Skip);
}

#[test]
fn doctor_needs_no_triage_secrets_without_a_classifier() {
    let finding = triage_secrets_finding("[classifier]\nbackend = \"none\"\n", Err("offline")).expect("finding");

    assert_eq!(finding.status, CheckStatus::Pass);
}

#[test]
fn github_token_check_names_its_source_and_skips_without_one() {
    let found = check_github_token(Ok("gh auth token"));
    let missing = check_github_token(Err("log in with `gh auth login`"));

    assert_eq!((found.status, found.detail.as_str()), (CheckStatus::Pass, "read from gh auth token"));
    assert_eq!((missing.status, missing.detail.as_str()), (CheckStatus::Skip, "log in with `gh auth login`"));
    assert_eq!((found.check.as_str(), missing.check.as_str()), ("github-token", "github-token"));
}

fn decision_config(toml: &str) -> Option<DecisionConfig> {
    DaemonConfig::parse(toml).ok()?.decision
}

#[test]
fn local_model_whose_file_and_command_exist_passes_and_is_marked_default() {
    let dir = TempRepo::new("doctor-decision-ok").expect("temp dir");
    dir.write("t-decision.gguf", "weights").expect("model file");
    create_executable_script(&dir.path, "bin/chorus-decide", "#!/bin/sh\n").expect("command");
    let model_path = dir.path.join("t-decision.gguf");
    let decision = decision_config(&format!(
        "[decision]\ndefault = \"t-decision\"\n[decision.models.t-decision]\npath = \"{}\"\n",
        model_path.display()
    ))
    .expect("[decision] table");
    let search_path = dir.path.join("bin").into_os_string();

    let findings = check_decision_models(Ok(Some(&decision)), None, Some(&search_path));

    assert_eq!(
        findings,
        vec![DoctorFinding {
            check: "decision:t-decision".to_owned(),
            status: CheckStatus::Pass,
            detail: format!("chorus-decide runs {} (default)", model_path.display()),
        }]
    );
}

#[test]
fn local_model_missing_its_file_and_command_fails_naming_both() {
    let dir = TempRepo::new("doctor-decision-missing").expect("temp dir");
    let model_path = dir.path.join("absent.gguf");
    let decision = decision_config(&format!("[decision.models.t-decision]\npath = \"{}\"\n", model_path.display()))
        .expect("[decision] table");
    let empty_path = dir.path.join("bin").into_os_string();

    let findings = check_decision_models(Ok(Some(&decision)), None, Some(&empty_path));

    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].status, CheckStatus::Fail);
    assert_eq!(
        findings[0].detail,
        format!("model file {} is missing; `chorus-decide` is not on PATH", model_path.display())
    );
}

#[test]
fn command_given_as_a_path_is_checked_at_that_path_without_searching_path() {
    let dir = TempRepo::new("doctor-decision-abs").expect("temp dir");
    dir.write("clef.gguf", "weights").expect("model file");
    create_executable_script(&dir.path, "chorus-decide", "#!/bin/sh\n").expect("command");
    let decision = decision_config(&format!(
        "[decision]\ndefault = \"jev\"\n[decision.models.clef]\npath = \"{}\"\ncommand = [\"{}\", \"--verbose\"]\n",
        dir.path.join("clef.gguf").display(),
        dir.path.join("chorus-decide").display()
    ))
    .expect("[decision] table");

    let findings = check_decision_models(Ok(Some(&decision)), None, None);

    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].status, CheckStatus::Pass, "{:?}", findings[0]);
    assert!(!findings[0].detail.contains("(default)"), "{}", findings[0].detail);
}

#[test]
fn bare_command_with_no_search_path_is_not_found() {
    let dir = TempRepo::new("doctor-decision-nopath").expect("temp dir");
    dir.write("m.gguf", "weights").expect("model file");
    let decision = decision_config(&format!("[decision.models.m]\npath = \"{}\"\n", dir.path.join("m.gguf").display()))
        .expect("[decision] table");

    let findings = check_decision_models(Ok(Some(&decision)), None, None);

    assert_eq!(findings[0].detail, "`chorus-decide` is not on PATH");
}

#[test]
fn unreadable_machine_config_is_a_failed_finding() {
    let findings =
        check_decision_models(Err("invalid daemon config: expected `=`"), Some(ClassifierBackendKind::Local), None);

    assert_eq!(
        findings,
        vec![DoctorFinding {
            check: "machine-config".to_owned(),
            status: CheckStatus::Fail,
            detail: "invalid daemon config: expected `=`".to_owned(),
        }]
    );
}

#[test]
fn machine_without_decision_table_adds_no_findings_for_a_jev_project() {
    assert!(check_decision_models(Ok(None), Some(ClassifierBackendKind::Jev), None).is_empty());
}

fn local_backend_finding(machine: &str) -> Option<DoctorFinding> {
    let decision = decision_config(machine);
    check_decision_models(Ok(decision.as_ref()), Some(ClassifierBackendKind::Local), None)
        .into_iter()
        .find(|f| f.check == "local-backend")
}

#[test]
fn local_project_fails_on_a_machine_without_a_decision_table() {
    let finding = local_backend_finding("").expect("local-backend finding");

    assert_eq!(finding.status, CheckStatus::Fail);
    assert_eq!(
        finding.detail,
        "Configuration error: [classifier].backend = \"local\" runs only local decision models, but the machine config \
         has no [decision] table"
    );
}

#[test]
fn local_project_fails_when_the_machine_default_is_missing_or_jev() {
    let no_default = local_backend_finding("[decision.models.clef]\npath = \"/m.gguf\"\n").expect("finding");
    let jev_default =
        local_backend_finding("[decision]\ndefault = \"jev\"\n[decision.models.clef]\npath = \"/m.gguf\"\n")
            .expect("finding");

    assert_eq!(no_default.status, CheckStatus::Fail);
    assert!(no_default.detail.ends_with("the machine config has no [decision].default"), "{}", no_default.detail);
    assert_eq!(jev_default.status, CheckStatus::Fail);
    assert!(jev_default.detail.ends_with("the machine's [decision].default is `jev`"), "{}", jev_default.detail);
}

#[test]
fn local_project_passes_naming_the_machine_default_it_runs() {
    let finding = local_backend_finding("[decision]\ndefault = \"clef\"\n[decision.models.clef]\npath = \"/m.gguf\"\n")
        .expect("finding");

    assert_eq!(finding.status, CheckStatus::Pass);
    assert_eq!(finding.detail, "triage runs the machine default `clef`");
}

#[test]
fn doctor_needs_no_triage_secrets_for_a_local_project() {
    let finding = triage_secrets_finding("[classifier]\nbackend = \"local\"\n", Err("offline")).expect("finding");

    assert_eq!(finding.status, CheckStatus::Pass);
}

/// A fake forge whose `/user` answers with `user`, as GitHub and GitLab both do.
fn forge_user_mock(user: serde_json::Value) -> io::Result<MockServer> {
    MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/user") => (200, user.to_string()),
        _ => (404, "{}".to_owned()),
    })
}

fn manifest(body: &str) -> Result<ProjectConfig, Box<dyn std::error::Error>> {
    let repo = TempRepo::new("agent-identity")?;
    repo.write(".agents/egregore.toml", body)?;
    Ok(ProjectConfig::load_from_repo(&repo.path)?)
}

fn identity(github_app: Result<Option<String>, String>, linear_auth: LinearIdentityMode) -> AgentIdentityCheck {
    AgentIdentityCheck { identity: Identity::Servitor, github_app, linear_auth }
}

fn operator(linear_auth: LinearIdentityMode) -> AgentIdentityCheck {
    AgentIdentityCheck { identity: Identity::Operator, github_app: Ok(None), linear_auth }
}

#[test]
fn an_operator_machine_passes_agent_identity_on_the_operators_own_github_token() -> TestResult {
    // Setup
    let config = manifest("default_branch = \"main\"\n")?;
    let server = forge_user_mock(serde_json::json!({ "login": "xarillian", "type": "User" }))?;
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "personal",
    );

    // Execute
    let finding =
        check_agent_identity(&config, Ok::<&dyn CodeForge, &str>(&forge), &operator(LinearIdentityMode::Unconfigured));

    // Assert
    assert_eq!(finding.status, CheckStatus::Pass, "{}", finding.detail);
    assert!(finding.detail.contains("identity = \"operator\""), "{}", finding.detail);
    Ok(())
}

#[test]
fn an_operator_linear_project_needs_the_personal_api_key() -> TestResult {
    // Setup
    let config = manifest("default_branch = \"main\"\n\n[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n")?;

    // Execute
    let with_key = check_agent_identity(&config, Err("no repo"), &operator(LinearIdentityMode::PersonalApiKey));
    let without = check_agent_identity(&config, Err("no repo"), &operator(LinearIdentityMode::Unconfigured));

    // Assert
    assert_eq!(with_key.status, CheckStatus::Pass, "{}", with_key.detail);
    assert_eq!(without.status, CheckStatus::Skip, "{}", without.detail);
    assert!(without.detail.contains("LINEAR_API_KEY is not set"), "{}", without.detail);
    Ok(())
}

#[test]
fn a_github_token_of_the_maintainer_fails_agent_identity_and_names_the_app_fix()
-> Result<(), Box<dyn std::error::Error>> {
    let config = manifest("default_branch = \"main\"\n")?;
    let server = forge_user_mock(serde_json::json!({ "login": "xarillian", "type": "User" }))?;
    let forge = GitHubAdapter::with_urls(
        RepoId::parse("xarillian/egregore")?,
        &server.base_url,
        format!("{}/graphql", server.base_url),
        "personal",
    );

    let finding = check_agent_identity(
        &config,
        Ok::<&dyn CodeForge, &str>(&forge),
        &identity(Ok(None), LinearIdentityMode::Unconfigured),
    );

    assert_eq!(finding.status, CheckStatus::Fail, "{}", finding.detail);
    assert!(finding.detail.contains("belongs to maintainer `xarillian`"), "{}", finding.detail);
    assert!(finding.detail.contains("[github_app]"), "{}", finding.detail);
    Ok(())
}

#[test]
fn a_configured_github_app_passes_agent_identity() -> Result<(), Box<dyn std::error::Error>> {
    let config = manifest("default_branch = \"main\"\n")?;
    let app = Ok(Some("app 6126230, installation 190686069".to_owned()));

    let finding = check_agent_identity(&config, Err("no repo"), &identity(app, LinearIdentityMode::Unconfigured));

    assert_eq!(finding.status, CheckStatus::Pass, "{}", finding.detail);
    Ok(())
}

#[test]
fn a_gitlab_token_passes_agent_identity_only_for_a_bot() -> Result<(), Box<dyn std::error::Error>> {
    let config = manifest("default_branch = \"main\"\n\n[forge]\nkind = \"gitlab\"\n")?;
    let repo = RepoId::parse("xarillian/app")?;
    let maintainer = forge_user_mock(serde_json::json!({ "username": "xarillian", "bot": false }))?;
    let bot = forge_user_mock(serde_json::json!({ "username": "project_7_bot_1", "bot": true }))?;
    let as_maintainer = GitLabAdapter::with_api_base(repo.clone(), &maintainer.base_url, "glpat");
    let as_bot = GitLabAdapter::with_api_base(repo, &bot.base_url, "glpat");
    let none = identity(Ok(None), LinearIdentityMode::Unconfigured);

    let refused = check_agent_identity(&config, Ok::<&dyn CodeForge, &str>(&as_maintainer), &none);
    let accepted = check_agent_identity(&config, Ok::<&dyn CodeForge, &str>(&as_bot), &none);

    assert_eq!(refused.status, CheckStatus::Fail, "{}", refused.detail);
    assert!(refused.detail.contains("project access token"), "{}", refused.detail);
    assert_eq!(accepted.status, CheckStatus::Pass, "{}", accepted.detail);
    Ok(())
}

#[test]
fn a_linear_project_on_a_personal_api_key_fails_agent_identity() -> Result<(), Box<dyn std::error::Error>> {
    let config = manifest("default_branch = \"main\"\n\n[tracker]\nkind = \"linear\"\nteam_key = \"OPS\"\n")?;
    let app = || Ok(Some("app 6126230".to_owned()));

    let personal = check_agent_identity(&config, Err("no repo"), &identity(app(), LinearIdentityMode::PersonalApiKey));
    let oauth =
        check_agent_identity(&config, Err("no repo"), &identity(app(), LinearIdentityMode::OAuthClientCredentials));

    assert_eq!(personal.status, CheckStatus::Fail, "{}", personal.detail);
    assert!(personal.detail.contains("LINEAR_CLIENT_ID"), "{}", personal.detail);
    assert_eq!(oauth.status, CheckStatus::Pass, "{}", oauth.detail);
    Ok(())
}

fn machine_config_finding(machine: &str) -> TestResult<DoctorFinding> {
    let dir = TempRepo::new("machine-config")?;
    dir.write("config.toml", machine)?;
    let error = DaemonConfig::load(&dir.path.join("config.toml")).err().ok_or("the machine config loaded")?;
    let mut findings = check_decision_models(Err(&error.to_string()), None, None);
    Ok(findings.remove(0))
}

#[test]
fn a_machine_config_that_still_routes_fails_diagnose_pointing_at_role_pools() -> TestResult {
    let finding = machine_config_finding(
        "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\n[[routing]]\nharness = \"claude\"\n",
    )?;

    assert_eq!((finding.check.as_str(), finding.status), ("machine-config", CheckStatus::Fail));
    assert!(finding.detail.contains("give each role a slot pool with [[role_slots]]"), "{}", finding.detail);
    Ok(())
}

#[test]
fn a_machine_config_with_an_unknown_role_fails_diagnose_naming_it() -> TestResult {
    let finding = machine_config_finding(
        "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n\n\
         [[role_slots]]\nrole = \"critic\"\nharness = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
    )?;

    assert_eq!((finding.check.as_str(), finding.status), ("machine-config", CheckStatus::Fail));
    assert!(finding.detail.contains("unknown role `critic`"), "{}", finding.detail);
    Ok(())
}

#[test]
fn doctor_reports_the_spec_stage_from_the_defaults_and_the_size_limit_from_the_manifest_alone() {
    // Setup
    let repo = TempRepo::new("doctor-defaults").expect("repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview).expect("classifiers");
    repo.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[review]\nruns = \"ci\"\n").expect("manifest");
    let machine = DaemonConfig::parse("[defaults.spec]\nenabled = true\n[defaults.review]\nmax_diff_lines = 9\n")
        .expect("machine config");

    // Execute
    let findings =
        run_doctor(&repo.path, Err("offline"), &AgentsConfig::new(), &machine.defaults, StatusPoster::Unknown);

    // Assert
    let detail = |check: &str| findings.iter().find(|f| f.check == check).map(|f| f.detail.as_str());
    assert_eq!(detail("spec"), Some("enabled, with specs stored in egregore.db"));
    assert_eq!(detail("size-limit"), Some("500 code lines"));
}
