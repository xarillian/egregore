use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;
use std::path::PathBuf;

use crate::aeon::{AEON_ROLE_LABEL, AEON_ROLE_VALUE, AEON_TERMINAL_NAME};
use crate::config::ReviewRuns;
use crate::config::{AutoMergeMode, CiConfig, ForgeKind, SpecApproval, TrackerKind, TriageOnFail};
use crate::daemon::effect::{
    CONTINUE_MESSAGE, Effect, EffectKey, EffectKind, Intent, LaunchIntent, MessagePurpose, PullRequestEvent, StageMove,
    WithdrawalCause,
};
use crate::daemon::issue_triage::IssueTriage;
use crate::daemon::repair_fingerprint::RepairFingerprint;
use crate::daemon::roles::Role;
use crate::daemon::work_state::{Condition, Repair as WaitRepair, WorkState, state_of, work_states};
use crate::daemon::world::{
    FINGERPRINT_LABEL, FailedJudgement, HARNESS_LABEL, ISSUE_LABEL, LedgerSnapshot, LintRequirement, MergeState,
    Observed, PassOverlay, ProjectWorld, REPO_LABEL, STAGE_LABEL, SourceFailure, StackedPullRequest, SubmittedSpec,
    WorktreeState, WorldDiff, WorldSnapshot, WorldView,
};
use crate::daemon::world::{HeadReview, HoldRelease};
use crate::daemon::{DaemonConfig, FailedLints, QueuedIssue, Stage, select_next_dispatch};
use crate::daemon_log::{CleanupReason, ClosedTerminal};
use crate::labels::{EgregoreLabel, LabelNames, Priority};
use crate::ports::Mergeability;
use crate::ports::{
    AnswerFrom, Approval, BranchPullRequest, BranchPullRequestState, Checkout, CiFailure, ClosedIssue,
    ClosedPullRequest, CommitStatus, HeadCi, HeldMessage, IssueId, Letter, MergeBasis, OpenIssueQuestion,
    OpenPullRequest, PullRequestBranchState, PullRequestOrigin, RepoId, SpecOnBoard, SpecReview, SpecRuling,
    SpecVerdict, StatusSource, StatusVerdict, StopRequest, TerminalActivity, TerminalInfo,
};

use super::{
    BoardMailDelivery, CiRepair, ClaimRelease, DEFAULT_RECONCILERS, Dispatch, IssueQuestions, IssueReturn, LintHolds,
    MissingClaims, Reconciler, ResumeStopped, ReviewJudgement, SpecHandover, StackedPullRequests, StageGuard,
    TriageDispatch, WaitingRepair, WorktreeCleanup, delayed_ci_failures, forecast_dispatch, waiting_repairs,
};
use crate::daemon::merge_queue::MergeQueue;
use crate::daemon::slots::{HoldReason, SkippedEntry, SlotUse, Slots};
use crate::daemon::world::testing::{ci_verdict, empty_project, fingerprint_factory_work, passed_pr};
use crate::fingerprint::Fingerprint;

fn repo(slug: &str) -> RepoId {
    RepoId::parse(slug).expect("repo")
}

fn fingerprint(raw: &str) -> Fingerprint {
    Fingerprint::parse(raw).expect("fingerprint")
}

fn base_config() -> DaemonConfig {
    DaemonConfig::parse(
        r#"

[harnesses.claude]
daytime_slots = 1
nighttime_slots = 1
default_model = "sonnet"
default_effort = "high"

[harnesses.antigravity]
daytime_slots = 1
nighttime_slots = 1
default_model = "gemini"
default_effort = "high"
"#,
    )
    .expect("config")
}

#[derive(Clone, Copy)]
enum TreeState {
    Clean,
    Dirty,
}

fn worktree_state(name: &str, pull_request: PullRequestBranchState, tree: TreeState) -> WorktreeState {
    WorktreeState {
        worktree: Checkout {
            path: PathBuf::from(format!("/wt/{name}")),
            branch: format!("egregore/{name}"),
            head: format!("head-{name}"),
            fingerprint: None,
        },
        pull_request,
        dirty: matches!(tree, TreeState::Dirty),
    }
}

#[test]
fn worktree_cleanup_reconciles_only_clean_finished_factory_worktrees() {
    let green = repo("acme/green");
    let snapshot = WorldSnapshot {
        projects: vec![ProjectWorld {
            worktrees: Observed::Fresh(vec![
                worktree_state("merged", PullRequestBranchState::Merged, TreeState::Clean),
                worktree_state("dirty", PullRequestBranchState::Closed, TreeState::Dirty),
                worktree_state("open", PullRequestBranchState::Open, TreeState::Clean),
                worktree_state("human", PullRequestBranchState::Closed, TreeState::Clean),
            ]),
            ..empty_project(green.clone())
        }],
        terminals: vec![
            TerminalInfo {
                address: "t-agent".to_owned(),
                name: Some("agent".to_owned()),
                cwd: PathBuf::from("/wt/merged"),
                status_state: "done".to_owned(),
                labels: BTreeMap::from([
                    (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                    (STAGE_LABEL.to_owned(), "implement".to_owned()),
                ]),
                activity: TerminalActivity::default(),
            },
            TerminalInfo {
                address: "t-human".to_owned(),
                name: Some("shell".to_owned()),
                cwd: PathBuf::from("/wt/human"),
                status_state: "idle".to_owned(),
                labels: BTreeMap::new(),
                activity: TerminalActivity::default(),
            },
        ],
        current_hour: 14,
        now_epoch_secs: 1_000,
    };

    let cfg = base_config();
    let diff = WorldDiff::default();
    let ledger = LedgerSnapshot::default();
    let overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    let intents = WorktreeCleanup.reconcile(&view);
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].repo, green);
    assert_eq!(
        intents[0].effect,
        Effect::RemoveWorktree {
            worktree: Checkout {
                path: PathBuf::from("/wt/merged"),
                branch: "egregore/merged".to_owned(),
                head: "head-merged".to_owned(),
                fingerprint: None,
            },
            reason: CleanupReason::PullRequestMerged,
            terminals: vec![ClosedTerminal {
                address: "t-agent".to_owned(),
                sigil: Some("agent".to_owned()),
                stage: Some("implement".to_owned()),
            }],
        }
    );
}

fn labelled_issue(issue_id: IssueId, labels: &[EgregoreLabel]) -> QueuedIssue {
    let labels: Vec<String> = labels.iter().map(|label| label.name().to_owned()).collect();
    QueuedIssue {
        repo: repo("acme/app"),
        issue_id,
        stage: Stage::from_labels(labels.iter().map(String::as_str)).expect("stage label"),
        title: "Returned work".to_owned(),
        priority: Priority::Position(1),
        issue_type: None,
        labels,
        created_at: "2026-12-07T00:00:00Z".to_owned(),
        branch_hint: None,
        open_blockers: Vec::new(),
        stage_actor: None,
        previous_stage: None,
        label_actors: Vec::new(),
    }
}

fn unmerged_close(number: u64, body: &str, head_ref: &str) -> ClosedPullRequest {
    ClosedPullRequest {
        number,
        title: "Add the flag".to_owned(),
        url: String::new(),
        head_ref: head_ref.to_owned(),
        base_ref: "main".to_owned(),
        labels: Vec::new(),
        merged: false,
        closed_at_epoch_secs: 900,
        body: body.to_owned(),
    }
}

fn reopened(number: u64, body: &str) -> OpenPullRequest {
    OpenPullRequest { body: body.to_owned(), ..open_pr(number, "feature", "main") }
}

struct ReturnWorld {
    snapshot: WorldSnapshot,
    ledger: LedgerSnapshot,
    overlay: PassOverlay,
}

impl ReturnWorld {
    fn new(issues: Vec<QueuedIssue>, closed_prs: Vec<ClosedPullRequest>, open_prs: Vec<OpenPullRequest>) -> Self {
        let mut project = project_with(repo("acme/app"), open_prs, Observed::Fresh(Vec::new()));
        project.tracker = TrackerKind::GitLab;
        project.issues = Observed::Fresh(issues);
        project.closed_prs = Observed::Fresh(closed_prs);
        let snapshot =
            WorldSnapshot { projects: vec![project], terminals: Vec::new(), current_hour: 14, now_epoch_secs: 1_000 };
        Self { snapshot, ledger: LedgerSnapshot::default(), overlay: PassOverlay::default() }
    }

    fn on_github(mut self) -> Self {
        self.snapshot.projects[0].tracker = TrackerKind::GitHub;
        self
    }

    fn returned_before(mut self, pr_number: u64, returns: u64) -> Self {
        self.ledger.returns.insert((repo("acme/app"), pr_number), returns);
        self
    }

    fn reconcile(&self) -> Vec<Intent> {
        let (cfg, diff) = (base_config(), WorldDiff::default());
        let view = WorldView {
            config: &cfg,
            snapshot: &self.snapshot,
            diff: &diff,
            ledger: &self.ledger,
            overlay: &self.overlay,
        };
        IssueReturn.reconcile(&view)
    }
}

fn stage_moves(intents: &[Intent]) -> Vec<&StageMove> {
    intents
        .iter()
        .map(|intent| {
            let Effect::MoveIssueStage(moved) = &intent.effect else {
                panic!("expected a stage move, got {:?}", intent.effect);
            };
            moved
        })
        .collect()
}

fn github_issue(number: u64, stage: Stage) -> QueuedIssue {
    QueuedIssue { stage, ..labelled_issue(IssueId::GitHub(number), &[EgregoreLabel::Triage]) }
}

#[test]
fn a_question_is_checked_while_its_issue_waits_for_triage_and_withdrawn_once_the_issue_left_it() {
    // Setup
    let app = repo("acme/app");
    let issues =
        vec![github_issue(4, Stage::Triage), github_issue(5, Stage::Triage), github_issue(6, Stage::UnderSpecified)];
    let project = ProjectWorld { issues: Observed::Fresh(issues), ..empty_project(app.clone()) };
    let snapshot =
        WorldSnapshot { projects: vec![project], terminals: Vec::new(), current_hour: 14, now_epoch_secs: 1_000 };
    let about = |thread: &str, repo: &str, issue: &str| OpenIssueQuestion {
        thread: thread.to_owned(),
        repo: repo.to_owned(),
        issue: issue.to_owned(),
    };
    let ledger = LedgerSnapshot {
        issue_questions: vec![
            about("thr-waits", "acme/app", "#5"),
            about("thr-moved", "acme/app", "#6"),
            about("thr-unlisted", "acme/app", "#7"),
            about("thr-elsewhere", "acme/other", "#5"),
        ],
        ..LedgerSnapshot::default()
    };
    let (config, diff, overlay) = (base_config(), WorldDiff::default(), PassOverlay::default());
    let view = WorldView { config: &config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    // Execute
    let effects: Vec<Effect> = IssueQuestions.reconcile(&view).into_iter().map(|intent| intent.effect).collect();

    // Assert
    let withdrawn = |thread: &str| Effect::WithdrawIssueQuestion { thread: thread.to_owned() };
    let checked = Effect::RecheckIssueQuestion { issue_id: IssueId::GitHub(5), thread: "thr-waits".to_owned() };
    assert_eq!(effects, [checked, withdrawn("thr-moved"), withdrawn("thr-unlisted")]);
}

/// Returns the threads that a pass over `issues` of `acme/app` withdraws, with the cause. #5 has a spec of episode 1 on the
/// board, and the daemon claimed it `claims` times.
fn withdrawn_specs(issues: Observed<Vec<QueuedIssue>>, claims: u64) -> Vec<(String, WithdrawalCause)> {
    let app = repo("acme/app");
    let project = ProjectWorld { issues, ..empty_project(app.clone()) };
    let snapshot =
        WorldSnapshot { projects: vec![project], terminals: Vec::new(), current_hour: 14, now_epoch_secs: 1_000 };
    let on_board = |thread: &str, repo: &str| SpecOnBoard {
        thread: thread.to_owned(),
        repo: repo.to_owned(),
        issue: "#5".to_owned(),
        episode: 1,
    };
    let ledger = LedgerSnapshot {
        specs_on_board: vec![on_board("thr-app", "acme/app"), on_board("thr-elsewhere", "acme/other")],
        claim_episodes: BTreeMap::from([((app, IssueId::GitHub(5)), claims)]),
        ..LedgerSnapshot::default()
    };
    let (config, diff, overlay) = (base_config(), WorldDiff::default(), PassOverlay::default());
    let view = WorldView { config: &config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
    SpecHandover
        .reconcile(&view)
        .into_iter()
        .map(|intent| {
            let Effect::WithdrawSpec { thread, cause } = intent.effect else {
                panic!("expected a withdrawal: {intent:?}")
            };
            (thread, cause)
        })
        .collect()
}

#[test]
fn a_spec_on_the_board_is_withdrawn_once_its_issue_is_not_listed() {
    // Execute
    let withdrawn = withdrawn_specs(Observed::Fresh(vec![github_issue(4, Stage::InProgress)]), 2);

    // Assert
    let unlisted = WithdrawalCause::Unlisted(IssueId::GitHub(5));
    assert_eq!(withdrawn, [("thr-app".to_owned(), unlisted)]);
}

#[test]
fn a_spec_on_the_board_is_withdrawn_once_its_issue_was_claimed_again() {
    // Execute
    let withdrawn = withdrawn_specs(Observed::Fresh(vec![github_issue(5, Stage::InProgress)]), 3);

    // Assert
    assert_eq!(withdrawn, [("thr-app".to_owned(), WithdrawalCause::ClaimedAgain)]);
}

#[test]
fn a_spec_stays_on_the_board_while_its_issue_keeps_its_claim_or_the_pass_did_not_list_the_issues() {
    // Execute
    let claimed = withdrawn_specs(Observed::Fresh(vec![github_issue(5, Stage::InProgress)]), 2);
    let not_listed = withdrawn_specs(Observed::Skipped, 3);

    // Assert
    assert_eq!((claimed, not_listed), (Vec::new(), Vec::new()));
}

#[test]
fn issue_return_moves_an_in_progress_issue_back_to_ready_when_its_pull_request_closes_unmerged() {
    let world = ReturnWorld::new(
        vec![labelled_issue(IssueId::GitLab(53), &[EgregoreLabel::InProgress])],
        vec![unmerged_close(74, "Closes #53", "feature")],
        Vec::new(),
    );

    let intents = world.reconcile();

    assert_eq!(intents.len(), 1);
    let key = intents[0].key.as_ref().expect("key");
    assert_eq!(
        (key.kind, key.subject.as_str(), key.event.as_str()),
        (EffectKind::Return, "acme/app pull request 74", "closed at 900")
    );
    assert_eq!(
        intents[0].effect,
        Effect::MoveIssueStage(StageMove {
            issue_id: IssueId::GitLab(53),
            pr_number: 74,
            cause: PullRequestEvent::ClosedUnmerged,
            to: Stage::Ready,
        })
    );
}

#[test]
fn issue_return_moves_a_forgejo_issue_when_its_pull_request_closes_unmerged() {
    let mut world = ReturnWorld::new(
        vec![labelled_issue(IssueId::Forgejo(53), &[EgregoreLabel::InProgress])],
        vec![unmerged_close(74, "Closes #53", "feature")],
        Vec::new(),
    );
    world.snapshot.projects[0].tracker = TrackerKind::Forgejo;

    let intents = world.reconcile();

    let moved: Vec<&IssueId> = stage_moves(&intents).into_iter().map(|moved| &moved.issue_id).collect();
    assert_eq!(moved, [&IssueId::Forgejo(53)]);
}

#[test]
fn a_github_issue_in_progress_or_in_review_goes_back_to_todo_when_its_pull_request_closes_unmerged() {
    for stage in [Stage::InProgress, Stage::InReview] {
        let world = ReturnWorld::new(
            vec![github_issue(53, stage)],
            vec![unmerged_close(74, "Closes #53", "feature")],
            Vec::new(),
        )
        .on_github();

        let intents = world.reconcile();

        let moves = stage_moves(&intents);
        assert_eq!(moves.len(), 1, "{stage:?}");
        assert_eq!(moves[0].to, Stage::Triage, "{stage:?}");
    }
}

#[test]
fn issue_return_keeps_a_human_stage_label_that_holds_the_issue() {
    for (held, stage) in
        [(EgregoreLabel::Triage, Stage::Triage), (EgregoreLabel::UnderSpecified, Stage::UnderSpecified)]
    {
        let world = ReturnWorld::new(
            vec![labelled_issue(IssueId::GitLab(53), &[held, EgregoreLabel::InProgress])],
            vec![unmerged_close(74, "Closes #53", "feature")],
            Vec::new(),
        );

        let intents = world.reconcile();

        let moves = stage_moves(&intents);
        assert_eq!(moves.len(), 1, "{held:?}");
        assert_eq!(moves[0].to, stage, "{held:?}");
    }
}

#[test]
fn issue_return_links_a_closed_pull_request_through_its_branch_name() {
    let world = ReturnWorld::new(
        vec![labelled_issue(IssueId::GitLab(53), &[EgregoreLabel::InProgress])],
        vec![unmerged_close(74, "", "egregore/issue-53")],
        Vec::new(),
    );

    let intents = world.reconcile();

    let moves = stage_moves(&intents);
    assert_eq!(moves.len(), 1);
    assert_eq!(moves[0].issue_id, IssueId::GitLab(53));
}

#[test]
fn issue_return_leaves_merged_unclaimed_and_linear_issues_alone() {
    let merged = ReturnWorld::new(
        vec![labelled_issue(IssueId::GitHub(53), &[EgregoreLabel::InProgress])],
        vec![ClosedPullRequest { merged: true, ..unmerged_close(74, "Closes #53", "feature") }],
        Vec::new(),
    );
    let unclaimed = ReturnWorld::new(
        vec![labelled_issue(IssueId::GitHub(53), &[EgregoreLabel::Implementation])],
        vec![unmerged_close(74, "Closes #53", "feature")],
        Vec::new(),
    );
    let linear = ReturnWorld::new(
        vec![labelled_issue(IssueId::Linear("OPS-53".to_owned()), &[EgregoreLabel::InProgress])],
        vec![unmerged_close(74, "Closes #53", "egregore/issue-53")],
        Vec::new(),
    );

    assert_eq!(merged.reconcile(), Vec::new());
    assert_eq!(unclaimed.reconcile(), Vec::new());
    assert_eq!(linear.reconcile(), Vec::new());
}

#[test]
fn issue_return_moves_an_issue_once_and_not_at_all_when_another_pull_request_merges_it() {
    let issue = labelled_issue(IssueId::GitLab(53), &[EgregoreLabel::InProgress]);
    let twice_closed = ReturnWorld::new(
        vec![issue.clone()],
        vec![unmerged_close(74, "Closes #53", "feature"), unmerged_close(75, "Fixes #53", "feature-2")],
        Vec::new(),
    );
    let also_merged = ReturnWorld::new(
        vec![issue],
        vec![
            unmerged_close(74, "Closes #53", "feature"),
            ClosedPullRequest { merged: true, ..unmerged_close(75, "Fixes #53", "feature-2") },
        ],
        Vec::new(),
    );

    let moves = twice_closed.reconcile();

    assert_eq!(stage_moves(&moves).iter().map(|m| m.pr_number).collect::<Vec<_>>(), vec![74]);
    assert_eq!(also_merged.reconcile(), Vec::new());
}

#[test]
fn issue_return_reclaims_a_ready_issue_when_its_returned_pull_request_reopens() {
    let world = ReturnWorld::new(
        vec![labelled_issue(IssueId::GitLab(53), &[EgregoreLabel::Implementation])],
        Vec::new(),
        vec![reopened(74, "Closes #53")],
    )
    .returned_before(74, 1);

    let intents = world.reconcile();

    assert_eq!(intents.len(), 1);
    let key = intents[0].key.as_ref().expect("key");
    assert_eq!(
        (key.kind, key.subject.as_str(), key.event.as_str()),
        (EffectKind::Reopen, "acme/app pull request 74", "after return 1")
    );
    assert_eq!(
        intents[0].effect,
        Effect::MoveIssueStage(StageMove {
            issue_id: IssueId::GitLab(53),
            pr_number: 74,
            cause: PullRequestEvent::Reopened,
            to: Stage::InProgress,
        })
    );
}

#[test]
fn a_reopened_pull_request_reclaims_its_returned_github_issue_from_todo() {
    let world = ReturnWorld::new(vec![github_issue(53, Stage::Triage)], Vec::new(), vec![reopened(74, "Closes #53")])
        .on_github()
        .returned_before(74, 1);

    let intents = world.reconcile();

    let moves = stage_moves(&intents);
    assert_eq!(moves.len(), 1, "{intents:?}");
    assert_eq!((moves[0].cause, moves[0].to), (PullRequestEvent::Reopened, Stage::InProgress));
}

#[test]
fn an_open_pull_request_moves_its_in_progress_github_issue_to_review_once() {
    let in_progress =
        ReturnWorld::new(vec![github_issue(53, Stage::InProgress)], Vec::new(), vec![reopened(74, "Closes #53")])
            .on_github();
    let in_review =
        ReturnWorld::new(vec![github_issue(53, Stage::InReview)], Vec::new(), vec![reopened(74, "Closes #53")])
            .on_github();
    let stacked = ReturnWorld::new(
        vec![github_issue(53, Stage::InProgress)],
        Vec::new(),
        vec![reopened(74, "Closes #53"), reopened(75, "Closes #53")],
    )
    .on_github();
    let on_gitlab = ReturnWorld::new(
        vec![labelled_issue(IssueId::GitLab(53), &[EgregoreLabel::InProgress])],
        Vec::new(),
        vec![reopened(74, "Closes #53")],
    );

    let intents = in_progress.reconcile();

    assert_eq!(intents, vec![Intent::review_issue(repo("acme/app"), IssueId::GitHub(53), 74)]);
    assert_eq!(intents[0].key, None);
    assert_eq!(stacked.reconcile(), intents);
    assert_eq!(in_review.reconcile(), Vec::new());
    assert_eq!(on_gitlab.reconcile(), Vec::new());
}

#[test]
fn issue_return_reclaims_nothing_without_an_earlier_return_or_a_ready_unclaimed_issue() {
    let pr = || vec![reopened(74, "Closes #53")];
    let ready = || vec![labelled_issue(IssueId::GitHub(53), &[EgregoreLabel::Implementation])];
    let never_returned = ReturnWorld::new(ready(), Vec::new(), pr());
    let triaged =
        ReturnWorld::new(vec![labelled_issue(IssueId::GitHub(53), &[EgregoreLabel::Triage])], Vec::new(), pr())
            .returned_before(74, 1);
    let in_progress =
        ReturnWorld::new(vec![labelled_issue(IssueId::GitHub(53), &[EgregoreLabel::InProgress])], Vec::new(), pr())
            .returned_before(74, 1);
    let mut claimed = ReturnWorld::new(ready(), Vec::new(), pr()).returned_before(74, 1);
    claimed.overlay.claim_issue(&repo("acme/app"), &IssueId::GitHub(53));

    assert_eq!(never_returned.reconcile(), Vec::new());
    assert_eq!(triaged.reconcile(), Vec::new());
    assert_eq!(in_progress.reconcile(), Vec::new());
    assert_eq!(claimed.reconcile(), Vec::new());
}

#[test]
fn worktree_cleanup_removes_a_resolved_issues_worktree_only_while_it_is_clean_and_has_no_pull_request() {
    let green = repo("acme/green");
    let snapshot = WorldSnapshot {
        projects: vec![ProjectWorld {
            worktrees: Observed::Fresh(vec![
                worktree_state("solved", PullRequestBranchState::None, TreeState::Clean),
                worktree_state("solved-dirty", PullRequestBranchState::None, TreeState::Dirty),
                worktree_state("solved-open", PullRequestBranchState::Open, TreeState::Clean),
                worktree_state("unresolved", PullRequestBranchState::None, TreeState::Clean),
            ]),
            ..empty_project(green.clone())
        }],
        terminals: vec![TerminalInfo {
            address: "t-agent".to_owned(),
            name: Some("agent".to_owned()),
            cwd: PathBuf::from("/wt/solved"),
            status_state: "idle".to_owned(),
            labels: BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]),
            activity: TerminalActivity::default(),
        }],
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let cfg = base_config();
    let diff = WorldDiff::default();
    let mut ledger = LedgerSnapshot::default();
    for name in ["solved", "solved-dirty", "solved-open"] {
        ledger.resolved_branches.insert((green.clone(), format!("egregore/{name}")));
    }
    let overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    let intents = WorktreeCleanup.reconcile(&view);

    let removed: Vec<_> = intents.iter().map(|intent| &intent.effect).collect();
    assert_eq!(
        removed,
        [&Effect::RemoveWorktree {
            worktree: Checkout {
                path: PathBuf::from("/wt/solved"),
                branch: "egregore/solved".to_owned(),
                head: "head-solved".to_owned(),
                fingerprint: None,
            },
            reason: CleanupReason::IssueResolved,
            terminals: vec![ClosedTerminal {
                address: "t-agent".to_owned(),
                sigil: Some("agent".to_owned()),
                stage: None
            }],
        }]
    );
}

#[test]
fn ci_repair_reads_attempts_from_ledger_snapshot_and_skips_cooled_harnesses() {
    let green = repo("acme/green");
    let snapshot = WorldSnapshot {
        projects: vec![ProjectWorld {
            open_prs: Observed::Fresh(vec![OpenPullRequest {
                mergeable: Mergeability::Unknown,
                ci: HeadCi::Failed(CiFailure {
                    workflow_name: "CI".to_owned(),
                    run_url: "https://ci.example/12".to_owned(),
                    run_id: None,
                    failed_at_epoch_secs: 100,
                    has_newer_run: false,
                }),
                body: fingerprint("fxbg-aaaaaa").marker(),
                ..passed_pr(12, "fix/bug")
            }]),
            ..empty_project(green.clone())
        }],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 1_000,
    };

    let cfg = base_config();
    let diff = WorldDiff::default();
    let mut ledger = LedgerSnapshot::default();
    ledger.fingerprints.insert((green.clone(), IssueId::GitHub(11)), fingerprint("fxbg-aaaaaa"));
    ledger.ci_repair_attempts.insert((green, 12, "sha-12".to_owned()), 1);
    let mut overlay = PassOverlay::default();
    overlay.cool_down("claude", 5_000);
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    let intents = CiRepair.reconcile(&view);
    assert_eq!(intents.len(), 1);
    let Effect::LaunchAgent(launch) = &intents[0].effect else {
        panic!("expected CI repair launch intent, got {:?}", intents[0].effect);
    };
    let LaunchIntent::CiRepair { candidate, entry, .. } = launch.as_ref() else {
        panic!("expected CI repair launch intent, got {:?}", intents[0].effect);
    };
    assert_eq!(candidate.attempt, 2);
    assert_eq!(candidate.fingerprint, RepairFingerprint::Stored(fingerprint("fxbg-aaaaaa")));
    assert_eq!(entry.harness, "antigravity");
}

#[test]
fn dispatch_emits_red_branch_pauses_and_episode_keyed_launch_and_claim() {
    let green = repo("acme/green");
    let red = repo("acme/red");
    let snapshot = WorldSnapshot {
        projects: vec![
            ProjectWorld {
                tracker: TrackerKind::GitLab,
                default_branch_failure: Observed::Fresh(Some("https://ci.example/red".to_owned())),
                issues: Observed::Fresh(vec![QueuedIssue {
                    repo: red.clone(),
                    issue_id: IssueId::GitHub(1),
                    stage: Stage::Ready,
                    title: "Ignored on red".to_owned(),
                    priority: Priority::Position(0),
                    issue_type: None,
                    labels: Vec::new(),
                    created_at: "2026-12-07T00:00:00Z".to_owned(),
                    branch_hint: None,
                    open_blockers: Vec::new(),
                    stage_actor: None,
                    previous_stage: None,
                    label_actors: Vec::new(),
                }]),
                ..empty_project(red.clone())
            },
            ProjectWorld {
                tracker: TrackerKind::GitLab,
                issues: Observed::Fresh(vec![QueuedIssue {
                    repo: green.clone(),
                    issue_id: IssueId::GitHub(8),
                    stage: Stage::Ready,
                    title: "Ship mirror".to_owned(),
                    priority: Priority::Position(1),
                    issue_type: None,
                    labels: Vec::new(),
                    created_at: "2026-12-07T00:00:00Z".to_owned(),
                    branch_hint: None,
                    open_blockers: Vec::new(),
                    stage_actor: None,
                    previous_stage: None,
                    label_actors: Vec::new(),
                }]),
                ..empty_project(green.clone())
            },
        ],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 1_000,
    };

    let cfg = base_config();
    let diff = WorldDiff::default();
    let mut ledger = LedgerSnapshot::default();
    ledger.claim_episodes.insert((green.clone(), IssueId::GitHub(8)), 2);
    let overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    let intents = Dispatch.reconcile(&view);
    assert_eq!(intents.len(), 3);
    assert_eq!(intents[0].repo, red);
    assert_eq!(intents[0].effect, Effect::RecordPause { failed_run_url: "https://ci.example/red".to_owned() });
    assert_eq!(intents[1].key.as_ref().map(|k| k.event.as_str()), Some("episode 2"));
    assert_eq!(intents[2], Intent::claim_issue(green, IssueId::GitHub(8), 2));
}

fn issue_at(repo: &RepoId, number: u64, stage: Stage) -> QueuedIssue {
    QueuedIssue {
        repo: repo.clone(),
        issue_id: IssueId::GitHub(number),
        stage,
        title: format!("Issue {number}"),
        priority: Priority::Position(2),
        issue_type: None,
        labels: Vec::new(),
        created_at: "2026-12-07T00:00:00Z".to_owned(),
        branch_hint: None,
        open_blockers: Vec::new(),
        stage_actor: None,
        previous_stage: None,
        label_actors: Vec::new(),
    }
}

#[test]
fn a_launch_without_a_claim_is_claimed_while_its_agent_lives_and_nothing_keeps_the_issue_from_pickup() {
    // Setup
    let app = repo("acme/app");
    let issue = (app.clone(), IssueId::GitHub(5));
    let intents = |stage, unclaimed_launches, terminals| {
        let mut world = SlotWorld::new(claude_slots(2), plain_project(&app, vec![issue_at(&app, 5, stage)]), terminals);
        world.ledger.claim_episodes.insert(issue.clone(), 2);
        world.ledger.fingerprints.insert(issue.clone(), issue_fingerprint("#5"));
        world.ledger.unclaimed_launches = unclaimed_launches;
        world.run(&MissingClaims)
    };
    let launched = || BTreeSet::from([issue.clone()]);
    let agent = || vec![agent_on("t1", &app, "#5", "implementation", "working")];

    // Execute
    let agent_works = intents(Stage::Ready, launched(), agent());
    let claimed_before = intents(Stage::Ready, BTreeSet::new(), agent());
    let held_from_pickup = intents(Stage::UnderSpecified, launched(), agent());
    let agent_gone = intents(Stage::Ready, launched(), Vec::new());

    // Assert
    let claim = [Intent::claim_issue(app.clone(), IssueId::GitHub(5), 2)];
    assert_eq!(agent_works, claim);
    assert_eq!(claimed_before, []);
    assert_eq!(held_from_pickup, []);
    assert_eq!(agent_gone, []);
}

#[test]
fn an_issue_whose_missing_claim_a_pass_applies_is_not_dispatched_in_that_pass() {
    // Setup
    let app = repo("acme/app");
    let issues = vec![issue_at(&app, 5, Stage::Ready), issue_at(&app, 6, Stage::Ready)];
    let agent = agent_on("t1", &app, "#5", "implementation", "working");
    let mut world = SlotWorld::new(claude_slots(2), plain_project(&app, issues), vec![agent]);
    let unclaimed = (app.clone(), IssueId::GitHub(5));
    world.ledger.fingerprints.insert(unclaimed.clone(), issue_fingerprint("#5"));
    world.ledger.unclaimed_launches.insert(unclaimed);

    // Execute
    for claim in world.run(&MissingClaims) {
        assert_eq!(world.fold(&claim), None);
    }
    // Drop the agent, since its fingerprint would hold the issue too.
    world.snapshot.terminals.clear();
    let dispatched = world.run(&Dispatch);

    // Assert
    assert_eq!(launches(&dispatched).len(), 1);
    assert_eq!(dispatched[1..], [Intent::claim_issue(app, IssueId::GitHub(6), 0)]);
}

fn specced_project(repo: &RepoId, issues: Vec<QueuedIssue>) -> ProjectWorld {
    ProjectWorld { spec_enabled: true, ..plain_project(repo, issues) }
}

fn plain_project(repo: &RepoId, issues: Vec<QueuedIssue>) -> ProjectWorld {
    ProjectWorld { tracker: TrackerKind::GitLab, issues: Observed::Fresh(issues), ..empty_project(repo.clone()) }
}

fn agent_on(address: &str, repo: &RepoId, issue: &str, stage: &str, status: &str) -> TerminalInfo {
    TerminalInfo {
        address: address.to_owned(),
        name: None,
        cwd: PathBuf::from("/repo/.agents/worktrees/issue-5"),
        status_state: status.to_owned(),
        labels: BTreeMap::from([
            (HARNESS_LABEL.to_owned(), "claude".to_owned()),
            (REPO_LABEL.to_owned(), repo.to_string()),
            (ISSUE_LABEL.to_owned(), issue.to_owned()),
            (STAGE_LABEL.to_owned(), stage.to_owned()),
            (FINGERPRINT_LABEL.to_owned(), issue_fingerprint(issue).to_string()),
        ]),
        activity: TerminalActivity::default(),
    }
}

/// Returns the fingerprint the agents `agent_on` makes carry for `issue`, such as `#5`.
fn issue_fingerprint(issue: &str) -> Fingerprint {
    fingerprint(&format!("i{}-aaaaaa", issue.trim_start_matches('#')))
}

/// Returns every condition of every issue `view` shows.
fn held(view: &WorldView<'_>) -> Vec<Condition> {
    work_states(view, &forecast_dispatch(view)).into_values().flat_map(|state| state.conditions).collect()
}

fn launches(intents: &[Intent]) -> Vec<&LaunchIntent> {
    intents
        .iter()
        .filter_map(
            |intent| if let Effect::LaunchAgent(launch) = &intent.effect { Some(launch.as_ref()) } else { None },
        )
        .collect()
}

#[test]
fn dispatch_sends_a_ready_issue_to_a_spec_agent_only_where_the_project_enables_the_spec_stage() {
    let specced = repo("acme/specced");
    let plain = repo("acme/plain");
    let snapshot = WorldSnapshot {
        projects: vec![
            specced_project(&specced, vec![issue_at(&specced, 1, Stage::Ready)]),
            plain_project(&plain, vec![issue_at(&plain, 2, Stage::Ready)]),
        ],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let cfg = base_config();
    let (diff, ledger, overlay) = (WorldDiff::default(), LedgerSnapshot::default(), PassOverlay::default());
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    let intents = Dispatch.reconcile(&view);

    let launched: Vec<(&str, &IssueId)> = launches(&intents)
        .into_iter()
        .map(|launch| match launch {
            LaunchIntent::Spec(plan) => ("spec", &plan.issue.issue_id),
            LaunchIntent::Implement(plan) => ("implement", &plan.issue.issue_id),
            other @ (LaunchIntent::HandOver { .. }
            | LaunchIntent::Respec { .. }
            | LaunchIntent::CiRepair { .. }
            | LaunchIntent::Comments { .. }
            | LaunchIntent::ConflictRepair { .. }
            | LaunchIntent::Resume { .. }
            | LaunchIntent::Replace(_)) => {
                panic!("dispatch launched {other:?}")
            }
        })
        .collect();
    assert_eq!(launched, [("spec", &IssueId::GitHub(1)), ("implement", &IssueId::GitHub(2))]);
    assert!(intents.contains(&Intent::claim_issue(specced, IssueId::GitHub(1), 0)), "the spec agent claims it");
}

#[test]
fn a_submitted_spec_goes_to_an_implementing_agent_once_its_spec_agent_stops_working() {
    let green = repo("acme/green");
    let world = |status: &str| WorldSnapshot {
        projects: vec![specced_project(&green, vec![issue_at(&green, 5, Stage::InProgress)])],
        terminals: vec![agent_on("t-spec", &green, "#5", "spec", status)],
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let cfg = base_config();
    let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
    let mut ledger = LedgerSnapshot::default();
    ledger
        .awaiting_handover
        .insert((green.clone(), IssueId::GitHub(5)), submitted_spec(3, ruled(SpecVerdict::Approved)));
    ledger.fingerprints.insert((green.clone(), IssueId::GitHub(5)), issue_fingerprint("#5"));

    let working = world("working");
    let view = WorldView { config: &cfg, snapshot: &working, diff: &diff, ledger: &ledger, overlay: &overlay };
    assert!(SpecHandover.reconcile(&view).is_empty(), "a working spec agent keeps the issue");

    let done = world("done");
    let view = WorldView { config: &cfg, snapshot: &done, diff: &diff, ledger: &ledger, overlay: &overlay };
    let intents = SpecHandover.reconcile(&view);

    assert_eq!(intents.len(), 1);
    let key = intents[0].key.as_ref().expect("keyed");
    assert_eq!((key.kind, key.event.as_str()), (EffectKind::Handover, "episode 3"));
    let [LaunchIntent::HandOver { plan, spec_agents, .. }] = launches(&intents)[..] else {
        panic!("expected a handover, got {intents:?}");
    };
    assert_eq!(spec_agents, &["t-spec".to_owned()]);
    assert_eq!((plan.issue.issue_id.clone(), plan.entry.harness.as_str()), (IssueId::GitHub(5), "claude"));
    assert_eq!(plan.fingerprint, issue_fingerprint("#5"), "the implementing agent shares the spec agent's fingerprint");
}

#[test]
fn a_spec_waits_for_its_handover_while_its_issue_has_no_fingerprint_or_another_live_agent_carries_it() {
    let green = repo("acme/green");
    let snapshot = |terminals| WorldSnapshot {
        projects: vec![specced_project(&green, vec![issue_at(&green, 5, Stage::InProgress)])],
        terminals,
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let spec_agent = agent_on("t-spec", &green, "#5", "spec", "done");
    let other = agent_on("t-other", &green, "#5", "implement", "idle");
    let (cfg, diff, overlay) = (base_config(), WorldDiff::default(), PassOverlay::default());
    let mut ledger = LedgerSnapshot::default();
    ledger
        .awaiting_handover
        .insert((green.clone(), IssueId::GitHub(5)), submitted_spec(1, ruled(SpecVerdict::Approved)));
    let reasons = |snapshot: &WorldSnapshot, ledger: &LedgerSnapshot| -> Vec<Condition> {
        let view = WorldView { config: &cfg, snapshot, diff: &diff, ledger, overlay: &overlay };
        assert_eq!(SpecHandover.reconcile(&view), []);
        state_of(&view, &green, &IssueId::GitHub(5)).expect("state").conditions
    };

    let unfingerprinted = snapshot(vec![spec_agent.clone()]);
    assert_eq!(reasons(&unfingerprinted, &ledger), [Condition::NoFingerprint]);

    ledger.fingerprints.insert((green.clone(), IssueId::GitHub(5)), issue_fingerprint("#5"));
    let beside_another = snapshot(vec![spec_agent, other]);
    assert_eq!(reasons(&beside_another, &ledger), [Condition::FingerprintLive { terminal: "t-other".to_owned() }]);
}

#[test]
fn a_handover_closes_only_its_own_issues_spec_agent_and_skips_issues_without_a_submitted_spec() {
    let green = repo("acme/green");
    let snapshot = WorldSnapshot {
        projects: vec![specced_project(
            &green,
            vec![issue_at(&green, 5, Stage::InProgress), issue_at(&green, 6, Stage::InProgress)],
        )],
        terminals: vec![agent_on("t-5", &green, "#5", "spec", "idle"), agent_on("t-6", &green, "#6", "spec", "done")],
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let cfg = base_config();
    let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
    let mut ledger = LedgerSnapshot::default();
    ledger
        .awaiting_handover
        .insert((green.clone(), IssueId::GitHub(5)), submitted_spec(0, ruled(SpecVerdict::Approved)));
    ledger.fingerprints.insert((green.clone(), IssueId::GitHub(5)), issue_fingerprint("#5"));
    ledger.fingerprints.insert((green.clone(), IssueId::GitHub(6)), issue_fingerprint("#6"));
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    let intents = SpecHandover.reconcile(&view);

    let [LaunchIntent::HandOver { plan, spec_agents, .. }] = launches(&intents)[..] else {
        panic!("expected one handover, got {intents:?}");
    };
    assert_eq!(plan.issue.issue_id, IssueId::GitHub(5), "#6 has no submitted spec");
    assert_eq!(spec_agents, &["t-5".to_owned()], "#6's spec agent stays");
}

#[test]
fn claim_release_emits_release_intents_and_forecast_explains_wait_reasons() {
    let green = repo("acme/green");
    let red = repo("acme/red");
    let closed = ClosedIssue {
        id: IssueId::GitHub(4),
        closed_at: "2026-12-07T01:00:00Z".to_owned(),
        labels: vec!["egregore:in-progress".to_owned()],
    };
    let snapshot = WorldSnapshot {
        projects: vec![
            ProjectWorld {
                tracker: TrackerKind::GitLab,
                default_branch_failure: Observed::Fresh(Some("https://ci.example/red".to_owned())),
                issues: Observed::Fresh(vec![QueuedIssue {
                    repo: red.clone(),
                    issue_id: IssueId::GitHub(1),
                    stage: Stage::Ready,
                    title: "Blocked by red".to_owned(),
                    priority: Priority::Position(0),
                    issue_type: None,
                    labels: Vec::new(),
                    created_at: "2026-12-07T00:00:00Z".to_owned(),
                    branch_hint: None,
                    open_blockers: Vec::new(),
                    stage_actor: None,
                    previous_stage: None,
                    label_actors: Vec::new(),
                }]),
                closed_issues: Observed::Fresh(vec![closed.clone()]),
                ..empty_project(red)
            },
            ProjectWorld {
                tracker: TrackerKind::GitLab,
                issues: Observed::Fresh(vec![QueuedIssue {
                    repo: green.clone(),
                    issue_id: IssueId::GitHub(9),
                    stage: Stage::Ready,
                    title: "Blocked issue".to_owned(),
                    priority: Priority::Position(1),
                    issue_type: None,
                    labels: Vec::new(),
                    created_at: "2026-12-07T00:00:00Z".to_owned(),
                    branch_hint: None,
                    open_blockers: vec!["#2".to_owned()],
                    stage_actor: None,
                    previous_stage: None,
                    label_actors: Vec::new(),
                }]),
                ..empty_project(green.clone())
            },
        ],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 1_000,
    };

    let cfg = base_config();
    let diff = WorldDiff::default();
    let ledger = LedgerSnapshot::default();
    let overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    let releases = ClaimRelease.reconcile(&view);
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].effect, Effect::RemoveIssueLabels { issue_id: closed.id, labels: closed.labels });

    let forecast = forecast_dispatch(&view);
    assert!(forecast.dispatched.is_empty());
    assert_eq!(forecast.waiting.len(), 2);
    assert_eq!(forecast.waiting[0].conditions, [Condition::DefaultBranchRed]);
    assert_eq!(forecast.waiting[1].conditions, [Condition::OpenBlockers(vec!["#2".to_owned()])]);
    assert_eq!(green, forecast.waiting[1].issue.repo);
}

fn failed_pr(number: u64, head_ref: &str) -> OpenPullRequest {
    OpenPullRequest {
        mergeable: Mergeability::Unknown,
        ci: HeadCi::Failed(CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: format!("https://ci.example/{number}"),
            run_id: None,
            failed_at_epoch_secs: 100,
            has_newer_run: false,
        }),
        ..passed_pr(number, head_ref)
    }
}

fn term(address: &str, cwd: &str, status: &str, harness: Option<&str>, repo_id: Option<&RepoId>) -> TerminalInfo {
    let mut labels = BTreeMap::new();
    if let Some(h) = harness {
        labels.insert(HARNESS_LABEL.to_owned(), h.to_owned());
    }
    if let Some(r) = repo_id {
        labels.insert(REPO_LABEL.to_owned(), r.to_string());
    }
    TerminalInfo {
        address: address.to_owned(),
        name: None,
        cwd: PathBuf::from(cwd),
        status_state: status.to_owned(),
        labels,
        activity: TerminalActivity::default(),
    }
}

/// Makes `pr` factory work whose worktree is gone: its body carries a fingerprint `ledger` stores.
fn without_worktree(repo: &RepoId, pr: OpenPullRequest, ledger: &mut LedgerSnapshot) -> OpenPullRequest {
    let fingerprint = fingerprint(&format!("pr{}-bbbbbb", pr.number));
    ledger.fingerprints.insert((repo.clone(), IssueId::GitHub(pr.number + 1_000)), fingerprint.clone());
    OpenPullRequest { body: fingerprint.marker(), ..pr }
}

fn project_with(repo: RepoId, open_prs: Vec<OpenPullRequest>, checkouts: Observed<Vec<Checkout>>) -> ProjectWorld {
    ProjectWorld { open_prs: Observed::Fresh(open_prs), checkouts, ..empty_project(repo) }
}

const LINTED_BRANCH: &str = "egregore/12";
const LINTED_WORKTREE: &str = "/repo/.agents/worktrees/issue-12";

/// What a pass does about pull request 12, and what its issue waits for.
#[derive(Debug, PartialEq, Eq)]
struct LintOutcome {
    repair: Repair,
    board: Board,
    merge: Option<MergeBasis>,
    waits: Vec<Condition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repair {
    Sent,
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Board {
    Told,
    Nothing,
}

fn posted(state: &str, description: &str, creator: &str) -> StatusVerdict {
    StatusVerdict {
        state: state.to_owned(),
        description: description.to_owned(),
        source: StatusSource::Forge(Some(creator.to_owned())),
    }
}

fn lints_status(state: &str, description: &str, creator: &str) -> Option<CommitStatus> {
    Some(CommitStatus {
        verdict: posted(state, description, creator),
        target_url: "https://ci.example/lints".to_owned(),
        created_at_epoch_secs: 100,
    })
}

const CI_LOGIN: &str = "github-actions[bot]";

fn failed_lints() -> Option<CommitStatus> {
    lints_status("failure", "Lints failed: comments", CI_LOGIN)
}

fn held_lints() -> Option<CommitStatus> {
    lints_status("pending", "Held for the operator: comments", CI_LOGIN)
}

fn passed_lints() -> Option<CommitStatus> {
    lints_status("success", "Lints pass", CI_LOGIN)
}

/// Returns what a pass does about a pull request whose CI and review triage passed and whose lints failed, after
/// `arrange` changes the project, the pull request, or the ledger.
fn lint_outcome(arrange: impl FnOnce(&mut ProjectWorld, &mut OpenPullRequest, &mut LedgerSnapshot)) -> LintOutcome {
    let green = repo("acme/green");
    let mut ledger = LedgerSnapshot::default();
    let open = OpenPullRequest {
        lints: failed_lints(),
        review_triage: Some(posted("success", "May merge on its own", CI_LOGIN)),
        ..passed_pr(12, LINTED_BRANCH)
    };
    let mut pr = without_worktree(&green, open, &mut ledger);
    let checkout = Checkout {
        path: PathBuf::from(LINTED_WORKTREE),
        branch: LINTED_BRANCH.to_owned(),
        head: "h".to_owned(),
        fingerprint: None,
    };
    let mut project = project_with(green.clone(), Vec::new(), Observed::Fresh(vec![checkout]));
    project.lints = LintRequirement::Required;
    project.auto_merge = AutoMergeMode::Squash;
    project.merge_state = Observed::Fresh(MergeState { default_tip: "tip".to_owned(), current: BTreeSet::from([12]) });
    project.lint_reports = Observed::Fresh(BTreeMap::from([(12, Some("the report".to_owned()))]));
    arrange(&mut project, &mut pr, &mut ledger);
    project.open_prs = Observed::Fresh(vec![pr]);
    let agent = term("t12", LINTED_WORKTREE, "idle", Some("claude"), Some(&green));
    let agent = TerminalInfo {
        labels: agent.labels.into_iter().chain([(STAGE_LABEL.to_owned(), "implement".to_owned())]).collect(),
        ..agent
    };
    let mut snapshot =
        WorldSnapshot { projects: vec![project], terminals: vec![agent], current_hour: 14, now_epoch_secs: 10_000 };
    fingerprint_factory_work(&mut snapshot, &mut ledger);
    let (cfg, diff, overlay) = (base_config(), WorldDiff::default(), PassOverlay::default());
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    LintOutcome {
        repair: if CiRepair.reconcile(&view).is_empty() { Repair::Nothing } else { Repair::Sent },
        board: if LintHolds.reconcile(&view).is_empty() { Board::Nothing } else { Board::Told },
        merge: MergeQueue.reconcile(&view).into_iter().find_map(|intent| {
            if let Effect::MergePullRequest { basis, .. } = intent.effect { Some(basis) } else { None }
        }),
        waits: work_states(&view, &forecast_dispatch(&view)).into_values().flat_map(|state| state.conditions).collect(),
    }
}

fn outcome(repair: Repair, board: Board, merge: Option<MergeBasis>, wait: Condition) -> LintOutcome {
    LintOutcome { repair, board, merge, waits: vec![wait] }
}

fn held_by(status: Option<CommitStatus>) -> Condition {
    let reason = status.map_or_else(String::new, |status| status.verdict.description);
    Condition::HeldByLints { reason }
}

#[test]
fn failed_lints_are_repaired_while_the_head_has_attempts_and_no_reapproval_due() {
    // Execute
    let fresh = lint_outcome(|_, _, _| {});
    let exhausted = lint_outcome(|project, pr, ledger| {
        let key = (project.repo.clone(), pr.number, pr.head_sha.clone());
        ledger.ci_repair_attempts.insert(key, project.ci.max_repair_attempts);
    });
    let awaiting = lint_outcome(|project, pr, ledger| {
        ledger.reapproval_heads.insert((project.repo.clone(), pr.number, pr.head_sha.clone()));
    });

    // Assert
    let attempts = u64::from(CiConfig::default().max_repair_attempts);
    let used_up = Condition::RepairAttemptsUsedUp { repair: WaitRepair::Ci, attempts };
    assert_eq!(fresh, outcome(Repair::Sent, Board::Nothing, None, Condition::FixingCi));
    assert_eq!(exhausted, outcome(Repair::Nothing, Board::Nothing, None, used_up));
    assert_eq!(awaiting, outcome(Repair::Nothing, Board::Nothing, None, Condition::AwaitsReapproval));
}

#[test]
fn held_lints_reach_the_board_once_their_report_is_read() {
    // Execute
    let held = lint_outcome(|_, pr, _| pr.lints = held_lints());
    let unread = lint_outcome(|project, pr, _| {
        pr.lints = held_lints();
        project.lint_reports = Observed::Fresh(BTreeMap::new());
    });

    // Assert
    assert_eq!(held, outcome(Repair::Nothing, Board::Told, None, held_by(held_lints())));
    assert_eq!(unread, outcome(Repair::Nothing, Board::Nothing, None, held_by(held_lints())));
}

#[test]
fn merge_waits_for_a_passing_status_from_ci_only_where_lints_run() {
    // Execute
    let passed = lint_outcome(|_, pr, _| pr.lints = passed_lints());
    let unposted = lint_outcome(|_, pr, _| pr.lints = None);
    let forged = lint_outcome(|_, pr, _| pr.lints = lints_status("success", "Lints pass", "stranger"));
    let without_lints = lint_outcome(|project, pr, _| {
        pr.lints = None;
        project.lints = LintRequirement::NotRequired;
    });

    // Assert
    let merged = outcome(Repair::Nothing, Board::Nothing, Some(MergeBasis::ReviewTriage), Condition::Merge);
    let waiting = outcome(Repair::Nothing, Board::Nothing, None, Condition::Lints);
    assert_eq!(passed, merged);
    assert_eq!(without_lints, merged);
    assert_eq!(unposted, waiting);
    assert_eq!(forged, waiting);
}

#[test]
fn approval_clears_failed_and_held_lints_and_is_the_basis_of_a_merge_triage_did_not_pass() {
    // Execute
    let failed = lint_outcome(|_, pr, _| pr.approval = Approval::Maintainer);
    let held = lint_outcome(|_, pr, _| {
        pr.approval = Approval::Maintainer;
        pr.lints = held_lints();
    });
    let approved_and_passed = lint_outcome(|_, pr, _| {
        pr.approval = Approval::Maintainer;
        pr.lints = passed_lints();
    });
    let untriaged = lint_outcome(|_, pr, _| {
        pr.approval = Approval::Maintainer;
        pr.lints = passed_lints();
        pr.review_triage = None;
    });

    // Assert
    let by_approval = Some(MergeBasis::MaintainerApproval);
    assert_eq!(failed, outcome(Repair::Nothing, Board::Nothing, by_approval, Condition::Merge));
    assert_eq!(held, outcome(Repair::Nothing, Board::Nothing, by_approval, Condition::Merge));
    assert_eq!(approved_and_passed.merge, Some(MergeBasis::ReviewTriage));
    assert_eq!(untriaged.merge, by_approval);
}

#[test]
fn gitlab_pipeline_the_lints_fail_is_repaired_only_for_a_failed_lint() {
    // Setup
    let on_gitlab = |status: Option<CommitStatus>| {
        lint_outcome(move |project, pr, _| {
            project.forge = ForgeKind::GitLab;
            pr.ci = failed_pr(12, LINTED_BRANCH).ci;
            pr.lints = status;
        })
    };

    // Execute
    let failed = on_gitlab(failed_lints());
    let held = on_gitlab(held_lints());
    let passed = on_gitlab(passed_lints());
    let approved = lint_outcome(|project, pr, _| {
        project.forge = ForgeKind::GitLab;
        pr.ci = failed_pr(12, LINTED_BRANCH).ci;
        pr.approval = Approval::Maintainer;
    });

    // Assert
    assert_eq!(failed, outcome(Repair::Sent, Board::Nothing, None, Condition::FixingCi));
    assert_eq!(held, outcome(Repair::Nothing, Board::Told, None, held_by(held_lints())));
    assert_eq!(passed, outcome(Repair::Sent, Board::Nothing, None, Condition::FixingCi));
    assert_eq!(approved.repair, Repair::Nothing);
}

#[test]
fn failed_ci_is_repaired_beside_held_lints_but_not_while_a_newer_run_goes() {
    // Execute
    let held = lint_outcome(|_, pr, _| {
        pr.ci = failed_pr(12, LINTED_BRANCH).ci;
        pr.lints = held_lints();
    });
    let rerunning = lint_outcome(|_, pr, _| {
        pr.ci = failed_pr(12, LINTED_BRANCH).ci;
        if let HeadCi::Failed(failure) = &mut pr.ci {
            failure.has_newer_run = true;
        }
        pr.lints = None;
    });

    // Assert
    assert_eq!(held.repair, Repair::Sent);
    assert_eq!(rerunning.repair, Repair::Nothing);
}

#[test]
fn with_zero_slots_a_daemon_agents_ci_repair_is_held_and_a_hand_made_pull_request_gets_no_agent() {
    let green = repo("acme/green");
    let cfg = DaemonConfig::parse("\n[harnesses.claude]\ndaytime_slots = 0\nnighttime_slots = 0\n").expect("cfg");
    let mut snapshot = WorldSnapshot {
        projects: vec![project_with(
            green.clone(),
            vec![failed_pr(12, "egregore/12"), failed_pr(13, "hand/13")],
            Observed::Fresh(vec![
                Checkout {
                    path: PathBuf::from("/repo"),
                    branch: "hand/13".to_owned(),
                    head: "h1".to_owned(),
                    fingerprint: None,
                },
                Checkout {
                    path: PathBuf::from("/repo/.agents/worktrees/issue-12"),
                    branch: "egregore/12".to_owned(),
                    head: "h2".to_owned(),
                    fingerprint: None,
                },
            ]),
        )],
        terminals: vec![
            term("t-wt", "/repo/.agents/worktrees/issue-12", "idle", Some("claude"), Some(&green)),
            term("t-hand", "/repo/crates", "done", None, None),
        ],
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let mut ledger = LedgerSnapshot::default();
    fingerprint_factory_work(&mut snapshot, &mut ledger);

    let diff = WorldDiff::default();
    let overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
    let intents = CiRepair.reconcile(&view);

    let effects: Vec<&Effect> = intents.iter().map(|intent| &intent.effect).collect();
    assert_eq!(
        effects,
        [&Effect::HoldMessage(HeldMessage {
            terminal: "t-wt".to_owned(),
            about: "CI repair for pull request #12".to_owned(),
            reason: "no free claude slot (0 of 0 held)".to_owned(),
        })]
    );
}

#[test]
fn ci_repair_waits_on_a_busy_or_errored_agent_launches_beside_a_shell_and_leaves_unfingerprinted_work_alone() {
    let green = repo("acme/green");
    let mut cfg = base_config();
    cfg.harnesses[0].daytime_slots = 2;
    let worktree = |issue: u64, branch: &str| Checkout {
        path: PathBuf::from(format!("/repo/.agents/worktrees/issue-{issue}")),
        branch: branch.to_owned(),
        head: format!("h{issue}"),
        fingerprint: None,
    };
    let mut snapshot = WorldSnapshot {
        projects: vec![project_with(
            green.clone(),
            vec![
                failed_pr(1, "busy-wt"),
                failed_pr(2, "main-branch"),
                failed_pr(3, "err-wt"),
                failed_pr(4, "shell-wt"),
            ],
            Observed::Fresh(vec![
                Checkout {
                    path: PathBuf::from("/repo"),
                    branch: "main-branch".to_owned(),
                    head: "h0".to_owned(),
                    fingerprint: None,
                },
                worktree(1, "busy-wt"),
                worktree(3, "err-wt"),
                worktree(4, "shell-wt"),
            ]),
        )],
        terminals: vec![
            // A working agent beside a done one carrying issue-1's fingerprint: the work waits.
            term("t-busy", "/repo/.agents/worktrees/issue-1", "working", Some("claude"), Some(&green)),
            term("t-done", "/repo/.agents/worktrees/issue-1", "done", Some("claude"), Some(&green)),
            // An idle agent in the main checkout carries no fingerprint, so the hand-made pull request is left alone.
            term("t-hand", "/repo", "idle", Some("claude"), Some(&green)),
            // An errored agent keeps issue-3's fingerprint, so no second agent starts beside it.
            term("t-err", "/repo/.agents/worktrees/issue-3", "error", Some("claude"), Some(&green)),
            // A shell is no agent, so issue-4's repair launches in its worktree.
            term("t-shell", "/repo/.agents/worktrees/issue-4", "", None, None),
        ],
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let mut ledger = LedgerSnapshot::default();
    fingerprint_factory_work(&mut snapshot, &mut ledger);

    let diff = WorldDiff::default();
    let overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
    let intents = CiRepair.reconcile(&view);

    assert_eq!(intents.len(), 1, "{intents:?}");
    let errored = Condition::AgentErrored { terminal: "t-err".to_owned(), with: AnswerFrom::Operator };
    assert!(held(&view).contains(&errored), "{:?}", held(&view));
    let Effect::LaunchAgent(launch) = &intents[0].effect else {
        panic!("expected a launch, got {:?}", intents[0].effect);
    };
    let LaunchIntent::CiRepair { candidate, checkout, .. } = launch.as_ref() else {
        panic!("unexpected launch {launch:?}");
    };
    assert_eq!(candidate.pr_number, 4);
    assert_eq!(checkout.as_deref(), Some(PathBuf::from("/repo/.agents/worktrees/issue-4").as_path()));
}

#[test]
fn ci_repair_waits_while_its_branch_is_checked_out_without_its_fingerprint() {
    let green = repo("acme/green");
    let mut ledger = LedgerSnapshot::default();
    let pr = without_worktree(&green, failed_pr(5, "feature/reviewed"), &mut ledger);
    let hand = Checkout {
        path: PathBuf::from("/repo"),
        branch: "feature/reviewed".to_owned(),
        head: "h".to_owned(),
        fingerprint: None,
    };
    let snapshot = WorldSnapshot {
        projects: vec![project_with(green, vec![pr], Observed::Fresh(vec![hand]))],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let (cfg, diff, overlay) = (base_config(), WorldDiff::default(), PassOverlay::default());
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    let intents = CiRepair.reconcile(&view);

    assert_eq!(intents, []);
    let reason = Condition::CheckedOutElsewhere { branch: "feature/reviewed".to_owned(), path: PathBuf::from("/repo") };
    assert_eq!(held(&view), [reason]);
}

#[test]
fn ci_repair_launches_a_pull_request_worktree_only_for_a_marker_the_ledger_minted() {
    let green = repo("acme/green");
    let mut ledger = LedgerSnapshot::default();
    let minted = without_worktree(&green, failed_pr(5, "feature/minted"), &mut ledger);
    let copied = OpenPullRequest { body: fingerprint("cpd-cccccc").marker(), ..failed_pr(6, "feature/copied") };
    let snapshot = WorldSnapshot {
        projects: vec![project_with(green, vec![minted, copied], Observed::Fresh(Vec::new()))],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let (cfg, diff, overlay) = (base_config(), WorldDiff::default(), PassOverlay::default());
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    let intents = CiRepair.reconcile(&view);

    let launched: Vec<(u64, Option<PathBuf>)> = intents
        .iter()
        .filter_map(|intent| {
            let Effect::LaunchAgent(launch) = &intent.effect else { return None };
            let LaunchIntent::CiRepair { candidate, checkout, .. } = launch.as_ref() else { return None };
            Some((candidate.pr_number, checkout.clone()))
        })
        .collect();
    assert_eq!(launched, [(5, None)], "{intents:?}");
}

#[test]
fn ci_repair_skips_when_checkouts_not_fresh_and_prioritizes_messages_over_launches() {
    let full = repo("acme/full");
    let open = repo("acme/open");
    let missing = repo("acme/missing");
    let cfg = DaemonConfig::parse(
        "\n\
         [projects.\"acme/full\"]\npath = \"/full\"\nmax_concurrent = 1\n\n\
         [projects.\"acme/open\"]\npath = \"/open\"\nmax_concurrent = 1\n\n\
         [harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\ndefault_model = \"sonnet\"\ndefault_effort = \"high\"\n",
    )
    .expect("cfg");

    let mut ledger = LedgerSnapshot::default();
    let mut snapshot = WorldSnapshot {
        projects: vec![
            project_with(
                full.clone(),
                vec![without_worktree(&full, failed_pr(10, "full-cold"), &mut ledger), failed_pr(11, "full-ready")],
                Observed::Fresh(vec![Checkout {
                    path: PathBuf::from("/full/.agents/worktrees/issue-11"),
                    branch: "full-ready".to_owned(),
                    head: "h11".to_owned(),
                    fingerprint: None,
                }]),
            ),
            project_with(
                open.clone(),
                vec![without_worktree(&open, failed_pr(20, "open-cold"), &mut ledger)],
                Observed::Fresh(Vec::new()),
            ),
            project_with(
                missing.clone(),
                vec![without_worktree(&missing, failed_pr(30, "missing-branch"), &mut ledger)],
                Observed::Failed(SourceFailure { call: "list checkouts", message: "git error".to_owned() }),
            ),
        ],
        terminals: vec![term("t-ready", "/full/.agents/worktrees/issue-11", "idle", Some("claude"), Some(&full))],
        current_hour: 14,
        now_epoch_secs: 1_000,
    };

    fingerprint_factory_work(&mut snapshot, &mut ledger);
    let diff = WorldDiff::default();
    let overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
    let intents = CiRepair.reconcile(&view);

    // full-ready is messaged first and claims acme/full's 1 slot, so full-cold waits without blocking open-cold.
    assert_eq!(intents.len(), 2, "{intents:?}");
    assert!(matches!(
        &intents[0].effect,
        Effect::MessageAgent { terminal, purpose: MessagePurpose::CiRepair { candidate: c, .. }, .. }
            if terminal == "t-ready" && c.pr_number == 11
    ));
    assert!(matches!(
        &intents[1].effect,
        Effect::LaunchAgent(launch)
            if matches!(launch.as_ref(), LaunchIntent::CiRepair { candidate, checkout: None, .. } if candidate.pr_number == 20)
    ));
}

const STACKED_BRANCH: &str = "egregore/issue-105";
const STACKED_WORKTREE: &str = "/repo/.agents/worktrees/issue-105";
const RECORDED_BASE: &str = "egregore/issue-87";

fn open_pr(number: u64, head_ref: &str, base_ref: &str) -> OpenPullRequest {
    OpenPullRequest { mergeable: Mergeability::Unknown, base_ref: base_ref.to_owned(), ..passed_pr(number, head_ref) }
}

fn managed(path: &str, branch: &str) -> WorktreeState {
    WorktreeState {
        worktree: Checkout {
            path: PathBuf::from(path),
            branch: branch.to_owned(),
            head: "h".to_owned(),
            fingerprint: None,
        },
        pull_request: PullRequestBranchState::Open,
        dirty: false,
    }
}

fn merged_into_main() -> Option<BranchPullRequest> {
    let state = BranchPullRequestState::Merged { merge_commit_sha: "abc123".to_owned() };
    Some(BranchPullRequest { number: 87, base_ref: "main".to_owned(), state })
}

fn closed_unmerged() -> Option<BranchPullRequest> {
    Some(BranchPullRequest { number: 87, base_ref: "main".to_owned(), state: BranchPullRequestState::Closed })
}

/// Pull request #105 on `egregore/issue-105`, recorded as stacked on `egregore/issue-87`, now targeting
/// `current_base`, with its agent in `agent_status` or no agent at all.
fn stacked_world(current_base: &str, underneath: Option<BranchPullRequest>, agent: Option<&str>) -> WorldSnapshot {
    let green = repo("acme/green");
    let terminals =
        agent.map(|status| term("t7", STACKED_WORKTREE, status, Some("claude"), Some(&green))).into_iter().collect();
    WorldSnapshot {
        projects: vec![ProjectWorld {
            open_prs: Observed::Fresh(vec![open_pr(105, STACKED_BRANCH, current_base)]),
            worktrees: Observed::Fresh(vec![managed(STACKED_WORKTREE, STACKED_BRANCH)]),
            checkouts: Observed::Fresh(vec![Checkout {
                path: PathBuf::from(STACKED_WORKTREE),
                branch: STACKED_BRANCH.to_owned(),
                head: "h".to_owned(),
                fingerprint: None,
            }]),
            stacked_prs: Observed::Fresh(vec![StackedPullRequest {
                pr_number: 105,
                recorded_base: RECORDED_BASE.to_owned(),
                underneath,
            }]),
            ..plain_project(&green, Vec::new())
        }],
        terminals,
        current_hour: 14,
        now_epoch_secs: 1_000,
    }
}

/// Reconciles stacks in `snapshot` with its managed worktrees made the factory's work.
fn reconcile_stacks(snapshot: &WorldSnapshot) -> Vec<Intent> {
    let (mut snapshot, mut ledger) = (snapshot.clone(), LedgerSnapshot::default());
    fingerprint_factory_work(&mut snapshot, &mut ledger);
    reconcile_unfingerprinted_stacks(&snapshot, &ledger)
}

fn reconcile_unfingerprinted_stacks(snapshot: &WorldSnapshot, ledger: &LedgerSnapshot) -> Vec<Intent> {
    let cfg = base_config();
    let diff = WorldDiff::default();
    let overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot, diff: &diff, ledger, overlay: &overlay };
    StackedPullRequests.reconcile(&view)
}

/// Returns the intents that settle a stack, leaving out the bookkeeping that records stacked bases.
fn settle_stacks(snapshot: &WorldSnapshot) -> Vec<Intent> {
    reconcile_stacks(snapshot)
        .into_iter()
        .filter(|intent| !matches!(intent.effect, Effect::RecordStackedBase { .. }))
        .collect()
}

fn handover_key(ended: &str) -> Option<EffectKey> {
    Some(EffectKey {
        kind: EffectKind::Stack,
        subject: "acme/green pull request 105".to_owned(),
        event: format!("base egregore/issue-87: pull request 87 {ended}"),
    })
}

fn move_onto_main() -> Effect {
    Effect::ChangePullRequestBase {
        pr_number: 105,
        underneath: 87,
        from: RECORDED_BASE.to_owned(),
        to: "main".to_owned(),
    }
}

fn message_text(intent: &Intent) -> String {
    let Effect::MessageAgent { terminal, purpose: purpose @ MessagePurpose::StackSettled(_) } = &intent.effect else {
        panic!("expected a stack message, got {:?}", intent.effect);
    };
    assert_eq!(terminal, "t7");
    purpose.message()
}

#[test]
fn a_merged_base_moves_the_stacked_pull_request_onto_main_and_tells_its_ready_agent() {
    let world = stacked_world(RECORDED_BASE, merged_into_main(), Some("idle"));

    let intents = settle_stacks(&world);

    assert_eq!(intents.len(), 2, "{intents:?}");
    assert_eq!(intents[0].effect, move_onto_main());
    assert_eq!(intents[0].key, None);
    assert_eq!(intents[1].key, handover_key("merged"));
    let message = message_text(&intents[1]);
    for fact in ["pull request #105", "pull request #87", "abc123", "`main`"] {
        assert!(message.contains(fact), "{fact} missing from {message}");
    }
}

#[test]
fn a_base_the_forge_already_moved_gets_no_second_change_but_still_a_message() {
    let world = stacked_world("main", merged_into_main(), Some("done"));

    let intents = settle_stacks(&world);

    assert_eq!(intents.len(), 1, "{intents:?}");
    assert_eq!(intents[0].key, handover_key("merged"));
    assert!(message_text(&intents[0]).contains("abc123"));
}

#[test]
fn a_base_closed_unmerged_leaves_the_base_alone_and_tells_the_agent() {
    let world = stacked_world(RECORDED_BASE, closed_unmerged(), Some("idle"));

    let intents = settle_stacks(&world);

    assert_eq!(intents.len(), 1, "{intents:?}");
    assert_eq!(intents[0].key, handover_key("closed"));
    let message = message_text(&intents[0]);
    assert!(message.contains("closed without merging"), "{message}");
    assert!(message.contains("still targets `egregore/issue-87`"), "{message}");
}

#[test]
fn a_busy_agent_lets_the_base_move_and_hears_of_it_on_a_later_pass() {
    let busy = stacked_world(RECORDED_BASE, merged_into_main(), Some("working"));
    let idle_after_the_move = stacked_world("main", merged_into_main(), Some("idle"));

    let while_busy = settle_stacks(&busy);
    let once_idle = settle_stacks(&idle_after_the_move);

    assert_eq!(while_busy.iter().map(|i| &i.effect).collect::<Vec<_>>(), vec![&move_onto_main()]);
    assert!(while_busy.iter().all(|intent| intent.key.is_none()));
    assert_eq!(once_idle.len(), 1, "{once_idle:?}");
    assert_eq!(once_idle[0].key, handover_key("merged"));
}

#[test]
fn with_no_live_agent_the_base_still_moves_and_the_hand_over_settles_silently() {
    let world = stacked_world(RECORDED_BASE, merged_into_main(), None);

    let intents = settle_stacks(&world);

    assert_eq!(intents.len(), 2, "{intents:?}");
    assert_eq!(intents[0].effect, move_onto_main());
    assert_eq!(intents[1].effect, Effect::ConcludeHandover);
    assert_eq!(intents[1].key, handover_key("merged"));
}

#[test]
fn an_agent_stopped_on_an_error_keeps_the_hand_over_pending_while_the_base_moves() {
    let world = stacked_world(RECORDED_BASE, merged_into_main(), Some("error"));

    let intents = settle_stacks(&world);

    let effects: Vec<&Effect> = intents.iter().map(|intent| &intent.effect).collect();
    assert_eq!(effects, [&move_onto_main()]);
}

#[test]
fn a_stacked_pull_request_without_a_fingerprint_still_moves_but_its_branchs_agent_hears_nothing() {
    let world = stacked_world(RECORDED_BASE, merged_into_main(), Some("idle"));

    let intents = reconcile_unfingerprinted_stacks(&world, &LedgerSnapshot::default());

    let effects: Vec<&Effect> = intents.iter().map(|intent| &intent.effect).collect();
    assert_eq!(effects, [&move_onto_main(), &Effect::ConcludeHandover]);
}

#[test]
fn the_pass_after_the_base_moved_repeats_only_the_hand_over_key_the_first_pass_used() {
    let first_pass = settle_stacks(&stacked_world(RECORDED_BASE, merged_into_main(), Some("idle")));
    let second_pass = settle_stacks(&stacked_world("main", merged_into_main(), Some("idle")));

    let keyed = |intents: &[Intent]| intents.iter().filter_map(|i| i.key.clone()).collect::<Vec<_>>();
    assert_eq!(keyed(&second_pass), keyed(&first_pass));
    assert!(second_pass.iter().all(|i| !matches!(i.effect, Effect::ChangePullRequestBase { .. })));
}

#[test]
fn a_pull_request_restacked_by_hand_onto_a_third_branch_is_left_alone() {
    let world = stacked_world("egregore/issue-99", merged_into_main(), Some("idle"));

    assert_eq!(settle_stacks(&world), Vec::new());
}

#[test]
fn nothing_settles_while_the_base_is_open_or_has_no_pull_request() {
    let open = Some(BranchPullRequest { number: 87, base_ref: "main".to_owned(), state: BranchPullRequestState::Open });

    assert_eq!(settle_stacks(&stacked_world(RECORDED_BASE, open, Some("idle"))), Vec::new());
    assert_eq!(settle_stacks(&stacked_world(RECORDED_BASE, None, Some("idle"))), Vec::new());
}

#[test]
fn only_factory_pull_requests_based_on_another_open_factory_pull_request_are_recorded_as_stacked() {
    let green = repo("acme/green");
    let snapshot = WorldSnapshot {
        projects: vec![ProjectWorld {
            open_prs: Observed::Fresh(vec![
                open_pr(87, RECORDED_BASE, "main"),
                open_pr(105, STACKED_BRANCH, RECORDED_BASE),
                open_pr(107, "hand/no-worktree", RECORDED_BASE),
                open_pr(108, "egregore/issue-108", "develop"),
            ]),
            worktrees: Observed::Fresh(vec![
                managed("/repo/.agents/worktrees/issue-87", RECORDED_BASE),
                managed(STACKED_WORKTREE, STACKED_BRANCH),
                managed("/repo/.agents/worktrees/issue-108", "egregore/issue-108"),
            ]),
            ..plain_project(&green, Vec::new())
        }],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 1_000,
    };

    let intents = reconcile_stacks(&snapshot);

    assert_eq!(
        intents.iter().map(|i| &i.effect).collect::<Vec<_>>(),
        vec![&Effect::RecordStackedBase { pr_number: 105, base_ref: RECORDED_BASE.to_owned() }]
    );
    assert_eq!(intents[0].key, None);
}

/// #87 sat on `egregore/issue-80` and merged into it, so #105 now targets `egregore/issue-80`, under the still open
/// #80. The ledger holds both of #105's bases.
fn one_level_down_world() -> WorldSnapshot {
    let mut world = stacked_world("egregore/issue-80", merged_into_main(), Some("idle"));
    let project = &mut world.projects[0];
    let open_80 = BranchPullRequest { number: 80, base_ref: "main".to_owned(), state: BranchPullRequestState::Open };
    if let Observed::Fresh(stacked) = &mut project.stacked_prs {
        stacked[0].underneath.as_mut().expect("merged #87").base_ref = "egregore/issue-80".to_owned();
        stacked.push(StackedPullRequest {
            pr_number: 105,
            recorded_base: "egregore/issue-80".to_owned(),
            underneath: Some(open_80),
        });
    }
    if let Observed::Fresh(prs) = &mut project.open_prs {
        prs.push(open_pr(80, "egregore/issue-80", "main"));
    }
    if let Observed::Fresh(worktrees) = &mut project.worktrees {
        worktrees.push(managed("/repo/.agents/worktrees/issue-80", "egregore/issue-80"));
    }
    world
}

#[test]
fn a_pull_request_moved_one_level_down_a_stack_still_hears_of_the_merge_after_its_new_base_is_recorded() {
    let intents = reconcile_stacks(&one_level_down_world());

    assert_eq!(intents.len(), 1, "{intents:?}");
    assert_eq!(intents[0].key, handover_key("merged"));
    assert!(message_text(&intents[0]).contains("now targets `egregore/issue-80`"));
}

#[test]
fn a_base_already_recorded_is_not_written_again() {
    let mut world = one_level_down_world();
    if let Observed::Fresh(stacked) = &mut world.projects[0].stacked_prs {
        stacked.remove(0);
    }

    assert_eq!(reconcile_stacks(&world), Vec::new());
}

const WAITING_BRANCH: &str = "egregore/issue-5";
const WAITING_PATH: &str = "/repo/.agents/worktrees/issue-5";

fn claude_slots(slots: usize) -> DaemonConfig {
    DaemonConfig::parse(&format!(
        "\n[harnesses.claude]\n\
         daytime_slots = {slots}\nnighttime_slots = {slots}\ndefault_model = \"sonnet\"\ndefault_effort = \"high\"\n"
    ))
    .expect("config")
}

fn daemon_agent(address: &str, cwd: &str, issue: &str, stage: &str, status: &str) -> TerminalInfo {
    TerminalInfo { cwd: PathBuf::from(cwd), ..agent_on(address, &repo("acme/green"), issue, stage, status) }
}

fn failed_ci() -> HeadCi {
    failed_pr(50, WAITING_BRANCH).ci
}

/// acme/green holding `issues` and issue #5's open pull request #50, whose head CI is `ci`, checked out in its
/// worktree.
fn slot_project(ci: HeadCi, issues: Vec<QueuedIssue>) -> ProjectWorld {
    ProjectWorld {
        open_prs: Observed::Fresh(vec![OpenPullRequest { ci, ..failed_pr(50, WAITING_BRANCH) }]),
        checkouts: Observed::Fresh(vec![Checkout {
            path: PathBuf::from(WAITING_PATH),
            branch: WAITING_BRANCH.to_owned(),
            head: "h".to_owned(),
            fingerprint: None,
        }]),
        ..plain_project(&repo("acme/green"), issues)
    }
}

/// A pass's view of one project, with an overlay that collects what earlier reconcilers did.
struct SlotWorld {
    config: DaemonConfig,
    snapshot: WorldSnapshot,
    diff: WorldDiff,
    ledger: LedgerSnapshot,
    overlay: PassOverlay,
}

impl SlotWorld {
    /// Builds a world whose managed worktrees, their agents and pull requests are the factory's work.
    fn new(config: DaemonConfig, project: ProjectWorld, terminals: Vec<TerminalInfo>) -> Self {
        let mut world = Self {
            config,
            snapshot: WorldSnapshot { projects: vec![project], terminals, current_hour: 14, now_epoch_secs: 1_000 },
            diff: WorldDiff::default(),
            ledger: LedgerSnapshot::default(),
            overlay: PassOverlay::default(),
        };
        fingerprint_factory_work(&mut world.snapshot, &mut world.ledger);
        world
    }

    fn view(&self) -> WorldView<'_> {
        WorldView {
            config: &self.config,
            snapshot: &self.snapshot,
            diff: &self.diff,
            ledger: &self.ledger,
            overlay: &self.overlay,
        }
    }

    fn run(&self, reconciler: &dyn Reconciler) -> Vec<Intent> {
        reconciler.reconcile(&self.view())
    }

    /// Runs `DEFAULT_RECONCILERS` in order, folding each one's messages, launches and claims into the overlay as
    /// the executor would, and names each message and launch.
    fn pass(&mut self) -> Vec<String> {
        let mut acted = Vec::new();
        for reconciler in DEFAULT_RECONCILERS {
            for intent in self.run(reconciler) {
                acted.extend(self.fold(&intent));
            }
        }
        acted
    }

    fn fold(&mut self, intent: &Intent) -> Option<String> {
        if let Effect::ClaimIssue { issue_id } = &intent.effect {
            self.overlay.claim_issue(&intent.repo, issue_id);
        }
        if let Effect::MessageAgent { terminal, .. } = &intent.effect {
            self.overlay.message_terminal(terminal.clone());
            return Some(format!("message {terminal}"));
        }
        let Effect::LaunchAgent(launch) = &intent.effect else {
            return None;
        };
        let (LaunchIntent::HandOver { plan, .. } | LaunchIntent::Spec(plan) | LaunchIntent::Implement(plan)) =
            launch.as_ref()
        else {
            panic!("unexpected launch {launch:?}");
        };
        let act = if matches!(launch.as_ref(), LaunchIntent::HandOver { .. }) { "hand over" } else { "launch" };
        let address = format!("new-{}", self.overlay.launched_agents.len());
        let agent = term(&address, "/new", "working", Some(&plan.entry.harness), Some(&intent.repo));
        self.overlay.launched_agents.push(agent);
        Some(format!("{act} {}", plan.issue.issue_id))
    }
}

#[test]
fn a_waiting_agent_holds_no_slot_so_a_ready_issue_takes_it() {
    let green = repo("acme/green");
    let world = SlotWorld::new(
        claude_slots(1),
        slot_project(HeadCi::Unfinished, vec![issue_at(&green, 8, Stage::Ready)]),
        vec![daemon_agent("t5", WAITING_PATH, "#5", "implement", "idle")],
    );

    let intents = world.run(&Dispatch);

    assert_eq!(intents.len(), 2, "{intents:?}");
    let [LaunchIntent::Implement(plan)] = launches(&intents)[..] else {
        panic!("expected one implementing agent, got {intents:?}");
    };
    assert_eq!((&plan.issue.issue_id, plan.entry.harness.as_str()), (&IssueId::GitHub(8), "claude"));
    assert_eq!(intents[1], Intent::claim_issue(green.clone(), IssueId::GitHub(8), 0));
    let state = state_of(&world.view(), &green, &IssueId::GitLab(5)).expect("state");
    assert_eq!(state.conditions, [Condition::Ci]);
}

#[test]
fn a_second_agent_is_refused_for_an_issue_while_an_agent_carrying_its_fingerprint_is_live() {
    let green = repo("acme/green");
    let world = |status: &str| {
        let carrier = daemon_agent("t8", "/repo/.agents/worktrees/issue-8", "#8", "implement", status);
        let mut world = SlotWorld::new(
            claude_slots(2),
            plain_project(&green, vec![issue_at(&green, 8, Stage::Ready)]),
            vec![carrier],
        );
        world.ledger.fingerprints.insert((green.clone(), IssueId::GitHub(8)), issue_fingerprint("#8"));
        world
    };

    let live = forecast_dispatch(&world("working").view());
    let closed = forecast_dispatch(&world("").view());

    assert!(live.dispatched.is_empty(), "{live:?}");
    let waiting: Vec<(IssueId, Vec<Condition>)> =
        live.waiting.into_iter().map(|waiting| (waiting.issue.issue_id, waiting.conditions)).collect();
    assert_eq!(waiting, [(IssueId::GitHub(8), vec![Condition::FingerprintLive { terminal: "t8".to_owned() }])]);
    let dispatched: Vec<(&IssueId, &Fingerprint)> =
        closed.dispatched.iter().map(|plan| (&plan.issue.issue_id, &plan.fingerprint)).collect();
    assert_eq!(dispatched, [(&IssueId::GitHub(8), &issue_fingerprint("#8"))], "a shell left behind holds nothing");
}

#[test]
fn dispatch_takes_the_fingerprint_its_worktree_carries_and_waits_when_the_ledger_names_another() {
    let green = repo("acme/green");
    let issue = issue_at(&green, 8, Stage::Ready);
    let worktree = Checkout {
        path: PathBuf::from("/repo/.agents/worktrees/issue-8"),
        branch: issue.branch(),
        head: "h".to_owned(),
        fingerprint: Some(issue_fingerprint("#8")),
    };
    let project = ProjectWorld { checkouts: Observed::Fresh(vec![worktree]), ..plain_project(&green, vec![issue]) };
    let snapshot =
        WorldSnapshot { projects: vec![project], terminals: Vec::new(), current_hour: 14, now_epoch_secs: 1_000 };
    let (cfg, diff, overlay) = (claude_slots(1), WorldDiff::default(), PassOverlay::default());
    let lost = LedgerSnapshot::default();
    let mut other = LedgerSnapshot::default();
    other.fingerprints.insert((green, IssueId::GitHub(8)), fingerprint("rnmd-cccccc"));

    let adopted = forecast_dispatch(&WorldView {
        config: &cfg,
        snapshot: &snapshot,
        diff: &diff,
        ledger: &lost,
        overlay: &overlay,
    });
    let refused = forecast_dispatch(&WorldView {
        config: &cfg,
        snapshot: &snapshot,
        diff: &diff,
        ledger: &other,
        overlay: &overlay,
    });

    let fingerprints: Vec<&Fingerprint> = adopted.dispatched.iter().map(|plan| &plan.fingerprint).collect();
    assert_eq!(fingerprints, [&issue_fingerprint("#8")]);
    assert!(refused.dispatched.is_empty(), "{refused:?}");
    let reasons: Vec<&Condition> = refused.waiting.iter().flat_map(|waiting| &waiting.conditions).collect();
    let carries = Condition::WorktreeCarriesOther {
        path: PathBuf::from("/repo/.agents/worktrees/issue-8"),
        fingerprint: issue_fingerprint("#8"),
    };
    assert_eq!(reasons, [&carries]);
}

#[test]
fn a_due_ci_repair_takes_the_slot_back_and_the_ready_issue_waits_for_one() {
    // Setup
    let green = repo("acme/green");
    let mut world = SlotWorld::new(
        claude_slots(1),
        slot_project(failed_ci(), vec![issue_at(&green, 8, Stage::Ready)]),
        vec![daemon_agent("t5", WAITING_PATH, "#5", "implement", "idle")],
    );

    // Execute
    let intents = world.run(&CiRepair);
    world.overlay.message_terminal("t5");
    let forecast = forecast_dispatch(&world.view());

    // Assert
    assert!(
        matches!(&intents[..], [Intent { effect: Effect::MessageAgent { terminal, .. }, .. }] if terminal == "t5"),
        "{intents:?}"
    );
    assert!(forecast.dispatched.is_empty(), "{forecast:?}");
    let waiting: Vec<(IssueId, Vec<Condition>)> =
        forecast.waiting.into_iter().map(|waiting| (waiting.issue.issue_id, waiting.conditions)).collect();
    let full =
        HoldReason::HarnessFull { harness: "claude".to_owned(), slots: SlotUse { held: 1, planned: 0, limit: 1 } };
    let skipped = vec![SkippedEntry { entry: "claude/sonnet".to_owned(), reason: full }];
    assert_eq!(waiting, [(IssueId::GitHub(8), vec![Condition::NoFreeSlot { role: Role::Implementation, skipped }])]);
}

#[test]
fn a_ci_repair_for_an_agent_on_a_full_harness_is_held_and_never_launched_beside_it() {
    let world = SlotWorld::new(
        claude_slots(1),
        slot_project(failed_ci(), Vec::new()),
        vec![
            daemon_agent("t5", WAITING_PATH, "#5", "implement", "idle"),
            daemon_agent("t9", "/repo/.agents/worktrees/issue-9", "#9", "implement", "working"),
        ],
    );

    let intents = world.run(&CiRepair);

    let effects: Vec<&Effect> = intents.iter().map(|intent| &intent.effect).collect();
    assert_eq!(
        effects,
        [&Effect::HoldMessage(HeldMessage {
            terminal: "t5".to_owned(),
            about: "CI repair for pull request #50".to_owned(),
            reason: "no free claude slot (1 of 1 held)".to_owned(),
        })]
    );
}

#[test]
fn a_stack_message_for_an_agent_on_a_full_harness_is_held_while_the_base_still_moves() {
    let mut snapshot = stacked_world(RECORDED_BASE, merged_into_main(), Some("idle"));
    snapshot.terminals.push(term("t9", "/elsewhere", "working", Some("claude"), Some(&repo("acme/green"))));

    let intents = settle_stacks(&snapshot);

    let effects: Vec<&Effect> = intents.iter().map(|intent| &intent.effect).collect();
    let held = Effect::HoldMessage(HeldMessage {
        terminal: "t7".to_owned(),
        about: "the merge of pull request #87 under pull request #105".to_owned(),
        reason: "no free claude slot (1 of 1 held)".to_owned(),
    });
    assert_eq!(effects, [&move_onto_main(), &held]);
    assert!(intents.iter().all(|intent| intent.key.is_none()), "a held hand-over records nothing: {intents:?}");
}

#[test]
fn free_slots_go_to_pull_request_work_then_spec_handovers_then_the_queue() {
    let green = repo("acme/green");
    let pass = |slots| {
        let issues = vec![issue_at(&green, 6, Stage::InProgress), issue_at(&green, 8, Stage::Ready)];
        let mut world = SlotWorld::new(
            claude_slots(slots),
            ProjectWorld { spec_enabled: true, ..slot_project(failed_ci(), issues) },
            vec![
                daemon_agent("t5", WAITING_PATH, "#5", "implement", "idle"),
                daemon_agent("t6", "/repo/.agents/worktrees/issue-6", "#6", "spec", "done"),
            ],
        );
        world
            .ledger
            .awaiting_handover
            .insert((green.clone(), IssueId::GitHub(6)), submitted_spec(1, ruled(SpecVerdict::Approved)));
        world.ledger.fingerprints.insert((green.clone(), IssueId::GitHub(6)), issue_fingerprint("#6"));
        world.pass()
    };

    assert_eq!(pass(1), ["message t5"]);
    assert_eq!(pass(2), ["message t5", "hand over #6"]);
    assert_eq!(pass(3), ["message t5", "hand over #6", "launch #8"]);
}

/// Issue #5 of a specced project, whose resting spec agent submitted revision 1 of a spec in claim episode 2.
struct SpecReviewScene {
    config: DaemonConfig,
    project: ProjectWorld,
    terminals: Vec<TerminalInfo>,
    ledger: LedgerSnapshot,
    now: u64,
}

impl SpecReviewScene {
    fn with(review: SpecReview) -> Self {
        let green = repo("acme/green");
        let mut ledger = LedgerSnapshot::default();
        ledger.awaiting_handover.insert((green.clone(), IssueId::GitHub(5)), submitted_spec(2, review));
        ledger.fingerprints.insert((green.clone(), IssueId::GitHub(5)), issue_fingerprint("#5"));
        Self {
            config: DaemonConfig::parse(
                "[aeon]\n\n[harnesses.claude]\ndaytime_slots = 2\nnighttime_slots = 2\n\
                 default_model = \"sonnet\"\ndefault_effort = \"high\"\n",
            )
            .expect("config"),
            project: specced_project(&green, vec![issue_at(&green, 5, Stage::InProgress)]),
            terminals: vec![agent_on("t-spec", &green, "#5", "spec", "done"), aeon_at("t-aeon")],
            ledger,
            now: 1_000,
        }
    }

    fn denied() -> Self {
        Self::with(ruled(SpecVerdict::Denied))
    }

    fn pass(&self) -> Vec<Intent> {
        let snapshot = WorldSnapshot {
            projects: vec![self.project.clone()],
            terminals: self.terminals.clone(),
            current_hour: 14,
            now_epoch_secs: self.now,
        };
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        SpecHandover.reconcile(&WorldView {
            config: &self.config,
            snapshot: &snapshot,
            diff: &diff,
            ledger: &self.ledger,
            overlay: &overlay,
        })
    }

    /// Records the keys of `intents` as applied, as the mirror reads them back on the next pass.
    fn apply(&mut self, intents: &[Intent]) {
        let delivered = intents.iter().filter_map(|intent| intent.key.clone());
        for spec in self.ledger.awaiting_handover.values_mut() {
            spec.delivered.extend(delivered.clone());
        }
    }

    /// Returns what issue #5 waits for.
    fn conditions(&self) -> Vec<Condition> {
        let snapshot = WorldSnapshot {
            projects: vec![self.project.clone()],
            terminals: self.terminals.clone(),
            current_hour: 14,
            now_epoch_secs: self.now,
        };
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let view = WorldView {
            config: &self.config,
            snapshot: &snapshot,
            diff: &diff,
            ledger: &self.ledger,
            overlay: &overlay,
        };
        state_of(&view, &repo("acme/green"), &IssueId::GitHub(5))
            .map(|WorkState { conditions, .. }| conditions)
            .expect("state")
    }
}

fn submitted_spec(episode: u64, review: SpecReview) -> SubmittedSpec {
    SubmittedSpec { episode, revision: 1, review, delivered: BTreeSet::new() }
}

fn ruled(verdict: SpecVerdict) -> SpecReview {
    SpecReview::Ruled(SpecRuling { verdict, by: "aeon".to_owned(), reason: "It has no tests.".to_owned(), at: 900 })
}

fn aeon_at(address: &str) -> TerminalInfo {
    TerminalInfo {
        address: address.to_owned(),
        name: Some(AEON_TERMINAL_NAME.to_owned()),
        cwd: PathBuf::from("/repo"),
        status_state: "working".to_owned(),
        labels: BTreeMap::from([(AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned())]),
        activity: TerminalActivity::default(),
    }
}

/// Returns the terminal each message in `intents` goes to, with its text.
fn messages(intents: &[Intent]) -> Vec<(&str, String)> {
    intents
        .iter()
        .filter_map(|intent| {
            if let Effect::MessageAgent { terminal, purpose } = &intent.effect {
                Some((terminal.as_str(), purpose.message()))
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn a_spec_without_a_fingerprint_waits_before_the_aeon_is_asked_to_review_it() {
    // Setup
    let mut scene = SpecReviewScene::with(SpecReview::WithAeon);
    scene.ledger.fingerprints.clear();

    // Execute
    let intents = scene.pass();

    // Assert
    assert_eq!(intents, []);
    assert_eq!(scene.conditions(), [Condition::NoFingerprint]);
}

#[test]
fn a_spec_waits_for_the_aeon_however_long_the_review_takes() {
    // Setup
    let mut scene = SpecReviewScene::with(SpecReview::WithAeon);

    // Execute
    let first = scene.pass();
    scene.apply(&first);
    scene.now += 24 * 60 * 60;
    let a_day_later = scene.pass();

    // Assert
    let asked = messages(&first);
    assert_eq!(asked.len(), 1, "{first:?}");
    assert_eq!(asked[0].0, "t-aeon");
    assert!(asked[0].1.contains("egregore spec review 5 --deny"), "{}", asked[0].1);
    assert_eq!(a_day_later, [], "asked once, and no hand-over");
    assert_eq!(scene.conditions(), [Condition::SpecWithAeon]);
}

#[test]
fn an_aeon_that_starts_later_is_asked_about_a_spec_the_last_one_left() {
    // Setup
    let mut scene = SpecReviewScene::with(SpecReview::WithAeon);
    let first = scene.pass();
    scene.apply(&first);
    scene.terminals.pop();

    // Execute
    let between_aeons = (scene.pass(), scene.conditions());
    scene.terminals.push(aeon_at("t-next"));
    let with_the_next = scene.pass();

    // Assert
    assert_eq!(between_aeons, (Vec::new(), vec![Condition::NoLiveAeon]));
    assert_eq!(messages(&with_the_next)[0].0, "t-next");
}

#[test]
fn a_spec_goes_to_the_operator_when_no_aeon_is_configured_and_waits_there() {
    // Setup
    let mut scene = SpecReviewScene::with(SpecReview::WithAeon);
    scene.config.aeon = None;
    let mut held = SpecReviewScene::with(SpecReview::WithOperator);
    held.now += 24 * 60 * 60;

    // Execute
    let sent = scene.pass();
    let waiting = held.pass();

    // Assert
    assert_eq!(sent, [Intent::send_spec_to_operator(repo("acme/green"), IssueId::GitHub(5))]);
    assert_eq!((waiting, held.conditions()), (Vec::new(), vec![Condition::SpecWithOperator]));
}

#[test]
fn a_spec_goes_to_the_operator_and_not_to_a_live_aeon_when_only_the_operator_approves_specs() {
    // Setup
    let mut scene = SpecReviewScene::with(SpecReview::WithAeon);
    scene.project.spec_approval = SpecApproval::Operator;

    // Execute
    let sent = scene.pass();

    // Assert
    assert_eq!(sent, [Intent::send_spec_to_operator(repo("acme/green"), IssueId::GitHub(5))]);
    assert_eq!(scene.conditions(), [Condition::SpecWithOperator]);
}

#[test]
fn a_spec_goes_to_the_operator_whatever_the_approval_setting_when_no_aeon_is_configured() {
    for approval in [SpecApproval::Aeon, SpecApproval::Operator, SpecApproval::Both] {
        // Setup
        let mut scene = SpecReviewScene::with(SpecReview::WithAeon);
        scene.config.aeon = None;
        scene.project.spec_approval = approval;

        // Execute
        let sent = scene.pass();

        // Assert
        assert_eq!(sent, [Intent::send_spec_to_operator(repo("acme/green"), IssueId::GitHub(5))], "{approval:?}");
        assert_eq!(scene.conditions(), [Condition::SpecWithOperator], "{approval:?}");
    }
}

#[test]
fn a_denied_spec_goes_back_once_to_the_agent_that_wrote_it() {
    // Setup
    let mut scene = SpecReviewScene::denied();

    // Execute
    let first = scene.pass();
    scene.apply(&first);
    let second = scene.pass();

    // Assert
    let told = messages(&first);
    assert_eq!(told.len(), 1, "{first:?}");
    assert_eq!(told[0].0, "t-spec");
    assert!(told[0].1.contains("denied by aeon") && told[0].1.contains("It has no tests."), "{}", told[0].1);
    assert!(launches(&first).is_empty(), "a denied spec starts no implementing agent");
    assert!(second.is_empty(), "{second:?}");
}

#[test]
fn a_denied_spec_whose_agent_is_gone_starts_one_new_spec_agent_with_the_reason() {
    // Setup
    let mut scene = SpecReviewScene::denied();
    scene.terminals.remove(0);

    // Execute
    let first = scene.pass();
    scene.apply(&first);
    let second = scene.pass();

    // Assert
    let [LaunchIntent::Respec { plan, denial }] = launches(&first)[..] else {
        panic!("expected a new spec agent, got {first:?}");
    };
    assert_eq!(plan.issue.issue_id, IssueId::GitHub(5));
    assert_eq!(denial.reason(), "It has no tests.");
    assert!(second.is_empty(), "{second:?}");
}

#[test]
fn a_denied_spec_waits_while_its_agent_is_in_an_error_state() {
    // Setup
    let mut scene = SpecReviewScene::denied();
    scene.terminals[0].status_state = "error".to_owned();

    // Execute
    let intents = scene.pass();

    // Assert
    let errored = Condition::AgentErrored { terminal: "t-spec".to_owned(), with: AnswerFrom::Aeon };
    assert_eq!((intents, scene.conditions()), (Vec::new(), vec![errored]));
}

#[test]
fn stage_guard_reverts_ready_moves_by_anyone_but_the_maintainer() {
    let green = repo("acme/green");
    let mut by_agent = issue_at(&green, 10, Stage::Ready);
    by_agent.stage_actor = Some("egregore-servitor[bot]".to_owned());
    by_agent.previous_stage = Some(Stage::UnderSpecified);

    let mut by_maintainer = issue_at(&green, 11, Stage::Ready);
    by_maintainer.stage_actor = Some("acme".to_owned());

    let mut by_triage = issue_at(&green, 12, Stage::Ready);
    by_triage.stage_actor = Some("github-actions[bot]".to_owned());

    let snapshot = WorldSnapshot {
        projects: vec![plain_project(&green, vec![by_agent, by_maintainer, by_triage])],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let cfg = base_config();
    let (diff, ledger, overlay) = (WorldDiff::default(), LedgerSnapshot::default(), PassOverlay::default());
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    let intents = StageGuard.reconcile(&view);
    assert_eq!(intents.len(), 2);
    assert!(
        matches!(&intents[1].effect, Effect::RevertReadyStage { issue_id: IssueId::GitHub(12), .. }),
        "{intents:?}"
    );
    assert_eq!(intents[0].repo, green);
    assert_eq!(intents[0].key, None);
    let Effect::RevertReadyStage { issue_id, target, actor, note } = &intents[0].effect else {
        panic!("expected RevertReadyStage, got {:?}", intents[0].effect);
    };
    assert_eq!(*issue_id, IssueId::GitHub(10));
    assert_eq!(*target, Stage::UnderSpecified);
    assert_eq!(actor, "egregore-servitor[bot]");
    assert!(note.contains("egregore-servitor[bot]"), "{note}");
}

fn github_project(repo: &RepoId, issues: Vec<QueuedIssue>) -> ProjectWorld {
    ProjectWorld { issues: Observed::Fresh(issues), ..empty_project(repo.clone()) }
}

fn triaged(intents: &[Intent]) -> Vec<&IssueId> {
    intents
        .iter()
        .map(|intent| {
            let Effect::TriageIssue { issue_id } = &intent.effect else {
                panic!("expected issue triage, got {:?}", intent.effect);
            };
            issue_id
        })
        .collect()
}

#[test]
fn a_todo_issue_on_a_green_github_project_with_a_free_slot_is_triaged() {
    let green = repo("acme/green");
    let world =
        SlotWorld::new(claude_slots(1), github_project(&green, vec![issue_at(&green, 8, Stage::Triage)]), vec![]);

    let intents = world.run(&IssueTriage);

    assert_eq!(intents, vec![Intent::triage_issue(green, IssueId::GitHub(8))]);
}

#[test]
fn no_todo_issue_is_triaged_without_a_free_slot() {
    let green = repo("acme/green");
    let world =
        SlotWorld::new(claude_slots(0), github_project(&green, vec![issue_at(&green, 8, Stage::Triage)]), vec![]);

    assert_eq!(world.run(&IssueTriage), Vec::new());
}

#[test]
fn a_blocked_or_claimed_todo_issue_or_one_on_a_red_project_is_not_triaged() {
    let green = repo("acme/green");
    let blocked = QueuedIssue { open_blockers: vec!["#3".to_owned()], ..issue_at(&green, 8, Stage::Triage) };
    let blocked_world = SlotWorld::new(claude_slots(1), github_project(&green, vec![blocked]), vec![]);
    let mut claimed_world =
        SlotWorld::new(claude_slots(1), github_project(&green, vec![issue_at(&green, 8, Stage::Triage)]), vec![]);
    claimed_world.overlay.claim_issue(&green, &IssueId::GitHub(8));
    let red = ProjectWorld {
        default_branch_failure: Observed::Fresh(Some("https://ci.example/red".to_owned())),
        ..github_project(&green, vec![issue_at(&green, 8, Stage::Triage)])
    };
    let red_world = SlotWorld::new(claude_slots(1), red, vec![]);

    assert_eq!(blocked_world.run(&IssueTriage), Vec::new());
    assert_eq!(claimed_world.run(&IssueTriage), Vec::new());
    assert_eq!(red_world.run(&IssueTriage), Vec::new());
}

#[test]
fn a_linear_issue_awaiting_triage_is_left_to_linear() {
    let green = repo("acme/green");
    let linear = ProjectWorld {
        tracker: TrackerKind::Linear,
        ..plain_project(&green, vec![issue_at(&green, 8, Stage::Triage)])
    };
    let world = SlotWorld::new(claude_slots(1), linear, vec![]);

    assert_eq!(world.run(&IssueTriage), Vec::new());
}

#[test]
fn with_one_slot_only_the_higher_priority_todo_issue_is_triaged() {
    let green = repo("acme/green");
    let urgent = QueuedIssue { priority: Priority::Position(0), ..issue_at(&green, 9, Stage::Triage) };
    let world = SlotWorld::new(
        claude_slots(1),
        github_project(&green, vec![issue_at(&green, 8, Stage::Triage), urgent]),
        vec![],
    );

    let intents = world.run(&IssueTriage);

    assert_eq!(triaged(&intents), vec![&IssueId::GitHub(9)]);
}

#[test]
fn issues_of_projects_with_different_priority_lists_dispatch_by_position_and_then_by_age() {
    // Setup
    let (short, long) = (repo("acme/short"), repo("acme/long"));
    let names =
        |list: &[&str]| LabelNames::new("duplicate".to_owned(), list.iter().map(|name| (*name).to_owned()).collect());
    let short_names = names(&["now", "later"]);
    let long_names = names(&["a", "b", "c", "d", "e", "f"]);
    let labelled = |repo: &RepoId, names: &LabelNames, number: u64, label: &str, day: u8| QueuedIssue {
        priority: names.from_labels([label]),
        created_at: format!("2026-12-{day:02}T00:00:00Z"),
        ..issue_at(repo, number, Stage::Ready)
    };
    let mut queued = vec![
        labelled(&short, &short_names, 1, "bug", 1),
        labelled(&long, &long_names, 2, "f", 2),
        labelled(&long, &long_names, 3, "b", 3),
        labelled(&short, &short_names, 4, "later", 4),
        labelled(&short, &short_names, 5, "now", 5),
    ];
    let world = SlotWorld::new(claude_slots(1), plain_project(&short, Vec::new()), Vec::new());
    let slots = Slots::from_world(&world.view());
    let green = BTreeSet::from([short, long]);

    // Execute
    let mut dispatched = Vec::new();
    while let Some(plan) = select_next_dispatch(&world.config, &slots, &green, &BTreeSet::new(), &queued, 14, |_| {
        fingerprint("fxbg-aaaaaa")
    }) {
        queued.retain(|issue| issue.issue_id != plan.issue.issue_id);
        dispatched.push(plan.issue.issue_id);
    }

    // Assert
    assert_eq!(dispatched, [5, 3, 4, 2, 1].map(IssueId::GitHub));
}

#[test]
fn an_issue_triage_sent_back_leaves_the_queue_and_frees_its_slot_for_the_next() {
    let green = repo("acme/green");
    let urgent = QueuedIssue { priority: Priority::Position(0), ..issue_at(&green, 9, Stage::Triage) };
    let mut world = SlotWorld::new(
        claude_slots(1),
        github_project(&green, vec![issue_at(&green, 8, Stage::Triage), urgent]),
        vec![],
    );
    world.overlay.send_back(&green, &IssueId::GitHub(9));

    let intents = world.run(&IssueTriage);

    assert_eq!(triaged(&intents), vec![&IssueId::GitHub(8)]);
}

#[test]
fn an_issue_that_left_the_triage_stage_frees_its_slot_for_the_next() {
    // Setup
    let green = repo("acme/green");
    let mut world = SlotWorld::new(claude_slots(1), github_project(&green, todo_issues(&green, 8..=9)), vec![]);
    world.overlay.leave_triage_stage(&green, &IssueId::GitHub(8));

    // Execute
    let intents = world.run(&IssueTriage);

    // Assert
    assert_eq!(triaged(&intents), vec![&IssueId::GitHub(9)]);
}

fn todo_issues(repo: &RepoId, numbers: RangeInclusive<u64>) -> Vec<QueuedIssue> {
    numbers.map(|number| issue_at(repo, number, Stage::Triage)).collect()
}

#[test]
fn the_pass_triages_at_most_ten_issues_whether_they_passed_were_sent_back_were_asked_about_or_left_the_stage() {
    // Setup
    let green = repo("acme/green");
    let triaged_before = |passed: RangeInclusive<u64>, sent_back: RangeInclusive<u64>| {
        let mut world = SlotWorld::new(claude_slots(8), github_project(&green, todo_issues(&green, 1..=20)), vec![]);
        passed.for_each(|number| world.overlay.pass_triage(&green, &IssueId::GitHub(number)));
        sent_back.for_each(|number| world.overlay.send_back(&green, &IssueId::GitHub(number)));
        world.overlay.ask_about_issue(&green, &IssueId::GitHub(20), "thr-1".to_owned());
        world.overlay.leave_triage_stage(&green, &IssueId::GitHub(19));
        world
    };
    let nine = triaged_before(1..=3, 4..=7);
    let ten = triaged_before(1..=3, 4..=8);

    // Execute
    let after_nine = nine.run(&IssueTriage);
    let after_ten = ten.run(&IssueTriage);

    // Assert
    assert_eq!(triaged(&after_nine), vec![&IssueId::GitHub(8)]);
    assert_eq!(after_ten, Vec::new());
}

#[test]
fn twelve_free_slots_still_triage_only_ten_issues() {
    // Setup
    let green = repo("acme/green");
    let world = SlotWorld::new(claude_slots(12), github_project(&green, todo_issues(&green, 1..=12)), vec![]);

    // Execute
    let intents = world.run(&IssueTriage);

    // Assert
    assert_eq!(triaged(&intents).len(), 10);
}

#[test]
fn a_todo_issue_triage_commented_on_and_left_in_place_is_not_triaged_again_until_its_label_is_lifted() {
    let green = repo("acme/green");
    let judged = QueuedIssue {
        labels: vec![EgregoreLabel::UnderSpecified.name().to_owned()],
        ..issue_at(&green, 8, Stage::Triage)
    };
    let project = |on_fail, issues| ProjectWorld { triage_on_fail: on_fail, ..github_project(&green, issues) };
    let comment_only = SlotWorld::new(claude_slots(1), project(TriageOnFail::Comment, vec![judged.clone()]), vec![]);
    let lifted = SlotWorld::new(
        claude_slots(1),
        project(TriageOnFail::Comment, vec![issue_at(&green, 8, Stage::Triage)]),
        vec![],
    );
    let moved_back = SlotWorld::new(claude_slots(1), project(TriageOnFail::MoveAndComment, vec![judged]), vec![]);

    assert_eq!(triaged(&comment_only.run(&IssueTriage)), Vec::<&IssueId>::new());
    assert_eq!(triaged(&lifted.run(&IssueTriage)), vec![&IssueId::GitHub(8)]);
    assert_eq!(triaged(&moved_back.run(&IssueTriage)), vec![&IssueId::GitHub(8)]);
}

#[test]
fn dispatch_launches_a_github_todo_issue_only_once_it_passed_triage_in_the_pass() {
    let green = repo("acme/green");
    let todo = || vec![issue_at(&green, 8, Stage::Triage)];
    let untriaged = SlotWorld::new(claude_slots(1), github_project(&green, todo()), vec![]);
    let mut passed = SlotWorld::new(claude_slots(1), github_project(&green, todo()), vec![]);
    passed.overlay.pass_triage(&green, &IssueId::GitHub(8));
    let mut specced =
        SlotWorld::new(claude_slots(1), ProjectWorld { spec_enabled: true, ..github_project(&green, todo()) }, vec![]);
    specced.overlay.pass_triage(&green, &IssueId::GitHub(8));

    let intents = passed.run(&Dispatch);

    assert_eq!(untriaged.run(&Dispatch), Vec::new());
    assert!(matches!(launches(&intents)[..], [LaunchIntent::Implement(_)]), "{intents:?}");
    assert_eq!(intents[1], Intent::claim_issue(green, IssueId::GitHub(8), 0));
    assert!(matches!(launches(&specced.run(&Dispatch))[..], [LaunchIntent::Spec(_)]));
}

#[test]
fn triage_dispatch_starts_review_triage_only_on_a_forge_that_cannot_trigger_it() {
    // Setup
    let project = |slug: &str, forge: crate::config::ForgeKind| ProjectWorld {
        forge,
        tracker: TrackerKind::Forgejo,
        open_prs: Observed::Fresh(vec![passed_pr(12, "fix/bug")]),
        ..empty_project(repo(slug))
    };
    let snapshot = WorldSnapshot {
        projects: vec![
            project("acme/forgejo", crate::config::ForgeKind::Forgejo),
            ProjectWorld {
                review_runs: ReviewRuns::Daemon,
                ..project("acme/judged-here", crate::config::ForgeKind::Forgejo)
            },
            project("acme/github", crate::config::ForgeKind::GitHub),
        ],
        terminals: Vec::new(),
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let cfg = base_config();
    let diff = WorldDiff::default();
    let ledger = LedgerSnapshot::default();
    let overlay = PassOverlay::default();
    let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    // Execute
    let intents = TriageDispatch.reconcile(&view);

    // Assert
    assert_eq!(intents, vec![Intent::dispatch_triage(repo("acme/forgejo"), 12, "sha-12".to_owned())]);
}

#[test]
fn a_labelled_fork_head_is_judged_only_once_its_ci_passed() {
    // Setup
    let held =
        StatusVerdict { state: "failure".to_owned(), description: "Held".to_owned(), source: StatusSource::Ledger };
    let labelled = HeadReview { posted: Some(held.clone()), release: Some(HoldRelease::Labelled) };
    let judged = |ci| {
        let pr = OpenPullRequest { review_triage: Some(held.clone()), ci, ..open_pr(12, "contributor/fix", "main") };
        let project = ProjectWorld {
            review_runs: ReviewRuns::Daemon,
            head_reviews: Observed::Fresh(BTreeMap::from([(12, labelled.clone())])),
            ..project_with(repo("acme/app"), vec![pr], Observed::Skipped)
        };
        let snapshot =
            WorldSnapshot { projects: vec![project], terminals: Vec::new(), current_hour: 14, now_epoch_secs: 1_000 };
        let (config, diff, ledger, overlay) =
            (base_config(), WorldDiff::default(), Default::default(), Default::default());
        let view = WorldView { config: &config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
        ReviewJudgement.reconcile(&view).len()
    };

    // Execute
    let judgements = [judged(HeadCi::Other("failed".to_owned())), judged(HeadCi::Passed)];

    // Assert
    assert_eq!(judgements, [0, 1]);
}

#[test]
fn a_stored_verdict_is_posted_again_unless_the_forge_shows_its_outcome_and_description() {
    // Setup
    let verdict = |state: &str, description: &str| StatusVerdict {
        state: state.to_owned(),
        description: description.to_owned(),
        source: StatusSource::Ledger,
    };
    let asked = |stored: StatusVerdict, posted: Option<StatusVerdict>, release: Option<HoldRelease>| {
        let pr = OpenPullRequest {
            review_triage: Some(stored),
            ci: HeadCi::Passed,
            ..open_pr(12, "egregore/issue-1", "main")
        };
        let project = ProjectWorld {
            review_runs: ReviewRuns::Daemon,
            head_reviews: Observed::Fresh(BTreeMap::from([(12, HeadReview { posted, release })])),
            ..project_with(repo("acme/app"), vec![pr], Observed::Skipped)
        };
        let snapshot =
            WorldSnapshot { projects: vec![project], terminals: Vec::new(), current_hour: 14, now_epoch_secs: 1_000 };
        let (config, diff, ledger, overlay) =
            (base_config(), WorldDiff::default(), Default::default(), Default::default());
        let view = WorldView { config: &config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
        ReviewJudgement.reconcile(&view)
    };
    let held = || verdict("failure", "Held");
    let post = |stored| vec![Intent::post_review_verdict(repo("acme/app"), 12, "sha-12".to_owned(), stored)];

    // Execute
    let never_posted = asked(held(), None, None);
    let shown_in_gitlabs_word = asked(held(), Some(verdict("failed", "Held")), None);
    let another_reason = asked(held(), Some(verdict("failure", "CI has not passed")), None);
    let another_outcome = asked(held(), Some(verdict("success", "Held")), None);
    let passed_after_approval =
        asked(verdict("success", "Approved"), Some(verdict("success", "Approved")), Some(HoldRelease::Approved));

    // Assert
    assert_eq!(never_posted, post(held()));
    assert_eq!(shown_in_gitlabs_word, []);
    assert_eq!(another_reason, post(held()));
    assert_eq!(another_outcome, post(held()));
    assert_eq!(passed_after_approval, []);
}

#[test]
fn a_head_the_daemon_failed_to_judge_goes_behind_the_others_and_the_oldest_failure_comes_first() {
    // Setup
    let app = repo("acme/app");
    let prs: Vec<_> = [7, 8, 9]
        .map(|number| OpenPullRequest { ci: HeadCi::Passed, ..open_pr(number, "egregore/issue-1", "main") })
        .into();
    let unjudged = HeadReview { posted: None, release: None };
    let project = ProjectWorld {
        review_runs: ReviewRuns::Daemon,
        head_reviews: Observed::Fresh(prs.iter().map(|pr| (pr.number, unjudged.clone())).collect()),
        ..project_with(app.clone(), prs.clone(), Observed::Skipped)
    };
    let snapshot =
        WorldSnapshot { projects: vec![project], terminals: Vec::new(), current_hour: 14, now_epoch_secs: 1_000 };
    let judged_after = |failures: &[(usize, u64)]| {
        let failed = |&(index, failed_at): &(usize, u64)| {
            let failure = FailedJudgement { failed_at, reason: None };
            ((app.clone(), prs[index].number, prs[index].head_sha.clone()), failure)
        };
        let ledger =
            LedgerSnapshot { failed_judgements: failures.iter().map(failed).collect(), ..LedgerSnapshot::default() };
        let (config, diff, overlay) = (base_config(), WorldDiff::default(), PassOverlay::default());
        let view = WorldView { config: &config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
        let intents = ReviewJudgement.reconcile(&view);
        intents
            .into_iter()
            .filter_map(
                |intent| if let Effect::JudgeReview { pr_number, .. } = intent.effect { Some(pr_number) } else { None },
            )
            .collect::<Vec<_>>()
    };

    // Execute
    let judged = [judged_after(&[]), judged_after(&[(0, 900)]), judged_after(&[(0, 900), (1, 800), (2, 850)])];

    // Assert
    assert_eq!(judged, [[7], [8], [8]]);
}

fn letter(subject: &str, about: &str, text: &str) -> Letter {
    Letter {
        id: format!("{subject} {about}"),
        subject: subject.to_owned(),
        about: about.to_owned(),
        text: text.to_owned(),
        addressees: BTreeSet::new(),
    }
}

#[test]
fn board_mail_hands_a_servitor_all_its_news_in_one_message_and_nothing_it_was_already_messaged_beside() {
    // Setup
    let app = repo("acme/app");
    let named = |address: &str, name: &str| TerminalInfo {
        name: Some(name.to_owned()),
        ..agent_on(address, &app, "#5", "implement", "working")
    };
    let news = vec![letter("q-3", "the answer from aeon", "Use forks."), letter("thr-7", "approved", "Go on.")];
    let ledger = LedgerSnapshot {
        letters: BTreeMap::from([("ldthmrgp".to_owned(), news.clone()), ("qwrtzpsd".to_owned(), news)]),
        ..LedgerSnapshot::default()
    };
    let snapshot = WorldSnapshot {
        projects: vec![plain_project(&app, Vec::new())],
        terminals: vec![named("t1", "ldthmrgp"), named("t2", "qwrtzpsd"), named("t3", "bcdfghjk")],
        current_hour: 14,
        now_epoch_secs: 1_000,
    };
    let overlay = PassOverlay { messaged_terminals: BTreeSet::from(["t2".to_owned()]), ..PassOverlay::default() };
    let (config, diff) = (base_config(), WorldDiff::default());
    let view = WorldView { config: &config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    // Execute
    let intents = BoardMailDelivery.reconcile(&view);

    // Assert
    let [Intent { effect: Effect::MessageAgent { terminal, purpose }, .. }] = intents.as_slice() else {
        panic!("expected one message, got {intents:?}");
    };
    assert_eq!(terminal, "t1");
    assert_eq!(purpose.message(), "Use forks.\n\nGo on.");
    assert_eq!(purpose.describe(), "q-3 the answer from aeon, thr-7 approved");
}

#[test]
fn repair_of_failed_lints_hands_over_the_report_or_else_how_to_get_the_findings() {
    // Setup
    let failed = |report: Option<&str>| FailedLints {
        description: "Lints failed: comments".to_owned(),
        report: report.map(str::to_owned),
    };

    // Execute
    let findings = [failed(Some("the report")), failed(None)].map(|lints| lints.findings());

    // Assert
    assert_eq!(
        findings,
        ["the report", "Lints failed: comments. Run `egregore lint` to see what each failed lint found."]
    );
}

#[test]
fn board_news_waits_for_an_agent_that_was_asked_to_stop_even_with_a_slot_free() {
    // Setup
    let app = repo("acme/app");
    let agents = ["t-asked", "t-unasked"].map(|address| {
        let mut terminal = term(address, "/wt", "idle", Some("claude"), Some(&app));
        terminal.name = Some(address.to_owned());
        terminal
    });
    let mut ledger = LedgerSnapshot::default();
    for agent in &agents {
        let id = format!("thr-7 {}", agent.address);
        let (subject, about, text) = ("thr-7".to_owned(), "answered".to_owned(), "Go on.".to_owned());
        ledger
            .letters
            .insert(agent.address.clone(), vec![Letter { id, subject, about, text, addressees: BTreeSet::new() }]);
    }
    ledger.stop_requests = vec![StopRequest::of(&agents[0], 100)];
    let config = base_config();
    let snapshot =
        WorldSnapshot { projects: Vec::new(), terminals: agents.to_vec(), current_hour: 14, now_epoch_secs: 200 };
    let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
    let view = WorldView { config: &config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    // Execute
    let intents = BoardMailDelivery.reconcile(&view);

    // Assert
    let told: Vec<&str> = intents
        .iter()
        .filter_map(|intent| {
            let Effect::MessageAgent { terminal, .. } = &intent.effect else {
                return None;
            };
            Some(terminal.as_str())
        })
        .collect();
    assert_eq!(told, ["t-unasked"]);
}

#[test]
fn each_agent_with_an_open_stop_request_is_told_to_continue_and_no_other() {
    // Setup
    let app = repo("acme/app");
    let agents = ["t-asked", "t-unasked"].map(|address| {
        let mut terminal = term(address, "/wt", "idle", Some("claude"), Some(&app));
        terminal.labels.insert(STAGE_LABEL.to_owned(), "implement".to_owned());
        terminal.labels.insert(ISSUE_LABEL.to_owned(), "12".to_owned());
        terminal
    });
    let ledger = LedgerSnapshot { stop_requests: vec![StopRequest::of(&agents[0], 100)], ..LedgerSnapshot::default() };
    let config = base_config();
    let snapshot =
        WorldSnapshot { projects: Vec::new(), terminals: agents.to_vec(), current_hour: 14, now_epoch_secs: 200 };
    let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
    let view = WorldView { config: &config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

    // Execute
    let intents = ResumeStopped.reconcile(&view);

    // Assert
    let told: Vec<(&str, String)> = intents
        .iter()
        .filter_map(|intent| {
            let Effect::MessageAgent { terminal, purpose } = &intent.effect else {
                return None;
            };
            Some((terminal.as_str(), purpose.message()))
        })
        .collect();
    assert_eq!(told, [("t-asked", CONTINUE_MESSAGE.to_owned())]);
}

/// Returns a world at 1000 whose pull request failed CI at 900, so the delay after that failure ends at 1500.
fn young_failure(change: impl FnOnce(&mut OpenPullRequest, &mut ProjectWorld)) -> SlotWorld {
    let mut pr = failed_pr(50, WAITING_BRANCH);
    fail_ci_at_900(&mut pr, |_| {});
    let mut project = slot_project(failed_ci(), Vec::new());
    change(&mut pr, &mut project);
    project.open_prs = Observed::Fresh(vec![pr]);
    SlotWorld::new(claude_slots(1), project, Vec::new())
}

fn fail_ci_at_900(pr: &mut OpenPullRequest, change: impl FnOnce(&mut CiFailure)) {
    if let HeadCi::Failed(failure) = &mut pr.ci {
        failure.failed_at_epoch_secs = 900;
        change(failure);
    }
}

#[test]
fn a_young_failure_is_repaired_once_the_failures_in_a_row_outlived_the_delay() {
    // Setup
    let first_failure = young_failure(|_, _| {});
    let second_failure = young_failure(|_, project| {
        project.failing_since = Observed::Fresh(BTreeMap::from([(50, 400)]));
    });

    // Execute
    let after_one = (first_failure.run(&CiRepair).len(), waiting_repairs(&first_failure.view()));
    let after_two = (second_failure.run(&CiRepair).len(), waiting_repairs(&second_failure.view()));

    // Assert
    let waiting = WaitingRepair {
        repo: repo("acme/green"),
        pr_number: 50,
        head_sha: "sha-50".to_owned(),
        workflow_name: "CI".to_owned(),
        failing_since_epoch_secs: 900,
        starts_at: 1_500,
    };
    assert_eq!(after_one, (0, vec![waiting]));
    assert_eq!(after_two, (1, Vec::new()));
}

#[test]
fn an_unfinished_run_holds_the_repair_however_long_the_workflow_has_been_failing() {
    // Setup
    let world = young_failure(|pr, project| {
        fail_ci_at_900(pr, |failure| failure.has_newer_run = true);
        project.failing_since = Observed::Fresh(BTreeMap::from([(50, 100)]));
    });

    // Execute
    let intents = world.run(&CiRepair);

    // Assert
    assert_eq!(intents, []);
    assert_eq!(waiting_repairs(&world.view()), []);
}

#[test]
fn only_a_ci_failure_that_the_delay_alone_holds_needs_its_earlier_runs() {
    // Setup
    let numbers = |world: &SlotWorld| -> Vec<u64> {
        let view = world.view();
        delayed_ci_failures(&view, &world.snapshot.projects[0]).iter().map(|(pr, _)| pr.number).collect()
    };
    let young = young_failure(|_, _| {});
    let mut due = young_failure(|_, _| {});
    due.snapshot.now_epoch_secs = 1_500;
    let others = [
        due,
        young_failure(|pr, _| fail_ci_at_900(pr, |failure| failure.has_newer_run = true)),
        young_failure(|pr, _| pr.origin = PullRequestOrigin::Fork),
        young_failure(|pr, _| pr.ci = HeadCi::Passed),
        young_failure(|pr, _| {
            let verdict = ci_verdict("failure", "Lints failed: comments");
            pr.lints = Some(CommitStatus { verdict, target_url: String::new(), created_at_epoch_secs: 900 });
        }),
    ];

    // Execute
    let needed = numbers(&young);
    let not_needed: Vec<Vec<u64>> = others.iter().map(numbers).collect();

    // Assert
    assert_eq!(needed, [50]);
    assert!(not_needed.iter().all(Vec::is_empty), "{not_needed:?}");
}
