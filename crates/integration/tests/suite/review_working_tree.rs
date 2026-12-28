//! Runs review triage's dry run against a working tree, as if a pull request carried its change.

use std::io;

use crate::support::{COMMENTS_LINT, ClassifierSet, FixedModel, MockServer, TempRepo, write_standard_classifiers};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::model_attribution::ModelAttribution;
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassificationResponse, ClassifierBackend, IssueTracker, RepoId,
};
use egregore_factory_rules::triage::review_rules::CheckConclusion;
use egregore_factory_workflows::triage::review::{
    ReviewVerdict, TrackerConnector, WorkingTreeDecision, WorkingTreeDeps, WorkingTreeReview, review_working_tree,
};
use egregore_swarm_runtime::git::{LocalGit, LocalRuleRunner};

const BRANCH: &str = "egregore/12-update-ok";

/// Marks protobuf output generated, as regenerated Go code usually is.
const GENERATED_PROTOBUF: &str = "*.pb.go linguist-generated=true\n";

/// Commits the standard review setup on `main`, then commits a change for issue 12 on a feature branch.
fn repo_with_change(prefix: &str) -> io::Result<TempRepo> {
    repo_with_files_and_change(prefix, &[])
}

/// Commits the standard review setup and `COMMENTS_LINT` on `main`, then commits a change for issue 12.
fn repo_with_lint_and_change(prefix: &str) -> io::Result<TempRepo> {
    repo_with_files_and_change(prefix, &[(".agents/lints/comments.yml", COMMENTS_LINT)])
}

fn repo_with_files_and_change(prefix: &str, files: &[(&str, &str)]) -> io::Result<TempRepo> {
    let repo = TempRepo::new(prefix)?;
    write_standard_classifiers(&repo, ClassifierSet::IssuesAndReview)?;
    for (path, contents) in files {
        repo.write(path, contents)?;
    }
    repo.write("Cargo.toml", "[package]\nname = \"demo\"\n")?;
    repo.write("src/lib.rs", "pub fn ok() -> u8 { 1 }\n")?;
    repo.init_git_with_base("main")?;
    repo.write("src/lib.rs", "pub fn ok() -> u8 { 2 }\n")?;
    repo.commit_branch(BRANCH, "feat: return 2")?;
    Ok(repo)
}

/// Serves issue 12 from GitHub's GraphQL API.
fn issue_tracker() -> io::Result<MockServer> {
    MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/graphql") => (
            200,
            serde_json::json!({
                "data": {
                    "repository": {
                        "issue": {
                            "number": 12,
                            "title": "Return 2",
                            "body": "# Description\n\nReturn 2.",
                            "issueType": { "name": "Feature" },
                            "labels": { "nodes": [] },
                            "blockedBy": { "nodes": [] },
                            "comments": { "nodes": [] }
                        }
                    }
                }
            })
            .to_string(),
        ),
        _ => (404, "{}".to_owned()),
    })
}

fn review(repo: &TempRepo, model: &FixedModel, head_ref: &str, description: &str) -> Result<ReviewVerdict> {
    Ok(review_allowing(ModelAttribution::Refused, repo, model, head_ref, description)?.verdict)
}

/// Reviews as [`review`] does, for a session whose `model_attribution` is `attribution`.
fn review_allowing(
    attribution: ModelAttribution,
    repo: &TempRepo,
    model: &FixedModel,
    head_ref: &str,
    description: &str,
) -> Result<WorkingTreeDecision> {
    let tracker_server = issue_tracker()?;
    let connect = || -> Result<Box<dyn IssueTracker>> {
        Ok(Box::new(GitHubAdapter::with_urls(
            RepoId::parse("xarillian/egregore")?,
            &tracker_server.base_url,
            format!("{}/graphql", tracker_server.base_url),
            "tok",
        )))
    };
    review_with(repo, model, &connect, head_ref, description, attribution)
}

fn review_with(
    repo: &TempRepo,
    model: &FixedModel,
    tracker: &TrackerConnector<'_>,
    head_ref: &str,
    description: &str,
    attribution: ModelAttribution,
) -> Result<WorkingTreeDecision> {
    let deps = WorkingTreeDeps { tracker, classifier: Some(model), git: &LocalGit::default(), rules: &LocalRuleRunner };
    let config = ProjectConfig::load_from_repo(&repo.path)?;
    let review =
        WorkingTreeReview { repo_path: &repo.path, base: None, issue: None, head_ref, description, attribution };
    review_working_tree(&deps, &config, &review)
}

fn passing_model() -> FixedModel {
    FixedModel::answering("diff", "same_intent", 0.95, "different")
}

fn lines(verdict: &ReviewVerdict) -> Vec<String> {
    verdict.lines()
}

#[test]
fn uncommitted_edit_to_a_protected_file_holds_before_any_classifier_runs() {
    let repo = repo_with_change("review-wt-protected").expect("repo");
    repo.write("Cargo.toml", "[package]\nname = \"renamed\"\n").expect("protected edit");
    let model = passing_model();

    let verdict = review(&repo, &model, BRANCH, "").expect("review");

    assert_eq!(verdict.conclusion(), CheckConclusion::ActionRequired);
    assert_eq!(
        lines(&verdict),
        ["[FAIL] fixed rules          changes protected files: Cargo.toml", "Verdict: Requires maintainer review"]
    );
    assert!(model.diffs_seen().is_empty(), "a held change never reaches the classifiers");
}

#[test]
fn clean_change_passes_when_its_classifier_allows_it() {
    let repo = repo_with_change("review-wt-clean").expect("repo");
    let model = passing_model();

    let verdict = review(&repo, &model, BRANCH, "").expect("review");

    assert_eq!(verdict.conclusion(), CheckConclusion::Success);
    assert_eq!(
        lines(&verdict),
        [
            "[PASS] fixed rules          none hold the change",
            "[PASS] diff                 same_intent; passing choices 0.95",
            "Verdict: May merge on its own",
        ]
    );
}

#[test]
fn classifier_holding_the_change_holds_it() {
    let repo = repo_with_change("review-wt-held").expect("repo");
    let model = FixedModel::answering("diff", "different", 0.9, "same_intent");

    let verdict = review(&repo, &model, BRANCH, "").expect("review");

    assert_eq!(verdict.conclusion(), CheckConclusion::ActionRequired);
    assert!(
        lines(&verdict).contains(&"[FAIL] diff                 different; passing choices 0.10, needs 0.80".to_owned())
    );
}

#[test]
fn classifiers_judge_uncommitted_edits_with_the_committed_change() {
    let repo = repo_with_change("review-wt-uncommitted").expect("repo");
    repo.write("src/lib.rs", "pub fn ok() -> u8 { 2 }\n// uncommitted edit\n").expect("uncommitted edit");
    let model = passing_model();

    review(&repo, &model, BRANCH, "").expect("review");

    let diffs = model.diffs_seen();
    assert_eq!(diffs.len(), 1);
    assert!(diffs[0].contains("+pub fn ok() -> u8 { 2 }"), "{}", diffs[0]);
    assert!(diffs[0].contains("+// uncommitted edit"), "{}", diffs[0]);
}

#[test]
fn uncommitted_lines_count_toward_the_size_limit() {
    let repo = repo_with_change("review-wt-size").expect("repo");
    repo.write("src/lib.rs", &"// filler\n".repeat(500)).expect("large uncommitted edit");

    let verdict = review(&repo, &passing_model(), BRANCH, "").expect("review");

    assert_eq!(
        lines(&verdict),
        [
            "[FAIL] fixed rules          changes 501 code lines (501 in all), over the limit of 500, so the maintainer reviews it",
            "Verdict: Requires maintainer review"
        ]
    );
}

/// A local decision model whose context is smaller than any request.
struct TinyContextModel;

impl ClassifierBackend for TinyContextModel {
    fn label(&self) -> &str {
        "t-decision"
    }

    fn evaluate(&self, _request: &ClassificationRequest) -> Result<ClassificationResponse> {
        Err(Error::TooLargeForModel(
            "the request is about 900 tokens, more than the model's 8-token context".to_owned(),
        ))
    }
}

#[test]
fn change_too_large_for_the_model_is_held_for_the_maintainer_naming_its_size() {
    let repo = repo_with_change("review-wt-too-large").expect("repo");
    let tracker_server = issue_tracker().expect("tracker");
    let connect = || -> Result<Box<dyn IssueTracker>> {
        Ok(Box::new(GitHubAdapter::with_urls(
            RepoId::parse("xarillian/egregore")?,
            &tracker_server.base_url,
            format!("{}/graphql", tracker_server.base_url),
            "tok",
        )))
    };
    let deps = WorkingTreeDeps {
        tracker: &connect,
        classifier: Some(&TinyContextModel),
        git: &LocalGit::default(),
        rules: &LocalRuleRunner,
    };
    let config = ProjectConfig::load_from_repo(&repo.path).expect("config");
    let review = WorkingTreeReview {
        repo_path: &repo.path,
        base: None,
        issue: None,
        head_ref: BRANCH,
        description: "",
        attribution: ModelAttribution::Refused,
    };

    let verdict = review_working_tree(&deps, &config, &review).expect("a size hold is a verdict").verdict;

    assert_eq!(verdict.conclusion(), CheckConclusion::ActionRequired);
    assert_eq!(
        lines(&verdict),
        [
            "[FAIL] fixed rules          changes 2 code lines (2 in all), more than t-decision can judge in one \
             request, so the maintainer reviews it",
            "Verdict: Requires maintainer review",
        ]
    );
}

#[test]
fn change_of_any_size_passes_the_size_rule_while_the_limit_is_off() {
    let manifest = "default_branch = \"main\"\n\n[review]\nmax_diff_lines = 0\nsize_exclude = []\n";
    let repo = repo_with_files_and_change("review-wt-size-off", &[(".agents/egregore.toml", manifest)]).expect("repo");
    repo.write("src/lib.rs", &"// filler\n".repeat(5000)).expect("large uncommitted edit");

    let verdict = review(&repo, &passing_model(), BRANCH, "").expect("review");

    assert_eq!(verdict.conclusion(), CheckConclusion::Success, "{:?}", lines(&verdict));
    assert!(!lines(&verdict).iter().any(|line| line.starts_with("[FAIL] fixed rules")), "{:?}", lines(&verdict));
}

#[test]
fn generated_files_do_not_count_toward_the_size_limit_and_reach_the_model_by_name() {
    let repo =
        repo_with_files_and_change("review-wt-generated", &[(".gitattributes", GENERATED_PROTOBUF)]).expect("repo");
    repo.write("api/service.pb.go", &"// generated\n".repeat(600)).expect("generated file");
    repo.git(&["add", "api/service.pb.go"]).expect("track the generated file");
    let model = passing_model();

    let verdict = review(&repo, &model, BRANCH, "").expect("review");

    assert_eq!(verdict.conclusion(), CheckConclusion::Success, "{:?}", lines(&verdict));
    let diffs = model.diffs_seen();
    assert!(diffs[0].contains("+pub fn ok() -> u8 { 2 }"), "{}", diffs[0]);
    assert!(diffs[0].contains("\n# api/service.pb.go\n"), "{}", diffs[0]);
    assert!(!diffs[0].contains("+// generated"), "{}", diffs[0]);
}

#[test]
fn a_change_cannot_mark_its_own_files_generated() {
    let repo = repo_with_change("review-wt-own-attributes").expect("repo");
    repo.write(".gitattributes", "*.rs linguist-generated\n").expect("attributes in the change");
    repo.write("src/lib.rs", &"// filler\n".repeat(500)).expect("large edit");
    repo.git(&["add", ".gitattributes"]).expect("track the attributes");

    let verdict = review(&repo, &passing_model(), BRANCH, "").expect("review");

    assert_eq!(
        lines(&verdict)[0],
        "[FAIL] fixed rules          changes 502 code lines (502 in all), over the limit of 500, so the maintainer reviews it"
    );
}

#[test]
fn the_size_hold_says_how_many_generated_files_it_left_uncounted() {
    let repo =
        repo_with_files_and_change("review-wt-uncounted", &[(".gitattributes", GENERATED_PROTOBUF)]).expect("repo");
    repo.write("src/lib.rs", &"// filler\n".repeat(500)).expect("large edit");
    repo.write("api/service.pb.go", "// generated\n").expect("generated file");
    repo.git(&["add", "api/service.pb.go"]).expect("track the generated file");

    let verdict = review(&repo, &passing_model(), BRANCH, "").expect("review");

    assert_eq!(
        lines(&verdict)[0],
        "[FAIL] fixed rules          changes 501 code lines (501 in all), over the limit of 500 (1 generated file not counted), so the maintainer reviews it"
    );
}

#[test]
fn description_stands_in_for_the_pull_request_body() {
    let repo = repo_with_change("review-wt-description").expect("repo");
    let model = passing_model();

    let verdict = review(&repo, &model, "feature", "Closes #12").expect("review");

    assert_eq!(verdict.conclusion(), CheckConclusion::Success);
    let requests = model.requests.lock().expect("requests").clone();
    let [request] = requests.as_slice() else { panic!("expected one request, got {}", requests.len()) };
    assert_eq!(request.state["pull_request"]["description"], "Closes #12");
    assert_eq!(request.state["pull_request"]["title"], "");
    assert_eq!(request.state["issue"]["title"], "Return 2");
}

#[test]
fn change_naming_no_issue_is_held_without_connecting_to_the_tracker() {
    let repo = repo_with_change("review-wt-no-issue").expect("repo");
    let model = passing_model();
    let no_credentials =
        || -> Result<Box<dyn IssueTracker>> { Err(Error::Config("no tracker credentials".to_owned())) };

    let verdict =
        review_with(&repo, &model, &no_credentials, "feature", "", ModelAttribution::Refused).expect("review").verdict;

    assert_eq!(
        lines(&verdict),
        ["[FAIL] fixed rules          names no tracked issue", "Verdict: Requires maintainer review"]
    );
    assert!(model.diffs_seen().is_empty());
}

#[test]
fn failing_lint_passes_the_working_tree_judged_on_the_classifiers_diff() {
    let repo = repo_with_lint_and_change("review-wt-lint").expect("repo");
    let model = passing_model().and_answering("comments", "clean", 0.3, "restates");

    let verdict = review(&repo, &model, BRANCH, "").expect("review");

    assert_eq!(
        lines(&verdict),
        [
            "[PASS] fixed rules          none hold the change",
            "[PASS] diff                 same_intent; passing choices 0.95",
            "[FAIL] lint:comments        clean; passing choices 0.30, needs 0.80",
            "Verdict: May merge on its own",
        ]
    );
    let requests = model.requests_seen();
    let [classifiers, lints] = requests.as_slice() else { panic!("expected two requests, got {}", requests.len()) };
    assert_eq!(lints.state, serde_json::json!({ "diff": classifiers.state["diff"] }));
}

#[test]
fn model_attribution_in_a_commit_or_the_description_holds_naming_each_line() {
    let repo = repo_with_change("review-wt-attribution").expect("repo");
    repo.write("src/lib.rs", "pub fn ok() -> u8 { 3 }\n").expect("edit");
    repo.git(&["commit", "--quiet", "-am", "feat: return 3\n\nCo-Authored-By: Claude <noreply@anthropic.com>"])
        .expect("attributed commit");
    let sha = repo.git(&["log", "-1", "--format=%h"]).expect("sha");
    let description = "Closes #12\n\n🤖 Generated with [Claude Code](https://claude.com/claude-code)\n";
    let model = passing_model();

    let verdict = review(&repo, &model, BRANCH, description).expect("review");

    assert_eq!(
        lines(&verdict),
        [
            format!(
                "[FAIL] fixed rules          carries model attribution: commit {}: Co-Authored-By: Claude \
                 <noreply@anthropic.com>, description: 🤖 Generated with [Claude Code](https://claude.com/claude-code)",
                sha.trim()
            ),
            "Verdict: Requires maintainer review".to_owned(),
        ]
    );
    assert!(model.diffs_seen().is_empty(), "a held change never reaches the classifiers");
}

#[test]
fn allowed_model_attribution_holds_nothing_in_the_working_tree() {
    // Setup
    let repo = repo_with_change("review-wt-attribution-allowed").expect("repo");
    repo.write("src/lib.rs", "pub fn ok() -> u8 { 3 }\n").expect("edit");
    repo.git(&["commit", "--quiet", "-am", "feat: return 3\n\nCo-Authored-By: Claude <noreply@anthropic.com>"])
        .expect("attributed commit");
    let model = passing_model();

    // Execute
    let decision = review_allowing(ModelAttribution::Allowed, &repo, &model, BRANCH, "Closes #12\n").expect("review");

    // Assert
    assert_eq!(lines(&decision.verdict)[0], "[PASS] fixed rules          none hold the change");
    let [line] = decision.allowed_attribution.as_slice() else { panic!("{decision:?}") };
    assert!(line.ends_with(": Co-Authored-By: Claude <noreply@anthropic.com>"), "{line}");
}

#[test]
fn person_credited_as_coauthor_passes_the_fixed_rules() {
    let repo = repo_with_change("review-wt-coauthor").expect("repo");
    repo.write("src/lib.rs", "pub fn ok() -> u8 { 3 }\n").expect("edit");
    repo.git(&["commit", "--quiet", "-am", "feat: return 3\n\nCo-Authored-By: Ada Lovelace <ada@example.com>"])
        .expect("co-authored commit");

    let verdict = review(&repo, &passing_model(), BRANCH, "Closes #12\n").expect("review");

    assert_eq!(lines(&verdict)[0], "[PASS] fixed rules          none hold the change");
}

#[test]
fn lints_without_a_decision_model_cannot_review_the_working_tree() {
    let repo = repo_with_lint_and_change("review-wt-lint-no-model").expect("repo");
    let unreachable_tracker =
        || -> Result<Box<dyn IssueTracker>> { Err(Error::Config("the tracker is never reached".to_owned())) };
    let deps = WorkingTreeDeps {
        tracker: &unreachable_tracker,
        classifier: None,
        git: &LocalGit::default(),
        rules: &LocalRuleRunner,
    };
    let config = ProjectConfig::load_from_repo(&repo.path).expect("config");
    let review = WorkingTreeReview {
        repo_path: &repo.path,
        base: None,
        issue: None,
        head_ref: BRANCH,
        description: "",
        attribution: ModelAttribution::Refused,
    };

    let result = review_working_tree(&deps, &config, &review);

    let Err(Error::Config(message)) = result else { panic!("expected a config error, got {result:?}") };
    assert_eq!(message, "lints need a decision model, but [classifier].backend is `none`");
}
