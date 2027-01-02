//! Central typed resource mirrors refreshing project and terminal state concurrently per pass.

use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use egregore_contracts::{Cooldown, board_name};
use egregore_factory_rules::adversarial_review::{ChangeReview, ReviewQuestion};
use egregore_factory_rules::config::{ProjectConfig, ReviewRuns, TrackerKind};
use egregore_factory_rules::daemon::comment_handover::{comment_key, watched_targets};
use egregore_factory_rules::daemon::conflict_handover::conflicts_with_default_branch;
use egregore_factory_rules::daemon::effect::{
    AppliedEffect, EffectKey, EffectKind, conflict_subject, episode_key, failed_judgement_key, handover_key,
    issue_subject, operator_send_back_key, pr_subject, reapproval_new_head,
};
use egregore_factory_rules::daemon::failure_streak::failing_since;
use egregore_factory_rules::daemon::implementing_agent::ImplementingAgent;
use egregore_factory_rules::daemon::lint_gate::uncleared_lints;
use egregore_factory_rules::daemon::mentions::{issues_to_look_up, mention_letters, mention_notice_key, subjects_of};
use egregore_factory_rules::daemon::merge_queue::{is_merge_candidate, notice_key};
use egregore_factory_rules::daemon::reconciler::{delayed_ci_failures, returned_issues_to_look_up};
use egregore_factory_rules::daemon::repair_fingerprint::issues_to_check;
use egregore_factory_rules::daemon::stall::{EndedCooldown, LabelledAgent, RecordedPause, advance_activity};
use egregore_factory_rules::daemon::world::{
    FailedJudgement, HeadReview, LedgerSnapshot, LintRequirement, MentionedIssue, MergeState, Observed, PassOverlay,
    ProjectWorld, Resource, ResourceSet, SourceFailure, StackedPullRequest, SubmittedSpec, WorktreeState, WorldDiff,
    WorldSnapshot, WorldView, watched_state,
};
use egregore_factory_rules::daemon::{DaemonConfig, QueuedIssue};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    ActivityMark, ArchonWorktree, BranchUpdate, Checkout, ChosenIssue, ChosenIssues, ClosedPullRequest, CodeForge,
    CommitStatus, ForgeComment, FoundIssues, HeadCi, IssueId, IssueState, Letter, Mention, MirrorStore, ObservedPr,
    OpenPullRequest, ProjectMirrorState, PullRequestAction, PullRequestBranchState, PullRequestChanges,
    RecordedPullRequest, RepoId, ReviewAnswer, ReviewVerdicts, ShownPullRequest, SpecOnBoard, StackedBase, Stage,
    StallAnswer, StalledRun, StatusVerdict, StopRequest, StoredReviewVerdict, TerminalInfo, WorktreeManager,
};
use egregore_factory_rules::templates::{COMMENT_SIGNATURE, TemplateScope};
use egregore_factory_rules::triage::classifiers::load_lints;
use egregore_factory_rules::triage::lints::{is_lint_failure, is_lint_hold, report_on_head, trusted_reports};
use egregore_factory_rules::triage::review_rules::{CheckConclusion, REVIEW_TRIAGE, is_sent_back};

use super::{DaemonDeps, ProjectHandle};
use crate::claim::claim_episode;
use crate::cooldown::ended_cooldowns;
use crate::lint::has_lints_job;
use crate::triage::review::hold_release;

/// Thread-safe pure-RAM implementation of [`MirrorStore`] keeping mirror cursors and observed pull requests in daemon
/// memory.
#[derive(Debug, Default)]
pub struct InMemoryMirrorStore {
    by_repo: Mutex<BTreeMap<RepoId, ProjectMirrorState>>,
}

impl InMemoryMirrorStore {
    /// Creates an empty in-memory mirror store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<MutexGuard<'_, BTreeMap<RepoId, ProjectMirrorState>>> {
        self.by_repo.lock().map_err(|err| Error::Ipc(format!("mirror store lock poisoned: {err}")))
    }
}

impl MirrorStore for InMemoryMirrorStore {
    fn load_project_mirror(&self, repo: &RepoId) -> Result<ProjectMirrorState> {
        Ok(self.lock()?.get(repo).cloned().unwrap_or_default())
    }

    fn save_project_mirror(&self, repo: &RepoId, state: &ProjectMirrorState) -> Result<()> {
        self.lock()?.insert(repo.clone(), state.clone());
        Ok(())
    }

    fn open_pull_request_on_branch(&self, repo: &RepoId, branch: &str) -> Result<Option<u64>> {
        Ok(self
            .lock()?
            .get(repo)
            .and_then(|state| state.observed_prs.iter().filter(|pr| pr.head_ref == branch).map(|pr| pr.number).max()))
    }
}

/// Names the terminal listing in the `CallFailed` line, which the daemon loop reads to skip listing them again.
pub(super) const LIST_TERMINALS: &str = "list terminals";

/// Controls whether a mirror source error aborts the pass or degrades only the affected project slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadPolicy {
    /// Logs `CallFailed` and stops on the first source error.
    Strict,
    /// Records `SourceFailed` per failing slice and lets remaining projects continue.
    BestEffort,
}

/// Complete immutable observation, persisted delta, and preloaded ledger view for one pass or status query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedPass {
    pub snapshot: WorldSnapshot,
    pub diff: WorldDiff,
    pub ledger: LedgerSnapshot,
    pub previous: BTreeMap<RepoId, ProjectMirrorState>,
}

struct ProjectReadResult {
    world: ProjectWorld,
    errors: Vec<(&'static str, Error)>,
}

/// Refreshes the requested central mirrors concurrently across `projects` and preloads ledger state.
///
/// # Errors
///
/// Returns an error if persisted mirror or ledger queries fail, or when `policy` is [`ReadPolicy::Strict`] and any
/// source read fails.
pub fn observe_world(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    resources: ResourceSet,
    policy: ReadPolicy,
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<ObservedPass> {
    let mut previous = BTreeMap::new();
    for project in projects {
        let state =
            deps.check(Some(&project.repo), "load mirror state", deps.mirrors.load_project_mirror(&project.repo))?;
        previous.insert(project.repo.clone(), state);
    }
    let issue_choices = deps.check(None, "read issue choices", deps.ledger.chosen_issues())?;
    let recorded = load_records(projects, deps, resources, (&previous, &issue_choices))?;

    let launcher = deps.launcher;
    let worktrees = deps.worktrees;
    let machine_templates = deps.machine_templates;
    let (terminals_res, project_results) = std::thread::scope(|scope| {
        let term_handle = scope.spawn(move || launcher.list_terminals());
        let project_handles: Vec<_> = projects
            .iter()
            .zip(&recorded)
            .map(|(project, records)| {
                let prior = previous.get(&project.repo);
                scope.spawn(move || read_project(project, machine_templates, worktrees, prior, records, resources))
            })
            .collect();

        let terminals = term_handle
            .join()
            .unwrap_or_else(|_| Err(Error::Io(std::io::Error::other("terminal mirror thread panicked"))));
        let mut results = Vec::with_capacity(project_handles.len());
        for (project, handle) in projects.iter().zip(project_handles) {
            let result = handle.join().unwrap_or_else(|_| {
                let err = Error::Io(std::io::Error::other("project mirror thread panicked"));
                ProjectReadResult { world: unread_world(project), errors: vec![("refresh project mirror", err)] }
            });
            results.push(result);
        }
        (terminals, results)
    });

    let terminals = deps.check(None, LIST_TERMINALS, terminals_res)?;
    let mut world_projects = Vec::with_capacity(project_results.len());
    for result in project_results {
        report_read_errors(deps, policy, &result.world.repo, result.errors)?;
        world_projects.push(result.world);
    }

    let mut snapshot = WorldSnapshot { projects: world_projects, terminals, current_hour, now_epoch_secs };
    let diff = WorldDiff::compute(&previous, &snapshot);
    let mut ledger = load_ledger_snapshot(&snapshot, deps, issue_choices, now_epoch_secs)?;
    let overlay = PassOverlay::default();
    // Read before the mentions are addressed, since the answer decides which project's agent hears one.
    if resources.includes(Resource::MentionedIssues) {
        let view = WorldView { config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
        let looked_up = read_after_ledger(&view, projects, &recorded, deps, policy, read_mentioned_issues)?;
        for (world, looked_up) in snapshot.projects.iter_mut().zip(looked_up) {
            world.mentioned_issues = looked_up;
        }
    }
    let addressed =
        mention_letters(&WorldView { config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay });
    for (to, letter) in addressed {
        ledger.address(to, letter);
    }
    if resources.includes(Resource::QueueIssues) {
        let view = WorldView { config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
        let passing = read_after_ledger(&view, projects, &recorded, deps, policy, read_queue_issues)?;
        for (world, passing) in snapshot.projects.iter_mut().zip(passing) {
            world.queue_issues = passing;
        }
    }
    if resources.includes(Resource::TriageStatuses) {
        let view = WorldView { config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
        let statuses = read_after_ledger(&view, projects, &recorded, deps, policy, read_triage_statuses)?;
        for (world, statuses) in snapshot.projects.iter_mut().zip(statuses) {
            world.triage_statuses = statuses;
        }
    }
    // Read after `[queue]`, which decides whose repair waits.
    if resources.includes(Resource::FailingSince) {
        let view = WorldView { config, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
        let since = read_after_ledger(&view, projects, &recorded, deps, policy, read_failing_since)?;
        for (world, since) in snapshot.projects.iter_mut().zip(since) {
            world.failing_since = since;
        }
    }
    Ok(ObservedPass { snapshot, diff, ledger, previous })
}

/// Stops on the first of `errors` under [`ReadPolicy::Strict`], or logs each as a source failure under
/// [`ReadPolicy::BestEffort`].
fn report_read_errors(
    deps: &DaemonDeps<'_>,
    policy: ReadPolicy,
    repo: &RepoId,
    errors: Vec<(&'static str, Error)>,
) -> Result<()> {
    match policy {
        ReadPolicy::Strict => match errors.into_iter().next() {
            Some((call, err)) => deps.check(Some(repo), call, Err(err)),
            None => Ok(()),
        },
        ReadPolicy::BestEffort => {
            for (call, err) in errors {
                let message = err.to_string();
                deps.log.record(&DaemonEvent::SourceFailed { repo, call, error: &message })?;
            }
            Ok(())
        }
    }
}

/// Reads one slice of every project at the same time, with `view` holding the ledger, and returns the slices in the
/// order of `projects`.
fn read_after_ledger<T: Send>(
    view: &WorldView<'_>,
    projects: &[ProjectHandle<'_>],
    recorded: &[LedgerRecords],
    deps: &DaemonDeps<'_>,
    policy: ReadPolicy,
    read: ReadAfterLedger<T>,
) -> Result<Vec<Observed<T>>> {
    let results = std::thread::scope(|scope| {
        let worlds = projects.iter().zip(&view.snapshot.projects).zip(recorded);
        let reads: Vec<_> = worlds
            .map(|((project, world), records)| {
                scope.spawn(move || {
                    let mut errors = Vec::new();
                    (read(view, project, world, records, &mut errors), errors)
                })
            })
            .collect();
        let joined = reads.into_iter().map(|read| {
            read.join().unwrap_or_else(|_| {
                let mut errors = Vec::new();
                let err = Error::Io(std::io::Error::other("project mirror thread panicked"));
                (record_failure("refresh project mirror", err, &mut errors), errors)
            })
        });
        joined.collect::<Vec<_>>()
    });
    let mut slices = Vec::with_capacity(results.len());
    for (project, (slice, errors)) in projects.iter().zip(results) {
        report_read_errors(deps, policy, &project.repo, errors)?;
        slices.push(slice);
    }
    Ok(slices)
}

type ReadAfterLedger<T> = fn(
    &WorldView<'_>,
    &ProjectHandle<'_>,
    &ProjectWorld,
    &LedgerRecords,
    &mut Vec<(&'static str, Error)>,
) -> Observed<T>;

/// Reads which issues of the open pull requests that need a repair pass the project's `[queue]`. One that the operator
/// added passes. The fingerprints in
/// the ledger spare a pull request the check.
fn read_queue_issues(
    view: &WorldView<'_>,
    project: &ProjectHandle<'_>,
    world: &ProjectWorld,
    records: &LedgerRecords,
    errors: &mut Vec<(&'static str, Error)>,
) -> Observed<BTreeSet<IssueId>> {
    let is_in_queue = |issue: &IssueId| records.chosen.get(issue).is_some_and(ChosenIssue::is_in_queue);
    let (added, filtered) = issues_to_check(view, world).into_iter().partition(is_in_queue);
    let passing = project.tracker.issues_passing_filter(&filtered).map(|mut passing: BTreeSet<IssueId>| {
        passing.extend::<BTreeSet<IssueId>>(added);
        passing
    });
    record_slice("check issues against queue", passing, errors)
}

/// Reads the `Review triage` verdict on the project's open pull request heads whose ready agent may not have heard the
/// verdict: the listing shows none, or one other than the last handed over. The ledger holds both the fingerprints that
/// find the agent and the verdicts already handed over. The verdict comes from `records` where review triage runs in the
/// daemon, and from the forge otherwise.
fn read_triage_statuses(
    view: &WorldView<'_>,
    project: &ProjectHandle<'_>,
    world: &ProjectWorld,
    records: &LedgerRecords,
    errors: &mut Vec<(&'static str, Error)>,
) -> Observed<BTreeMap<u64, CommitStatus>> {
    match world.open_prs.as_ref() {
        Some(open_prs) => {
            record_slice(READ_TRIAGE_STATUS, triage_statuses(view, project, &records.review_verdicts, open_prs), errors)
        }
        None => Observed::Skipped,
    }
}

const READ_TRIAGE_STATUS: &str = "read review triage status";

fn triage_statuses(
    view: &WorldView<'_>,
    project: &ProjectHandle<'_>,
    verdicts: &ReviewVerdicts,
    open_prs: &[OpenPullRequest],
) -> Result<BTreeMap<u64, CommitStatus>> {
    let mut statuses = BTreeMap::new();
    for pr in open_prs {
        // CI repair hands over a verdict that sends the change back.
        if pr.review_triage.as_ref().is_some_and(is_sent_back) {
            continue;
        }
        let heard =
            pr.review_triage.is_some() && view.handed_over_verdict(&project.repo, pr) == pr.review_triage.as_ref();
        if heard
            || !matches!(view.pr_agent(&project.repo, pr), ImplementingAgent::Ready(_) | ImplementingAgent::Archon(_))
        {
            continue;
        }
        let status = match project.config.review.runs {
            ReviewRuns::Daemon => verdicts.get(&(pr.number, pr.head_sha.clone())).map(StoredReviewVerdict::status),
            ReviewRuns::Ci => project.forge.commit_status(&pr.head_sha, REVIEW_TRIAGE)?,
        };
        if let Some(status) = status {
            statuses.insert(pr.number, status);
        }
    }
    Ok(statuses)
}

/// Reads when the consecutive CI failures of each pull request whose repair waits out the delay began. A pull request
/// whose runs could not be read gets no entry, so its delay counts from the failure on its head.
fn read_failing_since(
    view: &WorldView<'_>,
    project: &ProjectHandle<'_>,
    world: &ProjectWorld,
    _records: &LedgerRecords,
    errors: &mut Vec<(&'static str, Error)>,
) -> Observed<BTreeMap<u64, u64>> {
    let mut since = BTreeMap::new();
    for (pr, failure) in delayed_ci_failures(view, world) {
        match project.forge.finished_workflow_runs(pr, &failure.workflow_name) {
            Ok(runs) => {
                since.insert(pr.number, failing_since(failure, &pr.head_sha, &runs));
            }
            Err(err) => errors.push(("read CI run history", err)),
        }
    }
    Observed::Fresh(since)
}

/// Reads the state of each issue whose mention or reopened pull request waits for the tracker's answer.
fn read_mentioned_issues(
    view: &WorldView<'_>,
    project: &ProjectHandle<'_>,
    world: &ProjectWorld,
    _records: &LedgerRecords,
    errors: &mut Vec<(&'static str, Error)>,
) -> Observed<BTreeMap<IssueId, MentionedIssue>> {
    let mut mentioned = issues_to_look_up(view, world);
    mentioned.extend(returned_issues_to_look_up(view, world));
    if mentioned.is_empty() {
        return Observed::Skipped;
    }
    let looked_up = project.tracker.issue_states_among(&mentioned).map(|states| {
        let state = |issue: &IssueId| match states.get(issue) {
            Some(IssueState::Closed) => MentionedIssue::Closed,
            Some(IssueState::Open) => MentionedIssue::Open,
            None => MentionedIssue::Unknown,
        };
        mentioned.iter().map(|issue| (issue.clone(), state(issue))).collect()
    });
    record_slice("check mentioned issues", looked_up, errors)
}

/// What the ledger holds of one project that its mirror thread reads.
#[derive(Default)]
struct LedgerRecords {
    stacked_bases: Vec<StackedBase>,
    /// Empty where review triage runs in CI.
    review_verdicts: ReviewVerdicts,
    archon_worktrees: Vec<ArchonWorktree>,
    /// The pull requests an earlier daemon recorded as open. Empty once this daemon has a cursor for closed ones.
    recorded_open_prs: Vec<RecordedPullRequest>,
    chosen: BTreeMap<IssueId, ChosenIssue>,
}

/// Reads the records of each of `projects`, in their order, before the mirror threads start, since the ledger is not
/// shared into them.
fn load_records(
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    resources: ResourceSet,
    (previous, issue_choices): (&BTreeMap<RepoId, ProjectMirrorState>, &ChosenIssues),
) -> Result<Vec<LedgerRecords>> {
    let owned = if resources.includes(Resource::Worktrees) {
        deps.check(None, "read archon worktrees", deps.ledger.archon_worktrees())?
    } else {
        Vec::new()
    };
    let mut recorded = Vec::with_capacity(projects.len());
    for project in projects {
        let repo = &project.repo;
        let archon_worktrees = owned.iter().filter(|owned| owned.repo == *repo).cloned().collect();
        let mut records = LedgerRecords { archon_worktrees, ..LedgerRecords::default() };
        let of_project = issue_choices.iter().filter(|((owner, _), _)| owner == repo);
        records.chosen = of_project.map(|((_, issue), chosen)| (issue.clone(), chosen.clone())).collect();
        if resources.includes(Resource::StackedPrs) {
            let bases = deps.ledger.stacked_bases(repo);
            records.stacked_bases = deps.check(Some(repo), "read stacked pull requests", bases)?;
        }
        if resources.includes(Resource::OpenPrs) && project.config.review.runs == ReviewRuns::Daemon {
            let verdicts = deps.ledger.review_verdicts(repo);
            records.review_verdicts = deps.check(Some(repo), "read stored review verdicts", verdicts)?;
        }
        let has_cursor = previous.get(repo).is_some_and(|state| state.closed_prs_cursor.is_some());
        if resources.includes(Resource::ClosedPrs) && !has_cursor {
            let open = deps.ledger.recorded_open_pull_requests(repo);
            records.recorded_open_prs = deps.check(Some(repo), "read recorded pull requests", open)?;
        }
        recorded.push(records);
    }
    Ok(recorded)
}

/// Replaces the `Review triage` status on each of `open_prs` with the verdict stored for its head, so that no decision
/// reads a status that anyone can post. Returns what the forge showed instead, with whether the maintainer released each
/// head that the stored verdict holds.
fn take_stored_verdicts(
    project: &ProjectHandle<'_>,
    verdicts: &ReviewVerdicts,
    open_prs: &mut [OpenPullRequest],
    errors: &mut Vec<(&'static str, Error)>,
) -> BTreeMap<u64, HeadReview> {
    let maintainer = project.config.tracker.effective_maintainer(&project.repo);
    let mut reviews = BTreeMap::new();
    for pr in open_prs {
        let stored = verdicts.get(&(pr.number, pr.head_sha.clone()));
        let held = stored.filter(|stored| stored.conclusion == CheckConclusion::ActionRequired);
        let release = held.map_or(Ok(None), |held| hold_release(project.forge, maintainer, pr, held));
        let release = release.unwrap_or_else(|err| {
            errors.push(("read review hold release", err));
            None
        });
        let posted = mem::replace(&mut pr.review_triage, stored.map(|stored| stored.status().verdict));
        if stored.is_some_and(|stored| stored.conclusion == CheckConclusion::Success) {
            // Count the threads of a head whose threads cannot be read as unresolved, so that it does not merge.
            pr.unresolved_threads = project.forge.has_unresolved_threads(pr).unwrap_or_else(|err| {
                errors.push(("read unresolved review threads", err));
                true
            });
        }
        reviews.insert(pr.number, HeadReview { posted, release });
    }
    reviews
}

/// Lists the pull requests that closed since the last pass. The first pass has no last one, so it lists those that
/// closed after the ledger `recorded` them as open. Any other close was acted on before the daemon stopped.
fn read_closed_pull_requests(
    forge: &dyn CodeForge,
    cursor: Option<u64>,
    recorded: &[RecordedPullRequest],
) -> Result<Vec<ClosedPullRequest>> {
    if let Some(since) = cursor {
        return forge.list_closed_pull_requests(since);
    }
    let Some(since) = recorded.iter().map(|pr| pr.recorded_at).min() else {
        return Ok(Vec::new());
    };
    let mut closed = forge.list_closed_pull_requests(since)?;
    closed.retain(|pr| recorded.iter().any(|open| open.number == pr.number));
    Ok(closed)
}

fn read_project(
    project: &ProjectHandle<'_>,
    machine_templates: Option<&Path>,
    worktrees: &dyn WorktreeManager,
    previous: Option<&ProjectMirrorState>,
    records: &LedgerRecords,
    resources: ResourceSet,
) -> ProjectReadResult {
    let mut errors = Vec::new();
    let lints = lint_requirement(project, &mut errors);
    let comment_signature = read_comment_signature(project, machine_templates, &mut errors);
    let default_branch_failure =
        read_slice(resources, Resource::BranchCi, "read default branch CI", &mut errors, || {
            project.forge.default_branch_failure(&project.config.default_branch)
        });
    let mut unstaged = BTreeSet::new();
    let issues = read_slice(resources, Resource::OpenIssues, "list open issues", &mut errors, || {
        let found = read_issues(project, &records.chosen)?;
        unstaged = found.unstaged;
        Ok(found.issues)
    });
    let closed_issues = read_slice(resources, Resource::ClosedIssues, "list closed issues", &mut errors, || {
        project.tracker.list_closed_unreleased_issues()
    });
    let mut open_prs = read_slice(resources, Resource::OpenPrs, "list open pull requests", &mut errors, || {
        project.forge.list_open_pull_requests()
    });
    let head_reviews = match &mut open_prs {
        Observed::Fresh(open) if project.config.review.runs == ReviewRuns::Daemon => {
            Observed::Fresh(take_stored_verdicts(project, &records.review_verdicts, open, &mut errors))
        }
        Observed::Fresh(_) | Observed::Failed(_) | Observed::Skipped => Observed::Skipped,
    };

    let closed_prs = read_slice(resources, Resource::ClosedPrs, "list closed pull requests", &mut errors, || {
        let cursor = previous.and_then(|state| state.closed_prs_cursor);
        read_closed_pull_requests(project.forge, cursor, &records.recorded_open_prs)
    });

    let (checkouts, worktrees) = if resources.includes(Resource::Worktrees) {
        let checkouts = record_slice("list checkouts", worktrees.list_checkouts(&project.path), &mut errors);
        let worktrees = match &checkouts {
            Observed::Failed(failure) => Observed::Failed(failure.clone()),
            Observed::Fresh(listed) => {
                let of_archons = checkouts_of_archons(listed, &records.archon_worktrees);
                read_worktrees(project, worktrees, of_archons, open_prs.as_ref(), closed_prs.as_ref(), &mut errors)
            }
            Observed::Skipped => Observed::Skipped,
        };
        (checkouts, worktrees)
    } else {
        (Observed::Skipped, Observed::Skipped)
    };

    let stacked_prs = match open_prs.as_ref() {
        Some(open) if resources.includes(Resource::StackedPrs) => {
            Observed::Fresh(read_stacked_prs(project, &records.stacked_bases, open, &mut errors))
        }
        Some(_) | None => Observed::Skipped,
    };
    let comments = if resources.includes(Resource::Comments) {
        read_comments(project, previous, open_prs.as_ref(), checkouts.as_ref(), &mut errors)
    } else {
        Observed::Skipped
    };
    let merge_state = match open_prs.as_ref() {
        Some(open) if resources.includes(Resource::MergeState) => read_merge_state(project, lints, open, &mut errors),
        Some(_) | None => Observed::Skipped,
    };
    let failed_runs = match project.config.review.runs {
        ReviewRuns::Daemon => Observed::Skipped,
        ReviewRuns::Ci => read_slice(resources, Resource::FailedRuns, "list failed triage runs", &mut errors, || {
            project.forge.list_failed_triage_runs()
        }),
    };
    let lint_reports = match open_prs.as_ref() {
        Some(open) if resources.includes(Resource::LintReports) => {
            Observed::Fresh(read_lint_reports(project, open, &mut errors))
        }
        Some(_) | None => Observed::Skipped,
    };

    ProjectReadResult {
        world: ProjectWorld {
            default_branch_failure,
            issues,
            unstaged,
            closed_issues,
            open_prs,
            closed_prs,
            worktrees,
            checkouts,
            stacked_prs,
            comments,
            merge_state,
            failed_runs,
            head_reviews,
            lints,
            lint_reports,
            comment_signature,
            ..unread_world(project)
        },
        errors,
    }
}

/// Returns `project`'s world as its manifest describes it, with no source read.
fn unread_world(project: &ProjectHandle<'_>) -> ProjectWorld {
    let config = &project.config;
    ProjectWorld {
        repo: project.repo.clone(),
        comment_signature: COMMENT_SIGNATURE.shipped().to_owned(),
        maintainer: config.tracker.effective_maintainer(&project.repo).to_owned(),
        spec_enabled: config.spec.enabled,
        spec_approval: config.spec.approval,
        adversarial_review: config.adversarial_review.clone(),
        ci: config.ci,
        triage_on_fail: config.triage.on_fail,
        auto_merge: config.review.auto_merge,
        review_runs: config.review.runs,
        default_branch: config.default_branch.clone(),
        forge: config.forge.kind,
        tracker: config.tracker.kind,
        default_branch_failure: Observed::Skipped,
        issues: Observed::Skipped,
        unstaged: BTreeSet::new(),
        queue_issues: Observed::Skipped,
        closed_issues: Observed::Skipped,
        open_prs: Observed::Skipped,
        closed_prs: Observed::Skipped,
        worktrees: Observed::Skipped,
        checkouts: Observed::Skipped,
        stacked_prs: Observed::Skipped,
        comments: Observed::Skipped,
        merge_state: Observed::Skipped,
        failed_runs: Observed::Skipped,
        triage_statuses: Observed::Skipped,
        failing_since: Observed::Skipped,
        mentioned_issues: Observed::Skipped,
        head_reviews: Observed::Skipped,
        lints: LintRequirement::Required,
        lint_reports: Observed::Skipped,
    }
}

/// Returns the text of the `comment-signature` template in use for `project`, or the shipped one when the file in use
/// cannot be read.
fn read_comment_signature(
    project: &ProjectHandle<'_>,
    machine_templates: Option<&Path>,
    errors: &mut Vec<(&'static str, Error)>,
) -> String {
    let scope = TemplateScope {
        checkout: project.path.clone(),
        main_checkout: project.path.clone(),
        forge: project.config.forge.kind,
        machine_dir: machine_templates.map(Path::to_path_buf),
    };
    let found = COMMENT_SIGNATURE.find(&scope);
    let found = found.unwrap_or_else(|err| {
        errors.push(("read comment signature", err));
        COMMENT_SIGNATURE.as_shipped()
    });
    found.text().to_owned()
}

/// Returns whether the project's merges wait for `Lints`: it has an enabled lint and runs lints in CI. Reads the manifest
/// without `[defaults]`, as the `Lints` job does. Lints that cannot load are waited for, since the job fails on them.
/// The job is part of the review workflow, so a project that leaves review triage to the daemon and has no workflow
/// waits for none.
fn lint_requirement(project: &ProjectHandle<'_>, errors: &mut Vec<(&'static str, Error)>) -> LintRequirement {
    match lints_are_posted(project) {
        Ok(false) => LintRequirement::NotRequired,
        Ok(true) => LintRequirement::Required,
        Err(err) => {
            errors.push(("load lints", err));
            LintRequirement::Required
        }
    }
}

fn lints_are_posted(project: &ProjectHandle<'_>) -> Result<bool> {
    let config = &project.config;
    if !has_lints_job(config, &project.path)? {
        return Ok(false);
    }
    let manifest = ProjectConfig::load_or_default(&project.path)?;
    Ok(manifest.lint.run.runs_in_ci() && !load_lints(&project.path)?.is_empty())
}

/// Reads the lint report on each open pull request head whose lints failed or hold it. A head whose comments could not be
/// read gets no entry, so its repair and hold wait a pass.
fn read_lint_reports(
    project: &ProjectHandle<'_>,
    open_prs: &[OpenPullRequest],
    errors: &mut Vec<(&'static str, Error)>,
) -> BTreeMap<u64, Option<String>> {
    let mut reports = BTreeMap::new();
    let forge = project.config.forge.kind;
    let maintainer = project.config.tracker.effective_maintainer(&project.repo);
    for pr in open_prs {
        let reported = uncleared_lints(pr, forge, maintainer)
            .is_some_and(|status| is_lint_failure(&status.verdict) || is_lint_hold(&status.verdict));
        if !reported {
            continue;
        }
        match lint_report_on_head(project, pr) {
            Ok(report) => {
                reports.insert(pr.number, report);
            }
            Err(err) => errors.push(("read lint report", err)),
        }
    }
    reports
}

/// Returns what the newest trusted lint report on `pr`'s head says, or `None` when no comment is one.
fn lint_report_on_head(project: &ProjectHandle<'_>, pr: &OpenPullRequest) -> Result<Option<String>> {
    let forge = project.config.forge.kind;
    let maintainer = project.config.tracker.effective_maintainer(&project.repo);
    let comments = trusted_reports(project.forge, forge, maintainer, pr.number)?;
    Ok(comments.iter().find_map(|comment| report_on_head(&comment.body, &pr.head_sha)).map(str::to_owned))
}

/// Looks up the pull request whose head is the recorded base of each stacked pull request that is still open.
///
/// A failed lookup leaves out only its own entry, so one unreadable base does not hold back the project's other stacks.
fn read_stacked_prs(
    project: &ProjectHandle<'_>,
    stacked_bases: &[StackedBase],
    open_prs: &[OpenPullRequest],
    errors: &mut Vec<(&'static str, Error)>,
) -> Vec<StackedPullRequest> {
    let mut stacked = Vec::new();
    for base in stacked_bases.iter().filter(|base| open_prs.iter().any(|pr| pr.number == base.pr_number)) {
        match project.forge.pull_request_for_branch(&base.base_ref) {
            Ok(underneath) => stacked.push(StackedPullRequest {
                pr_number: base.pr_number,
                recorded_base: base.base_ref.clone(),
                underneath,
            }),
            Err(err) => errors.push(("read stacked base pull request", err)),
        }
    }
    stacked
}

/// Reads new comments on the pull requests and issues checked out in `project`, which depend on its open pull requests
/// and checkouts. The first pass only sets the cursor, so an upgrade hands no agent a backlog of old comments.
fn read_comments(
    project: &ProjectHandle<'_>,
    previous: Option<&ProjectMirrorState>,
    open_prs: Option<&Vec<OpenPullRequest>>,
    checkouts: Option<&Vec<Checkout>>,
    errors: &mut Vec<(&'static str, Error)>,
) -> Observed<Vec<ForgeComment>> {
    let (Some(open_prs), Some(checkouts)) = (open_prs, checkouts) else {
        return Observed::Skipped;
    };
    let Some(since) = previous.and_then(|state| state.comments_cursor) else {
        return Observed::Fresh(Vec::new());
    };
    let watched = watched_targets(open_prs, checkouts, project.config.tracker.kind);
    if watched.is_empty() {
        return Observed::Fresh(Vec::new());
    }
    record_slice("list comments", project.forge.list_comments_since(since, &watched), errors)
}

/// Reads the default branch tip, and which clean merge candidates are built on it, when a candidate could merge or a
/// pull request conflicts with the default branch. Otherwise nothing needs them, and the forge is not asked.
fn read_merge_state(
    project: &ProjectHandle<'_>,
    lints: LintRequirement,
    open_prs: &[OpenPullRequest],
    errors: &mut Vec<(&'static str, Error)>,
) -> Observed<MergeState> {
    let default_branch = &project.config.default_branch;
    let merging = project.config.review.auto_merge.merge_method().is_some();
    let candidates: Vec<&OpenPullRequest> = open_prs
        .iter()
        .filter(|pr| {
            merging
                && is_merge_candidate(
                    pr,
                    default_branch,
                    project.config.forge.kind,
                    project.config.tracker.effective_maintainer(&project.repo),
                    lints,
                )
        })
        .collect();
    let conflicting = open_prs.iter().any(|pr| conflicts_with_default_branch(pr, default_branch));
    if candidates.is_empty() && !conflicting {
        return Observed::Skipped;
    }
    record_slice("read merge state", merge_state(project.forge, default_branch, &candidates), errors)
}

fn merge_state(forge: &dyn CodeForge, default_branch: &str, candidates: &[&OpenPullRequest]) -> Result<MergeState> {
    let default_tip = forge.branch_head_sha(default_branch)?;
    let mut current = BTreeSet::new();
    for pr in candidates {
        if forge.contains_commit(&pr.head_sha, &default_tip)? {
            current.insert(pr.number);
        }
    }
    Ok(MergeState { default_tip, current })
}

/// Reads one slice of a project's world with `read` when the pass reads `resource`, recording a failure in `errors`.
fn read_slice<T>(
    resources: ResourceSet,
    resource: Resource,
    call: &'static str,
    errors: &mut Vec<(&'static str, Error)>,
    read: impl FnOnce() -> Result<T>,
) -> Observed<T> {
    if resources.includes(resource) { record_slice(call, read(), errors) } else { Observed::Skipped }
}

fn record_slice<T>(call: &'static str, result: Result<T>, errors: &mut Vec<(&'static str, Error)>) -> Observed<T> {
    match result {
        Ok(value) => Observed::Fresh(value),
        Err(err) => record_failure(call, err, errors),
    }
}

fn record_failure<T>(call: &'static str, err: Error, errors: &mut Vec<(&'static str, Error)>) -> Observed<T> {
    let message = err.to_string();
    errors.push((call, err));
    Observed::Failed(SourceFailure { call, message })
}

/// Reads the issues that `[queue]` matches and those that the operator added or started, without the ones that they
/// removed. A removed issue stays while it is claimed, since an agent works on it.
fn read_issues(project: &ProjectHandle<'_>, chosen: &BTreeMap<IssueId, ChosenIssue>) -> Result<FoundIssues> {
    let mut issues = project.tracker.list_open_issues()?;
    let listed: BTreeSet<&IssueId> = issues.iter().map(|issue| &issue.issue_id).collect();
    // A choice outlasts a change of the project's tracker, and an adapter fails for an ID of another tracker.
    let is_on_tracker = |issue: &IssueId| issue.tracker() == project.config.tracker.kind;
    let is_missing = |issue: &IssueId| is_on_tracker(issue) && !listed.contains(issue);
    let added = chosen.iter().filter(|(issue, chosen)| chosen.is_in_queue() && is_missing(issue));
    let missing: BTreeSet<IssueId> = added.map(|(issue, _)| issue.clone()).collect();
    let found = if missing.is_empty() { FoundIssues::default() } else { project.tracker.find_issues(&missing)? };
    issues.extend(found.issues);
    let is_left_out = |issue: &QueuedIssue| chosen.get(&issue.issue_id).is_some_and(ChosenIssue::is_left_out);
    issues.retain(|issue| issue.stage.is_claimed() || !is_left_out(issue));
    // Trackers such as Linear serve multiple repositories per team, so bind each listed issue to this project.
    for issue in &mut issues {
        issue.repo = project.repo.clone();
    }
    Ok(FoundIssues { issues, unstaged: found.unstaged })
}

fn read_worktrees(
    project: &ProjectHandle<'_>,
    worktrees: &dyn WorktreeManager,
    of_archons: Vec<Checkout>,
    open_prs: Option<&Vec<OpenPullRequest>>,
    closed_prs: Option<&Vec<ClosedPullRequest>>,
    errors: &mut Vec<(&'static str, Error)>,
) -> Observed<Vec<WorktreeState>> {
    match worktree_states(project, worktrees, of_archons, open_prs, closed_prs) {
        Ok(states) => Observed::Fresh(states),
        Err((call, err)) => record_failure(call, err, errors),
    }
}

/// Returns the checkouts among `listed` that are archons' worktrees and still on the branch the archon owns.
fn checkouts_of_archons(listed: &[Checkout], owned: &[ArchonWorktree]) -> Vec<Checkout> {
    let is_owned =
        |checkout: &&Checkout| owned.iter().any(|row| row.path == checkout.path && row.branch == checkout.branch);
    listed.iter().filter(is_owned).cloned().collect()
}

/// Reads the pull request state of each managed worktree and of each archon's worktree in `of_archons`, and whether it
/// holds changes, stopping at the first failed read.
fn worktree_states(
    project: &ProjectHandle<'_>,
    worktrees: &dyn WorktreeManager,
    of_archons: Vec<Checkout>,
    open_prs: Option<&Vec<OpenPullRequest>>,
    closed_prs: Option<&Vec<ClosedPullRequest>>,
) -> std::result::Result<Vec<WorktreeState>, (&'static str, Error)> {
    let managed = worktrees.list_managed(&project.path).map_err(|err| ("list worktrees", err))?;
    managed
        .into_iter()
        .chain(of_archons)
        .map(|worktree| {
            let pull_request = match resolve_branch_pr_state(&worktree.branch, open_prs, closed_prs) {
                Some(state) => state,
                None => project
                    .forge
                    .pull_request_for_branch(&worktree.branch)
                    .map(|pull_request| PullRequestBranchState::of(pull_request.as_ref()))
                    .map_err(|err| ("read pull request state", err))?,
            };
            let dirty = worktrees.is_dirty(&worktree.path).map_err(|err| ("check worktree for changes", err))?;
            Ok(WorktreeState { worktree, pull_request, dirty })
        })
        .collect()
}

fn resolve_branch_pr_state(
    branch: &str,
    open_prs: Option<&Vec<OpenPullRequest>>,
    closed_prs: Option<&Vec<ClosedPullRequest>>,
) -> Option<PullRequestBranchState> {
    if let Some(prs) = open_prs
        && prs.iter().any(|pr| pr.head_ref == branch)
    {
        return Some(PullRequestBranchState::Open);
    }
    if let Some(prs) = closed_prs
        && let Some(pr) = prs.iter().find(|pr| pr.head_ref == branch)
    {
        return Some(if pr.merged { PullRequestBranchState::Merged } else { PullRequestBranchState::Closed });
    }
    None
}

/// When each running cooldown ends (Unix epoch seconds).
#[derive(Default)]
struct CooldownEnds {
    harnesses: BTreeMap<String, u64>,
    models: BTreeMap<(String, String), u64>,
}

impl CooldownEnds {
    fn load(deps: &DaemonDeps<'_>, now_epoch_secs: u64) -> Result<Self> {
        let cooldowns = deps.check(None, "read cooldowns", deps.runtime_state.cooldowns(now_epoch_secs))?;
        let mut ends = Self::default();
        for Cooldown { harness, model, until } in cooldowns {
            match model {
                Some(model) => ends.models.insert((harness, model), until),
                None => ends.harnesses.insert(harness, until),
            };
        }
        Ok(ends)
    }
}

fn load_ledger_snapshot(
    snapshot: &WorldSnapshot,
    deps: &DaemonDeps<'_>,
    issue_choices: ChosenIssues,
    now_epoch_secs: u64,
) -> Result<LedgerSnapshot> {
    let pull_requests = PullRequestLedger::load(deps, snapshot)?;
    let specs_on_board = deps.check(None, "read specs on the board", deps.board.specs_on_board())?;
    let issues = IssueLedger::load(deps, snapshot, &specs_on_board)?;
    let cooldowns = CooldownEnds::load(deps, now_epoch_secs)?;
    let MentionLedger { mentions, notices } = MentionLedger::load(deps, snapshot)?;
    let stalled_runs = deps.check(None, "read open stalls", deps.ledger.open_stalls())?;
    let change_reviews = load_change_reviews(deps, snapshot)?;
    Ok(LedgerSnapshot {
        issue_choices,
        open_requests: deps.check(None, "read open requests", deps.board.open_requests())?,
        stop_requests: load_stop_requests(deps, &snapshot.terminals)?,
        letters: load_letters(deps, &snapshot.terminals)?,
        mentions,
        mention_notices: notices,
        cooling_harnesses: cooldowns.harnesses,
        cooling_models: cooldowns.models,
        memory_limit_since: deps.check(None, "read memory limit", deps.runtime_state.memory_limit_since())?,
        ci_repair_attempts: pull_requests.ci_repair_attempts,
        sent_back_heads: pull_requests.sent_back_heads,
        pull_request_changes: pull_requests.changes,
        taken_send_backs: pull_requests.taken_send_backs,
        standing_send_backs: None,
        issue_questions: deps.check(None, "read issue questions", deps.board.open_issue_questions())?,
        specs_on_board,
        claim_episodes: issues.claim_episodes,
        unclaimed_launches: issues.unclaimed_launches,
        awaiting_handover: issues.spec_stage.awaiting_handover,
        handled_comments: handled_comments(deps, snapshot)?,
        returns: pull_requests.returns,
        resolved_branches: resolved_branches(snapshot, deps),
        conflict_repair_attempts: pull_requests.conflict_repair_attempts,
        failed_judgements: pull_requests.failed_judgements,
        pending_branch_updates: pull_requests.pending_branch_updates,
        unspecced: issues.spec_stage.unspecced,
        activity: load_activity(deps, snapshot)?,
        review_answers: load_review_answers(deps, &change_reviews)?,
        change_reviews,
        stall_answers: load_stall_answers(deps, &stalled_runs)?,
        stalled_runs,
        nudges: load_nudges(deps, &snapshot.terminals)?,
        usage_limit_pauses: load_usage_limit_pauses(deps, &snapshot.terminals)?,
        ended_cooldowns: load_ended_cooldowns(deps, &snapshot.terminals)?,
        archon_worktrees: deps.check(None, "read archon worktrees", deps.ledger.archon_worktrees())?,
        mailed_pull_requests: match deps.archons {
            Some(archons) => deps.check(None, "read archon mailboxes", archons.mailed_pull_requests())?,
            None => BTreeSet::new(),
        },
        fingerprints: load_fingerprints(deps, snapshot)?,
        pull_request_fingerprints: load_pull_request_fingerprints(deps, snapshot)?,
        handed_over_verdicts: pull_requests.handed_over_verdicts,
        reapproval_heads: pull_requests.reapproval_heads,
    })
}

/// Reads where the question about each of `stalled_runs` stands, by board thread.
fn load_stall_answers(deps: &DaemonDeps<'_>, stalled_runs: &[StalledRun]) -> Result<BTreeMap<String, StallAnswer>> {
    let asked = stalled_runs.iter().filter_map(|stalled| stalled.thread.as_ref());
    let answer =
        |thread: &String| Ok((thread.clone(), deps.check(None, "read stall answer", deps.board.stall_answer(thread))?));
    asked.map(answer).collect()
}

/// Reads the unfinished reviews of each project in `snapshot`.
fn load_change_reviews(deps: &DaemonDeps<'_>, snapshot: &WorldSnapshot) -> Result<Vec<ChangeReview>> {
    let mut reviews = Vec::new();
    for ProjectWorld { repo, tracker, .. } in &snapshot.projects {
        let unfinished = deps.ledger.unfinished_reviews(repo, *tracker);
        reviews.extend(deps.check(Some(repo), "read change reviews", unfinished)?);
    }
    Ok(reviews)
}

/// Reads where the open question about each of `reviews` stands, by board thread.
fn load_review_answers(deps: &DaemonDeps<'_>, reviews: &[ChangeReview]) -> Result<BTreeMap<String, ReviewAnswer>> {
    let asked = reviews.iter().filter_map(|review| review.question.as_ref());
    let answer = |question: &ReviewQuestion| {
        let thread = &question.thread;
        Ok((thread.clone(), deps.check(None, "read review answer", deps.board.review_answer(thread))?))
    };
    asked.map(answer).collect()
}

/// Reads the open stop requests of the agents among `terminals`.
fn load_stop_requests(deps: &DaemonDeps<'_>, terminals: &[TerminalInfo]) -> Result<Vec<StopRequest>> {
    let mut requests = deps.check(None, "read stop requests", deps.ledger.stop_requests())?;
    requests.retain(|request| request.is_open() && terminals.iter().any(|t| request.is_for(t)));
    Ok(requests)
}

/// Reads the news from the board each agent among `terminals` has not heard, by its board name.
fn load_letters(deps: &DaemonDeps<'_>, terminals: &[TerminalInfo]) -> Result<BTreeMap<String, Vec<Letter>>> {
    let mut unheard = BTreeMap::new();
    for name in terminals.iter().filter_map(board_name) {
        let mut letters = deps.check(None, "read board news", deps.board.letters_to(name))?;
        if !letters.is_empty() {
            let heard = heard_letters(deps, name)?;
            letters.retain(|letter| !heard.contains(&letter.id));
        }
        for letter in &mut letters {
            letter.addressees.insert(name.to_owned());
        }
        if !letters.is_empty() {
            unheard.insert(name.to_owned(), letters);
        }
    }
    Ok(unheard)
}

/// Reads the ids of the letters whose hearing is recorded under `addressee`.
fn heard_letters(deps: &DaemonDeps<'_>, addressee: &str) -> Result<BTreeSet<String>> {
    let heard = deps.ledger.applied_effects(EffectKind::BoardMail, addressee);
    Ok(deps.check(None, "read heard board news", heard)?.into_iter().map(|effect| effect.event).collect())
}

/// The operator's mentions that no agent has heard, and the notices already posted about them.
#[derive(Default)]
struct MentionLedger {
    mentions: Vec<Mention>,
    notices: BTreeSet<EffectKey>,
}

impl MentionLedger {
    /// Reads the mentions, and drops each name that an agent has heard or that reaches no agent the daemon runs.
    fn load(deps: &DaemonDeps<'_>, snapshot: &WorldSnapshot) -> Result<Self> {
        let mut unheard = Self::default();
        let mut heard = HeardLetters::default();
        for mut mention in deps.check(None, "read mentions", deps.board.mentions())? {
            for name in mem::take(&mut mention.names) {
                let subjects = subjects_of(snapshot, &mention, &name);
                if subjects.is_empty() || heard.contains_any(deps, &subjects, &mention.letter.id)? {
                    continue;
                }
                unheard.load_notices(deps, &subjects, &mention.letter.id)?;
                mention.names.insert(name);
            }
            if !mention.names.is_empty() {
                unheard.mentions.push(mention);
            }
        }
        Ok(unheard)
    }

    fn load_notices(&mut self, deps: &DaemonDeps<'_>, subjects: &[String], letter: &str) -> Result<()> {
        for key in subjects.iter().map(|subject| mention_notice_key(subject, letter)) {
            if deps.check(None, "read mention notices", deps.ledger.is_effect_applied(&key))? {
                self.notices.insert(key);
            }
        }
        Ok(())
    }
}

/// The ids of the letters heard under each ledger subject, read once for each subject.
#[derive(Default)]
struct HeardLetters(BTreeMap<String, BTreeSet<String>>);

impl HeardLetters {
    fn contains_any(&mut self, deps: &DaemonDeps<'_>, subjects: &[String], letter: &str) -> Result<bool> {
        for subject in subjects {
            if !self.0.contains_key(subject) {
                self.0.insert(subject.clone(), heard_letters(deps, subject)?);
            }
            if self.0.get(subject).is_some_and(|heard| heard.contains(letter)) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Reads the fingerprint stored for each issue of every project.
fn load_fingerprints(
    deps: &DaemonDeps<'_>,
    snapshot: &WorldSnapshot,
) -> Result<BTreeMap<(RepoId, IssueId), Fingerprint>> {
    let mut fingerprints = BTreeMap::new();
    for project in &snapshot.projects {
        let stored = deps.ledger.fingerprints(&project.repo, project.tracker);
        for (issue, fingerprint) in deps.check(Some(&project.repo), "read fingerprints", stored)? {
            fingerprints.insert((project.repo.clone(), issue), fingerprint);
        }
    }
    Ok(fingerprints)
}

/// Reads the fingerprint stored for each pull request of every project.
fn load_pull_request_fingerprints(
    deps: &DaemonDeps<'_>,
    snapshot: &WorldSnapshot,
) -> Result<BTreeMap<(RepoId, u64), Fingerprint>> {
    let mut fingerprints = BTreeMap::new();
    for ProjectWorld { repo, .. } in &snapshot.projects {
        let stored = deps.ledger.pull_request_fingerprints(repo);
        for (number, fingerprint) in deps.check(Some(repo), "read pull request fingerprints", stored)? {
            fingerprints.insert((repo.clone(), number), fingerprint);
        }
    }
    Ok(fingerprints)
}

/// Returns the keys of the observed comments that an earlier pass already handed over or skipped.
fn handled_comments(deps: &DaemonDeps<'_>, snapshot: &WorldSnapshot) -> Result<BTreeSet<EffectKey>> {
    let mut handled = BTreeSet::new();
    for project in &snapshot.projects {
        for comment in project.comments.as_ref().into_iter().flatten() {
            let key = comment_key(&project.repo, comment);
            if deps.check(Some(&project.repo), "read applied effects", deps.ledger.is_effect_applied(&key))? {
                handled.insert(key);
            }
        }
    }
    Ok(handled)
}

/// What the ledger holds on each open pull request the projects list.
#[derive(Default)]
struct PullRequestLedger {
    ci_repair_attempts: BTreeMap<(RepoId, u64, String), u32>,
    sent_back_heads: BTreeMap<(RepoId, u64), BTreeSet<String>>,
    changes: PullRequestChanges,
    taken_send_backs: BTreeSet<u64>,
    conflict_repair_attempts: BTreeMap<(RepoId, u64, String), u64>,
    failed_judgements: BTreeMap<(RepoId, u64, String), FailedJudgement>,
    returns: BTreeMap<(RepoId, u64), u64>,
    pending_branch_updates: BTreeMap<RepoId, Vec<BranchUpdate>>,
    handed_over_verdicts: BTreeMap<(RepoId, u64, String), StatusVerdict>,
    reapproval_heads: BTreeSet<(RepoId, u64, String)>,
}

impl PullRequestLedger {
    fn load(deps: &DaemonDeps<'_>, snapshot: &WorldSnapshot) -> Result<Self> {
        let changes = deps.check(None, "read changes of pull requests", deps.ledger.pull_request_changes())?;
        let mut ledger = Self { taken_send_backs: taken_send_backs(deps, &changes)?, changes, ..Self::default() };
        for project in &snapshot.projects {
            let Some(open_prs) = project.open_prs.as_ref() else {
                continue;
            };
            for pr in open_prs {
                ledger.record(deps, project, pr)?;
            }
            let pending = unheard_branch_updates(deps, &project.repo, open_prs)?;
            if !pending.is_empty() {
                ledger.pending_branch_updates.insert(project.repo.clone(), pending);
            }
        }
        Ok(ledger)
    }

    /// Records the repair attempts, last failed judgement, returns, last handed-over verdict, and re-approval notices of
    /// `pr`'s head.
    fn record(&mut self, deps: &DaemonDeps<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Result<()> {
        let repo = &project.repo;
        let head = (repo.clone(), pr.number, pr.head_sha.clone());
        if matches!(pr.ci, HeadCi::Failed(_))
            || project.uncleared_lints(pr).is_some_and(|status| is_lint_failure(&status.verdict))
        {
            let attempts = deps.ledger.ci_repair_attempts(repo, pr.number, &pr.head_sha);
            self.ci_repair_attempts.insert(head.clone(), deps.check(Some(repo), "read CI repair attempts", attempts)?);
        }
        if pr.review_triage.as_ref().is_some_and(is_sent_back) {
            let taken = deps.ledger.applied_effects(EffectKind::SendBack, &pr_subject(repo, pr.number));
            let taken = deps.check(Some(repo), "read send-backs", taken)?;
            let heads = taken.into_iter().map(|effect| effect.event).collect();
            self.sent_back_heads.insert((repo.clone(), pr.number), heads);
        }
        if conflicts_with_default_branch(pr, &project.default_branch) {
            let attempts =
                deps.ledger.count_effects(EffectKind::Conflict, &conflict_subject(repo, pr.number, &pr.head_sha));
            let attempts = deps.check(Some(repo), "count conflict hand-overs", attempts)?;
            self.conflict_repair_attempts.insert(head.clone(), attempts);
        }
        if project.review_runs == ReviewRuns::Daemon {
            let key = failed_judgement_key(repo, pr.number, &pr.head_sha);
            let failed = deps.check(Some(repo), "read judgements", deps.ledger.applied_effect(&key))?;
            let failed = failed.map(|effect| FailedJudgement { failed_at: effect.applied_at, reason: effect.detail });
            self.failed_judgements.extend(failed.map(|failure| (head.clone(), failure)));
        }
        let returns = deps.ledger.count_effects(EffectKind::Return, &pr_subject(repo, pr.number));
        self.returns.insert((repo.clone(), pr.number), deps.check(Some(repo), "count return effects", returns)?);
        let verdict = deps.ledger.handed_over_verdict(repo, pr.number, &pr.head_sha);
        if let Some(verdict) = deps.check(Some(repo), "read handed-over verdict", verdict)? {
            self.handed_over_verdicts.insert(head.clone(), verdict);
        }
        let notices = deps.ledger.applied_effects(EffectKind::ReapprovalNotice, &pr_subject(repo, pr.number));
        let notices = deps.check(Some(repo), "read reapproval notices", notices)?;
        if notices.iter().any(|notice| reapproval_new_head(&notice.event) == Some(pr.head_sha.as_str())) {
            self.reapproval_heads.insert(head);
        }
        Ok(())
    }
}

/// Returns the IDs of the operator's send-backs among `changes` that an agent took.
fn taken_send_backs(deps: &DaemonDeps<'_>, changes: &PullRequestChanges) -> Result<BTreeSet<u64>> {
    let mut taken = BTreeSet::new();
    for change in changes.values().filter(|change| change.action == PullRequestAction::SendBack) {
        let ShownPullRequest { repo, number, .. } = &change.pull_request;
        let key = operator_send_back_key(repo, *number, change.id);
        if deps.check(Some(repo), "read the operator's send-backs", deps.ledger.is_effect_applied(&key))? {
            taken.insert(change.id);
        }
    }
    Ok(taken)
}

/// What the ledger holds on the issues the projects list: claim episodes, launches without a claim, and where specs stand.
struct IssueLedger {
    claim_episodes: BTreeMap<(RepoId, IssueId), u64>,
    unclaimed_launches: BTreeSet<(RepoId, IssueId)>,
    spec_stage: SpecStage,
}

impl IssueLedger {
    fn load(deps: &DaemonDeps<'_>, snapshot: &WorldSnapshot, specs_on_board: &[SpecOnBoard]) -> Result<Self> {
        let mut claim_episodes = BTreeMap::new();
        let mut unclaimed_launches = BTreeSet::new();
        let mut spec_stage = SpecStage::default();
        for project in &snapshot.projects {
            let Some(issues) = project.issues.as_ref() else {
                continue;
            };
            for issue in issues.iter().filter(|issue| {
                project.tracker.queue_stages().contains(&issue.stage)
                    || issue.stage == Stage::InProgress
                    || specs_on_board.iter().any(|spec| spec.is_about(&project.repo, &issue.issue_id))
            }) {
                let count =
                    deps.ledger.count_effects(EffectKind::Claim, &issue_subject(&project.repo, &issue.issue_id));
                let count = deps.check(Some(&project.repo), "count claim effects", count)?;
                let launch = episode_key(EffectKind::Launch, &project.repo, &issue.issue_id, count);
                let launched = deps.ledger.is_effect_applied(&launch);
                let key = (project.repo.clone(), issue.issue_id.clone());
                if deps.check(Some(&project.repo), "read applied effects", launched)? {
                    unclaimed_launches.insert(key.clone());
                }
                claim_episodes.insert(key, count);
            }
            if project.spec_enabled {
                for issue in issues.iter().filter(|issue| issue.stage.is_claimed()) {
                    spec_stage.record(deps, &project.repo, &issue.issue_id)?;
                }
            }
        }
        Ok(Self { claim_episodes, unclaimed_launches, spec_stage })
    }
}

/// Where the specs of claimed issues stand, in the projects that run the spec stage.
#[derive(Default)]
struct SpecStage {
    unspecced: BTreeMap<(RepoId, IssueId), u64>,
    awaiting_handover: BTreeMap<(RepoId, IssueId), SubmittedSpec>,
}

impl SpecStage {
    /// Records where `issue_id`'s spec stands in its latest claim episode.
    fn record(&mut self, deps: &DaemonDeps<'_>, repo: &RepoId, issue_id: &IssueId) -> Result<()> {
        match spec_progress(deps, repo, issue_id)? {
            SpecProgress::Unspecced(episode) => {
                self.unspecced.insert((repo.clone(), issue_id.clone()), episode);
            }
            SpecProgress::AwaitingHandover(spec) => {
                self.awaiting_handover.insert((repo.clone(), issue_id.clone()), spec);
            }
            SpecProgress::HandedOver | SpecProgress::Unclaimed => {}
        }
        Ok(())
    }
}

/// Returns the latest branch update of each open pull request in `repo` whose agent has yet to hear of it.
fn unheard_branch_updates(
    deps: &DaemonDeps<'_>,
    repo: &RepoId,
    open_prs: &[OpenPullRequest],
) -> Result<Vec<BranchUpdate>> {
    let updates = deps.check(Some(repo), "read branch updates", deps.ledger.latest_branch_updates(repo))?;
    let mut unheard = Vec::new();
    for update in updates.into_iter().filter(|update| open_prs.iter().any(|pr| pr.number == update.pr_number)) {
        let heard = deps.ledger.is_effect_applied(&notice_key(repo, update.pr_number, &update.old_head_sha));
        if !deps.check(Some(repo), "read applied effects", heard)? {
            unheard.push(update);
        }
    }
    Ok(unheard)
}

/// Returns the branches of clean managed worktrees without a pull request whose issue an agent closed as already
/// solved and that hold no commits beyond the default branch.
fn resolved_branches(snapshot: &WorldSnapshot, deps: &DaemonDeps<'_>) -> BTreeSet<(RepoId, String)> {
    let mut branches = BTreeSet::new();
    for project in &snapshot.projects {
        let default_ref = format!("origin/{}", project.default_branch);
        let removable = project
            .worktrees
            .as_ref()
            .into_iter()
            .flatten()
            .filter(|state| !state.dirty && state.pull_request == PullRequestBranchState::None);
        for state in removable {
            // Keep the worktree when either read fails: removal force-deletes the branch, and cleanup can wait a pass.
            let resolved = resolved_without_commits(deps, &project.repo, project.tracker, state, &default_ref);
            if matches!(resolved, Ok(true)) {
                branches.insert((project.repo.clone(), state.worktree.branch.clone()));
            }
        }
    }
    branches
}

fn resolved_without_commits(
    deps: &DaemonDeps<'_>,
    repo: &RepoId,
    tracker: TrackerKind,
    state: &WorktreeState,
    default_ref: &str,
) -> Result<bool> {
    if !resolved_in_current_episode(deps, repo, tracker, &state.worktree.branch)? {
        return Ok(false);
    }
    let ahead = deps.worktrees.has_commits_beyond(&state.worktree.path, default_ref);
    Ok(!deps.check(Some(repo), "compare worktree with the default branch", ahead)?)
}

/// Returns whether an agent closed the issue on `branch` as already solved in the issue's current claim episode.
///
/// A reopened issue's next claim reuses the branch name, so a resolution from an earlier episode must not mark the
/// new, still clean worktree for removal.
fn resolved_in_current_episode(
    deps: &DaemonDeps<'_>,
    repo: &RepoId,
    tracker: TrackerKind,
    branch: &str,
) -> Result<bool> {
    let resolution = deps.ledger.resolution_on_branch(repo, branch, tracker);
    let Some(resolution) = deps.check(Some(repo), "read resolutions", resolution)? else {
        return Ok(false);
    };
    let episode = claim_episode(deps.ledger, repo, &resolution.issue);
    Ok(deps.check(Some(repo), "count claim effects", episode)? == Some(resolution.episode))
}

/// Where a claimed issue stands in the spec stage of its current claim episode.
enum SpecProgress {
    Unspecced(u64),
    AwaitingHandover(SubmittedSpec),
    HandedOver,
    Unclaimed,
}

fn spec_progress(deps: &DaemonDeps<'_>, repo: &RepoId, issue_id: &IssueId) -> Result<SpecProgress> {
    let Some(episode) = deps.check(Some(repo), "count claim effects", claim_episode(deps.ledger, repo, issue_id))?
    else {
        return Ok(SpecProgress::Unclaimed);
    };
    let submitted = deps.specs.latest_spec(repo, issue_id, Some(episode));
    let Some(spec) = deps.check(Some(repo), "read spec submissions", submitted)? else {
        return Ok(SpecProgress::Unspecced(episode));
    };
    let handed_over = deps.ledger.is_effect_applied(&handover_key(repo, issue_id, episode));
    Ok(if deps.check(Some(repo), "read applied effects", handed_over)? {
        SpecProgress::HandedOver
    } else {
        SpecProgress::AwaitingHandover(SubmittedSpec {
            episode,
            revision: spec.revision,
            review: deps.check(Some(repo), "read spec review", deps.specs.spec_review(&spec))?,
            delivered: delivered_about_spec(deps, repo, issue_id)?,
        })
    })
}

/// Reads the keys of the review requests and denials agents received about `issue_id`'s specs.
fn delivered_about_spec(deps: &DaemonDeps<'_>, repo: &RepoId, issue_id: &IssueId) -> Result<BTreeSet<EffectKey>> {
    let subject = issue_subject(repo, issue_id);
    let mut delivered = BTreeSet::new();
    for kind in [EffectKind::SpecReviewRequest, EffectKind::SpecReturn] {
        let applied = deps.check(Some(repo), "read spec deliveries", deps.ledger.applied_effects(kind, &subject))?;
        delivered.extend(applied.into_iter().map(|effect| EffectKey {
            kind,
            subject: subject.clone(),
            event: effect.event,
        }));
    }
    Ok(delivered)
}

/// Advances the activity marks the last pass saved to what the agents show now.
fn load_activity(deps: &DaemonDeps<'_>, snapshot: &WorldSnapshot) -> Result<BTreeMap<String, ActivityMark>> {
    let stored = deps.check(None, "load agent activity", deps.runtime_state.load_agent_activity())?;
    let readings =
        deps.check(None, "read agent transcripts and memory pressure", deps.runtime_state.agent_readings())?;
    let advanced = advance_activity(&stored, &snapshot.terminals, &readings, snapshot.now_epoch_secs);
    Ok(advanced.into_iter().map(|mark| (mark.terminal.clone(), mark)).collect())
}

fn load_nudges(deps: &DaemonDeps<'_>, terminals: &[TerminalInfo]) -> Result<BTreeMap<(String, String), u64>> {
    let applied = agent_effects(deps, terminals, EffectKind::Nudge, "read nudges")?;
    Ok(applied.into_iter().map(|(subject, effect)| ((subject, effect.event), effect.applied_at)).collect())
}

fn load_usage_limit_pauses(
    deps: &DaemonDeps<'_>,
    terminals: &[TerminalInfo],
) -> Result<BTreeMap<String, Vec<RecordedPause>>> {
    let mut pauses: BTreeMap<String, Vec<RecordedPause>> = BTreeMap::new();
    for (subject, effect) in agent_effects(deps, terminals, EffectKind::UsageLimit, "read usage-limit pauses")? {
        if let Some(pause) = RecordedPause::parse(&effect.event) {
            pauses.entry(subject).or_default().push(pause);
        }
    }
    Ok(pauses)
}

/// Reads the ended cooldowns of each harness that an agent among `terminals` runs on.
fn load_ended_cooldowns(
    deps: &DaemonDeps<'_>,
    terminals: &[TerminalInfo],
) -> Result<BTreeMap<String, Vec<EndedCooldown>>> {
    let harnesses: BTreeSet<String> =
        terminals.iter().filter_map(LabelledAgent::read).map(|agent| agent.harness).collect();
    harnesses
        .into_iter()
        .map(|harness| {
            let ended = ended_cooldowns(deps, &harness)?;
            Ok((harness, ended))
        })
        .collect()
}

/// Reads the applied effects of `kind` for each labelled agent, paired with the agent's stall subject.
fn agent_effects(
    deps: &DaemonDeps<'_>,
    terminals: &[TerminalInfo],
    kind: EffectKind,
    call: &'static str,
) -> Result<Vec<(String, AppliedEffect)>> {
    let mut effects = Vec::new();
    for agent in terminals.iter().filter_map(LabelledAgent::read) {
        let subject = agent.stall_subject();
        let applied = deps.check(Some(&agent.repo), call, deps.ledger.applied_effects(kind, &subject))?;
        effects.extend(applied.into_iter().map(|effect| (subject.clone(), effect)));
    }
    Ok(effects)
}

/// Saves the activity marks of the agent terminals still open after a pass. An agent waiting for an answer, or asked to
/// stop, is marked as of now, so its stall window starts when it hears the answer or is told to continue.
pub(super) fn commit_activity(deps: &DaemonDeps<'_>, view: &WorldView<'_>) -> Result<()> {
    let mut open = Vec::new();
    for terminal in view.active_terminals() {
        if let Some(mark) = view.ledger.activity.get(&terminal.address) {
            let waits = view.is_waiting(terminal);
            let since = if waits { view.snapshot.now_epoch_secs } else { mark.since };
            open.push(ActivityMark { since, ..mark.clone() });
        }
    }
    deps.check(None, "save agent activity", deps.runtime_state.save_agent_activity(&open))
}

/// Persists updated per-project mirror cursors, observed PR states, and watched labels and agent states once a pass
/// finishes cleanly for each repo.
///
/// Projects whose reconcilers failed in this pass or whose PR slices were not freshly read retain their previous
/// cursors so no comment or close event is skipped. One without a closed pull request cursor gets its first. `terminals` are the live terminals once the pass ends, so an agent
/// launched in it is saved as working and its later change is reported.
pub(super) fn commit_mirror_state(
    deps: &DaemonDeps<'_>,
    view: &WorldView<'_>,
    previous: &BTreeMap<RepoId, ProjectMirrorState>,
    skipped_repos: &BTreeSet<RepoId>,
) -> Result<()> {
    let snapshot = view.snapshot;
    for project in &snapshot.projects {
        let prev = previous.get(&project.repo);
        let read = (project.open_prs.as_ref(), project.closed_prs.as_ref());
        let (Some(open_prs), Some(closed_prs), false) = (read.0, read.1, skipped_repos.contains(&project.repo)) else {
            keep_first_closes(deps, snapshot, project, prev)?;
            continue;
        };
        let max_closed_at = closed_prs.iter().map(|pr| pr.closed_at_epoch_secs).max();
        let previous_cursor = prev.and_then(|state| state.closed_prs_cursor);
        let closed_prs_cursor = match (&project.issues, previous_cursor, max_closed_at) {
            // List the closes again once the issues they return can be read.
            (Observed::Failed(_) | Observed::Skipped, cursor, _) => {
                cursor.or_else(|| first_closed_prs_cursor(snapshot, project))
            }
            (Observed::Fresh(_), Some(_), Some(ts)) => Some(ts.saturating_add(1)),
            (Observed::Fresh(_), Some(cursor), None) => Some(cursor.max(snapshot.now_epoch_secs)),
            // The first pass left out closes it did not need, so a cursor at an old one would list them next time.
            (Observed::Fresh(_), None, _) => Some(snapshot.now_epoch_secs),
        };
        let comments_cursor = next_comments_cursor(view, project, prev);
        let observed_prs = observed_prs(open_prs);
        let watched = watched_state(prev.and_then(|s| s.watched.as_ref()), project);
        let state = ProjectMirrorState { comments_cursor, closed_prs_cursor, observed_prs, watched };
        save_project_mirror(deps, &project.repo, &state)?;
    }
    Ok(())
}

/// Persists the observed PR states and watched labels of each project read outside a pass, so the next read reports only
/// later label changes. A project whose open pull requests were not read keeps its observed PR states.
///
/// The comment and closed pull request cursors hold, so the next pass still reads every comment and close since the last
/// one. A project without a closed pull request cursor gets one at the oldest close this read found, since no pass acted
/// on it yet, or else at the time of this read. It gets none when its closed pull requests could not be read.
pub(super) fn commit_observed_state(
    deps: &DaemonDeps<'_>,
    snapshot: &WorldSnapshot,
    previous: &BTreeMap<RepoId, ProjectMirrorState>,
) -> Result<()> {
    for project in &snapshot.projects {
        let prev = previous.get(&project.repo);
        let observed_prs = match project.open_prs.as_ref() {
            Some(open_prs) => observed_prs(open_prs),
            None => prev.map_or_else(Vec::new, |s| s.observed_prs.clone()),
        };
        let state = ProjectMirrorState {
            comments_cursor: prev.and_then(|s| s.comments_cursor),
            closed_prs_cursor: prev
                .and_then(|s| s.closed_prs_cursor)
                .or_else(|| first_closed_prs_cursor(snapshot, project)),
            observed_prs,
            watched: watched_state(prev.and_then(|s| s.watched.as_ref()), project),
        };
        save_project_mirror(deps, &project.repo, &state)?;
    }
    Ok(())
}

/// Saves the first closed pull request cursor of a project that this pass did not finish, so that the next pass lists
/// the same closes again. The ledger records them as closed already, so only the cursor still finds them.
fn keep_first_closes(
    deps: &DaemonDeps<'_>,
    snapshot: &WorldSnapshot,
    project: &ProjectWorld,
    prev: Option<&ProjectMirrorState>,
) -> Result<()> {
    if prev.is_some_and(|state| state.closed_prs_cursor.is_some()) {
        return Ok(());
    }
    let Some(cursor) = first_closed_prs_cursor(snapshot, project) else {
        return Ok(());
    };
    let kept = prev.cloned().unwrap_or_default();
    save_project_mirror(deps, &project.repo, &ProjectMirrorState { closed_prs_cursor: Some(cursor), ..kept })
}

/// Returns the oldest close that a read without a cursor found, or the time of the read when it found none. Returns
/// `None` when the closed pull requests could not be read.
fn first_closed_prs_cursor(snapshot: &WorldSnapshot, project: &ProjectWorld) -> Option<u64> {
    let closed = project.closed_prs.as_ref()?;
    Some(closed.iter().map(|pr| pr.closed_at_epoch_secs).min().unwrap_or(snapshot.now_epoch_secs))
}

fn observed_prs(open_prs: &[OpenPullRequest]) -> Vec<ObservedPr> {
    open_prs.iter().map(|pr| ObservedPr { number: pr.number, head_ref: pr.head_ref.clone() }).collect()
}

fn save_project_mirror(deps: &DaemonDeps<'_>, repo: &RepoId, state: &ProjectMirrorState) -> Result<()> {
    deps.check(Some(repo), "save mirror state", deps.mirrors.save_project_mirror(repo, state))
}

/// Advances the comment cursor to now, but never past a comment still waiting for its agent, such as one whose agent
/// is busy. A cursor past it would drop the comment. A project whose comments were not read keeps its cursor.
fn next_comments_cursor(
    view: &WorldView<'_>,
    project: &ProjectWorld,
    prev: Option<&ProjectMirrorState>,
) -> Option<u64> {
    let previous = prev.and_then(|state| state.comments_cursor);
    if project.comments.as_ref().is_none() {
        return previous;
    }
    let now = view.snapshot.now_epoch_secs;
    let advanced = previous.map_or(now, |cursor| cursor.max(now));
    Some(view.pending_comment_floor(&project.repo).map_or(advanced, |floor| advanced.min(floor)))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egregore_factory_forge::github::GitHubAdapter;
    use egregore_factory_rules::ports::{PullRequestObservation, StateStore as _};

    use super::super::fakes::Fakes;
    use super::*;

    #[test]
    fn a_project_with_a_closed_pull_request_cursor_does_not_read_the_recorded_pull_requests() {
        // Setup
        let fakes = Fakes::default();
        let repo = RepoId::parse("acme/app").expect("repo");
        let open = PullRequestObservation {
            number: 7,
            issue: None,
            title: "Load the manifest".to_owned(),
            opened_at: None,
            head_sha: "abc".to_owned(),
            ci: "passed".to_owned(),
            ci_run: None,
            review: None,
        };
        fakes.ledger.observe_pull_requests(&repo, &[open], &[], 900).expect("record");
        let github = GitHubAdapter::with_urls(repo.clone(), "http://unused.test", "http://unused.test/graphql", "tok");
        let project = ProjectHandle {
            repo: repo.clone(),
            path: PathBuf::from("/app"),
            config: ProjectConfig::parse("").expect("config"),
            tracker: &github,
            forge: &github,
        };
        let read_after = |closed_prs_cursor| {
            let state = ProjectMirrorState { closed_prs_cursor, ..ProjectMirrorState::default() };
            let previous = BTreeMap::from([(repo.clone(), state)]);
            let projects = std::slice::from_ref(&project);
            let records =
                load_records(projects, &fakes.deps(), ResourceSet::DAEMON_PASS, (&previous, &ChosenIssues::new()))
                    .expect("records");
            records.iter().flat_map(|records| &records.recorded_open_prs).map(|pr| pr.number).collect::<Vec<_>>()
        };

        // Execute
        let [without_cursor, with_cursor] = [None, Some(1_000)].map(read_after);

        // Assert
        assert_eq!(without_cursor, [7]);
        assert_eq!(with_cursor, Vec::<u64>::new());
    }
}
