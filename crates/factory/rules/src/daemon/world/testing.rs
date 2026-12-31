use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{FINGERPRINT_LABEL, LedgerSnapshot, LintRequirement, Observed, ProjectWorld, WorldSnapshot};
use crate::config::{
    AdversarialReviewConfig, AutoMergeMode, CiConfig, ForgeKind, ReviewRuns, SpecApproval, TrackerKind, TriageOnFail,
};
use crate::daemon::comment_handover::branch_issue;
use crate::daemon::implementing_agent::innermost_checkout;
use crate::daemon::{QueuedIssue, Stage};
use crate::fingerprint::{Fingerprint, with_marker};
use crate::labels::Priority;
use crate::ports::{
    Approval, Checkout, ChosenIssue, ChosenIssues, HeadCi, IssueAction, IssueChoice, IssueId, Mergeability,
    OpenPullRequest, PullRequestOrigin, RepoId, StatusSource, StatusVerdict,
};
use crate::templates::COMMENT_SIGNATURE;

/// Returns a GitHub project with a green default branch, no work, no merges, and no lints.
pub(crate) fn empty_project(repo: RepoId) -> ProjectWorld {
    ProjectWorld {
        maintainer: repo.owner.clone(),
        repo,
        comment_signature: COMMENT_SIGNATURE.shipped().to_owned(),
        spec_enabled: false,
        spec_approval: SpecApproval::default(),
        adversarial_review: AdversarialReviewConfig::default(),
        ci: CiConfig::default(),
        auto_merge: AutoMergeMode::Off,
        default_branch: "main".to_owned(),
        forge: ForgeKind::GitHub,
        tracker: TrackerKind::GitHub,
        triage_on_fail: TriageOnFail::default(),
        default_branch_failure: Observed::Fresh(None),
        issues: Observed::Fresh(Vec::new()),
        unstaged: BTreeSet::new(),
        pickup_issues: Observed::Fresh(BTreeSet::new()),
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
        lint_reports: Observed::Fresh(BTreeMap::new()),
    }
}

/// Returns the choices of an operator who paused `issue` in `repo`, and chose nothing else.
pub(crate) fn paused_issue(repo: RepoId, issue: IssueId) -> ChosenIssues {
    let choice = IssueChoice::default().after(IssueAction::Pause, 900);
    ChosenIssues::from([((repo, issue), ChosenIssue { choice, change: None })])
}

/// Returns an unblocked issue without a priority or a label.
pub(crate) fn queued_issue(repo: RepoId, issue_id: IssueId, stage: Stage) -> QueuedIssue {
    QueuedIssue {
        repo,
        title: format!("Issue {issue_id}"),
        issue_id,
        stage,
        priority: Priority::Unset,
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

/// Returns an open pull request that passed CI, merges cleanly, and has no `Review triage` or `Lints` status.
pub(crate) fn passed_pr(number: u64, head_ref: &str) -> OpenPullRequest {
    OpenPullRequest {
        opened_at: None,
        number,
        title: format!("Fix {number}"),
        head_sha: format!("sha-{number}"),
        head_ref: head_ref.to_owned(),
        base_ref: "main".to_owned(),
        labels: Vec::new(),
        ci: HeadCi::Passed,
        review_triage: None,
        lints: None,
        body: String::new(),
        label_actors: Vec::new(),
        mergeable: Mergeability::Clean,
        approval: Approval::None,
        origin: PullRequestOrigin::SameRepository,
        unresolved_threads: false,
    }
}

/// Returns a verdict that GitHub Actions posted, which a GitHub project trusts.
pub(crate) fn ci_verdict(state: &str, description: &str) -> StatusVerdict {
    StatusVerdict {
        state: state.to_owned(),
        description: description.to_owned(),
        source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
    }
}

/// Returns the fingerprint the fixtures give the work on `branch`.
pub(crate) fn branch_fingerprint(branch: &str) -> Fingerprint {
    let name: String =
        branch.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    Fingerprint::parse(&format!("{name}-aaaaaa")).unwrap_or_else(|| panic!("no fingerprint for `{branch}`"))
}

/// Makes the work in every managed worktree, under `.agents/worktrees/`, the factory's: the worktree, the agents
/// in it, the open pull requests on its branch and the ledger all carry the branch's fingerprint. The main checkout
/// stays unfingerprinted, as a hand-made checkout is.
pub(crate) fn fingerprint_factory_work(snapshot: &mut WorldSnapshot, ledger: &mut LedgerSnapshot) {
    let mut managed: Vec<Checkout> = Vec::new();
    for project in &mut snapshot.projects {
        let issues = project.issues.as_ref().cloned().unwrap_or_default();
        let tracker = project.tracker;
        let Observed::Fresh(checkouts) = &mut project.checkouts else {
            continue;
        };
        for (index, checkout) in checkouts.iter_mut().filter(|c| is_managed(&c.path)).enumerate() {
            let fingerprint = branch_fingerprint(&checkout.branch);
            checkout.fingerprint = Some(fingerprint.clone());
            let issue = branch_issue(&checkout.branch, &issues, tracker)
                .unwrap_or_else(|| IssueId::Linear(format!("WORK-{index}")));
            ledger.fingerprints.insert((project.repo.clone(), issue), fingerprint.clone());
            if let Observed::Fresh(open_prs) = &mut project.open_prs {
                for pr in open_prs.iter_mut().filter(|pr| pr.head_ref == checkout.branch) {
                    pr.body = with_marker(&pr.body, &fingerprint);
                }
            }
            managed.push(checkout.clone());
        }
    }
    let managed: Vec<&Checkout> = managed.iter().collect();
    for terminal in &mut snapshot.terminals {
        if let Some(fingerprint) = innermost_checkout(&terminal.cwd, &managed).and_then(|c| c.fingerprint.as_ref()) {
            terminal.labels.insert(FINGERPRINT_LABEL.to_owned(), fingerprint.to_string());
        }
    }
}

fn is_managed(path: &Path) -> bool {
    path.to_string_lossy().contains("/.agents/worktrees/")
}
