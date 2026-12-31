//! Publishes the work of a project that a test writes, as a pass does.

use std::collections::BTreeSet;
use std::path::PathBuf;

use egregore_contracts::TerminalInfo;
use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::{ProjectConfig, ReviewRuns};
use egregore_factory_rules::daemon::reconciler::forecast_dispatch;
use egregore_factory_rules::daemon::work_state::WorkStates;
use egregore_factory_rules::daemon::world::{
    LedgerSnapshot, LintRequirement, Observed, PassOverlay, ProjectWorld, WorldDiff, WorldSnapshot, WorldView,
};
use egregore_factory_rules::daemon::{DaemonConfig, QueuedIssue};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::labels::Priority;
use egregore_factory_rules::ports::{
    Approval, HeadCi, IssueId, Mergeability, OpenPullRequest, PullRequestOrigin, RepoId, Stage, StatusSource,
    StatusVerdict,
};
use egregore_factory_workflows::daemon::ProjectHandle;
use egregore_factory_workflows::operator_work::VerdictSource;
use egregore_factory_workflows::work_registry::WorkRegistry;

pub(crate) struct Unlogged;

impl DaemonLog for Unlogged {
    fn record(&self, _: &DaemonEvent<'_>) -> egregore_factory_rules::error::Result<()> {
        Ok(())
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }
}

/// Publishes `project` with the agents in `terminals` to `registry`.
pub(crate) fn publish(registry: &WorkRegistry, project: ProjectWorld, terminals: Vec<TerminalInfo>) {
    let repo = project.repo.clone();
    let forge = GitHubAdapter::new(repo.clone(), "token");
    let handle = ProjectHandle {
        repo,
        path: PathBuf::from("/app"),
        config: ProjectConfig::parse("").expect("project config"),
        tracker: &forge,
        forge: &forge,
    };
    let snapshot = WorldSnapshot { projects: vec![project], terminals, current_hour: 14, now_epoch_secs: 100 };
    let machine = "[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n";
    let view = WorldView {
        config: &DaemonConfig::parse(machine).expect("machine config"),
        snapshot: &snapshot,
        diff: &WorldDiff::default(),
        ledger: &LedgerSnapshot::default(),
        overlay: &PassOverlay::default(),
    };
    let states = WorkStates::read(&view, &forecast_dispatch(&view));
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let verdicts = VerdictSource { ledger: &ledger, log: &Unlogged };
    registry.publish((&view, &states), &[handle], None, verdicts).expect("published");
}

/// Returns the open issue `#number` of `repo` at `stage`.
pub(crate) fn issue(repo: &RepoId, number: u64, stage: Stage) -> QueuedIssue {
    QueuedIssue {
        repo: repo.clone(),
        issue_id: IssueId::GitHub(number),
        stage,
        title: "Load the manifest".to_owned(),
        priority: Priority::Position(1),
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

/// Returns `repo` as it lists `issues` and nothing else.
pub(crate) fn listing(repo: &RepoId, issues: Vec<QueuedIssue>) -> ProjectWorld {
    ProjectWorld {
        comment_signature: String::new(),
        repo: repo.clone(),
        spec_enabled: false,
        spec_approval: Default::default(),
        adversarial_review: Default::default(),
        ci: Default::default(),
        auto_merge: Default::default(),
        default_branch: "main".to_owned(),
        forge: Default::default(),
        tracker: Default::default(),
        triage_on_fail: Default::default(),
        maintainer: "acme".to_owned(),
        default_branch_failure: Observed::Fresh(None),
        issues: Observed::Fresh(issues),
        unstaged: BTreeSet::new(),
        pickup_issues: Observed::Skipped,
        closed_issues: Observed::Fresh(Vec::new()),
        open_prs: Observed::Fresh(Vec::new()),
        closed_prs: Observed::Fresh(Vec::new()),
        worktrees: Observed::Fresh(Vec::new()),
        checkouts: Observed::Fresh(Vec::new()),
        comments: Observed::Fresh(Vec::new()),
        stacked_prs: Observed::Skipped,
        merge_state: Observed::Skipped,
        failed_runs: Observed::Skipped,
        review_runs: ReviewRuns::Ci,
        head_reviews: Observed::Skipped,
        triage_statuses: Observed::Skipped,
        failing_since: Observed::Skipped,
        mentioned_issues: Observed::Skipped,
        lints: LintRequirement::NotRequired,
        lint_reports: Observed::Skipped,
    }
}

/// Returns the open pull request `number`, which review triage held at `head_sha`.
pub(crate) fn held_pull_request(number: u64, head_sha: &str, origin: PullRequestOrigin) -> OpenPullRequest {
    OpenPullRequest {
        lints: None,
        number,
        title: "Load the plugins".to_owned(),
        opened_at: None,
        head_sha: head_sha.to_owned(),
        head_ref: "plugins".to_owned(),
        base_ref: "main".to_owned(),
        labels: Vec::new(),
        ci: HeadCi::Passed,
        review_triage: Some(StatusVerdict {
            state: "failure".to_owned(),
            description: "Classifier held diff".to_owned(),
            source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
        }),
        body: String::new(),
        label_actors: Vec::new(),
        mergeable: Mergeability::Clean,
        approval: Approval::None,
        origin,
        unresolved_threads: false,
    }
}
