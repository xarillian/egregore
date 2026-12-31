use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use egregore_contracts::ContextLimit;
use proptest::prelude::*;
use proptest::sample::select;

use super::{
    FINGERPRINT_LABEL, HARNESS_LABEL, ISSUE_LABEL, LabelChange, LabelSubject, LedgerSnapshot, Observed,
    PULL_REQUEST_LABEL, PassOverlay, ProjectWorld, REPO_LABEL, Resource, ResourceSet, STAGE_LABEL, SourceFailure,
    WorktreeState, WorldDiff, WorldSnapshot, WorldView, watched_state,
};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::work_state::Condition;
use crate::daemon::world::testing::{empty_project, passed_pr, queued_issue};
use crate::daemon::{DaemonConfig, QueuedIssue, Stage};
use crate::daemon_log::ClosedTerminal;
use crate::fingerprint::Fingerprint;
use crate::ports::{
    AgentLaunchSpec, AgentWork, ArchonWorktree, Checkout, IssueId, LabelActor, LabelChangeKind, LaunchRoom,
    Mergeability, OpenPullRequest, ProjectMirrorState, PullRequestBranchState, PullRequestOrigin, RepoId, StopRequest,
    TerminalActivity, TerminalInfo, WatchedState,
};

fn repo(slug: &str) -> RepoId {
    RepoId::parse(slug).expect("repo")
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn queued(number: u64, labels: &[&str], label_actors: Vec<LabelActor>) -> QueuedIssue {
    QueuedIssue {
        labels: strings(labels),
        label_actors,
        ..queued_issue(repo("acme/green"), IssueId::GitHub(number), Stage::Triage)
    }
}

fn open_pr(number: u64, labels: &[&str]) -> OpenPullRequest {
    OpenPullRequest {
        title: "Work".to_owned(),
        head_sha: "sha".to_owned(),
        labels: strings(labels),
        mergeable: Mergeability::Unknown,
        ..passed_pr(number, &format!("egregore/issue-{number}"))
    }
}

fn green_world(issues: Observed<Vec<QueuedIssue>>, open_prs: Vec<OpenPullRequest>) -> ProjectWorld {
    ProjectWorld { issues, open_prs: Observed::Fresh(open_prs), ..empty_project(repo("acme/green")) }
}

fn diff_since(watched: Option<WatchedState>, project: ProjectWorld) -> super::ProjectDiff {
    let previous =
        BTreeMap::from([(project.repo.clone(), ProjectMirrorState { watched, ..ProjectMirrorState::default() })]);
    let snapshot =
        WorldSnapshot { projects: vec![project], terminals: Vec::new(), current_hour: 14, now_epoch_secs: 200 };
    WorldDiff::compute(&previous, &snapshot).projects.remove(0)
}

fn watching_issue_12(labels: &[&str]) -> WatchedState {
    WatchedState { issue_labels: BTreeMap::from([("#12".to_owned(), strings(labels))]), ..WatchedState::default() }
}

#[test]
fn a_label_added_names_its_actor_and_one_removed_without_a_reported_actor_names_none() {
    let actors = vec![LabelActor {
        label: "egregore:implementation".to_owned(),
        change: LabelChangeKind::Added,
        actor: "github-actions[bot]".to_owned(),
        at_epoch_secs: 150,
    }];
    let now = queued(12, &["egregore:implementation", "p2"], actors);

    let diff = diff_since(
        Some(watching_issue_12(&["egregore:triage", "p2"])),
        green_world(Observed::Fresh(vec![now]), Vec::new()),
    );

    let issue = LabelSubject::Issue(IssueId::GitHub(12));
    assert_eq!(
        diff.label_changes,
        [
            LabelChange {
                subject: issue.clone(),
                label: "egregore:triage".to_owned(),
                change: LabelChangeKind::Removed,
                actor: None,
            },
            LabelChange {
                subject: issue,
                label: "egregore:implementation".to_owned(),
                change: LabelChangeKind::Added,
                actor: Some("github-actions[bot]".to_owned()),
            },
        ]
    );
}

#[test]
fn a_newly_listed_issue_or_pull_request_logs_its_labels_as_added_and_a_dropped_issue_is_unlisted() {
    let watched = WatchedState {
        issue_labels: BTreeMap::from([("#12".to_owned(), strings(&["egregore:triage"]))]),
        pr_labels: BTreeMap::from([(9, strings(&["egregore:bypass"]))]),
    };
    let world = green_world(
        Observed::Fresh(vec![queued(13, &["egregore:triage"], Vec::new())]),
        vec![open_pr(9, &["egregore:bypass"]), open_pr(10, &["egregore:bypass"])],
    );

    let diff = diff_since(Some(watched), world);

    let subjects: Vec<(&LabelSubject, &str, LabelChangeKind)> =
        diff.label_changes.iter().map(|c| (&c.subject, c.label.as_str(), c.change)).collect();
    assert_eq!(
        subjects,
        [
            (&LabelSubject::Issue(IssueId::GitHub(13)), "egregore:triage", LabelChangeKind::Added),
            (&LabelSubject::PullRequest(10), "egregore:bypass", LabelChangeKind::Added),
        ]
    );
    assert_eq!(diff.unlisted_issues, ["#12"]);
}

#[test]
fn no_baseline_or_a_failed_issue_listing_reports_no_label_changes() {
    let issues = || Observed::Fresh(vec![queued(12, &["egregore:triage"], Vec::new())]);
    let failed = Observed::Failed(SourceFailure { call: "list open issues", message: "502".to_owned() });

    let unwatched = diff_since(None, green_world(issues(), vec![open_pr(9, &["x"])]));
    let after_failure = diff_since(Some(watching_issue_12(&["p2"])), green_world(failed, Vec::new()));

    assert!(unwatched.label_changes.is_empty(), "{:?}", unwatched.label_changes);
    assert!(unwatched.unlisted_issues.is_empty());
    assert!(after_failure.label_changes.is_empty(), "{:?}", after_failure.label_changes);
    assert!(after_failure.unlisted_issues.is_empty());
}

#[test]
fn the_saved_baseline_keeps_earlier_issue_labels_when_the_listing_failed() {
    let previous = watching_issue_12(&["egregore:triage"]);
    let failed = Observed::Failed(SourceFailure { call: "list open issues", message: "502".to_owned() });

    let after_failure = watched_state(Some(&previous), &green_world(failed.clone(), vec![open_pr(9, &["x"])]))
        .expect("a baseline carries forward");
    let fresh = watched_state(Some(&previous), &green_world(Observed::Fresh(Vec::new()), Vec::new()))
        .expect("a fresh listing makes a baseline");
    let first_after_failure = watched_state(None, &green_world(failed, Vec::new()));

    assert_eq!(after_failure.issue_labels, previous.issue_labels);
    assert_eq!(after_failure.pr_labels, BTreeMap::from([(9, strings(&["x"]))]));
    assert!(fresh.issue_labels.is_empty());
    assert_eq!(first_after_failure, None, "the first baseline waits for a fresh listing");
}

#[test]
fn world_view_applies_overlay_deltas_without_mutating_snapshot() {
    let green = repo("acme/green");
    let wt_path = PathBuf::from("/work/wt-1");
    let snapshot = WorldSnapshot {
        projects: vec![ProjectWorld {
            worktrees: Observed::Fresh(vec![WorktreeState {
                worktree: Checkout {
                    path: wt_path.clone(),
                    branch: "egregore/1".to_owned(),
                    head: "abc".to_owned(),
                    fingerprint: None,
                },
                pull_request: PullRequestBranchState::Open,
                dirty: false,
            }]),
            checkouts: Observed::Fresh(vec![Checkout {
                path: wt_path.clone(),
                branch: "egregore/1".to_owned(),
                head: "abc".to_owned(),
                fingerprint: None,
            }]),
            ..empty_project(green.clone())
        }],
        terminals: vec![TerminalInfo {
            address: "t1".to_owned(),
            name: Some("sigil".to_owned()),
            cwd: wt_path.clone(),
            status_state: "working".to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), green.to_string()),
            ]),
            activity: TerminalActivity::default(),
        }],
        current_hour: 14,
        now_epoch_secs: 200,
    };

    let mut overlay = PassOverlay::default();
    overlay.remove_worktree(&green, &wt_path, &[ClosedTerminal { address: "t1".to_owned(), sigil: None, stage: None }]);
    overlay.cool_down("claude", 5_000);
    overlay.claim_issue(&green, &IssueId::GitHub(9));
    overlay.add_agent(
        &AgentLaunchSpec {
            name: "sigil-2".to_owned(),
            title: "#9: Work".to_owned(),
            heading: "(#9) Work".to_owned(),
            repo: green.clone(),
            harness: "antigravity".to_owned(),
            model: "gemini".to_owned(),
            effort: "high".to_owned(),
            context_limit: ContextLimit::Default,
            work: AgentWork::Implement(IssueId::GitHub(9)).to_work_ref(),
            prompt: "go".to_owned(),
            worktree: PathBuf::from("/work/wt-9"),
            branch: "egregore/9".to_owned(),
            shared_target_dir: None,
            environment: crate::environment::AgentEnvironment::aeon_outside_projects(
                &crate::environment::AgentsConfig::new(),
            )
            .to_environment_bundle(),
            fingerprint: Some(Fingerprint::parse("tst-abc123").expect("fingerprint")),
            issue: None,
            resume: None,
            room: LaunchRoom::Servitor,
        },
        "t2".to_owned(),
    );

    let cfg = DaemonConfig::parse("").expect("default");
    let diff = WorldDiff::default();
    let ledger = LedgerSnapshot::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    assert!(view.is_worktree_removed(&green, &wt_path));
    assert!(view.is_harness_cooling("claude"));
    assert!(!view.is_harness_cooling("codex"));
    assert!(view.is_issue_claimed(&green, &IssueId::GitHub(9)));
    assert_eq!(view.fingerprinted_agent(&fingerprint("tst-abc123")), ImplementingAgent::Busy, "launched this pass");
    assert_eq!(view.active_runs_by_repo().get(&green).copied(), Some(1));
    assert_eq!(view.busy_branches(), BTreeSet::from([(green, "egregore/9".to_owned())]));
    assert_eq!(view.taken_terminal_names(), BTreeSet::from(["sigil-2".to_owned()]));
    assert_eq!(snapshot.terminals.len(), 1);
}

#[test]
fn a_repair_agent_launched_this_pass_names_its_pull_request_and_no_issue() {
    let mut overlay = PassOverlay::default();
    overlay.add_agent(
        &AgentLaunchSpec {
            name: "fxc".to_owned(),
            title: "PR #47: Fix CI".to_owned(),
            heading: "(PR #47) Fix CI".to_owned(),
            repo: repo("acme/green"),
            harness: "claude".to_owned(),
            model: "opus".to_owned(),
            effort: "high".to_owned(),
            context_limit: ContextLimit::Default,
            work: AgentWork::Repair { pr_number: 47 }.to_work_ref(),
            prompt: "repair".to_owned(),
            worktree: PathBuf::from("/work/pr-47"),
            branch: "fix/ci".to_owned(),
            shared_target_dir: None,
            environment: crate::environment::AgentEnvironment::aeon_outside_projects(
                &crate::environment::AgentsConfig::new(),
            )
            .to_environment_bundle(),
            fingerprint: Some(Fingerprint::parse("tst-abc123").expect("fingerprint")),
            issue: None,
            resume: None,
            room: LaunchRoom::Servitor,
        },
        "t3".to_owned(),
    );

    let labels = &overlay.launched_agents[0].labels;

    assert_eq!(labels.get(STAGE_LABEL).map(String::as_str), Some("repair"));
    assert_eq!(labels.get(PULL_REQUEST_LABEL).map(String::as_str), Some("47"));
    assert_eq!(labels.get(ISSUE_LABEL), None);
    assert_eq!(labels.get(FINGERPRINT_LABEL).map(String::as_str), Some("tst-abc123"));
}

fn fingerprint(raw: &str) -> Fingerprint {
    Fingerprint::parse(raw).expect("fingerprint")
}

fn terminal(address: &str, cwd: &Path, status: &str, fingerprint: Option<&str>) -> TerminalInfo {
    let mut labels = BTreeMap::from([
        (HARNESS_LABEL.to_owned(), "claude".to_owned()),
        (REPO_LABEL.to_owned(), "acme/green".to_owned()),
    ]);
    if let Some(fingerprint) = fingerprint {
        labels.insert(FINGERPRINT_LABEL.to_owned(), fingerprint.to_owned());
    }
    TerminalInfo {
        address: address.to_owned(),
        name: Some(address.to_owned()),
        cwd: cwd.to_path_buf(),
        status_state: status.to_owned(),
        labels,
        activity: TerminalActivity::default(),
    }
}

/// A main checkout with a hand-started agent, and a worktree carrying `wrk-aaaaaa` with its agent.
fn fingerprinted_world(agent_status: &str) -> WorldSnapshot {
    let main_path = PathBuf::from("/repo");
    let wt_path = PathBuf::from("/repo/.agents/worktrees/issue-7");
    let main = Checkout {
        path: main_path.clone(),
        branch: "hand-branch".to_owned(),
        head: "aaa".to_owned(),
        fingerprint: None,
    };
    let worktree = Checkout {
        path: wt_path.clone(),
        branch: "egregore/7".to_owned(),
        head: "bbb".to_owned(),
        fingerprint: Some(fingerprint("wrk-aaaaaa")),
    };
    WorldSnapshot {
        projects: vec![ProjectWorld {
            checkouts: Observed::Fresh(vec![main, worktree]),
            ..empty_project(repo("acme/green"))
        }],
        terminals: vec![
            terminal("t-shell", &wt_path, "", Some("wrk-aaaaaa")),
            terminal("t-hand", &main_path.join("crates"), "working", None),
            terminal("t-wt", &wt_path, agent_status, Some("wrk-aaaaaa")),
        ],
        current_hour: 14,
        now_epoch_secs: 200,
    }
}

fn ledger_with(issue: u64, raw: &str) -> LedgerSnapshot {
    let fingerprints = BTreeMap::from([((repo("acme/green"), IssueId::GitHub(issue)), fingerprint(raw))]);
    LedgerSnapshot { fingerprints, ..LedgerSnapshot::default() }
}

fn marked(body: &str) -> OpenPullRequest {
    OpenPullRequest {
        title: "Fix".to_owned(),
        head_sha: "sha".to_owned(),
        body: body.to_owned(),
        ..passed_pr(3, "egregore/7")
    }
}

#[test]
fn the_agent_carrying_a_fingerprint_answers_for_it_and_a_shell_or_hand_started_agent_never_does() {
    let (green, snapshot) = (repo("acme/green"), fingerprinted_world("idle"));
    let (cfg, diff, ledger) =
        (DaemonConfig::parse("").expect("default"), WorldDiff::default(), ledger_with(7, "wrk-aaaaaa"));
    let mut overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    assert_eq!(view.fingerprinted_agent(&fingerprint("wrk-aaaaaa")), ImplementingAgent::Ready(&snapshot.terminals[2]));
    assert_eq!(view.fingerprinted_agent(&fingerprint("thr-bbbbbb")), ImplementingAgent::Absent);
    let launch = |fingerprint: &Fingerprint, branch: &str| {
        view.launch_checkout(&green, fingerprint, branch).map(|c| c.map(|c| c.branch.clone()))
    };
    assert_eq!(launch(&fingerprint("wrk-aaaaaa"), "egregore/7"), Ok(Some("egregore/7".to_owned())));
    assert_eq!(launch(&fingerprint("wrk-aaaaaa"), "feature/unchecked"), Ok(None));
    assert!(
        matches!(launch(&fingerprint("thr-bbbbbb"), "egregore/7"), Err(Condition::CheckedOutElsewhere { .. })),
        "a checkout carrying other work takes no agent for this one"
    );
    assert!(matches!(
        launch(&fingerprint("wrk-aaaaaa"), "hand-branch"),
        Err(Condition::CheckedOutElsewhere { branch, .. }) if branch == "hand-branch"
    ));
    assert_eq!(view.busy_branches(), BTreeSet::from([(green.clone(), "hand-branch".to_owned())]));

    overlay.message_terminal("t-wt");
    let messaged = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
    assert_eq!(messaged.fingerprinted_agent(&fingerprint("wrk-aaaaaa")), ImplementingAgent::Busy);
    assert_eq!(
        messaged.busy_branches(),
        BTreeSet::from([(green.clone(), "hand-branch".to_owned()), (green, "egregore/7".to_owned())])
    );
}

#[test]
fn an_agent_that_stopped_on_an_error_keeps_its_fingerprint() {
    let snapshot = fingerprinted_world("error");
    let (cfg, diff, ledger, overlay) = (
        DaemonConfig::parse("").expect("default"),
        WorldDiff::default(),
        LedgerSnapshot::default(),
        PassOverlay::default(),
    );
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    assert_eq!(
        view.fingerprinted_agent(&fingerprint("wrk-aaaaaa")),
        ImplementingAgent::Errored(&snapshot.terminals[2])
    );
    assert_eq!(
        view.live_agents_with(&fingerprint("wrk-aaaaaa")).map(|t| t.address.as_str()).collect::<Vec<_>>(),
        ["t-wt"]
    );
}

#[test]
fn a_pull_request_carries_a_fingerprint_only_when_its_marker_names_work_the_daemon_launched() {
    let (green, snapshot) = (repo("acme/green"), fingerprinted_world("idle"));
    let (cfg, diff, ledger) =
        (DaemonConfig::parse("").expect("default"), WorldDiff::default(), ledger_with(7, "wrk-aaaaaa"));
    let mut overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
    let known = marked(&fingerprint("wrk-aaaaaa").marker());
    let copied = marked(&fingerprint("cpd-cccccc").marker());

    assert_eq!(view.pr_fingerprint(&green, &known), Some(&fingerprint("wrk-aaaaaa")));
    assert_eq!(view.pr_fingerprint(&repo("acme/other"), &known), None);
    assert_eq!(view.pr_fingerprint(&green, &copied), None);
    assert_eq!(view.pr_fingerprint(&green, &marked("Closes #7.")), None);

    overlay.mint(&green, &IssueId::GitHub(8), fingerprint("cpd-cccccc"));
    let minted = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
    assert_eq!(minted.pr_fingerprint(&green, &copied), Some(&fingerprint("cpd-cccccc")));
    assert_eq!(minted.issue_fingerprint(&green, &IssueId::GitHub(8)), Some(&fingerprint("cpd-cccccc")));
    assert_eq!(minted.issue_fingerprint(&green, &IssueId::GitHub(7)), Some(&fingerprint("wrk-aaaaaa")));
    assert_eq!(minted.issue_fingerprint(&green, &IssueId::GitHub(9)), None);
}

#[test]
fn a_marker_two_open_pull_requests_carry_names_neither_of_them() {
    let green = repo("acme/green");
    let factory = marked(&fingerprint("wrk-aaaaaa").marker());
    let copy = OpenPullRequest { number: 40, head_ref: "hand/x".to_owned(), ..factory.clone() };
    let with_prs = |open_prs: Vec<OpenPullRequest>| {
        let mut snapshot = fingerprinted_world("idle");
        snapshot.projects[0].open_prs = Observed::Fresh(open_prs);
        snapshot
    };
    let (alone, shared) = (with_prs(vec![factory.clone()]), with_prs(vec![factory.clone(), copy.clone()]));
    let (cfg, diff, ledger, overlay) = (
        DaemonConfig::parse("").expect("default"),
        WorldDiff::default(),
        ledger_with(7, "wrk-aaaaaa"),
        PassOverlay::default(),
    );
    let view = |snapshot| WorldView { config: &cfg, snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    assert_eq!(view(&alone).pr_fingerprint(&green, &factory), Some(&fingerprint("wrk-aaaaaa")));
    assert_eq!(view(&shared).pr_fingerprint(&green, &factory), None);
    assert_eq!(view(&shared).pr_fingerprint(&green, &copy), None);
    assert_eq!(view(&shared).pr_agent(&green, &copy), ImplementingAgent::Absent);
}

#[test]
fn world_view_returns_none_checkouts_when_checkouts_not_fresh() {
    let green = repo("acme/green");
    let snapshot = WorldSnapshot {
        projects: vec![ProjectWorld {
            worktrees: Observed::Skipped,
            checkouts: Observed::Failed(SourceFailure { call: "list checkouts", message: "git failed".to_owned() }),
            ..empty_project(green.clone())
        }],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 200,
    };
    let cfg = DaemonConfig::parse("").expect("default");
    let diff = WorldDiff::default();
    let ledger = LedgerSnapshot::default();
    let overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    assert_eq!(view.active_checkouts(&green), None);
    assert_eq!(view.launch_checkout(&green, &fingerprint("mn-aaaaaa"), "main"), Ok(None));
    assert!(view.busy_branches().is_empty());
}

#[test]
fn status_refreshes_only_what_it_reports_and_a_daemon_pass_refreshes_everything() {
    // Setup
    let all = [
        Resource::BranchCi,
        Resource::OpenIssues,
        Resource::ClosedIssues,
        Resource::OpenPrs,
        Resource::Comments,
        Resource::ClosedPrs,
        Resource::Worktrees,
        Resource::StackedPrs,
        Resource::MergeState,
        Resource::FailedRuns,
        Resource::TriageStatuses,
        Resource::LintReports,
        Resource::PickupIssues,
        Resource::FailingSince,
        Resource::MentionedIssues,
    ];

    // Execute
    let read = |set: ResourceSet| all.into_iter().filter(|resource| set.includes(*resource)).collect::<Vec<_>>();

    // Assert
    assert_eq!(read(ResourceSet::DAEMON_PASS), all);
    assert_eq!(
        read(ResourceSet::STATUS),
        [
            Resource::BranchCi,
            Resource::OpenIssues,
            Resource::OpenPrs,
            Resource::Worktrees,
            Resource::FailedRuns,
            Resource::PickupIssues,
            Resource::FailingSince,
            Resource::MentionedIssues,
        ]
    );
}

#[test]
fn an_agent_asked_to_stop_is_taken_and_waiting_but_holds_a_slot_only_while_mid_turn() {
    // Setup
    let agents = [("asked-working", "working"), ("asked-resting", "idle"), ("working", "working"), ("resting", "idle")]
        .map(|(address, status)| terminal(address, Path::new("/wt"), status, None));
    let stop_requests = agents[..2].iter().map(|agent| StopRequest::of(agent, 100)).collect();
    let ledger = LedgerSnapshot { stop_requests, ..LedgerSnapshot::default() };
    let config = DaemonConfig::parse("").expect("config");
    let snapshot =
        WorldSnapshot { projects: Vec::new(), terminals: agents.to_vec(), current_hour: 14, now_epoch_secs: 200 };
    let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
    let view = WorldView { config: &config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    // Execute
    let read =
        agents.each_ref().map(|agent| (view.is_terminal_busy(agent), view.holds_slot(agent), view.is_waiting(agent)));

    // Assert
    assert_eq!(read, [(true, true, true), (true, false, true), (true, true, false), (false, false, false)]);
}

/// Two archons, of which only `herald` may change `acme/green`.
const TWO_ARCHONS: &str = "[projects.\"acme/green\"]\npath = \"/green\"\n[projects.\"acme/blue\"]\npath = \"/blue\"\n\
                           [archons.herald]\nimplement_in = [\"acme/green\"]\n\
                           [archons.scribe]\nimplement_in = [\"acme/blue\"]\n";

fn owned_by(archon: &str, slug: &str, branch: &str) -> ArchonWorktree {
    ArchonWorktree {
        repo: repo(slug),
        branch: branch.to_owned(),
        archon: archon.to_owned(),
        path: PathBuf::from("/archons").join(archon).join("worktrees/fix"),
        fingerprint: fingerprint("fix-aaaaaa"),
    }
}

/// Reads the pass over `acme/green` with `open_prs` and the archons of [`TWO_ARCHONS`].
fn view_green<T>(
    open_prs: Vec<OpenPullRequest>,
    ledger: &LedgerSnapshot,
    overlay: &PassOverlay,
    read: impl FnOnce(&WorldView<'_>) -> T,
) -> T {
    let config = DaemonConfig::parse(TWO_ARCHONS).expect("config");
    let snapshot = WorldSnapshot {
        projects: vec![green_world(Observed::Fresh(Vec::new()), open_prs)],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 200,
    };
    read(&WorldView { config: &config, snapshot: &snapshot, diff: &WorldDiff::default(), ledger, overlay })
}

proptest! {
    #[test]
    fn an_archon_owns_a_pull_request_only_from_its_own_branch_in_the_same_repository(
        origin in select(vec![PullRequestOrigin::SameRepository, PullRequestOrigin::Fork]),
        owned_repo in select(vec!["acme/green", "acme/blue"]),
        owned_branch in select(vec!["herald/fix", "herald/other"]),
    ) {
        // Setup
        let pr = OpenPullRequest { origin, ..passed_pr(7, "herald/fix") };
        let owned = owned_by("herald", owned_repo, owned_branch);
        let ledger = LedgerSnapshot { archon_worktrees: vec![owned.clone()], ..LedgerSnapshot::default() };

        // Execute
        let owner = view_green(vec![pr.clone()], &ledger, &PassOverlay::default(), |view| {
            view.archon_worktree_of(&repo("acme/green"), &pr).cloned()
        });

        // Assert
        let is_own = (origin, owned_repo, owned_branch)
            == (PullRequestOrigin::SameRepository, "acme/green", "herald/fix");
        prop_assert_eq!(owner, is_own.then_some(owned));
    }

    #[test]
    fn an_archon_is_busy_while_the_pull_request_on_its_branch_has_mail_from_this_pass_or_an_earlier_one(
        mailed_before in select(vec![None, Some(7), Some(8), Some(9)]),
        mailed_now in select(vec![None, Some(7), Some(8), Some(9)]),
    ) {
        // Setup: number 8 is on another branch, and number 9 comes from a fork whose branch has the same name.
        let forked = OpenPullRequest { origin: PullRequestOrigin::Fork, ..passed_pr(9, "herald/fix") };
        let open_prs = vec![passed_pr(7, "herald/fix"), passed_pr(8, "herald/other"), forked];
        let owned = owned_by("herald", "acme/green", "herald/fix");
        let ledger = LedgerSnapshot {
            archon_worktrees: vec![owned.clone()],
            mailed_pull_requests: mailed_before.map(|number| (repo("acme/green"), number)).into_iter().collect(),
            ..LedgerSnapshot::default()
        };
        let mut overlay = PassOverlay::default();
        if let Some(number) = mailed_now {
            overlay.mail_pull_request(&repo("acme/green"), number);
        }

        // Execute
        let is_busy = view_green(open_prs, &ledger, &overlay, |view| {
            match view.fingerprinted_agent(&owned.fingerprint) {
                ImplementingAgent::Busy => Ok(true),
                ImplementingAgent::Archon(_) => Ok(false),
                other @ (ImplementingAgent::Ready(_)
                | ImplementingAgent::Errored(_)
                | ImplementingAgent::BarredArchon(_)
                | ImplementingAgent::Stalled(_)
                | ImplementingAgent::Absent) => Err(format!("{other:?}")),
            }
        });

        // Assert
        prop_assert_eq!(is_busy, Ok([mailed_before, mailed_now].contains(&Some(7))));
    }
}

#[test]
fn an_archon_that_may_not_change_the_project_is_barred_although_another_archon_may() {
    for (archon, may_change) in [("herald", true), ("scribe", false), ("gone", false)] {
        // Setup
        let owned = owned_by(archon, "acme/green", "fix");
        let ledger = LedgerSnapshot { archon_worktrees: vec![owned.clone()], ..LedgerSnapshot::default() };

        // Execute / Assert
        view_green(vec![passed_pr(7, "fix")], &ledger, &PassOverlay::default(), |view| {
            let expected =
                if may_change { ImplementingAgent::Archon(&owned) } else { ImplementingAgent::BarredArchon(&owned) };
            assert_eq!(view.fingerprinted_agent(&owned.fingerprint), expected, "{archon}");
        });
    }
}

#[test]
fn a_harness_that_did_not_start_an_agent_is_out_for_new_agents_only_and_does_not_cool_down() {
    // Setup
    let mut overlay = PassOverlay::default();

    // Execute
    overlay.fail_start("claude");

    // Assert
    assert_eq!(overlay.harnesses_not_starting.iter().collect::<Vec<_>>(), ["claude"]);
    assert!(overlay.harnesses_not_resuming.is_empty());
    assert!(overlay.cooling_harnesses.is_empty());
}
