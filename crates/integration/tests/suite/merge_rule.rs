//! `egregore sync` blocks merges on `Review triage` in the default branch's ruleset, and `egregore diagnose` catches
//! a rule that has drifted.

use std::io;

use serde_json::{Value, json};

use crate::support::{ClassifierSet, MockServer, RecordedRequest, TempRepo, write_standard_classifiers};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_rules::config::ManifestDefaults;
use egregore_factory_rules::environment::AgentsConfig;
use egregore_factory_rules::ports::{CodeForge, RepoId};
use egregore_factory_workflows::diagnose::{CheckStatus, DoctorFinding, run_doctor};
use egregore_factory_workflows::merge_rule::{MergeRuleSync, sync_merge_rule};

const REPO: &str = "/repos/xarillian/egregore";

fn ci_check() -> Value {
    json!({ "context": "CI", "integration_id": 15368 })
}

fn review_triage_from_ci() -> Value {
    json!({ "context": "Review triage", "integration_id": 15368 })
}

fn repository_admin() -> Value {
    json!({ "actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "pull_request" })
}

fn team(id: u64) -> Value {
    json!({ "actor_id": id, "actor_type": "Team", "bypass_mode": "always" })
}

/// The rules of a "Protect main" ruleset other than its required status checks.
fn unmanaged_rules() -> Vec<Value> {
    vec![
        json!({ "type": "deletion" }),
        json!({ "type": "non_fast_forward" }),
        json!({ "type": "pull_request", "parameters": {
            "required_approving_review_count": 0,
            "required_review_thread_resolution": true,
            "allowed_merge_methods": ["merge", "squash", "rebase"]
        } }),
    ]
}

fn status_checks_rule(checks: &[Value]) -> Value {
    json!({ "type": "required_status_checks", "parameters": {
        "strict_required_status_checks_policy": true,
        "do_not_enforce_on_create": false,
        "required_status_checks": checks
    } })
}

/// A repository ruleset on the default branch, as `GET /rulesets/7` returns it to an admin.
fn protect_main(checks: &[Value], bypass_actors: &[Value]) -> Value {
    let mut rules = unmanaged_rules();
    rules.push(status_checks_rule(checks));
    json!({
        "id": 7,
        "name": "Protect main",
        "target": "branch",
        "source_type": "Repository",
        "source": "xarillian/egregore",
        "enforcement": "active",
        "conditions": { "ref_name": { "include": ["~DEFAULT_BRANCH"], "exclude": [] } },
        "rules": rules,
        "bypass_actors": bypass_actors,
        "current_user_can_bypass": "never"
    })
}

/// Serves `rulesets` as the rulesets that apply to `main`, and accepts every write to them.
fn ruleset_server(rulesets: Vec<Value>) -> io::Result<MockServer> {
    MockServer::start(move |req| {
        let path = req.path.strip_prefix(REPO).unwrap_or_default();
        match (req.method.as_str(), path) {
            ("GET", "/rules/branches/main?per_page=100") => {
                let rules: Vec<Value> = rulesets
                    .iter()
                    .map(|ruleset| {
                        json!({
                            "type": "deletion",
                            "ruleset_source_type": ruleset["source_type"],
                            "ruleset_id": ruleset["id"]
                        })
                    })
                    .collect();
                (200, Value::from(rules).to_string())
            }
            ("GET", p) if p.starts_with("/rulesets/") => {
                let id: Option<u64> = p.trim_start_matches("/rulesets/").parse().ok();
                match rulesets.iter().find(|ruleset| ruleset["id"].as_u64() == id) {
                    Some(ruleset) => (200, ruleset.to_string()),
                    None => (404, "{}".to_owned()),
                }
            }
            ("PUT", p) if p.starts_with("/rulesets/") => (200, "{}".to_owned()),
            ("POST", "/rulesets") => (201, "{}".to_owned()),
            _ => (404, json!({ "message": "Not Found" }).to_string()),
        }
    })
}

fn github_at(server: &MockServer) -> egregore_factory_rules::error::Result<GitHubAdapter> {
    let repo = RepoId::parse("xarillian/egregore")?;
    Ok(GitHubAdapter::with_urls(repo, &server.base_url, format!("{}/graphql", server.base_url), "tok"))
}

fn writes(server: &MockServer) -> Vec<RecordedRequest> {
    server.requests().into_iter().filter(|req| req.method != "GET").collect()
}

fn body(request: &RecordedRequest) -> Option<Value> {
    serde_json::from_str(&request.body).ok()
}

#[test]
fn sync_adds_the_rule_to_the_default_branch_ruleset_and_keeps_its_other_rules() {
    let server = ruleset_server(vec![protect_main(&[ci_check()], &[])]).expect("github mock");

    let outcome = sync_merge_rule(&github_at(&server).expect("adapter"), "main").expect("sync");

    assert_eq!(outcome, MergeRuleSync::AddedTo { ruleset: "Protect main".to_owned() });
    let [put] = writes(&server).try_into().unwrap_or_else(|w: Vec<_>| panic!("expected one write, got {w:?}"));
    assert_eq!(put.method, "PUT");
    assert_eq!(put.path, format!("{REPO}/rulesets/7"));
    let mut rules = unmanaged_rules();
    rules.push(status_checks_rule(&[ci_check(), review_triage_from_ci()]));
    assert_eq!(body(&put).expect("JSON body"), json!({ "rules": rules, "bypass_actors": [repository_admin()] }));
}

#[test]
fn sync_pins_an_unpinned_review_triage_check_and_keeps_existing_bypass_actors() {
    let unpinned = json!({ "context": "Review triage" });
    let server = ruleset_server(vec![protect_main(&[unpinned, ci_check()], &[team(42)])]).expect("github mock");

    sync_merge_rule(&github_at(&server).expect("adapter"), "main").expect("sync");

    let [put] = writes(&server).try_into().unwrap_or_else(|w: Vec<_>| panic!("expected one write, got {w:?}"));
    let written = body(&put).expect("JSON body");
    let status_checks = &written["rules"][3]["parameters"]["required_status_checks"];
    assert_eq!(status_checks, &json!([ci_check(), review_triage_from_ci()]));
    assert_eq!(written["bypass_actors"], json!([team(42), repository_admin()]));
}

#[test]
fn sync_adds_the_admin_bypass_to_a_ruleset_that_already_requires_review_triage() {
    let server = ruleset_server(vec![protect_main(&[review_triage_from_ci()], &[])]).expect("github mock");

    let outcome = sync_merge_rule(&github_at(&server).expect("adapter"), "main").expect("sync");

    assert_eq!(outcome, MergeRuleSync::AddedTo { ruleset: "Protect main".to_owned() });
    let [put] = writes(&server).try_into().unwrap_or_else(|w: Vec<_>| panic!("expected one write, got {w:?}"));
    assert_eq!(body(&put).expect("JSON body")["bypass_actors"], json!([repository_admin()]));
}

#[test]
fn sync_creates_a_ruleset_when_no_repository_ruleset_applies() {
    let inherited = json!({ "id": 99, "name": "Org rules", "source_type": "Organization" });
    let server = ruleset_server(vec![inherited]).expect("github mock");

    let outcome = sync_merge_rule(&github_at(&server).expect("adapter"), "main").expect("sync");

    assert_eq!(outcome, MergeRuleSync::Created { ruleset: "Require review triage".to_owned() });
    let [post] = writes(&server).try_into().unwrap_or_else(|w: Vec<_>| panic!("expected one write, got {w:?}"));
    assert_eq!(post.path, format!("{REPO}/rulesets"));
    assert_eq!(
        body(&post).expect("JSON body"),
        json!({
            "name": "Require review triage",
            "target": "branch",
            "enforcement": "active",
            "conditions": { "ref_name": { "include": ["refs/heads/main"], "exclude": [] } },
            "rules": [{ "type": "required_status_checks", "parameters": {
                "strict_required_status_checks_policy": false,
                "required_status_checks": [review_triage_from_ci()]
            } }],
            "bypass_actors": [repository_admin()]
        })
    );
}

#[test]
fn sync_leaves_a_ruleset_that_already_blocks_merges_alone() {
    let blocking = protect_main(&[ci_check(), review_triage_from_ci()], &[repository_admin()]);
    let server = ruleset_server(vec![blocking]).expect("github mock");

    let outcome = sync_merge_rule(&github_at(&server).expect("adapter"), "main").expect("sync");

    assert_eq!(outcome, MergeRuleSync::AlreadyRequired { ruleset: "Protect main".to_owned() });
    assert!(writes(&server).is_empty(), "sync wrote to a ruleset that already blocks merges: {:?}", writes(&server));
}

/// Runs doctor on a standard repository whose default branch is `main`, reading rulesets from `forge`.
fn merge_rule_finding(forge: Result<&dyn CodeForge, &str>) -> Option<DoctorFinding> {
    let repo = TempRepo::new("doctor-merge-rule").ok()?;
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview).ok()?;
    run_doctor(&repo.path, forge, &AgentsConfig::new(), &ManifestDefaults::default())
        .into_iter()
        .find(|f| f.check == "merge-rule")
}

fn diagnose(rulesets: Vec<Value>) -> Option<DoctorFinding> {
    let server = ruleset_server(rulesets).ok()?;
    merge_rule_finding(Ok(&github_at(&server).ok()?))
}

#[test]
fn diagnose_passes_a_rule_only_the_repository_admin_role_can_bypass() {
    let finding = diagnose(vec![protect_main(&[ci_check(), review_triage_from_ci()], &[repository_admin()])])
        .expect("merge-rule finding");

    assert_eq!(finding.status, CheckStatus::Pass, "{}", finding.detail);
    assert_eq!(
        finding.detail,
        "ruleset `Protect main` requires `Review triage` on `main`, and only the repository admin role can bypass it"
    );
}

#[test]
fn diagnose_fails_when_the_default_branch_does_not_require_review_triage() {
    let finding = diagnose(vec![protect_main(&[ci_check()], &[repository_admin()])]).expect("merge-rule finding");

    assert_eq!(finding.status, CheckStatus::Fail);
    assert_eq!(finding.detail, "`main` does not require `Review triage` from CI; `egregore sync` adds it");
}

#[test]
fn diagnose_fails_when_any_app_can_satisfy_the_review_triage_check() {
    let unpinned = json!({ "context": "Review triage" });

    let finding =
        diagnose(vec![protect_main(&[ci_check(), unpinned], &[repository_admin()])]).expect("merge-rule finding");

    assert_eq!(finding.status, CheckStatus::Fail);
    assert!(finding.detail.contains("does not require `Review triage` from CI"), "{}", finding.detail);
}

#[test]
fn diagnose_fails_naming_whoever_else_can_bypass_review_triage() {
    let finding = diagnose(vec![protect_main(&[review_triage_from_ci()], &[repository_admin(), team(42)])])
        .expect("merge-rule finding");

    assert_eq!(finding.status, CheckStatus::Fail);
    assert_eq!(finding.detail, "Team 42 can bypass `Review triage` on `main`");
}

#[test]
fn diagnose_counts_a_repository_role_other_than_admin_as_someone_else() {
    let maintain_role = json!({ "actor_id": 2, "actor_type": "RepositoryRole", "bypass_mode": "always" });

    let finding =
        diagnose(vec![protect_main(&[review_triage_from_ci()], &[maintain_role])]).expect("merge-rule finding");

    assert_eq!(finding.status, CheckStatus::Fail);
    assert_eq!(finding.detail, "RepositoryRole 2 can bypass `Review triage` on `main`");
}

#[test]
fn diagnose_skips_when_the_token_cannot_see_who_can_bypass() {
    let mut hidden = protect_main(&[review_triage_from_ci()], &[]);
    hidden["bypass_actors"] = Value::Null;

    let finding = diagnose(vec![hidden]).expect("merge-rule finding");

    assert_eq!(finding.status, CheckStatus::Skip);
    assert!(finding.detail.contains("needs admin access"), "{}", finding.detail);
}

#[test]
fn diagnose_skips_with_the_reason_it_has_no_forge() {
    let finding = merge_rule_finding(Err("pass --repo <owner/repo> to read the repository on the forge"))
        .expect("merge-rule finding");

    assert_eq!(finding.status, CheckStatus::Skip);
    assert!(finding.detail.contains("pass --repo"), "{}", finding.detail);
}
