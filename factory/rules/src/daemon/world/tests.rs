use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::{
    AgentStatusChange, CiBaseline, FINGERPRINT_LABEL, HARNESS_LABEL, ISSUE_LABEL, LabelChange, LabelSubject,
    LedgerSnapshot, Observed, PULL_REQUEST_LABEL, PassOverlay, PrHeadMoved, PrOpened, ProjectWorld, REPO_LABEL,
    STAGE_LABEL, SourceFailure, WorktreeState, WorldDiff, WorldSnapshot, WorldView, watched_state,
};
use crate::config::{AutoMergeMode, TrackerKind};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::{DaemonConfig, QueuedIssue, Stage, WaitReason};
use crate::daemon_log::ClosedTerminal;
use crate::fingerprint::Fingerprint;
use crate::labels::Priority;
use crate::ports::{
    AgentLaunchSpec, AgentWork, Checkout, CiFailure, CiSummary, ClosedPullRequest, HeadCi, IssueId, LabelActor,
    LabelChangeKind, ManagedWorktree, Mergeability, ObservedPr, OpenPullRequest, ProjectMirrorState,
    PullRequestBranchState, RepoId, StatusVerdict, TerminalActivity, TerminalInfo, WatchedState,
};

fn repo(slug: &str) -> RepoId {
    RepoId::parse(slug).expect("repo")
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn queued(number: u64, labels: &[&str], label_actors: Vec<LabelActor>) -> QueuedIssue {
    QueuedIssue {
        repo: repo("acme/green"),
        issue_id: IssueId::GitHub(number),
        stage: Stage::Triage,
        title: "Work".to_owned(),
        priority: Priority::Unset,
        issue_type: None,
        labels: strings(labels),
        created_at: "2026-12-07T00:00:00Z".to_owned(),
        branch_hint: None,
        open_blockers: Vec::new(),
        stage_actor: None,
        previous_stage: None,
        label_actors,
    }
}

fn open_pr(number: u64, labels: &[&str]) -> OpenPullRequest {
    OpenPullRequest {
        number,
        approval: crate::ports::Approval::None,
        title: "Work".to_owned(),
        head_sha: "sha".to_owned(),
        head_ref: format!("egregore/issue-{number}"),
        base_ref: "main".to_owned(),
        labels: strings(labels),
        ci: HeadCi::Passed,
        review_triage: None,
        body: String::new(),
        label_actors: Vec::new(),
        mergeable: Mergeability::Unknown,
        unresolved_threads: false,
    }
}

fn green_world(issues: Observed<Vec<QueuedIssue>>, open_prs: Vec<OpenPullRequest>) -> ProjectWorld {
    ProjectWorld {
        repo: repo("acme/green"),
        spec_enabled: false,
        spec_review_minutes: crate::config::DEFAULT_SPEC_REVIEW_MINUTES,
        ci: crate::config::CiConfig::default(),
        triage_on_fail: crate::config::TriageOnFail::default(),
        default_branch: "main".to_owned(),
        forge: crate::config::ForgeKind::GitHub,
        tracker: TrackerKind::GitHub,
        maintainer: "acme".to_owned(),
        default_branch_failure: Observed::Fresh(None),
        issues,
        closed_issues: Observed::Fresh(Vec::new()),
        open_prs: Observed::Fresh(open_prs),
        closed_prs: Observed::Fresh(Vec::new()),
        worktrees: Observed::Fresh(Vec::new()),
        checkouts: Observed::Fresh(Vec::new()),
        comments: Observed::Fresh(Vec::new()),
        stacked_prs: Observed::Skipped,
        auto_merge: AutoMergeMode::Off,
        merge_state: Observed::Skipped,
        failed_runs: Observed::Skipped,
        triage_statuses: Observed::Skipped,
    }
}

fn agent(address: &str, slug: &str, state: &str) -> TerminalInfo {
    TerminalInfo {
        address: address.to_owned(),
        name: None,
        cwd: PathBuf::from("/work"),
        status_state: state.to_owned(),
        labels: BTreeMap::from([
            (HARNESS_LABEL.to_owned(), "claude".to_owned()),
            (REPO_LABEL.to_owned(), slug.to_owned()),
            (STAGE_LABEL.to_owned(), "implement".to_owned()),
            (ISSUE_LABEL.to_owned(), "#11".to_owned()),
        ]),
        activity: TerminalActivity { status_message: Some("overloaded".to_owned()), ..TerminalActivity::default() },
    }
}

fn diff_since(
    watched: Option<WatchedState>,
    project: ProjectWorld,
    terminals: Vec<TerminalInfo>,
) -> super::ProjectDiff {
    let previous =
        BTreeMap::from([(project.repo.clone(), ProjectMirrorState { watched, ..ProjectMirrorState::default() })]);
    let snapshot = WorldSnapshot { projects: vec![project], terminals, current_hour: 14, now_epoch_secs: 200 };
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
        Vec::new(),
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
        agent_states: BTreeMap::new(),
    };
    let world = green_world(
        Observed::Fresh(vec![queued(13, &["egregore:triage"], Vec::new())]),
        vec![open_pr(9, &["egregore:bypass"]), open_pr(10, &["egregore:bypass"])],
    );

    let diff = diff_since(Some(watched), world, Vec::new());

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
fn no_baseline_or_a_failed_issue_listing_reports_no_label_or_agent_changes() {
    let issues = || Observed::Fresh(vec![queued(12, &["egregore:triage"], Vec::new())]);
    let failed = Observed::Failed(SourceFailure { call: "list open issues", message: "502".to_owned() });
    let idle = || vec![agent("t7", "acme/green", "idle")];

    let unwatched = diff_since(None, green_world(issues(), vec![open_pr(9, &["x"])]), idle());
    let after_failure = diff_since(Some(watching_issue_12(&["p2"])), green_world(failed, Vec::new()), idle());

    assert!(unwatched.label_changes.is_empty(), "{:?}", unwatched.label_changes);
    assert!(unwatched.unlisted_issues.is_empty());
    assert!(unwatched.agent_changes.is_empty());
    assert!(after_failure.label_changes.is_empty(), "{:?}", after_failure.label_changes);
    assert!(after_failure.unlisted_issues.is_empty());
}

#[test]
fn an_agent_that_goes_idle_done_or_into_error_is_reported_and_other_moves_are_not() {
    let watched = WatchedState {
        agent_states: [
            ("t1", "working"),
            ("t2", "working"),
            ("t3", "working"),
            ("t4", "idle"),
            ("t5", "idle"),
            ("t7", "working"),
        ]
        .into_iter()
        .map(|(address, state)| (address.to_owned(), state.to_owned()))
        .collect(),
        ..WatchedState::default()
    };
    let terminals = vec![
        agent("t1", "acme/green", "idle"),
        agent("t2", "acme/green", "error"),
        agent("t3", "acme/green", "done"),
        agent("t4", "acme/green", "idle"),
        agent("t5", "acme/green", "working"),
        agent("t6", "acme/green", "idle"),
        agent("t7", "acme/red", "idle"),
    ];

    let diff = diff_since(Some(watched), green_world(Observed::Fresh(Vec::new()), Vec::new()), terminals);

    let reported: Vec<(&str, &str)> =
        diff.agent_changes.iter().map(|c| (c.address.as_str(), c.state.as_str())).collect();
    assert_eq!(reported, [("t1", "idle"), ("t2", "error"), ("t3", "done")]);
    assert_eq!(
        diff.agent_changes[1],
        AgentStatusChange {
            address: "t2".to_owned(),
            stage: Some("implement".to_owned()),
            work: Some("#11".to_owned()),
            state: "error".to_owned(),
            message: Some("overloaded".to_owned()),
        }
    );
}

#[test]
fn the_saved_baseline_keeps_earlier_issue_labels_when_the_listing_failed_and_only_this_repos_agents() {
    let previous = watching_issue_12(&["egregore:triage"]);
    let failed = Observed::Failed(SourceFailure { call: "list open issues", message: "502".to_owned() });
    let terminals = [agent("t1", "acme/green", "working"), agent("t2", "acme/red", "idle")];

    let after_failure =
        watched_state(Some(&previous), &green_world(failed.clone(), vec![open_pr(9, &["x"])]), terminals.iter())
            .expect("a baseline carries forward");
    let fresh = watched_state(Some(&previous), &green_world(Observed::Fresh(Vec::new()), Vec::new()), terminals.iter())
        .expect("a fresh listing makes a baseline");
    let first_after_failure = watched_state(None, &green_world(failed, Vec::new()), terminals.iter());

    assert_eq!(after_failure.issue_labels, previous.issue_labels);
    assert_eq!(after_failure.pr_labels, BTreeMap::from([(9, strings(&["x"]))]));
    assert_eq!(after_failure.agent_states, BTreeMap::from([("t1".to_owned(), "working".to_owned())]));
    assert!(fresh.issue_labels.is_empty());
    assert_eq!(first_after_failure, None, "the first baseline waits for a fresh listing");
}

#[test]
fn world_diff_detects_ci_triage_and_closed_pr_transitions() {
    let green = repo("acme/green");
    let previous = BTreeMap::from([(
        green.clone(),
        ProjectMirrorState {
            comments_cursor: Some(100),
            closed_prs_cursor: Some(100),
            observed_prs: vec![ObservedPr {
                number: 7,
                head_sha: "sha-1".to_owned(),
                head_ref: "feat/x".to_owned(),
                base_ref: "main".to_owned(),
                ci: CiSummary::Passed,
                review_triage: Some(StatusVerdict {
                    state: "pending".to_owned(),
                    description: "Wait".to_owned(),
                    creator: Some("github-actions[bot]".to_owned()),
                }),
            }],
            watched: None,
        },
    )]);

    let snapshot = WorldSnapshot {
        projects: vec![ProjectWorld {
            auto_merge: AutoMergeMode::Off,
            merge_state: Observed::Skipped,
            failed_runs: Observed::Skipped,
            triage_statuses: Observed::Skipped,
            repo: green.clone(),
            maintainer: green.owner.clone(),
            spec_enabled: false,
            spec_review_minutes: crate::config::DEFAULT_SPEC_REVIEW_MINUTES,
            ci: crate::config::CiConfig::default(),
            triage_on_fail: crate::config::TriageOnFail::default(),
            default_branch: "main".to_owned(),
            stacked_prs: Observed::Skipped,
            forge: crate::config::ForgeKind::GitHub,
            tracker: TrackerKind::GitHub,
            default_branch_failure: Observed::Fresh(None),
            issues: Observed::Fresh(Vec::new()),
            closed_issues: Observed::Fresh(Vec::new()),
            open_prs: Observed::Fresh(vec![OpenPullRequest {
                mergeable: Mergeability::Unknown,
                unresolved_threads: false,
                number: 7,
                approval: crate::ports::Approval::None,
                title: "Add feature".to_owned(),
                head_sha: "sha-1".to_owned(),
                head_ref: "feat/x".to_owned(),
                base_ref: "main".to_owned(),
                labels: Vec::new(),
                ci: HeadCi::Failed(CiFailure {
                    workflow_name: "CI".to_owned(),
                    run_url: "https://ci.example/9".to_owned(),
                    run_id: None,
                    failed_at_epoch_secs: 150,
                    has_newer_run: false,
                }),
                review_triage: Some(StatusVerdict {
                    state: "success".to_owned(),
                    description: "Pass".to_owned(),
                    creator: Some("github-actions[bot]".to_owned()),
                }),
                body: String::new(),
                label_actors: Vec::new(),
            }]),
            closed_prs: Observed::Fresh(vec![ClosedPullRequest {
                number: 5,
                head_ref: "feat/old".to_owned(),
                base_ref: "main".to_owned(),
                labels: Vec::new(),
                merged: true,
                closed_at_epoch_secs: 180,
                body: String::new(),
            }]),
            worktrees: Observed::Fresh(Vec::new()),
            comments: Observed::Fresh(Vec::new()),
            checkouts: Observed::Fresh(Vec::new()),
        }],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 200,
    };

    let diff = WorldDiff::compute(&previous, &snapshot);
    assert_eq!(diff.projects.len(), 1);
    let project = &diff.projects[0];
    assert_eq!(project.closed_prs.len(), 1);
    assert_eq!(project.ci_changed.len(), 1);
    assert_eq!(project.ci_changed[0].previous, CiBaseline::Head(CiSummary::Passed));
    assert_eq!(project.triage_changed.len(), 1);
    assert_eq!(project.triage_changed[0].current.as_ref().map(|v| v.state.as_str()), Some("success"));
}

fn observed_pr(number: u64, head_sha: &str, ci: CiSummary) -> ObservedPr {
    ObservedPr {
        number,
        head_sha: head_sha.to_owned(),
        head_ref: format!("egregore/issue-{number}"),
        base_ref: "main".to_owned(),
        ci,
        review_triage: None,
    }
}

fn pr_at(number: u64, head_sha: &str) -> OpenPullRequest {
    OpenPullRequest { head_sha: head_sha.to_owned(), ..open_pr(number, &[]) }
}

fn mirror_with(observed: Vec<ObservedPr>, watched: Option<WatchedState>) -> ProjectMirrorState {
    ProjectMirrorState { observed_prs: observed, watched, ..ProjectMirrorState::default() }
}

fn diff_against(previous: ProjectMirrorState, open_prs: Vec<OpenPullRequest>) -> super::ProjectDiff {
    let world = green_world(Observed::Fresh(Vec::new()), open_prs);
    let previous = BTreeMap::from([(world.repo.clone(), previous)]);
    let snapshot =
        WorldSnapshot { projects: vec![world], terminals: Vec::new(), current_hour: 14, now_epoch_secs: 200 };
    WorldDiff::compute(&previous, &snapshot).projects.remove(0)
}

#[test]
fn a_pull_request_missing_from_the_watched_baseline_is_opened_with_the_issue_its_branch_names() {
    let watched = WatchedState { pr_labels: BTreeMap::from([(9, Vec::new())]), ..WatchedState::default() };

    let diff = diff_against(mirror_with(Vec::new(), Some(watched)), vec![pr_at(9, "aaaaaaa1"), pr_at(148, "1a2b3c4d")]);

    assert_eq!(
        diff.opened_prs,
        [PrOpened {
            pr_number: 148,
            head_ref: "egregore/issue-148".to_owned(),
            head_sha: "1a2b3c4d".to_owned(),
            issue: Some(148),
        }]
    );
}

#[test]
fn an_opened_pull_request_whose_branch_and_body_name_no_issue_closes_none() {
    let mut pr = pr_at(5, "1a2b3c4d");
    pr.head_ref = "scratch".to_owned();

    let diff = diff_against(mirror_with(Vec::new(), Some(WatchedState::default())), vec![pr]);

    assert_eq!(diff.opened_prs.len(), 1);
    assert_eq!(diff.opened_prs[0].issue, None);
}

#[test]
fn a_moved_head_with_passing_ci_on_both_heads_logs_the_move_and_a_ci_change_with_no_earlier_state() {
    let previous = mirror_with(vec![observed_pr(167, "7d1f6e0aa", CiSummary::Passed)], None);

    let diff = diff_against(previous, vec![pr_at(167, "b8c019eaa")]);

    assert_eq!(
        diff.moved_heads,
        [PrHeadMoved { pr_number: 167, from: "7d1f6e0aa".to_owned(), to: "b8c019eaa".to_owned() }]
    );
    assert_eq!(diff.ci_changed.len(), 1);
    assert_eq!(diff.ci_changed[0].previous, CiBaseline::OtherHead);
}

#[test]
fn an_unmoved_head_with_unchanged_ci_reports_neither_a_move_nor_a_ci_change() {
    let previous = mirror_with(vec![observed_pr(167, "7d1f6e0aa", CiSummary::Passed)], None);

    let diff = diff_against(previous, vec![pr_at(167, "7d1f6e0aa")]);

    assert!(diff.moved_heads.is_empty());
    assert!(diff.ci_changed.is_empty());
}

#[test]
fn the_first_pass_with_no_baseline_logs_no_opened_or_moved_pull_request() {
    let diff = diff_against(ProjectMirrorState::default(), vec![pr_at(168, "1a2b3c4d")]);

    assert!(diff.opened_prs.is_empty());
    assert!(diff.moved_heads.is_empty());
    assert_eq!(diff.ci_changed[0].previous, CiBaseline::Unseen);
}

#[test]
fn world_view_applies_overlay_deltas_without_mutating_snapshot() {
    let green = repo("acme/green");
    let wt_path = PathBuf::from("/work/wt-1");
    let snapshot = WorldSnapshot {
        projects: vec![ProjectWorld {
            auto_merge: AutoMergeMode::Off,
            merge_state: Observed::Skipped,
            failed_runs: Observed::Skipped,
            triage_statuses: Observed::Skipped,
            repo: green.clone(),
            maintainer: green.owner.clone(),
            spec_enabled: false,
            spec_review_minutes: crate::config::DEFAULT_SPEC_REVIEW_MINUTES,
            ci: crate::config::CiConfig::default(),
            triage_on_fail: crate::config::TriageOnFail::default(),
            default_branch: "main".to_owned(),
            stacked_prs: Observed::Skipped,
            forge: crate::config::ForgeKind::GitHub,
            tracker: TrackerKind::GitHub,
            default_branch_failure: Observed::Fresh(None),
            issues: Observed::Fresh(Vec::new()),
            closed_issues: Observed::Fresh(Vec::new()),
            open_prs: Observed::Fresh(Vec::new()),
            closed_prs: Observed::Fresh(Vec::new()),
            worktrees: Observed::Fresh(vec![WorktreeState {
                worktree: ManagedWorktree {
                    path: wt_path.clone(),
                    branch: "egregore/1".to_owned(),
                    head: "abc".to_owned(),
                    fingerprint: None,
                },
                pull_request: PullRequestBranchState::Open,
                dirty: false,
            }]),
            comments: Observed::Fresh(Vec::new()),
            checkouts: Observed::Fresh(vec![Checkout {
                path: wt_path.clone(),
                branch: "egregore/1".to_owned(),
                head: "abc".to_owned(),
                fingerprint: None,
            }]),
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
    overlay.cool_down("claude");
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
            work: AgentWork::Implement(IssueId::GitHub(9)).to_work_ref(),
            prompt: "go".to_owned(),
            worktree: PathBuf::from("/work/wt-9"),
            branch: "egregore/9".to_owned(),
            cargo_target_dir: None,
            environment: crate::environment::AgentEnvironment::aeon_outside_projects(
                &crate::environment::AgentsConfig::new(),
            )
            .to_environment_bundle(),
            fingerprint: Fingerprint::parse("tst-abc123").expect("fingerprint"),
        },
        "t2".to_owned(),
    );

    let cfg = DaemonConfig::parse("").expect("default");
    let diff = WorldDiff::default();
    let ledger = LedgerSnapshot::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    assert!(view.is_worktree_removed(&green, &wt_path));
    assert!(view.is_harness_cooling("claude"));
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
            work: AgentWork::Repair { pr_number: 47 }.to_work_ref(),
            prompt: "repair".to_owned(),
            worktree: PathBuf::from("/work/pr-47"),
            branch: "fix/ci".to_owned(),
            cargo_target_dir: None,
            environment: crate::environment::AgentEnvironment::aeon_outside_projects(
                &crate::environment::AgentsConfig::new(),
            )
            .to_environment_bundle(),
            fingerprint: Fingerprint::parse("tst-abc123").expect("fingerprint"),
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
            auto_merge: AutoMergeMode::Off,
            merge_state: Observed::Skipped,
            failed_runs: Observed::Skipped,
            triage_statuses: Observed::Skipped,
            repo: repo("acme/green"),
            maintainer: "acme".to_owned(),
            spec_enabled: false,
            spec_review_minutes: crate::config::DEFAULT_SPEC_REVIEW_MINUTES,
            ci: crate::config::CiConfig::default(),
            triage_on_fail: crate::config::TriageOnFail::default(),
            default_branch: "main".to_owned(),
            stacked_prs: Observed::Skipped,
            forge: crate::config::ForgeKind::GitHub,
            tracker: TrackerKind::GitHub,
            default_branch_failure: Observed::Fresh(None),
            issues: Observed::Fresh(Vec::new()),
            closed_issues: Observed::Fresh(Vec::new()),
            open_prs: Observed::Fresh(Vec::new()),
            closed_prs: Observed::Fresh(Vec::new()),
            worktrees: Observed::Fresh(Vec::new()),
            comments: Observed::Fresh(Vec::new()),
            checkouts: Observed::Fresh(vec![main, worktree]),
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
        number: 3,
        approval: crate::ports::Approval::None,
        title: "Fix".to_owned(),
        head_sha: "sha".to_owned(),
        head_ref: "egregore/7".to_owned(),
        base_ref: "main".to_owned(),
        labels: Vec::new(),
        ci: crate::ports::HeadCi::Passed,
        review_triage: None,
        body: body.to_owned(),
        label_actors: Vec::new(),
        mergeable: crate::ports::Mergeability::Clean,
        unresolved_threads: false,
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
        matches!(launch(&fingerprint("thr-bbbbbb"), "egregore/7"), Err(WaitReason::CheckedOutElsewhere { .. })),
        "a checkout carrying other work takes no agent for this one"
    );
    assert!(matches!(
        launch(&fingerprint("wrk-aaaaaa"), "hand-branch"),
        Err(WaitReason::CheckedOutElsewhere { branch, .. }) if branch == "hand-branch"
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
            auto_merge: AutoMergeMode::Off,
            merge_state: Observed::Skipped,
            failed_runs: Observed::Skipped,
            triage_statuses: Observed::Skipped,
            repo: green.clone(),
            maintainer: green.owner.clone(),
            spec_enabled: false,
            spec_review_minutes: crate::config::DEFAULT_SPEC_REVIEW_MINUTES,
            ci: crate::config::CiConfig::default(),
            triage_on_fail: crate::config::TriageOnFail::default(),
            default_branch: "main".to_owned(),
            stacked_prs: Observed::Skipped,
            forge: crate::config::ForgeKind::GitHub,
            tracker: TrackerKind::GitHub,
            default_branch_failure: Observed::Fresh(None),
            issues: Observed::Fresh(Vec::new()),
            closed_issues: Observed::Fresh(Vec::new()),
            open_prs: Observed::Fresh(Vec::new()),
            closed_prs: Observed::Fresh(Vec::new()),
            worktrees: Observed::Skipped,
            comments: Observed::Fresh(Vec::new()),
            checkouts: Observed::Failed(SourceFailure { call: "list checkouts", message: "git failed".to_owned() }),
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
