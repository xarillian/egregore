//! Checks which issues each tracker lists under a `[pickup]` filter, against fakes that read the filter as the service
//! does: one test per named setting and the raw filter on each tracker, the default assignees (AC3), and claimed issues
//! that stay listed whatever the filter says (AC5). A looping daemon applies an edited filter on its next pass and keeps the
//! last valid filter while the manifest is invalid (#351).

mod support;

use std::path::Path;
use std::time::Duration;

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::reconciler::DEFAULT_RECONCILERS;
use egregore_factory_rules::ports::{IssueId, IssueTracker, RepoId, SleepInhibitor};
use egregore_factory_workflows::daemon::{
    ControllerOptions, DaemonDeps, FactoryController, ManifestRoster, OwnedProject, PassContext, PassSummary,
    ReadPolicy, run_pass_with,
};
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_daemon::run_supervision_loop;
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;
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
        IssueId::GitHub(n) | IssueId::GitLab(n) | IssueId::Forgejo(n) => Ok(*n),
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

/// A daemon over acme/app with rule-only triage, against a GitHub fake that applies the pickup filter.
struct PickupPass {
    work: TempRepo,
    _origin: TempRepo,
    server: MockServer,
}

impl PickupPass {
    fn run(issues: Vec<FakeIssue>) -> Result<(Self, PassSummary), Box<dyn std::error::Error>> {
        let pass = Self::start(issues, "default_branch = \"main\"\n\n[pickup]\nunfiltered = true\n")?;
        let summary = pass.once()?;
        Ok((pass, summary))
    }

    /// Sets up acme/app with `manifest` and a GitHub fake holding `issues`, without running a pass.
    fn start(issues: Vec<FakeIssue>, manifest: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let server = pickup_fakes::github_serving(issues, rest_of_github)?;
        let origin = TempRepo::new("pickup-pass-origin")?;
        origin.git(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let work = TempRepo::new("pickup-pass")?;
        write_standard_classifiers(&work, ClassifierSet::IssuesOnly)?;
        work.write(".agents/egregore.toml", manifest)?;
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
        Ok(Self { work, _origin: origin, server })
    }

    fn once(&self) -> Result<PassSummary, Box<dyn std::error::Error>> {
        let config = self.machine()?;
        let repo = RepoId::parse("acme/app")?;
        let project = self.connect(&repo, &self.work.path, ProjectConfig::load_from_repo(&self.work.path)?)?;
        let launcher = self.launcher();
        let ledger = SqliteLedger::open_in_memory()?;
        let log = daemon_log_in(&self.work.path)?;
        let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
        let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger: &ledger,
            runtime_state: &test_swarm,
            mirrors: &test_mirrors,
            specs: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
        };
        Ok(run_pass_with(
            &config,
            &[project.handle()],
            &deps,
            &DEFAULT_RECONCILERS,
            ReadPolicy::Strict,
            14,
            1_796_602_200,
        )?)
    }

    /// Runs `passes` passes of the looping daemon, calling `between` while it waits after each pass but the last.
    fn looping(&self, passes: usize, mut between: impl FnMut(&TempRepo)) -> TestResult {
        let config = self.machine()?;
        let repo = RepoId::parse("acme/app")?;
        let started = self.connect(&repo, &self.work.path, ProjectConfig::load_from_repo(&self.work.path)?)?;
        let connect = |repo: &RepoId, path: &Path, config| self.connect(repo, path, config);
        let mut projects = ManifestRoster::new(vec![started], &connect);
        let launcher = self.launcher();
        let ledger = SqliteLedger::open_in_memory()?;
        let log = daemon_log_in(&self.work.path)?;
        let test_swarm = egregore_swarm_core::InMemorySwarmState::new();
        let test_mirrors = egregore_factory_workflows::daemon::InMemoryMirrorStore::new();
        let deps = DaemonDeps {
            worktrees: &LocalWorktreeManager,
            launcher: &launcher,
            ledger: &ledger,
            runtime_state: &test_swarm,
            mirrors: &test_mirrors,
            specs: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
        };
        let mut stderr = Vec::new();
        let context = PassContext::default();
        let options = ControllerOptions {
            interval: Duration::from_secs(300),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || 1_796_602_200,
            connect_digest: || None,
            stderr: &mut stderr,
        };
        let mut factory = FactoryController::new(&config, &mut projects, &deps, &context, options);
        // The loop asks before each pass and after it, so the last pass is the one whose second answer is no.
        let mut asked = 0;
        run_supervision_loop(
            &mut factory,
            &InMemorySwarmState::new(),
            &mut NoInhibitor,
            Duration::from_millis(50),
            |_| between(&self.work),
            || {
                asked += 1;
                asked < 2 * passes
            },
        )?;
        assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
        Ok(())
    }

    fn machine(&self) -> Result<DaemonConfig, Box<dyn std::error::Error>> {
        Ok(DaemonConfig::parse(&format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n[harnesses.claude]\n\
             daytime_slots = 2\nnighttime_slots = 2\ndefault_model = \"sonnet\"\ndefault_effort = \"high\"\n",
            self.work.path.display()
        ))?)
    }

    /// Builds acme/app's adapters against the fake, its tracker listing by the `[pickup]` of `config`.
    fn connect(
        &self,
        repo: &RepoId,
        path: &Path,
        config: ProjectConfig,
    ) -> egregore_factory_rules::error::Result<OwnedProject> {
        let base = &self.server.base_url;
        let github = || GitHubAdapter::with_urls(repo.clone(), base, format!("{base}/graphql"), "tok");
        let tracker = github().with_pickup(config.pickup_filter(), config.tracker.effective_maintainer(repo));
        Ok(OwnedProject {
            repo: repo.clone(),
            path: path.to_path_buf(),
            config,
            tracker: Box::new(tracker),
            forge: Box::new(github()),
        })
    }

    fn launcher(&self) -> HerdrAdapter {
        HerdrAdapter::with_bin(
            self.work.path.join("fake_hc.sh").display().to_string(),
            Duration::from_secs(2),
            Duration::from_millis(20),
        )
        .with_command_builder(support::default_harness_builder())
    }

    /// Returns the search string of each issue search the daemon sent, in order.
    fn searches(&self) -> Vec<String> {
        self.server
            .requests()
            .iter()
            .filter_map(|req| {
                let body = serde_json::from_str::<serde_json::Value>(&req.body).ok()?;
                body["variables"]["search"].as_str().map(str::to_owned)
            })
            .collect()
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

// A looping daemon re-reads the manifest before each pass, so an edited filter applies without a restart.

struct NoInhibitor;

impl SleepInhibitor for NoInhibitor {
    fn acquire(&mut self, _: &str) -> egregore_factory_rules::error::Result<()> {
        Ok(())
    }
    fn release(&mut self) -> egregore_factory_rules::error::Result<()> {
        Ok(())
    }
    fn is_active(&self) -> bool {
        false
    }
}

fn picks_up(label: &str) -> String {
    format!("default_branch = \"main\"\n\n[pickup]\nlabels = [\"{label}\"]\n")
}

fn position(messages: &[String], prefix: &str) -> Option<usize> {
    messages.iter().position(|message| message.starts_with(prefix))
}

#[test]
fn a_running_daemon_launches_an_issue_its_edited_filter_admits_without_a_restart() -> TestResult {
    // Setup
    let later = FakeIssue { labels: vec!["later"], ..FakeIssue::passing(62) };
    let daemon = PickupPass::start(vec![later], &picks_up("agent"))?;

    // Execute
    daemon.looping(2, |work| work.write(".agents/egregore.toml", &picks_up("later")).expect("edit manifest"))?;

    // Assert
    assert_eq!(github_status_moves(&daemon.server.requests()), [(62, "In progress".to_owned())]);
    let messages = logged_messages(&daemon.work.path)?;
    let reloaded = position(&messages, "Reloaded the manifest of acme/app from ").ok_or("no reload line")?;
    let launched = position(&messages, "Launched").ok_or("no launch line")?;
    assert!(reloaded < launched, "{messages:?}");
    Ok(())
}

#[test]
fn a_running_daemon_keeps_its_last_valid_filter_and_says_so_once_when_the_manifest_breaks() -> TestResult {
    // Setup
    let later = FakeIssue { labels: vec!["later"], ..FakeIssue::passing(62) };
    let daemon = PickupPass::start(vec![later], &picks_up("agent"))?;

    // Execute
    daemon.looping(3, |work| work.write(".agents/egregore.toml", "[pickup\n").expect("break manifest"))?;

    // Assert
    let unclaimed: Vec<String> =
        daemon.searches().into_iter().filter(|search| search.contains(" status:Todo ")).collect();
    assert_eq!(unclaimed.len(), 9, "three passes of three unclaimed searches: {unclaimed:?}");
    assert!(unclaimed.iter().all(|search| search.ends_with(" label:agent")), "{unclaimed:?}");
    let messages = logged_messages(&daemon.work.path)?;
    let refusals =
        messages.iter().filter(|m| m.starts_with("Kept the last valid manifest of acme/app, because ")).count();
    assert_eq!(refusals, 1, "{messages:?}");
    assert_eq!(messages.iter().filter(|m| m.starts_with("Pass complete")).count(), 3, "{messages:?}");
    assert!(github_status_moves(&daemon.server.requests()).is_empty());
    Ok(())
}

#[test]
fn a_manifest_that_breaks_again_after_a_repair_is_reported_again() -> TestResult {
    // Setup
    let daemon = PickupPass::start(Vec::new(), &picks_up("agent"))?;
    let mut edits = ["[pickup\n".to_owned(), picks_up("agent"), "[pickup\n".to_owned()].into_iter();

    // Execute
    daemon.looping(4, |work| {
        let manifest = edits.next().expect("one edit per wait");
        work.write(".agents/egregore.toml", &manifest).expect("edit manifest");
    })?;

    // Assert
    let messages = logged_messages(&daemon.work.path)?;
    let refusals =
        messages.iter().filter(|m| m.starts_with("Kept the last valid manifest of acme/app, because ")).count();
    assert_eq!(refusals, 2, "{messages:?}");
    assert_eq!(
        position(&messages, "Reloaded the manifest"),
        None,
        "the repair matched the running manifest: {messages:?}"
    );
    Ok(())
}
