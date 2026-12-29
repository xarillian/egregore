//! `egregore triage lints` against a mock GitHub: what it posts on a pull request's head.

use std::io;

use crate::support::{COMMENTS_LINT, FixedModel, MockServer, RecordedRequest, TempRepo};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{ClassifierBackend, RepoId};
use egregore_factory_workflows::lint::ModelConnector;
use egregore_factory_workflows::triage::lints::{LintTriageDeps, LintTriageOutcome, run_lint_triage};
use egregore_factory_workflows::triage::review::{CommitSource, ReviewTriageInput};
use egregore_swarm_runtime::git::LocalGit;

const NAMES_LINT: &str = "instructions: Do names say what things are?\ncriteria:\n  clear: Names are plain.\n  vague: A name is vague.\nmerges_on: [clear]\n";
const MANIFEST: &str = "default_branch = \"main\"\n";
const WARNING_BELOW_PASS: &str = "default_branch = \"main\"\n[lint]\nthresholds = [{ at_least = 0.8, result = \"pass\" }, { at_least = 0, result = \"warn\" }]\n";
const HOLDING_BELOW_PASS: &str = "default_branch = \"main\"\n[lint]\nthresholds = [{ at_least = 0.8, result = \"pass\" }, { at_least = 0, result = \"hold\" }]\n";

/// What the mock forge says about pull request 42, and what the default branch and the pull request carry.
struct Scenario {
    /// Files on the default branch.
    main: Vec<(&'static str, &'static str)>,
    /// Files the pull request writes.
    change: Vec<(&'static str, &'static str)>,
    ci_conclusion: &'static str,
    approval: Approval,
    /// Body of a comment CI's token left earlier.
    earlier_report: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Approval {
    ByMaintainer,
    Missing,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            main: vec![
                (".agents/egregore.toml", MANIFEST),
                (".agents/lints/comments.yml", COMMENTS_LINT),
                (".agents/lints/names.yml", NAMES_LINT),
                ("src/lib.rs", "pub fn ok() -> u8 { 1 }\n"),
            ],
            change: vec![("src/lib.rs", "pub fn ok() -> u8 { 2 }\n")],
            ci_conclusion: "success",
            approval: Approval::Missing,
            earlier_report: None,
        }
    }
}

impl Scenario {
    fn with_manifest(manifest: &'static str) -> Self {
        let mut scenario = Self::default();
        scenario.main[0] = (".agents/egregore.toml", manifest);
        scenario
    }

    /// Commits the default branch and the pull request, leaving the default branch checked out, as the job does.
    fn start(self) -> io::Result<PullRequestUnderLint> {
        let repo = TempRepo::new("triage-lints")?;
        for (path, contents) in &self.main {
            repo.write(path, contents)?;
        }
        let base_sha = repo.init_git_with_base("main")?;
        for (path, contents) in &self.change {
            repo.write(path, contents)?;
        }
        let head_sha = repo.commit_branch("egregore/12-update-ok", "feat: return 2")?;
        repo.git(&["checkout", "--quiet", "main"])?;
        let answers = ForgeAnswers::of(&self, &base_sha, &head_sha);
        let server = MockServer::start(move |request| answers.answer(request))?;
        Ok(PullRequestUnderLint { repo, head_sha, server })
    }
}

struct ForgeAnswers {
    pull_request: String,
    ci_runs: String,
    reviews: String,
    comments: String,
}

impl ForgeAnswers {
    fn of(scenario: &Scenario, base_sha: &str, head_sha: &str) -> Self {
        let pull_request = serde_json::json!({
            "node_id": "PR_kwDO123",
            "number": 42,
            "title": "Implement feature",
            "body": "Closes #12",
            "head": { "sha": head_sha, "ref": "egregore/12-update-ok", "repo": { "id": 1 } },
            "base": { "sha": base_sha, "ref": "main", "repo": { "id": 1 } },
            "user": { "login": "xarillian" },
            "labels": []
        });
        let ci_runs = serde_json::json!({ "workflow_runs": [{
            "name": "CI",
            "html_url": "https://github.example/runs/5",
            "conclusion": scenario.ci_conclusion,
            "created_at": "2026-12-04T10:00:00Z"
        }] });
        let reviews = match scenario.approval {
            Approval::Missing => serde_json::json!([]),
            Approval::ByMaintainer => {
                serde_json::json!([{ "user": { "login": "xarillian" }, "state": "APPROVED", "commit_id": head_sha }])
            }
        };
        let comments: Vec<serde_json::Value> = scenario
            .earlier_report
            .iter()
            .map(|body| serde_json::json!({ "id": 7, "body": body, "user": { "login": "github-actions[bot]" } }))
            .collect();
        Self {
            pull_request: pull_request.to_string(),
            ci_runs: ci_runs.to_string(),
            reviews: reviews.to_string(),
            comments: serde_json::Value::from(comments).to_string(),
        }
    }

    fn answer(&self, request: &RecordedRequest) -> (u16, String) {
        let path = request.path.strip_prefix("/repos/xarillian/egregore/").unwrap_or(&request.path);
        match (request.method.as_str(), path) {
            ("GET", "pulls/42") => (200, self.pull_request.clone()),
            ("GET", "pulls/42/reviews?per_page=100") => (200, self.reviews.clone()),
            ("GET", "issues/42/events?per_page=100") => (200, "[]".to_owned()),
            ("GET", runs) if runs.starts_with("actions/runs") => (200, self.ci_runs.clone()),
            ("GET", comments) if comments.starts_with("issues/42/comments") => (200, self.comments.clone()),
            ("POST", "issues/42/comments") => (201, "{}".to_owned()),
            ("PATCH", "issues/comments/7") => (200, "{}".to_owned()),
            ("POST", status) if status.starts_with("statuses/") => (201, "{}".to_owned()),
            _ => (404, "{}".to_owned()),
        }
    }
}

struct PullRequestUnderLint {
    repo: TempRepo,
    head_sha: String,
    server: MockServer,
}

impl PullRequestUnderLint {
    fn lint(&self, connect: &ModelConnector<'_>) -> Result<LintTriageOutcome> {
        let forge = GitHubAdapter::with_urls(
            RepoId::parse("xarillian/egregore")?,
            &self.server.base_url,
            format!("{}/graphql", self.server.base_url),
            "tok",
        );
        let git = LocalGit::default();
        let input = ReviewTriageInput {
            pr_number: Some(42),
            head_sha: None,
            event_name: "workflow_dispatch".to_owned(),
            run_url: "https://example.invalid/run/9".to_owned(),
            step_summary: None,
            repo_path: self.repo.path.clone(),
            maintainer: "xarillian".to_owned(),
            commit_source: CommitSource::LocalRepo,
        };
        run_lint_triage(&LintTriageDeps { forge: &forge, git: &git, connect }, &input)
    }

    fn lint_judged_by(&self, model: &FixedModel) -> Result<LintTriageOutcome> {
        self.lint(&|_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> {
            Ok(Some(Box::new(model.clone())))
        })
    }

    /// Returns every write asked of the forge, oldest first.
    fn writes(&self) -> Vec<RecordedRequest> {
        self.server.requests().into_iter().filter(|request| request.method != "GET").collect()
    }

    /// Returns the state and description of the `Lints` status posted on the head.
    fn status(&self) -> Option<(String, String)> {
        let path = format!("/repos/xarillian/egregore/statuses/{}", self.head_sha);
        let posted = self.writes().into_iter().find(|request| request.path == path)?;
        let status: serde_json::Value = serde_json::from_str(&posted.body).ok()?;
        (status["context"] == "Lints").then_some(())?;
        Some((status["state"].as_str()?.to_owned(), status["description"].as_str()?.to_owned()))
    }

    /// Returns the report comment written, whether new or edited.
    fn report(&self) -> Option<String> {
        let written = self.writes().into_iter().find(|request| request.path.contains("/comments"))?;
        let comment: serde_json::Value = serde_json::from_str(&written.body).ok()?;
        comment["body"].as_str().map(str::to_owned)
    }
}

/// Answers both lints at the given probabilities of their passing choice.
fn answering(comments: f64, names: f64) -> FixedModel {
    FixedModel::answering("comments", "clean", comments, "restates").and_answering("names", "clear", names, "vague")
}

fn posted(state: &str, description: &str) -> Option<(String, String)> {
    Some((state.to_owned(), description.to_owned()))
}

#[test]
fn failing_lints_get_a_report_naming_each_one_before_the_failed_status() {
    // Setup
    let pr = Scenario::default().start().expect("fixture");

    // Execute
    pr.lint_judged_by(&answering(0.3, 0.1)).expect("a failing lint is a verdict");

    // Assert
    assert_eq!(pr.status(), posted("failure", "Lints failed: comments, names"));
    let report = pr.report().expect("report comment");
    assert!(report.starts_with(&format!("<!-- egregore:lints {}", pr.head_sha)), "{report}");
    for finding in [
        "#### `comments`: fail\n\n- Answer: `clean`\n- Confidence: 0.30\n- Threshold: 0.80 passes\n\nDoes a comment restate the code?",
        "#### `names`: fail\n\n- Answer: `clear`\n- Confidence: 0.10\n- Threshold: 0.80 passes\n\nDo names say what things are?",
    ] {
        assert!(report.contains(finding), "{finding} missing from {report}");
    }
    let writes: Vec<String> = pr.writes().into_iter().map(|request| request.path).collect();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(writes[0].ends_with("/issues/42/comments"), "{writes:?}");
}

#[test]
fn warned_lint_is_named_on_a_status_that_does_not_fail() {
    // Setup
    let pr = Scenario::with_manifest(WARNING_BELOW_PASS).start().expect("fixture");

    // Execute
    pr.lint_judged_by(&answering(0.3, 0.9)).expect("lint triage");

    // Assert
    assert_eq!(pr.status(), posted("success", "Lints pass with warnings: comments"));
    assert!(pr.report().is_some_and(|report| report.contains("Does a comment restate the code?")));
}

#[test]
fn held_lint_leaves_the_status_pending_naming_it_for_the_operator() {
    // Setup
    let pr = Scenario::with_manifest(HOLDING_BELOW_PASS).start().expect("fixture");

    // Execute
    pr.lint_judged_by(&answering(0.3, 0.9)).expect("lint triage");

    // Assert
    assert_eq!(pr.status(), posted("pending", "Held for the operator: comments"));
}

#[test]
fn passing_lints_post_success_and_write_no_report() {
    // Setup
    let pr = Scenario::default().start().expect("fixture");

    // Execute
    pr.lint_judged_by(&answering(0.9, 0.9)).expect("lint triage");

    // Assert
    assert_eq!(pr.status(), posted("success", "Lints pass"));
    assert_eq!(pr.report(), None);
}

#[test]
fn passing_lints_update_the_report_an_earlier_head_left() {
    // Setup
    let earlier = Scenario { earlier_report: Some("<!-- egregore:lints abc -->\nfailed"), ..Scenario::default() };
    let pr = earlier.start().expect("fixture");

    // Execute
    pr.lint_judged_by(&answering(0.9, 0.9)).expect("lint triage");

    // Assert
    let edits: Vec<RecordedRequest> = pr.writes().into_iter().filter(|request| request.method == "PATCH").collect();
    assert_eq!(edits.len(), 1);
    assert!(pr.report().is_some_and(|report| report.starts_with(&format!("<!-- egregore:lints {}", pr.head_sha))));
}

#[test]
fn pull_request_that_weakens_its_lints_and_manifest_is_judged_by_the_default_branchs() {
    // Setup
    let weakened = Scenario {
        change: vec![
            (".agents/egregore.toml", WARNING_BELOW_PASS),
            (
                ".agents/lints/comments.yml",
                "instructions: Anything goes?\ncriteria:\n  clean: Yes.\n  restates: No.\nmerges_on: [clean, restates]\n",
            ),
            ("src/lib.rs", "pub fn ok() -> u8 { 2 }\n"),
        ],
        ..Scenario::default()
    };
    let pr = weakened.start().expect("fixture");
    let model = answering(0.3, 0.9);

    // Execute
    pr.lint_judged_by(&model).expect("lint triage");

    // Assert
    assert_eq!(pr.status(), posted("failure", "Lints failed: comments"));
    let requests = model.requests_seen();
    assert_eq!(requests[0].questions["comments"].instructions, "Does a comment restate the code?");
}

#[test]
fn model_that_cannot_answer_posts_a_failed_status_naming_why_and_fails_the_job() {
    // Setup
    let pr = Scenario::default().start().expect("fixture");

    // Execute
    let outcome = pr.lint(&|_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> {
        Err(Error::Config("TYPESAFE_API_KEY must be set".to_owned()))
    });

    // Assert
    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(
        pr.status(),
        posted("failure", "The decision model could not answer: Configuration error: TYPESAFE_API_KEY must be set")
    );
    assert_eq!(pr.report(), None);
}

#[test]
fn head_the_maintainer_approved_passes_without_asking_the_model() {
    // Setup
    let pr = Scenario { approval: Approval::ByMaintainer, ..Scenario::default() }.start().expect("fixture");
    let model = answering(0.1, 0.1);

    // Execute
    pr.lint_judged_by(&model).expect("lint triage");

    // Assert
    assert_eq!(pr.status(), posted("success", "Approved by the maintainer"));
    assert!(model.requests_seen().is_empty());
}

#[test]
fn head_whose_ci_has_not_passed_gets_no_status_yet() {
    // Setup
    let pr = Scenario { ci_conclusion: "failure", ..Scenario::default() }.start().expect("fixture");

    // Execute
    pr.lint_judged_by(&answering(0.1, 0.1)).expect("lint triage");

    // Assert
    assert!(pr.writes().is_empty());
}

#[test]
fn gitlab_job_judges_while_the_pipeline_it_belongs_to_is_unfinished() {
    // Setup
    let gitlab = Scenario::with_manifest("default_branch = \"main\"\n[forge]\nkind = \"gitlab\"\n");
    let pr = Scenario { ci_conclusion: "", ..gitlab }.start().expect("fixture");

    // Execute
    pr.lint_judged_by(&answering(0.9, 0.9)).expect("lint triage");

    // Assert
    assert_eq!(pr.status(), posted("success", "Lints pass"));
}

#[test]
fn change_no_lint_judges_passes_without_asking_the_model() {
    // Setup
    let excluded =
        Scenario::with_manifest("default_branch = \"main\"\n[lint]\nexclude = [\"src/\"]\n").start().expect("fixture");
    let model = answering(0.1, 0.1);

    // Execute
    excluded.lint_judged_by(&model).expect("lint triage");

    // Assert
    assert_eq!(excluded.status(), posted("success", "No lint applies to this change"));
    assert!(model.requests_seen().is_empty());
}

#[test]
fn project_running_no_lint_in_ci_publishes_nothing() {
    // Setup
    let before_only = Scenario::with_manifest("default_branch = \"main\"\n[lint]\nrun = \"before\"\n");
    let mut all_disabled = Scenario::default();
    all_disabled.main.retain(|(path, _)| !path.starts_with(".agents/lints/"));
    all_disabled.main.push((
        ".agents/lints/comments.yml",
        "enabled: false\ninstructions: Off?\ncriteria:\n  clean: Yes.\n  restates: No.\nmerges_on: [clean]\n",
    ));

    for scenario in [before_only, all_disabled] {
        let pr = scenario.start().expect("fixture");

        // Execute
        pr.lint_judged_by(&answering(0.1, 0.1)).expect("lint triage");

        // Assert
        assert!(pr.writes().is_empty());
    }
}
