//! Checks which issues each tracker lists under a `[pickup]` filter, against fakes that read the filter as the service
//! does: one test per named setting and the raw filter on each tracker, the default assignees (AC3), and claimed issues
//! that stay listed whatever the filter says (AC5). A looping daemon applies an edited filter on its next pass and keeps the
//! last valid filter while the manifest is invalid (#351).

use crate::support;
use std::path::Path;
use std::time::Duration;

use crate::support::TestResult;
use crate::support::pickup_fakes::{self, FakeIssue, LINEAR_DUPLICATE, LINEAR_VIEWER};
use crate::support::{
    ClassifierSet, GITHUB_LOGIN, MockServer, RecordedRequest, TempRepo, create_executable_script, daemon_log_in,
    github_status_moves, logged_messages, write_standard_classifiers,
};
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_forge::gitlab::GitLabAdapter;
use egregore_factory_forge::linear::{LinearAdapter, LinearAuth};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::Error;
use egregore_factory_rules::ports::{IssueId, IssueTracker, RepoId};
use egregore_factory_workflows::daemon::{
    ControllerOptions, DaemonDeps, FactoryController, MachineRoster, ManifestRoster, PassContext, PassSummary,
    PolledProject, WatchedKeys, run_pass,
};
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_daemon::run_supervision_loop;
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::worktree::LocalWorktreeManager;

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

    fn id(self, number: u64) -> IssueId {
        match self {
            Self::GitHub => IssueId::GitHub(number),
            Self::GitLab => IssueId::GitLab(number),
            Self::Linear => IssueId::Linear(format!("OPS-{number}")),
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
    let (_server, adapter) = connected(tracker, pickup, issues)?;
    let mut numbers =
        adapter.list_open_issues()?.iter().map(|issue| number(&issue.issue_id)).collect::<TestResult<Vec<_>>>()?;
    numbers.sort_unstable();
    Ok(numbers)
}

/// Returns which of the issues `asked` pass `pickup`, as `tracker` answers over `issues`.
fn passing_pickup(tracker: Tracker, pickup: &str, issues: Vec<FakeIssue>, asked: &[u64]) -> TestResult<Vec<u64>> {
    let (_server, adapter) = connected(tracker, Some(pickup), issues)?;
    let asked = asked.iter().map(|number| tracker.id(*number)).collect();
    adapter.issues_passing_pickup(&asked)?.iter().map(number).collect()
}

/// Connects `tracker` to a fake that holds `issues`, under the manifest that [`listed`] describes.
fn connected(
    tracker: Tracker,
    pickup: Option<&str>,
    issues: Vec<FakeIssue>,
) -> TestResult<(MockServer, Box<dyn IssueTracker>)> {
    let section = pickup.map(|body| format!("[pickup]\n{body}\n")).unwrap_or_default();
    let manifest =
        format!("[tracker]\nkind = \"{}\"\nteam_key = \"OPS\"\nmaintainer = \"austin\"\n{section}", tracker.kind());
    let config = ProjectConfig::parse(&manifest)?;
    let repo = RepoId::parse("acme/app")?;
    let maintainer = config.tracker.effective_maintainer(&repo).to_owned();
    Ok(match tracker {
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
    })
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
    let named = match tracker {
        Tracker::Linear => "priority = [\"Urgent\", \"High\"]",
        Tracker::GitHub | Tracker::GitLab => "priority = [\"p0\", \"p1\"]",
    };
    assert_selects(tracker, named, passing(), |issue| issue.priority = "p2")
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
         project = \"Factory\"\npriority = [\"High\"]\ncreator = \"bob\"\nraw = '{\"estimate\": {\"eq\": 3}}'",
    )
}

// Which issues pass the filter whatever their stage, which decides whose pull requests are repaired (#747).

/// Asserts that an in-progress issue passes `pickup` and that each issue in `failing`, which differs from it by one
/// setting, does not.
fn assert_passes_at_any_stage(tracker: Tracker, pickup: &str, failing: Vec<FakeIssue>) -> TestResult {
    let numbered = (2..).zip(failing).map(|(number, issue)| FakeIssue { number, claimed: true, ..issue });
    let issues: Vec<FakeIssue> =
        std::iter::once(FakeIssue { number: 1, claimed: true, ..assigned("alice") }).chain(numbered).collect();
    let asked: Vec<u64> = issues.iter().map(|issue| issue.number).collect();

    assert_eq!(passing_pickup(tracker, pickup, issues, &asked)?, [1]);
    Ok(())
}

/// Returns issues that each fail one setting that every tracker reads.
fn failing_one_setting() -> Vec<FakeIssue> {
    vec![
        assigned("carol"),
        FakeIssue { labels: Vec::new(), ..assigned("alice") },
        FakeIssue { labels: vec!["agent", "blocked"], ..assigned("alice") },
        FakeIssue { priority: "p3", ..assigned("alice") },
        FakeIssue { creator: "carol", ..assigned("alice") },
    ]
}

const EVERY_TRACKER_READS: &str = "assignee = [\"alice\"]\nlabels = [\"agent\"]\nexclude_labels = [\"blocked\"]\n\
                                   priority = [\"p1\"]\ncreator = \"bob\"\n";

#[test]
fn github_passes_an_in_progress_issue_on_every_setting_but_its_status() -> TestResult {
    let mut failing = failing_one_setting();
    failing.push(FakeIssue { project: "acme/9", ..assigned("alice") });
    failing.push(FakeIssue { milestone: "v1", ..assigned("alice") });

    let pickup = format!("{EVERY_TRACKER_READS}status = [\"Todo\"]\nproject = \"acme/7\"\nraw = \"milestone:v2\"");
    assert_passes_at_any_stage(Tracker::GitHub, &pickup, failing)
}

#[test]
fn gitlab_passes_an_in_progress_issue_on_every_setting() -> TestResult {
    let mut failing = failing_one_setting();
    failing.push(FakeIssue { milestone: "v1", ..assigned("alice") });

    let pickup = format!("{EVERY_TRACKER_READS}raw = \"milestone=v2\"");
    assert_passes_at_any_stage(Tracker::GitLab, &pickup, failing)
}

#[test]
fn linear_passes_an_in_progress_issue_on_every_setting_but_its_status() -> TestResult {
    let mut failing = failing_one_setting();
    failing.push(FakeIssue { project: "Other", ..assigned("alice") });
    failing.push(FakeIssue { estimate: 5, ..assigned("alice") });

    let shared = EVERY_TRACKER_READS.replace("p1", "High");
    let pickup = format!("{shared}status = [\"Todo\"]\nproject = \"acme/7\"\nraw = '{{\"estimate\": {{\"eq\": 3}}}}'");
    assert_passes_at_any_stage(Tracker::Linear, &pickup, failing)
}

#[test]
fn github_finds_a_passing_issue_past_the_first_page_and_leaves_out_one_nobody_asked_about() -> TestResult {
    let issues = (1..=5).map(FakeIssue::passing).collect();

    assert_eq!(passing_pickup(Tracker::GitHub, "labels = [\"agent\"]", issues, &[1, 5])?, [1, 5]);
    Ok(())
}

#[test]
fn no_tracker_is_called_to_check_no_issues() -> TestResult {
    for tracker in [Tracker::GitHub, Tracker::GitLab, Tracker::Linear] {
        let (server, adapter) = connected(tracker, None, vec![passing()])?;

        assert_eq!(adapter.issues_passing_pickup(&Default::default())?, Default::default());
        assert!(server.requests().is_empty(), "{}", tracker.kind());
    }
    Ok(())
}

// How many open issues pass a filter, and what the open issues offer one (#959).

/// Returns how many of `issues` pass `pickup`, as `tracker` counts them.
fn counted(tracker: Tracker, pickup: &str, issues: Vec<FakeIssue>) -> TestResult<u32> {
    let (_server, adapter) = connected(tracker, Some(pickup), issues)?;
    Ok(adapter.count_passing_pickup()?)
}

/// Asserts that `tracker` counts an issue that passes `pickup` at each stage, and none of `failing`, each of which
/// differs from it by one setting.
fn assert_counts_at_any_stage(tracker: Tracker, pickup: &str, failing: Vec<FakeIssue>) -> TestResult {
    let stages = [
        FakeIssue { claimed: true, ..assigned("alice") },
        assigned("alice"),
        FakeIssue { status: "Backlog", ..assigned("alice") },
    ];
    let issues = (1..).zip(stages.into_iter().chain(failing)).map(|(number, issue)| FakeIssue { number, ..issue });

    assert_eq!(counted(tracker, pickup, issues.collect())?, 3);
    Ok(())
}

#[test]
fn github_counts_the_issues_that_pass_every_setting_at_any_stage() -> TestResult {
    let mut failing = failing_one_setting();
    failing.push(FakeIssue { project: "acme/9", ..assigned("alice") });
    failing.push(FakeIssue { milestone: "v1", ..assigned("alice") });

    let pickup = format!("{EVERY_TRACKER_READS}project = \"acme/7\"\nraw = \"milestone:v2\"");
    assert_counts_at_any_stage(Tracker::GitHub, &pickup, failing)
}

#[test]
fn gitlab_counts_the_issues_that_pass_every_setting_at_any_stage() -> TestResult {
    let mut failing = failing_one_setting();
    failing.push(FakeIssue { milestone: "v1", ..assigned("alice") });

    let pickup = format!("{EVERY_TRACKER_READS}raw = \"milestone=v2\"");
    assert_counts_at_any_stage(Tracker::GitLab, &pickup, failing)
}

#[test]
fn linear_counts_the_issues_that_pass_every_setting_at_any_stage_but_no_duplicate() -> TestResult {
    let mut failing = failing_one_setting();
    failing.push(FakeIssue { project: "Other", ..assigned("alice") });
    failing.push(FakeIssue { estimate: 5, ..assigned("alice") });
    failing.push(FakeIssue { status: LINEAR_DUPLICATE, ..assigned("alice") });

    let shared = EVERY_TRACKER_READS.replace("p1", "High");
    let pickup = format!("{shared}project = \"acme/7\"\nraw = '{{\"estimate\": {{\"eq\": 3}}}}'");
    assert_counts_at_any_stage(Tracker::Linear, &pickup, failing)
}

#[test]
fn a_status_narrows_the_count_where_the_filter_takes_one() -> TestResult {
    for tracker in [Tracker::GitHub, Tracker::Linear] {
        let issues = vec![
            FakeIssue::passing(1),
            FakeIssue { status: "Backlog", ..FakeIssue::passing(2) },
            FakeIssue { claimed: true, ..FakeIssue::passing(3) },
        ];

        assert_eq!(counted(tracker, "status = [\"Todo\"]", issues)?, 1, "{}", tracker.kind());
    }
    Ok(())
}

#[test]
fn the_count_and_the_choices_read_every_page() -> TestResult {
    for tracker in [Tracker::GitHub, Tracker::GitLab, Tracker::Linear] {
        // Setup
        let issues: Vec<FakeIssue> = (1..=101).map(FakeIssue::passing).collect();
        let (_server, adapter) = connected(tracker, Some("labels = [\"agent\"]"), issues)?;

        // Execute
        let (passing, choices) = (adapter.count_passing_pickup()?, adapter.pickup_choices()?);

        // Assert
        assert_eq!((passing, choices.open), (101, 101), "{}", tracker.kind());
    }
    Ok(())
}

#[test]
fn the_choices_hold_each_label_and_creator_of_the_open_issues_once() -> TestResult {
    let expected = [
        (Tracker::GitHub, vec!["agent", "later", "p1"], vec!["Backlog", "Todo", "In progress", "In review"]),
        (Tracker::GitLab, vec!["agent", "egregore:implementation", "later", "p1"], vec![]),
        (Tracker::Linear, vec!["agent", "later"], vec!["Todo", "In Progress"]),
    ];
    for (tracker, labels, statuses) in expected {
        // Setup
        let issues = vec![
            FakeIssue::passing(1),
            FakeIssue { creator: "carol", labels: vec!["later", "agent"], ..FakeIssue::passing(2) },
            FakeIssue { assignee: Some("carol"), ..FakeIssue::passing(3) },
        ];
        let (_server, adapter) = connected(tracker, Some("labels = [\"later\"]"), issues)?;

        // Execute
        let choices = adapter.pickup_choices()?;

        // Assert
        assert_eq!(choices.open, 3, "{}", tracker.kind());
        assert_eq!(
            (choices.labels, choices.creators),
            (owned(&labels), owned(&["bob", "carol"])),
            "{}",
            tracker.kind()
        );
        assert_eq!(choices.statuses, owned(&statuses), "{}", tracker.kind());
    }
    Ok(())
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn linear_offers_no_duplicate_to_a_filter() -> TestResult {
    let repeated = FakeIssue { status: LINEAR_DUPLICATE, labels: vec!["repeated"], ..FakeIssue::passing(2) };
    let (_server, adapter) = connected(Tracker::Linear, None, vec![FakeIssue::passing(1), repeated])?;

    let choices = adapter.pickup_choices()?;

    assert_eq!((choices.open, choices.labels), (1, owned(&["agent"])));
    Ok(())
}

#[test]
fn a_bot_daemon_alone_in_the_assignees_passes_no_issue_and_sends_no_search() -> TestResult {
    let config = ProjectConfig::parse("[pickup]\nassignee = [\"@daemon\"]\n")?;
    let server = pickup_fakes::github_bot(vec![passing()])?;
    let base = server.base_url.clone();
    let github = GitHubAdapter::with_urls(RepoId::parse("acme/app")?, &base, format!("{base}/graphql"), "tok")
        .with_pickup(config.pickup_filter(), "austin");

    assert_eq!(github.count_passing_pickup()?, 0);
    assert!(server.requests().iter().all(|request| request.path != "/graphql"));
    Ok(())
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
        let server = pickup_fakes::github_serving(issues, pickup_fakes::rest_of_github)?;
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
        let project = pickup_fakes::connect(
            &self.server,
            &repo,
            &self.work.path,
            ProjectConfig::load_from_repo(&self.work.path)?,
        )?;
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
            board: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        Ok(run_pass(&config, &[project.handle()], &deps, 14, 1_796_602_200, &PassContext::default())?)
    }

    /// Runs `passes` passes of the looping daemon, calling `between` while it waits after each pass but the last.
    fn looping(&self, passes: usize, mut between: impl FnMut(&TempRepo)) -> TestResult {
        let config = self.machine()?;
        let repo = RepoId::parse("acme/app")?;
        let started = pickup_fakes::connect(
            &self.server,
            &repo,
            &self.work.path,
            ProjectConfig::load_from_repo(&self.work.path)?,
        )?;
        let connect = |repo: &RepoId, path: &Path, config| {
            pickup_fakes::connect(&self.server, repo, path, config).map(PolledProject::from)
        };
        let unchanged =
            |_: &DaemonConfig, _: &[&PolledProject]| Err(Error::Config("the machine config is fixed".to_owned()));
        let machine_path = self.work.path.join("machine.toml");
        std::fs::write(&machine_path, self.machine_text())?;
        let keys = WatchedKeys::new(&|| Ok(0), 0);
        let watched = ManifestRoster::new(vec![started.into()], &connect);
        let mut projects = MachineRoster::new(machine_path, config, watched, keys, &unchanged);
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
            board: support::spec_store::empty_specs(),
            log: &log,
            decision_model: &|_| Ok(None),
            review: None,
            archons: None,
            machine_templates: None,
        };
        let mut stderr = Vec::new();
        let context = PassContext::default();
        let options = ControllerOptions {
            interval_override: Some(Duration::from_secs(300)),
            poll_step: Duration::from_secs(30),
            now_epoch_secs: || 1_796_602_200,
            stderr: &mut stderr,
        };
        let mut factory = FactoryController::new(&mut projects, &deps, &context, options);
        // The loop asks before each pass and after it, so the last pass is the one whose second answer is no.
        let mut asked = 0;
        run_supervision_loop(
            &mut factory,
            &InMemorySwarmState::new(),
            &mut pickup_fakes::NoInhibitor,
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
        Ok(DaemonConfig::parse(&self.machine_text())?)
    }

    fn machine_text(&self) -> String {
        format!(
            "[projects.\"acme/app\"]\npath = \"{}\"\n\n[harnesses.claude]\n\
             daytime_slots = 2\nnighttime_slots = 2\ndefault_model = \"sonnet\"\ndefault_effort = \"high\"\n",
            self.work.path.display()
        )
    }

    fn launcher(&self) -> HerdrAdapter {
        support::fake_hc_launcher(&self.work.path.join("fake_hc.sh"))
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
    let launched =
        messages.iter().position(|message| message.contains(" implement: working")).ok_or("no launch line")?;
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
