//! Each default watcher decides from a hand-built snapshot and a real ledger, without touching a forge.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use egregore_adapters::ledger::SqliteLedger;
use egregore_domain::daemon::action::{Action, CLAIM, issue_subject};
use egregore_domain::daemon::snapshot::{ProjectSnapshot, Snapshot, WorktreeState};
use egregore_domain::daemon::watchers::{CiRepair, Dispatch, Watcher, WorktreeCleanup};
use egregore_domain::daemon::{DaemonConfig, IssueStage, QueuedIssue};
use egregore_domain::daemon_log::CleanupReason;
use egregore_domain::labels::Priority;
use egregore_domain::ports::{
    AgentLaunchSpec, CiFailure, HeadCi, IssueId, LedgerStore, ManagedWorktree, OpenPullRequest, PullRequestBranchState,
    RepoId, TerminalInfo,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const NOW: u64 = 1_796_385_600;

fn repo() -> RepoId {
    RepoId { owner: "acme".to_owned(), name: "app".to_owned() }
}

fn config(slots: usize) -> TestResult<DaemonConfig> {
    let toml = format!(
        "ci_repair_delay_minutes = 10\nmax_ci_repair_attempts = 2\n\n[[harnesses]]\nname = \"claude\"\n\
         daytime_slots = {slots}\nnighttime_slots = {slots}\n"
    );
    Ok(DaemonConfig::parse(&toml)?)
}

fn project() -> ProjectSnapshot {
    ProjectSnapshot {
        repo: repo(),
        default_branch_failure: None,
        issues: Vec::new(),
        open_prs: Vec::new(),
        closed_prs: Vec::new(),
        worktrees: Vec::new(),
    }
}

fn snapshot(project: ProjectSnapshot) -> Snapshot {
    Snapshot {
        projects: vec![project],
        terminals: Vec::new(),
        cooling_harnesses: BTreeSet::new(),
        current_hour: 14,
        now_epoch_secs: NOW,
        launched_branches: BTreeSet::new(),
    }
}

fn worktree(slug: &str, pull_request: PullRequestBranchState) -> WorktreeState {
    WorktreeState {
        worktree: ManagedWorktree {
            path: PathBuf::from(format!("/repo/.agents/worktrees/{slug}")),
            branch: format!("egregore/{slug}"),
            head: format!("sha-{slug}"),
        },
        pull_request,
        dirty: false,
    }
}

fn terminal(address: &str, cwd: &str, harness: Option<&str>) -> TerminalInfo {
    let labels = harness.map(|h| BTreeMap::from([("egregore.harness".to_owned(), h.to_owned())])).unwrap_or_default();
    TerminalInfo { address: address.to_owned(), cwd: PathBuf::from(cwd), status_state: "idle".to_owned(), labels }
}

fn issue(number: u64, stage: IssueStage) -> QueuedIssue {
    QueuedIssue {
        repo: repo(),
        issue_id: IssueId::GitHub(number),
        stage,
        title: format!("Issue {number}"),
        priority: Priority::P1,
        issue_type: None,
        labels: Vec::new(),
        created_at: format!("2026-12-0{number}T00:00:00Z"),
        branch_hint: None,
        open_blockers: Vec::new(),
    }
}

fn failed_pr(number: u64, failed_at: u64) -> OpenPullRequest {
    OpenPullRequest {
        number,
        head_sha: format!("sha-{number}"),
        head_ref: format!("fix/{number}"),
        labels: Vec::new(),
        ci: HeadCi::Failed(CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: format!("https://ci.example/{number}"),
            failed_at_epoch_secs: failed_at,
            has_newer_run: false,
        }),
        review_triage: None,
        new_comments: Vec::new(),
    }
}

fn watch(watcher: &dyn Watcher, config: &DaemonConfig, snapshot: &Snapshot) -> TestResult<Vec<Action>> {
    let ledger = SqliteLedger::open_in_memory()?;
    Ok(watcher.watch(config, snapshot, &ledger)?)
}

#[test]
fn cleanup_removes_only_clean_finished_worktrees_that_no_person_occupies() -> TestResult {
    let mut state = project();
    state.worktrees = vec![
        worktree("merged", PullRequestBranchState::Merged),
        worktree("closed", PullRequestBranchState::Closed),
        worktree("dirty", PullRequestBranchState::Merged),
        worktree("open", PullRequestBranchState::Open),
        worktree("by-hand", PullRequestBranchState::Merged),
    ];
    state.worktrees[2].dirty = true;
    let mut snapshot = snapshot(state);
    snapshot.terminals = vec![
        terminal("t1", "/repo/.agents/worktrees/merged/src", Some("claude")),
        terminal("t2", "/repo/.agents/worktrees/by-hand", None),
    ];

    let actions = watch(&WorktreeCleanup, &config(1)?, &snapshot)?;

    let removed: Vec<(String, CleanupReason, Vec<String>)> = actions
        .into_iter()
        .filter_map(|action| {
            if let Action::RemoveWorktree { worktree, reason, terminals, .. } = action {
                Some((worktree.branch, reason, terminals))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        removed,
        [
            ("egregore/merged".to_owned(), CleanupReason::PullRequestMerged, vec!["t1".to_owned()]),
            ("egregore/closed".to_owned(), CleanupReason::PullRequestClosed, Vec::new()),
        ]
    );
    Ok(())
}

#[test]
fn removing_a_worktree_again_at_a_new_head_is_a_new_event() {
    let removal = |head: &str| Action::RemoveWorktree {
        repo: repo(),
        worktree: ManagedWorktree {
            path: PathBuf::from("/wt/issue-1"),
            branch: "egregore/issue-1".to_owned(),
            head: head.to_owned(),
        },
        reason: CleanupReason::PullRequestClosed,
        terminals: Vec::new(),
    };

    assert_eq!(removal("abc").key(), removal("abc").key());
    assert_ne!(removal("abc").key(), removal("def").key());
}

#[test]
fn dispatch_pauses_a_red_project_and_launches_nothing_there() -> TestResult {
    let mut state = project();
    state.default_branch_failure = Some("https://ci.example/red".to_owned());
    state.issues = vec![issue(1, IssueStage::Ready)];

    let actions = watch(&Dispatch, &config(2)?, &snapshot(state))?;

    assert_eq!(actions, [Action::PauseDispatch { repo: repo(), failed_run_url: "https://ci.example/red".to_owned() }]);
    Ok(())
}

#[test]
fn dispatch_launches_and_claims_each_ready_issue_while_slots_last() -> TestResult {
    let mut state = project();
    state.issues = vec![issue(1, IssueStage::Ready), issue(2, IssueStage::Triage), issue(3, IssueStage::Ready)];
    state.issues.push(issue(4, IssueStage::InProgress));

    let actions = watch(&Dispatch, &config(1)?, &snapshot(state))?;

    let summary: Vec<String> = actions
        .iter()
        .map(|action| match action {
            Action::Launch { plan, episode } => format!("launch {} episode {episode}", plan.issue.issue_id),
            Action::Claim { issue_id, episode, .. } => format!("claim {issue_id} episode {episode}"),
            other @ (Action::RemoveWorktree { .. } | Action::PauseDispatch { .. } | Action::RepairCi { .. }) => {
                format!("{other:?}")
            }
        })
        .collect();
    assert_eq!(summary, ["launch #1 episode 0", "claim #1 episode 0"]);
    Ok(())
}

#[test]
fn an_issue_claimed_before_starts_a_new_dispatch_episode() -> TestResult {
    let ledger = SqliteLedger::open_in_memory()?;
    let earlier_claim = Action::Claim { repo: repo(), issue_id: IssueId::GitHub(1), episode: 0 };
    ledger.record_action(&earlier_claim.key(), NOW - 600)?;
    let mut state = project();
    state.issues = vec![issue(1, IssueStage::Ready)];

    let actions = Dispatch.watch(&config(1)?, &snapshot(state), &ledger)?;

    assert_eq!(ledger.count_actions(CLAIM, &issue_subject(&repo(), &IssueId::GitHub(1)))?, 1);
    assert!(matches!(actions.as_slice(), [Action::Launch { episode: 1, .. }, Action::Claim { episode: 1, .. }]));
    Ok(())
}

#[test]
fn an_agent_launched_this_pass_holds_its_slot_for_later_decisions() -> TestResult {
    let mut state = project();
    state.issues = vec![issue(1, IssueStage::Ready)];
    let mut snapshot = snapshot(state);
    snapshot.add_agent(
        &AgentLaunchSpec {
            name: "pr-9".to_owned(),
            repo: repo(),
            harness: "claude".to_owned(),
            model: String::new(),
            effort: String::new(),
            issue_id: IssueId::GitHub(9),
            worktree: PathBuf::from("/repo/.agents/worktrees/pr-9"),
            branch: "fix/9".to_owned(),
            prompt: String::new(),
            cargo_target_dir: None,
        },
        "t9".to_owned(),
    );

    let actions = watch(&Dispatch, &config(1)?, &snapshot)?;

    assert!(actions.is_empty(), "{actions:?}");
    assert!(snapshot.busy_branches().contains(&(repo(), "fix/9".to_owned())));
    Ok(())
}

#[test]
fn ci_repair_names_the_next_attempt_and_skips_a_branch_an_agent_works_on() -> TestResult {
    let ledger = SqliteLedger::open_in_memory()?;
    ledger.record_ci_repair_attempt("acme/app", 21, "sha-21", "CI", "0")?;
    let mut state = project();
    state.open_prs = vec![failed_pr(21, NOW - 1200), failed_pr(22, NOW - 1200)];
    let mut snapshot = snapshot(state);
    snapshot.launched_branches.insert((repo(), "fix/22".to_owned()));

    let actions = CiRepair.watch(&config(2)?, &snapshot, &ledger)?;

    let repairs: Vec<(u64, u32)> = actions
        .iter()
        .filter_map(|action| {
            if let Action::RepairCi { candidate, .. } = action {
                Some((candidate.pr_number, candidate.attempt))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(repairs, [(21, 2)]);
    Ok(())
}
