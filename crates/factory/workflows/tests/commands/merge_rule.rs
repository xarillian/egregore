//! `egregore sync` blocks merges on `Review triage` in the default branch's ruleset, and `egregore diagnose` catches
//! a rule that has drifted.

use std::io;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_rules::config::{ManifestDefaults, ProjectConfig};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::environment::AgentsConfig;
use egregore_factory_rules::ports::{CodeForge, RepoId};
use egregore_factory_workflows::diagnose::{CheckStatus, DoctorFinding, run_doctor};
use egregore_factory_workflows::merge_rule::{MergeRuleSync, StatusPoster, sync_merge_rule};
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};

use crate::fixtures::Checkout;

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
fn ruleset_server(rulesets: Vec<Value>) -> io::Result<MockHttpServer> {
    MockHttpServer::with_handler(move |req| {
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
                MockResponse::json(200, Value::from(rules).to_string())
            }
            ("GET", p) if p.starts_with("/rulesets/") => {
                let id: Option<u64> = p.trim_start_matches("/rulesets/").parse().ok();
                match rulesets.iter().find(|ruleset| ruleset["id"].as_u64() == id) {
                    Some(ruleset) => MockResponse::json(200, ruleset.to_string()),
                    None => MockResponse::json(404, "{}".to_owned()),
                }
            }
            ("PUT", p) if p.starts_with("/rulesets/") => MockResponse::json(200, "{}".to_owned()),
            ("POST", "/rulesets") => MockResponse::json(201, "{}".to_owned()),
            _ => MockResponse::json(404, json!({ "message": "Not Found" }).to_string()),
        }
    })
}

fn github_at(server: &MockHttpServer) -> egregore_factory_rules::error::Result<GitHubAdapter> {
    let repo = RepoId::parse("xarillian/egregore")?;
    Ok(GitHubAdapter::with_urls(repo, server.base_url(), format!("{}/graphql", server.base_url()), "tok"))
}

fn writes(server: &MockHttpServer) -> Vec<RecordedRequest> {
    server.requests().into_iter().filter(|req| req.method != "GET").collect()
}

fn body(request: &RecordedRequest) -> Option<Value> {
    serde_json::from_str(&request.body).ok()
}

#[test]
fn sync_adds_the_rule_to_the_default_branch_ruleset_and_keeps_its_other_rules() {
    let server = ruleset_server(vec![protect_main(&[ci_check()], &[])]).expect("github mock");

    let outcome =
        sync_merge_rule(&github_at(&server).expect("adapter"), &judged_in("ci").expect("manifest"), APP).expect("sync");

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

    sync_merge_rule(&github_at(&server).expect("adapter"), &judged_in("ci").expect("manifest"), APP).expect("sync");

    let [put] = writes(&server).try_into().unwrap_or_else(|w: Vec<_>| panic!("expected one write, got {w:?}"));
    let written = body(&put).expect("JSON body");
    let status_checks = &written["rules"][3]["parameters"]["required_status_checks"];
    assert_eq!(status_checks, &json!([ci_check(), review_triage_from_ci()]));
    assert_eq!(written["bypass_actors"], json!([team(42), repository_admin()]));
}

#[test]
fn sync_adds_the_admin_bypass_to_a_ruleset_that_already_requires_review_triage() {
    let server = ruleset_server(vec![protect_main(&[review_triage_from_ci()], &[])]).expect("github mock");

    let outcome =
        sync_merge_rule(&github_at(&server).expect("adapter"), &judged_in("ci").expect("manifest"), APP).expect("sync");

    assert_eq!(outcome, MergeRuleSync::AddedTo { ruleset: "Protect main".to_owned() });
    let [put] = writes(&server).try_into().unwrap_or_else(|w: Vec<_>| panic!("expected one write, got {w:?}"));
    assert_eq!(body(&put).expect("JSON body")["bypass_actors"], json!([repository_admin()]));
}

#[test]
fn sync_creates_a_ruleset_when_no_repository_ruleset_applies() {
    let inherited = json!({ "id": 99, "name": "Org rules", "source_type": "Organization" });
    let server = ruleset_server(vec![inherited]).expect("github mock");

    let outcome =
        sync_merge_rule(&github_at(&server).expect("adapter"), &judged_in("ci").expect("manifest"), APP).expect("sync");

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

    let outcome =
        sync_merge_rule(&github_at(&server).expect("adapter"), &judged_in("ci").expect("manifest"), APP).expect("sync");

    assert_eq!(outcome, MergeRuleSync::AlreadyRequired { ruleset: "Protect main".to_owned() });
    assert!(writes(&server).is_empty(), "sync wrote to a ruleset that already blocks merges: {:?}", writes(&server));
}

/// Runs doctor on a repository that review triage judges in CI and whose default branch is `main`, reading rulesets from `forge`.
fn merge_rule_finding(forge: Result<&dyn CodeForge, &str>) -> Option<DoctorFinding> {
    let checkout = Checkout::with(&[(".agents/egregore.toml", "[review]\nruns = \"ci\"\n")]).ok()?;
    run_doctor(&checkout.0, forge, &AgentsConfig::new(), &ManifestDefaults::default(), StatusPoster::Unknown)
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

/// Serves the rulesets as [`ruleset_server`] does, keeping what each `PUT` changes.
fn editable_ruleset_server(rulesets: Vec<Value>) -> io::Result<MockHttpServer> {
    let rulesets = Mutex::new(rulesets);
    MockHttpServer::with_handler(move |req| {
        let mut rulesets = rulesets.lock().unwrap_or_else(PoisonError::into_inner);
        let path = req.path.strip_prefix(REPO).unwrap_or_default();
        let id = path.strip_prefix("/rulesets/").and_then(|id| id.parse::<u64>().ok());
        let named = rulesets.iter_mut().find(|ruleset| ruleset["id"].as_u64() == id);
        match (req.method.as_str(), named) {
            ("GET", Some(ruleset)) => MockResponse::json(200, ruleset.to_string()),
            ("PUT", Some(ruleset)) => {
                let Ok(written) = serde_json::from_str::<Value>(&req.body) else {
                    return MockResponse::json(400, "{}".to_owned());
                };
                for field in ["rules", "bypass_actors"] {
                    ruleset[field] = written[field].clone();
                }
                MockResponse::json(200, ruleset.to_string())
            }
            ("GET", None) if path == "/rules/branches/main?per_page=100" => {
                let rule = |ruleset: &Value| json!({ "type": "deletion", "ruleset_source_type": "Repository", "ruleset_id": ruleset["id"] });
                MockResponse::json(200, Value::from(rulesets.iter().map(rule).collect::<Vec<_>>()).to_string())
            }
            _ => MockResponse::json(404, json!({ "message": "Not Found" }).to_string()),
        }
    })
}

const APP: StatusPoster = StatusPoster::App(4_242);

/// Returns what `diagnose` finds on a project whose review triage runs in `runs`, on a machine that posts as `poster`.
fn finding_for(server: &MockHttpServer, runs: &str, poster: StatusPoster) -> Option<CheckStatus> {
    let checkout = Checkout::with(&[(".agents/egregore.toml", &format!("[review]\nruns = \"{runs}\"\n"))]).ok()?;
    let github = github_at(server).ok()?;
    run_doctor(&checkout.0, Ok(&github), &AgentsConfig::new(), &ManifestDefaults::default(), poster)
        .into_iter()
        .find(|finding| finding.check == "merge-rule")
        .map(|finding| finding.status)
}

/// Returns the settings of a project whose review triage runs in `runs`.
fn judged_in(runs: &str) -> egregore_factory_rules::error::Result<ProjectConfig> {
    ProjectConfig::parse(&format!("[review]\nruns = \"{runs}\"\n"))
}

#[test]
fn sync_moves_the_check_to_the_app_and_back_in_every_ruleset_and_diagnose_agrees_each_time() {
    // Setup
    let mut second = protect_main(&[review_triage_from_ci()], &[repository_admin()]);
    second["id"] = json!(8);
    second["name"] = json!("Also main");
    let mut unrelated = protect_main(&[ci_check()], &[repository_admin()]);
    unrelated["id"] = json!(9);
    let first = protect_main(&[ci_check(), review_triage_from_ci()], &[repository_admin()]);
    let server = editable_ruleset_server(vec![first, second, unrelated]).expect("github mock");
    let github = github_at(&server).expect("adapter");

    for (from, to) in [("ci", "daemon"), ("daemon", "ci")] {
        // Execute
        let before = finding_for(&server, to, APP);
        let moved = sync_merge_rule(&github, &judged_in(to).expect("manifest"), APP).expect("sync");
        let after = [finding_for(&server, to, APP), finding_for(&server, from, APP)];
        let again = sync_merge_rule(&github, &judged_in(to).expect("manifest"), APP).expect("sync");

        // Assert
        let rulesets = vec!["Protect main".to_owned(), "Also main".to_owned()];
        assert_eq!(before, Some(CheckStatus::Fail), "to {to}");
        assert_eq!(moved, MergeRuleSync::Corrected { rulesets }, "to {to}");
        assert_eq!(after, [Some(CheckStatus::Pass), Some(CheckStatus::Fail)], "to {to}");
        assert_eq!(again, MergeRuleSync::AlreadyRequired { ruleset: "Protect main".to_owned() }, "to {to}");
    }
    assert_eq!(writes(&server).len(), 4, "the ruleset that does not require review triage is left alone");
}

#[test]
fn without_a_machine_config_diagnose_accepts_any_source_but_ci_for_a_project_the_daemon_judges() {
    // Setup
    let from_app = json!({ "context": "Review triage", "integration_id": 4_242 });
    let unpinned = json!({ "context": "Review triage" });

    // Execute
    let found = [from_app, unpinned, review_triage_from_ci()].map(|check| {
        let server = ruleset_server(vec![protect_main(&[check], &[repository_admin()])]).expect("github mock");
        finding_for(&server, "daemon", StatusPoster::Unknown)
    });

    // Assert
    assert_eq!(found, [Some(CheckStatus::Pass), Some(CheckStatus::Pass), Some(CheckStatus::Fail)]);
}

#[test]
fn sync_without_a_machine_config_keeps_the_app_that_a_rule_names_and_replaces_ci() {
    // Setup
    let from_app = json!({ "context": "Review triage", "integration_id": 4_242 });
    let synced = |check: Value, bypassers: &[Value]| {
        let server = editable_ruleset_server(vec![protect_main(&[check], bypassers)]).expect("github mock");
        let github = github_at(&server).expect("adapter");
        sync_merge_rule(&github, &judged_in("daemon").expect("manifest"), StatusPoster::Unknown).expect("sync");
        writes(&server).iter().filter_map(body).map(|written| required_checks(&written)).collect::<Vec<_>>()
    };

    // Execute
    let blocking = synced(from_app.clone(), &[repository_admin()]);
    let without_bypass = synced(from_app.clone(), &[]);
    let from_ci = synced(review_triage_from_ci(), &[repository_admin()]);

    // Assert
    assert_eq!(blocking, Vec::<Value>::new());
    assert_eq!(without_bypass, [json!([from_app])]);
    assert_eq!(from_ci, [json!([{ "context": "Review triage" }])]);
}

/// Returns the status checks that a ruleset sent to GitHub requires.
fn required_checks(written: &Value) -> Value {
    let rules = written["rules"].as_array().into_iter().flatten();
    let checks = rules.filter(|rule| rule["type"] == "required_status_checks");
    checks.map(|rule| rule["parameters"]["required_status_checks"].clone()).next().unwrap_or_default()
}

#[test]
fn the_app_posts_review_triage_only_on_a_machine_that_acts_as_the_servitor() {
    // Setup
    let app = "[github_app]\napp_id = 4242\ninstallation_id = 7\nprivate_key_path = \"/keys/app.pem\"\n";
    let machine = |text: &str| DaemonConfig::parse(text).expect("machine config");

    // Execute
    let servitor = StatusPoster::of_machine(Some(&machine(app)));
    let operator = StatusPoster::of_machine(Some(&machine(&format!("identity = \"operator\"\n{app}"))));
    let unconfigured = StatusPoster::of_machine(None);

    // Assert
    assert_eq!([servitor, operator, unconfigured], [APP, StatusPoster::Operator, StatusPoster::Unknown]);
}
