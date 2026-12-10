//! Checks which issues each tracker lists under a `[pickup]` filter, against fakes that read the filter as the service
//! does: one test per named setting and the raw filter on each tracker, the default assignees (AC3), and claimed issues
//! that stay listed whatever the filter says (AC5).

mod support;

use std::time::Duration;

use egregore_adapters::github::GitHubAdapter;
use egregore_adapters::gitlab::GitLabAdapter;
use egregore_adapters::herdr::HerdrAdapter;
use egregore_adapters::ledger::SqliteLedger;
use egregore_adapters::linear::{LinearAdapter, LinearAuth};
use egregore_adapters::worktree::LocalWorktreeManager;
use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::DaemonConfig;
use egregore_domain::daemon::reconciler::DEFAULT_RECONCILERS;
use egregore_domain::ports::{IssueId, IssueTracker, RepoId};
use egregore_engine::daemon::{DaemonDeps, PassSummary, ProjectHandle, ReadPolicy, run_pass_with};
use support::pickup_fakes::{self, FakeIssue, LINEAR_VIEWER};
use support::{
    ClassifierSet, GITHUB_LOGIN, MockServer, RecordedRequest, TempRepo, create_executable_script, daemon_log_in,
    github_status_moves, github_status_reply, logged_messages, write_standard_classifiers,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy)]
enum Tracker {
    GitHub,
    GitLab,
    Linear,
}

impl Tracker {
    const fn kind(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Linear => "linear",
        }
    }

    /// Returns the login the tracker's credentials belong to.
    const fn me(self) -> &'static str {
        match self {
            Self::GitHub | Self::GitLab => GITHUB_LOGIN,
            Self::Linear => LINEAR_VIEWER,
        }
    }
}

/// Lists the open issues `tracker` returns for `issues` under a manifest whose `[pickup]` holds `pickup`, or that
/// has no `[pickup]` when `pickup` is `None`. The maintainer is `austin`.
fn listed(tracker: Tracker, pickup: Option<&str>, issues: Vec<FakeIssue>) -> TestResult<Vec<u64>> {
    let section = pickup.map(|body| format!("[pickup]\n{body}\n")).unwrap_or_default();
    let manifest =
        format!("[tracker]\nkind = \"{}\"\nteam_key = \"OPS\"\nmaintainer = \"austin\"\n{section}", tracker.kind());
    let config = ProjectConfig::parse(&manifest)?;
    let repo = RepoId::parse("acme/app")?;
    let maintainer = config.tracker.effective_maintainer(&repo).to_owned();
    let (_server, adapter): (_, Box<dyn IssueTracker>) = match tracker {
        Tracker::GitHub => {
            let server = pickup_fakes::github(issues)?;
            let base = server.base_url.clone();
            let github = GitHubAdapter::with_urls(repo, &base, format!("{base}/graphql"), "tok");
            (server, Box::new(github.with_pickup(config.pickup_filter(), maintainer)))
        }
        Tracker::GitLab => {
            let server = pickup_fakes::gitlab(issues)?;
            let gitlab = GitLabAdapter::with_api_base(repo, format!("{}/api/v4", server.base_url), "glpat");
            (server, Box::new(gitlab.with_pickup(config.pickup_filter(), maintainer)))
        }
        Tracker::Linear => {
            let server = pickup_fakes::linear(issues)?;
            let auth = LinearAuth::ApiKey("lin_key".to_owned());
            let linear = LinearAdapter::with_graphql_url(auth, &server.base_url, config.tracker.states.clone())
                .with_tracker(&config.tracker)
                .with_pickup(config.pickup_filter());
            (server, Box::new(linear))
        }
    };
    let mut numbers =
        adapter.list_open_issues()?.iter().map(|issue| number(&issue.issue_id)).collect::<TestResult<Vec<_>>>()?;
    numbers.sort_unstable();
    Ok(numbers)
}

fn number(id: &IssueId) -> TestResult<u64> {
    match id {
        IssueId::GitHub(n) | IssueId::GitLab(n) => Ok(*n),
        IssueId::Linear(identifier) => Ok(identifier.trim_start_matches("OPS-").parse()?),
    }
}

/// Asserts that under `pickup` the tracker lists an issue that passes it, and not one that differs only by `differ`.
fn assert_selects(tracker: Tracker, pickup: &str, base: FakeIssue, differ: impl FnOnce(&mut FakeIssue)) -> TestResult {
    let passing = FakeIssue { number: 1, ..base.clone() };
    let mut failing = FakeIssue { number: 2, ..base };
    differ(&mut failing);

    assert_eq!(listed(tracker, Some(pickup), vec![passing, failing])?, [1], "{pickup}");
    Ok(())
}

fn passing() -> FakeIssue {
    FakeIssue::passing(0)
}

fn assigned(to: &'static str) -> FakeIssue {
    FakeIssue { assignee: Some(to), ..passing() }
}

// Each named setting and the raw filter, on each tracker.

fn assert_assignee(tracker: Tracker) -> TestResult {
    assert_selects(tracker, "assignee = [\"alice\"]", assigned("alice"), |issue| issue.assignee = Some("carol"))
}

fn assert_labels(tracker: Tracker) -> TestResult {
    assert_selects(tracker, "labels = [\"agent\"]", passing(), |issue| issue.labels = Vec::new())
}

fn assert_excluded_labels(tracker: Tracker) -> TestResult {
    assert_selects(tracker, "exclude_labels = [\"blocked\"]", passing(), |issue| issue.labels.push("blocked"))
}

fn assert_priority(tracker: Tracker) -> TestResult {
    assert_selects(tracker, "priority = [\"p0\", \"p1\"]", passing(), |issue| issue.priority = "p2")
}

fn assert_creator(tracker: Tracker) -> TestResult {
    assert_selects(tracker, "creator = \"bob\"", passing(), |issue| issue.creator = "carol")
}

#[test]
fn github_lists_only_issues_held_by_the_named_assignee() -> TestResult {
    assert_assignee(Tracker::GitHub)
}

#[test]
fn github_lists_only_issues_with_every_required_label() -> TestResult {
    assert_labels(Tracker::GitHub)
}

#[test]
fn github_leaves_out_issues_with_an_excluded_label() -> TestResult {
    assert_excluded_labels(Tracker::GitHub)
}

#[test]
fn github_lists_only_issues_in_a_named_status() -> TestResult {
    assert_selects(Tracker::GitHub, "status = [\"Todo\"]", passing(), |issue| issue.status = "Backlog")
}

#[test]
fn github_lists_only_issues_on_the_named_project_board() -> TestResult {
    assert_selects(Tracker::GitHub, "project = \"acme/7\"", passing(), |issue| issue.project = "acme/8")
}

#[test]
fn github_lists_only_issues_of_a_named_priority() -> TestResult {
    assert_priority(Tracker::GitHub)
}

#[test]
fn github_lists_only_issues_the_named_creator_opened() -> TestResult {
    assert_creator(Tracker::GitHub)
}

#[test]
fn github_lists_only_issues_that_pass_the_raw_search_qualifiers() -> TestResult {
    assert_selects(Tracker::GitHub, "raw = \"milestone:v2\"", passing(), |issue| issue.milestone = "v1")
}

#[test]
fn gitlab_lists_only_issues_held_by_the_named_assignee() -> TestResult {
    assert_assignee(Tracker::GitLab)
}

#[test]
fn gitlab_lists_only_issues_with_every_required_label() -> TestResult {
    assert_labels(Tracker::GitLab)
}

#[test]
fn gitlab_leaves_out_issues_with_an_excluded_label() -> TestResult {
    assert_excluded_labels(Tracker::GitLab)
}

#[test]
fn gitlab_lists_only_issues_of_a_named_priority() -> TestResult {
    assert_priority(Tracker::GitLab)
}

#[test]
fn gitlab_lists_only_issues_the_named_creator_opened() -> TestResult {
    assert_creator(Tracker::GitLab)
}

#[test]
fn gitlab_lists_only_issues_that_pass_the_raw_query_parameters() -> TestResult {
    assert_selects(Tracker::GitLab, "raw = \"milestone=v2\"", passing(), |issue| issue.milestone = "v1")
}

#[test]
fn linear_lists_only_issues_held_by_the_named_assignee() -> TestResult {
    assert_assignee(Tracker::Linear)
}

#[test]
fn linear_lists_only_issues_with_every_required_label() -> TestResult {
    assert_labels(Tracker::Linear)
}

#[test]
fn linear_leaves_out_issues_with_an_excluded_label() -> TestResult {
    assert_excluded_labels(Tracker::Linear)
}

#[test]
fn linear_lists_only_issues_in_a_named_workflow_state() -> TestResult {
    assert_selects(Tracker::Linear, "status = [\"Todo\"]", passing(), |issue| issue.status = "Queued")
}

#[test]
fn linear_lists_only_issues_in_the_named_project() -> TestResult {
    let in_factory = FakeIssue { project: "Factory", ..passing() };
    assert_selects(Tracker::Linear, "project = \"Factory\"", in_factory, |issue| issue.project = "Other")
}

#[test]
fn linear_lists_only_issues_of_a_named_priority() -> TestResult {
    assert_priority(Tracker::Linear)
}

#[test]
fn linear_lists_only_issues_the_named_creator_opened() -> TestResult {
    assert_creator(Tracker::Linear)
}

#[test]
fn linear_lists_only_issues_that_pass_the_raw_issue_filter() -> TestResult {
    assert_selects(Tracker::Linear, "raw = '{\"estimate\": {\"eq\": 3}}'", passing(), |issue| issue.estimate = 5)
}

// AC3: without an assignee setting, only the credentials' user, the maintainer, or nobody.

fn assert_default_assignees(tracker: Tracker) -> TestResult {
    let issues = vec![
        FakeIssue { number: 1, ..assigned(tracker.me()) },
        FakeIssue { number: 2, ..assigned("austin") },
        FakeIssue { number: 3, ..passing() },
        FakeIssue { number: 4, ..assigned("carol") },
    ];

    assert_eq!(listed(tracker, Some("labels = [\"agent\"]"), issues.clone())?, [1, 2, 3], "with a section");
    assert_eq!(listed(tracker, None, issues.clone())?, [1, 2, 3], "without one");
    assert_eq!(listed(tracker, Some("assignee = [\"carol\"]"), issues)?, [4], "carol named");
    Ok(())
}

#[test]
fn github_lists_by_default_only_the_credentials_user_the_maintainer_or_nobody() -> TestResult {
    assert_default_assignees(Tracker::GitHub)
}

#[test]
fn github_leaves_a_bot_daemon_out_of_the_search_and_lists_the_rest_of_the_default() -> TestResult {
    let config = ProjectConfig::parse("[pickup]\nassignee = [\"@daemon\", \"@maintainer\", \"@none\"]\n")?;
    let server = pickup_fakes::github_bot(vec![
        FakeIssue { number: 1, ..assigned("austin") },
        FakeIssue { number: 2, ..passing() },
        FakeIssue { number: 3, ..assigned("carol") },
    ])?;
    let base = server.base_url.clone();
    let github = GitHubAdapter::with_urls(RepoId::parse("acme/app")?, &base, format!("{base}/graphql"), "tok")
        .with_pickup(config.pickup_filter(), "austin");

    let mut numbers =
        github.list_open_issues()?.iter().map(|issue| number(&issue.issue_id)).collect::<TestResult<Vec<_>>>()?;
    numbers.sort_unstable();

    assert_eq!(numbers, [1, 2]);
    Ok(())
}

#[test]
fn gitlab_lists_by_default_only_the_credentials_user_the_maintainer_or_nobody() -> TestResult {
    assert_default_assignees(Tracker::GitLab)
}

#[test]
fn linear_lists_by_default_only_the_credentials_user_the_maintainer_or_nobody() -> TestResult {
    assert_default_assignees(Tracker::Linear)
}

// AC5: a claimed issue stays listed whatever the filter says.

fn assert_claimed_stays_listed(tracker: Tracker, pickup: &str) -> TestResult {
    let claimed = FakeIssue {
        number: 9,
        claimed: true,
        assignee: Some("carol"),
        labels: vec!["blocked"],
        status: "Backlog",
        project: "Other",
        priority: "p3",
        creator: "carol",
        milestone: "v1",
        estimate: 5,
    };

    assert_eq!(listed(tracker, Some(pickup), vec![claimed])?, [9]);
    Ok(())
}

#[test]
fn github_keeps_listing_a_claimed_issue_that_fails_every_setting() -> TestResult {
    assert_claimed_stays_listed(
        Tracker::GitHub,
        "assignee = [\"alice\"]\nlabels = [\"agent\"]\nexclude_labels = [\"blocked\"]\nstatus = [\"Todo\"]\n\
         project = \"acme/7\"\npriority = [\"p1\"]\ncreator = \"bob\"\nraw = \"milestone:v2\"",
    )
}

#[test]
fn gitlab_keeps_listing_a_claimed_issue_that_fails_every_setting() -> TestResult {
    assert_claimed_stays_listed(
        Tracker::GitLab,
        "assignee = [\"alice\"]\nlabels = [\"agent\"]\nexclude_labels = [\"blocked\"]\npriority = [\"p1\"]\n\
         creator = \"bob\"\nraw = \"milestone=v2\"",
    )
}

#[test]
fn linear_keeps_listing_a_claimed_issue_that_fails_every_setting() -> TestResult {
    assert_claimed_stays_listed(
        Tracker::Linear,
        "assignee = [\"alice\"]\nlabels = [\"agent\"]\nexclude_labels = [\"blocked\"]\nstatus = [\"Todo\"]\n\
         project = \"Factory\"\npriority = [\"p1\"]\ncreator = \"bob\"\nraw = '{\"estimate\": {\"eq\": 3}}'",
    )
}

// AC5 in a daemon pass: an issue the filter leaves out is never triaged, reverted, commented on, claimed or launched.

/// One daemon pass over acme/app with rule-only triage, against a GitHub fake that applies the pickup filter.
struct PickupPass {
    work: TempRepo,
    _origin: TempRepo,
    server: MockServer,
}

impl PickupPass {
    fn run(issues: Vec<FakeIssue>) -> Result<(Self, PassSummary), Box<dyn std::error::Error>> {
        let server = pickup_fakes::github_serving(issues, rest_of_github)?;
        let origin = TempRepo::new("pickup-pass-origin")?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let work = TempRepo::new("pickup-pass")?;
        write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
        work.write(".agents/egregore.toml", "default_branch = \"main\"\n\n[pickup]\nunfiltered = true\n")?;
        work.init_git_with_base("main")?;
        work.git(&["remote", "add", "origin", &origin.path.display().to_string()])?;
        work.git(&["push", "--quiet", "-u", "origin", "main"])?;
        create_executable_script(
            &work.path,
            "fake_hc.sh",
            r#"#!/usr/bin/env sh
set -eu
case "$1" in
  ls) echo '{"terminals":[]}' ;;
  get) echo '{"address":"t10","parent":null,"status":{"state":"working","msg":"active"},"labels":{}}' ;;
esac
"#,
        )?;
        let summary = Self::pass(&work, &server)?;
        Ok((Self { work, _origin: origin, server }, summary))
    }

    fn pass(work: &TempRepo, server: &MockServer) -> Result<PassSummary, Box<dyn std::error::Error>> {
        let config = DaemonConfig::parse(&format!(
            "[[projects]]\nrepo = \"acme/app\"\npath = \"{}\"\n\n[[harnesses]]\nname = \"claude\"\n\
             daytime_slots = 2\nnighttime_slots = 2\ndefault_model = \"sonnet\"\ndefault_effort = \"high\"\n",
            work.path.display()
        ))?;
        let repo = RepoId::parse("acme/app")?;
        let manifest = ProjectConfig::load_from_repo(&work.path)?;
        let base = &server.base_url;
        let github = GitHubAdapter::with_urls(repo.clone(), base, format!("{base}/graphql"), "tok")
            .with_pickup(manifest.pickup_filter(), manifest.tracker.effective_maintainer(&repo));
        let projects =
            [ProjectHandle { repo, path: work.path.clone(), config: manifest, tracker: &github, forge: &github }];
        let launcher = HerdrAdapter::with_bin(
            work.path.join("fake_hc.sh").display().to_string(),
            Duration::from_secs(2),
            Duration::from_millis(20),
        );
        let ledger = SqliteLedger::open_in_memory()?;
        let log = daemon_log_in(&work.path)?;
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger: &ledger,
            log: &log,
            decision_model: &|_| Ok(None),
        };
        Ok(run_pass_with(&config, &projects, &deps, &DEFAULT_RECONCILERS, ReadPolicy::Strict, 14, 1_796_602_200)?)
    }

    /// Returns the requests that named issue `number` other than the listing searches.
    fn requests_about(&self, number: u64) -> Vec<RecordedRequest> {
        self.server
            .requests()
            .into_iter()
            .filter(|req| {
                let variables = serde_json::from_str::<serde_json::Value>(&req.body).map(|b| b["variables"].clone());
                let named = variables.is_ok_and(|v| v["number"] == number || v["issueId"] == format!("I_{number}"));
                named || req.path.contains(&format!("/issues/{number}"))
            })
            .collect()
    }
}

/// Answers the GitHub reads and writes a pass makes besides issue searches: issue 53 and 54 read as clear work.
fn rest_of_github(req: &RecordedRequest) -> (u16, String) {
    if let Some(reply) = github_status_reply(req) {
        return reply;
    }
    let variables = serde_json::from_str::<serde_json::Value>(&req.body).map(|b| b["variables"].clone());
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/repos/acme/app/actions/runs?branch=main&per_page=20") => (
            200,
            serde_json::json!({ "workflow_runs": [{ "name": "CI", "html_url": "https://ci.example/1", "conclusion": "success", "created_at": "2026-12-06T00:00:00Z" }] })
                .to_string(),
        ),
        ("GET", p) if p.contains("/pulls?") || p.contains("/issues?state=closed") || p.ends_with("/comments?per_page=100") => {
            (200, "[]".to_owned())
        }
        ("POST", "/graphql") if req.body.contains("issue(number:") => {
            let number = variables.ok().and_then(|v| v["number"].as_u64()).unwrap_or_default();
            let issue = serde_json::json!({
                "number": number,
                "title": format!("Issue {number}"),
                "body": "# Description\n\nAdd the flag.\n",
                "createdAt": "2026-12-02T00:00:00Z",
                "status": { "name": "Todo" },
                "labels": { "nodes": [] },
                "blockedBy": { "nodes": [] },
                "comments": { "nodes": [] }
            });
            (200, serde_json::json!({ "data": { "repository": { "issue": issue } } }).to_string())
        }
        ("POST", "/graphql") if req.body.contains("pullRequests(") => {
            (200, serde_json::json!({ "data": { "repository": { "pullRequests": { "nodes": [] } } } }).to_string())
        }
        _ => (404, "{}".to_owned()),
    }
}

#[test]
fn a_pass_leaves_alone_an_issue_assigned_to_a_colleague_and_launches_an_unassigned_one() {
    let colleagues = FakeIssue { assignee: Some("carol"), ..FakeIssue::passing(53) };
    let unassigned = FakeIssue::passing(54);

    let (pass, summary) = PickupPass::run(vec![colleagues, unassigned]).expect("pass");

    let launched: Vec<IssueId> = summary.launched.iter().map(|plan| plan.issue.issue_id.clone()).collect();
    assert_eq!(launched, [IssueId::GitHub(54)]);
    assert_eq!(github_status_moves(&pass.server.requests()), [(54, "In progress".to_owned())]);
    assert!(pass.requests_about(53).is_empty(), "{:?}", pass.requests_about(53));
    let messages = logged_messages(&pass.work.path).expect("daemon.log");
    assert!(!messages.iter().any(|m| m.contains("#53")), "{messages:?}");
}
