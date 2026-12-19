//! Central typed resource mirrors refreshing project and terminal state concurrently per pass.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::daemon::comment_handover::{comment_key, watched_targets};
use egregore_factory_rules::daemon::conflict_handover::conflicts_with_default_branch;
use egregore_factory_rules::daemon::effect::{
    CLAIM, CONFLICT, RETURN, SPEC_REVIEW_REQUEST, conflict_subject, handover_key, issue_subject, pr_subject,
};
use egregore_factory_rules::daemon::merge_queue::{is_merge_candidate, notice_key};
use egregore_factory_rules::daemon::roles::Role;
use egregore_factory_rules::daemon::stall::{LabelledAgent, NUDGE, advance_activity};
use egregore_factory_rules::daemon::world::{
    LedgerSnapshot, MergeState, Observed, PassOverlay, ProjectWorld, Resource, ResourceSet, SourceFailure,
    StackedPullRequest, WorktreeState, WorldDiff, WorldSnapshot, WorldView, watched_state,
};
use egregore_factory_rules::daemon::{DaemonConfig, QueuedIssue};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ActivityMark, BranchUpdate, Checkout, ClosedPullRequest, CodeForge, ForgeComment, HeadCi, IssueId, MirrorStore,
    ObservedPr, OpenPullRequest, ProjectMirrorState, PullRequestBranchState, RepoId, StackedBase, TerminalInfo,
    WorktreeManager,
};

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
}

impl MirrorStore for InMemoryMirrorStore {
    fn load_project_mirror(&self, repo: &RepoId) -> Result<ProjectMirrorState> {
        let guard = self.by_repo.lock().map_err(|err| Error::Ipc(format!("mirror store lock poisoned: {err}")))?;
        Ok(guard.get(repo).cloned().unwrap_or_default())
    }

    fn save_project_mirror(&self, repo: &RepoId, state: &ProjectMirrorState) -> Result<()> {
        let mut guard = self.by_repo.lock().map_err(|err| Error::Ipc(format!("mirror store lock poisoned: {err}")))?;
        guard.insert(repo.clone(), state.clone());
        Ok(())
    }

    fn open_pull_request_on_branch(&self, repo: &RepoId, branch: &str) -> Result<Option<u64>> {
        let guard = self.by_repo.lock().map_err(|err| Error::Ipc(format!("mirror store lock poisoned: {err}")))?;
        Ok(guard
            .get(repo)
            .and_then(|state| state.observed_prs.iter().filter(|pr| pr.head_ref == branch).map(|pr| pr.number).max()))
    }
}

use super::{DaemonDeps, ProjectHandle};
use crate::claim::claim_episode;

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
    let stacked_bases = load_stacked_bases(projects, deps, resources)?;

    let launcher = deps.launcher;
    let worktrees = deps.worktrees;
    let (terminals_res, project_results) = std::thread::scope(|scope| {
        let term_handle = scope.spawn(move || launcher.list_terminals());
        let project_handles: Vec<_> = projects
            .iter()
            .map(|project| {
                let prior = previous.get(&project.repo);
                let stacked = stacked_bases.get(&project.repo).map_or(&[][..], Vec::as_slice);
                scope.spawn(move || read_project(project, worktrees, prior, stacked, resources))
            })
            .collect();

        let terminals = term_handle
            .join()
            .unwrap_or_else(|_| Err(Error::Io(std::io::Error::other("terminal mirror thread panicked"))));
        let mut results = Vec::with_capacity(project_handles.len());
        for (project, handle) in projects.iter().zip(project_handles) {
            let result = handle.join().unwrap_or_else(|_| {
                let err = Error::Io(std::io::Error::other("project mirror thread panicked"));
                ProjectReadResult {
                    world: ProjectWorld {
                        repo: project.repo.clone(),
                        maintainer: project.config.tracker.effective_maintainer(&project.repo).to_owned(),
                        spec_enabled: project.config.spec.enabled,
                        spec_review_minutes: project.config.spec.review_minutes,
                        ci: project.config.ci,
                        triage_on_fail: project.config.triage.on_fail,
                        auto_merge: project.config.review.auto_merge,
                        default_branch: project.config.default_branch.clone(),
                        forge: project.config.forge.kind,
                        tracker: project.config.tracker.kind,
                        default_branch_failure: Observed::Skipped,
                        issues: Observed::Skipped,
                        closed_issues: Observed::Skipped,
                        open_prs: Observed::Skipped,
                        closed_prs: Observed::Skipped,
                        worktrees: Observed::Skipped,
                        checkouts: Observed::Skipped,
                        stacked_prs: Observed::Skipped,
                        comments: Observed::Skipped,
                        merge_state: Observed::Skipped,
                        failed_runs: Observed::Skipped,
                    },
                    errors: vec![("refresh project mirror", err)],
                }
            });
            results.push(result);
        }
        (terminals, results)
    });

    let terminals = deps.check(None, "list terminals", terminals_res)?;
    let mut world_projects = Vec::with_capacity(project_results.len());
    for result in project_results {
        if !result.errors.is_empty() {
            match policy {
                ReadPolicy::Strict => {
                    if let Some((call, err)) = result.errors.into_iter().next() {
                        return deps.check(Some(&result.world.repo), call, Err(err));
                    }
                }
                ReadPolicy::BestEffort => {
                    for (call, err) in result.errors {
                        let message = err.to_string();
                        deps.log.record(&DaemonEvent::SourceFailed {
                            repo: &result.world.repo,
                            call,
                            error: &message,
                        })?;
                    }
                }
            }
        }
        world_projects.push(result.world);
    }

    let snapshot = WorldSnapshot { projects: world_projects, terminals, current_hour, now_epoch_secs };
    let diff = WorldDiff::compute(&previous, &snapshot);
    let ledger = load_ledger_snapshot(config, &snapshot, deps, now_epoch_secs)?;
    Ok(ObservedPass { snapshot, diff, ledger, previous })
}

/// Reads each project's recorded stacked pull requests before the mirror threads start, since the ledger is not
/// shared into them.
fn load_stacked_bases(
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    resources: ResourceSet,
) -> Result<BTreeMap<RepoId, Vec<StackedBase>>> {
    let mut stacked = BTreeMap::new();
    if !resources.includes(Resource::StackedPrs) {
        return Ok(stacked);
    }
    for project in projects {
        let bases = deps.ledger.stacked_bases(&project.repo);
        stacked.insert(project.repo.clone(), deps.check(Some(&project.repo), "read stacked pull requests", bases)?);
    }
    Ok(stacked)
}

fn read_project(
    project: &ProjectHandle<'_>,
    worktrees: &dyn WorktreeManager,
    previous: Option<&ProjectMirrorState>,
    stacked_bases: &[StackedBase],
    resources: ResourceSet,
) -> ProjectReadResult {
    let mut errors = Vec::new();
    let default_branch_failure = if resources.includes(Resource::BranchCi) {
        record_slice(
            "read default branch CI",
            project.forge.default_branch_failure(&project.config.default_branch),
            &mut errors,
        )
    } else {
        Observed::Skipped
    };

    let issues = if resources.includes(Resource::OpenIssues) {
        record_slice("list open issues", read_issues(project), &mut errors)
    } else {
        Observed::Skipped
    };

    let closed_issues = if resources.includes(Resource::ClosedIssues) {
        record_slice("list closed issues", project.tracker.list_closed_unreleased_issues(), &mut errors)
    } else {
        Observed::Skipped
    };

    let open_prs = if resources.includes(Resource::OpenPrs) {
        record_slice("list open pull requests", project.forge.list_open_pull_requests(), &mut errors)
    } else {
        Observed::Skipped
    };

    let closed_prs = if resources.includes(Resource::ClosedPrs) {
        match previous.and_then(|state| state.closed_prs_cursor) {
            Some(since) => {
                record_slice("list closed pull requests", project.forge.list_closed_pull_requests(since), &mut errors)
            }
            None => Observed::Fresh(Vec::new()),
        }
    } else {
        Observed::Skipped
    };

    let (checkouts, worktrees) = if resources.includes(Resource::Worktrees) {
        let checkouts = record_slice("list checkouts", worktrees.list_checkouts(&project.path), &mut errors);
        let worktrees = match &checkouts {
            Observed::Failed(failure) => Observed::Failed(failure.clone()),
            Observed::Fresh(_) | Observed::Skipped => {
                read_worktrees(project, worktrees, open_prs.as_ref(), closed_prs.as_ref(), &mut errors)
            }
        };
        (checkouts, worktrees)
    } else {
        (Observed::Skipped, Observed::Skipped)
    };

    let stacked_prs = match open_prs.as_ref() {
        Some(open) if resources.includes(Resource::StackedPrs) => {
            Observed::Fresh(read_stacked_prs(project, stacked_bases, open, &mut errors))
        }
        Some(_) | None => Observed::Skipped,
    };
    let comments = if resources.includes(Resource::Comments) {
        read_comments(project, previous, open_prs.as_ref(), checkouts.as_ref(), &mut errors)
    } else {
        Observed::Skipped
    };
    let merge_state = match open_prs.as_ref() {
        Some(open) if resources.includes(Resource::MergeState) => read_merge_state(project, open, &mut errors),
        Some(_) | None => Observed::Skipped,
    };
    let failed_runs = if resources.includes(Resource::FailedRuns) {
        record_slice("list failed triage runs", project.forge.list_failed_triage_runs(), &mut errors)
    } else {
        Observed::Skipped
    };

    ProjectReadResult {
        world: ProjectWorld {
            repo: project.repo.clone(),
            maintainer: project.config.tracker.effective_maintainer(&project.repo).to_owned(),
            spec_enabled: project.config.spec.enabled,
            spec_review_minutes: project.config.spec.review_minutes,
            ci: project.config.ci,
            triage_on_fail: project.config.triage.on_fail,
            auto_merge: project.config.review.auto_merge,
            default_branch: project.config.default_branch.clone(),
            forge: project.config.forge.kind,
            tracker: project.config.tracker.kind,
            default_branch_failure,
            issues,
            closed_issues,
            open_prs,
            closed_prs,
            worktrees,
            checkouts,
            stacked_prs,
            comments,
            merge_state,
            failed_runs,
        },
        errors,
    }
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

fn record_slice<T>(call: &'static str, result: Result<T>, errors: &mut Vec<(&'static str, Error)>) -> Observed<T> {
    match result {
        Ok(value) => Observed::Fresh(value),
        Err(err) => {
            let message = err.to_string();
            errors.push((call, err));
            Observed::Failed(SourceFailure { call, message })
        }
    }
}

fn read_issues(project: &ProjectHandle<'_>) -> Result<Vec<QueuedIssue>> {
    let mut issues = project.tracker.list_open_issues()?;
    // Trackers such as Linear serve multiple repositories per team, so bind each listed issue to this project.
    for issue in &mut issues {
        issue.repo = project.repo.clone();
    }
    Ok(issues)
}

fn read_worktrees(
    project: &ProjectHandle<'_>,
    worktrees: &dyn WorktreeManager,
    open_prs: Option<&Vec<OpenPullRequest>>,
    closed_prs: Option<&Vec<ClosedPullRequest>>,
    errors: &mut Vec<(&'static str, Error)>,
) -> Observed<Vec<WorktreeState>> {
    let managed = match worktrees.list_managed(&project.path) {
        Ok(list) => list,
        Err(err) => {
            let message = err.to_string();
            errors.push(("list worktrees", err));
            return Observed::Failed(SourceFailure { call: "list worktrees", message });
        }
    };

    let mut states = Vec::with_capacity(managed.len());
    for worktree in managed {
        let pull_request = match resolve_branch_pr_state(&worktree.branch, open_prs, closed_prs) {
            Some(state) => state,
            None => match project.forge.pr_state_for_branch(&worktree.branch) {
                Ok(state) => state,
                Err(err) => {
                    let message = err.to_string();
                    errors.push(("read pull request state", err));
                    return Observed::Failed(SourceFailure { call: "read pull request state", message });
                }
            },
        };
        let dirty = match worktrees.is_dirty(&worktree.path) {
            Ok(dirty) => dirty,
            Err(err) => {
                let message = err.to_string();
                errors.push(("check worktree for changes", err));
                return Observed::Failed(SourceFailure { call: "check worktree for changes", message });
            }
        };
        states.push(WorktreeState { worktree, pull_request, dirty });
    }
    Observed::Fresh(states)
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

/// Reads the cooldown of every `(harness, model)` that a `spec` or `implementation` pool entry runs on.
fn cooling_models(
    config: &DaemonConfig,
    deps: &DaemonDeps<'_>,
    now_epoch_secs: u64,
) -> Result<BTreeSet<(String, String)>> {
    let models: BTreeSet<(String, String)> = Role::SLOT_HOLDING
        .into_iter()
        .flat_map(|role| config.role_pool(role))
        .filter(|entry| !entry.model.trim().is_empty())
        .map(|entry| (entry.harness, entry.model))
        .collect();
    let mut cooling = BTreeSet::new();
    for (harness, model) in models {
        let cooldown = deps.runtime_state.is_model_in_cooldown(&harness, &model, now_epoch_secs);
        if deps.check(None, "read model cooldown", cooldown)? {
            cooling.insert((harness, model));
        }
    }
    Ok(cooling)
}

fn load_ledger_snapshot(
    config: &DaemonConfig,
    snapshot: &WorldSnapshot,
    deps: &DaemonDeps<'_>,
    now_epoch_secs: u64,
) -> Result<LedgerSnapshot> {
    let mut cooling_harnesses = BTreeSet::new();
    for pool in &config.harnesses {
        let cooldown = deps.runtime_state.is_harness_in_cooldown(&pool.name, now_epoch_secs);
        if deps.check(None, "read harness cooldown", cooldown)? {
            cooling_harnesses.insert(pool.name.clone());
        }
    }

    let cooling_models = cooling_models(config, deps, now_epoch_secs)?;
    let mut ci_repair_attempts = BTreeMap::new();
    let mut claim_episodes = BTreeMap::new();
    let mut awaiting_handover = BTreeMap::new();
    let mut unspecced = BTreeMap::new();
    let mut handled_comments = BTreeSet::new();
    let mut conflict_repair_attempts = BTreeMap::new();
    let mut pending_branch_updates = BTreeMap::new();
    let mut returns = BTreeMap::new();
    let mut spec_reviewed = BTreeSet::new();
    let mut spec_review_requested_at = BTreeMap::new();
    let mut fingerprints = BTreeMap::new();
    for project in &snapshot.projects {
        let stored = deps.ledger.fingerprints(&project.repo, project.tracker);
        for (issue, fingerprint) in deps.check(Some(&project.repo), "read fingerprints", stored)? {
            fingerprints.insert((project.repo.clone(), issue), fingerprint);
        }
        for comment in project.comments.as_ref().into_iter().flatten() {
            let key = comment_key(&project.repo, comment);
            if deps.check(Some(&project.repo), "read applied effects", deps.ledger.is_effect_applied(&key))? {
                handled_comments.insert(key);
            }
        }
        if let Some(open_prs) = project.open_prs.as_ref() {
            let repo_str = project.repo.to_string();
            for pr in open_prs {
                if matches!(pr.ci, HeadCi::Failed(_)) {
                    let attempts = deps.check(
                        Some(&project.repo),
                        "read CI repair attempts",
                        deps.ledger.ci_repair_attempts(&repo_str, pr.number, &pr.head_sha),
                    )?;
                    ci_repair_attempts.insert((project.repo.clone(), pr.number, pr.head_sha.clone()), attempts);
                }
                if conflicts_with_default_branch(pr, &project.default_branch) {
                    let attempts = deps.check(
                        Some(&project.repo),
                        "count conflict hand-overs",
                        deps.ledger.count_effects(CONFLICT, &conflict_subject(&project.repo, pr.number, &pr.head_sha)),
                    )?;
                    conflict_repair_attempts.insert((project.repo.clone(), pr.number, pr.head_sha.clone()), attempts);
                }
                let count = deps.check(
                    Some(&project.repo),
                    "count return effects",
                    deps.ledger.count_effects(RETURN, &pr_subject(&project.repo, pr.number)),
                )?;
                returns.insert((project.repo.clone(), pr.number), count);
            }
            let pending = unheard_branch_updates(deps, &project.repo, open_prs)?;
            if !pending.is_empty() {
                pending_branch_updates.insert(project.repo.clone(), pending);
            }
        }
        if let Some(issues) = project.issues.as_ref() {
            for issue in issues.iter().filter(|issue| project.tracker.pickup_stages().contains(&issue.stage)) {
                let count = deps.check(
                    Some(&project.repo),
                    "count claim effects",
                    deps.ledger.count_effects(CLAIM, &issue_subject(&project.repo, &issue.issue_id)),
                )?;
                claim_episodes.insert((project.repo.clone(), issue.issue_id.clone()), count);
            }
            if project.spec_enabled {
                for issue in issues.iter().filter(|issue| issue.stage.is_claimed()) {
                    let key = (project.repo.clone(), issue.issue_id.clone());
                    match spec_progress(deps, &project.repo, &issue.issue_id)? {
                        SpecProgress::Unspecced(episode) => {
                            unspecced.insert(key, episode);
                        }
                        SpecProgress::AwaitingHandover(episode) => {
                            awaiting_handover.insert(key.clone(), episode);
                            if deps.check(
                                Some(&project.repo),
                                "read spec review",
                                deps.specs.spec_reviewed(&project.repo, &issue.issue_id, episode),
                            )? {
                                spec_reviewed.insert((project.repo.clone(), issue.issue_id.clone(), episode));
                            }
                            let requested = deps.check(
                                Some(&project.repo),
                                "read spec review request",
                                deps.ledger.applied_effects(
                                    SPEC_REVIEW_REQUEST,
                                    &issue_subject(&project.repo, &issue.issue_id),
                                ),
                            )?;
                            let event_name = format!("episode {episode}");
                            if let Some(effect) = requested.into_iter().find(|e| e.event == event_name) {
                                spec_review_requested_at
                                    .insert((project.repo.clone(), issue.issue_id.clone(), episode), effect.applied_at);
                            }
                        }
                        SpecProgress::HandedOver | SpecProgress::Unclaimed => {}
                    }
                }
            }
        }
    }

    let resolved_branches = resolved_branches(snapshot, deps);
    Ok(LedgerSnapshot {
        cooling_harnesses,
        cooling_models,
        ci_repair_attempts,
        claim_episodes,
        awaiting_handover,
        handled_comments,
        returns,
        resolved_branches,
        conflict_repair_attempts,
        pending_branch_updates,
        unspecced,
        activity: load_activity(deps, snapshot)?,
        nudges: load_nudges(deps, &snapshot.terminals)?,
        spec_reviewed,
        spec_review_requested_at,
        fingerprints,
    })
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
    AwaitingHandover(u64),
    HandedOver,
    Unclaimed,
}

fn spec_progress(deps: &DaemonDeps<'_>, repo: &RepoId, issue_id: &IssueId) -> Result<SpecProgress> {
    let Some(episode) = deps.check(Some(repo), "count claim effects", claim_episode(deps.ledger, repo, issue_id))?
    else {
        return Ok(SpecProgress::Unclaimed);
    };
    let submitted = deps.specs.spec_submitted(repo, issue_id, episode);
    if !deps.check(Some(repo), "read spec submissions", submitted)? {
        return Ok(SpecProgress::Unspecced(episode));
    }
    let handed_over = deps.ledger.is_effect_applied(&handover_key(repo, issue_id, episode));
    Ok(if deps.check(Some(repo), "read applied effects", handed_over)? {
        SpecProgress::HandedOver
    } else {
        SpecProgress::AwaitingHandover(episode)
    })
}

/// Advances the activity marks the last pass saved to what the agent terminals show now.
fn load_activity(deps: &DaemonDeps<'_>, snapshot: &WorldSnapshot) -> Result<BTreeMap<String, ActivityMark>> {
    let stored = deps.check(None, "load agent activity", deps.runtime_state.load_agent_activity())?;
    let advanced = advance_activity(&stored, &snapshot.terminals, snapshot.now_epoch_secs);
    Ok(advanced.into_iter().map(|mark| (mark.terminal.clone(), mark)).collect())
}

fn load_nudges(deps: &DaemonDeps<'_>, terminals: &[TerminalInfo]) -> Result<BTreeMap<(String, String), u64>> {
    let mut nudges = BTreeMap::new();
    for agent in terminals.iter().filter_map(LabelledAgent::read) {
        let subject = agent.stall_subject();
        let applied = deps.check(Some(&agent.repo), "read nudges", deps.ledger.applied_effects(NUDGE, &subject))?;
        for effect in applied {
            nudges.insert((subject.clone(), effect.event), effect.applied_at);
        }
    }
    Ok(nudges)
}

/// Saves the activity marks of the agent terminals still open after a pass.
pub(super) fn commit_activity(deps: &DaemonDeps<'_>, ledger: &LedgerSnapshot, overlay: &PassOverlay) -> Result<()> {
    let open: Vec<ActivityMark> =
        ledger.activity.values().filter(|mark| !overlay.killed_terminals.contains(&mark.terminal)).cloned().collect();
    deps.check(None, "save agent activity", deps.runtime_state.save_agent_activity(&open))
}

/// Persists updated per-project mirror cursors, observed PR states, and watched labels and agent states once a pass
/// finishes cleanly for each repo.
///
/// Projects whose reconcilers failed in this pass or whose PR slices were not freshly read retain their previous
/// cursors so no comment or close event is skipped. `terminals` are the live terminals once the pass ends, so an agent
/// launched in it is saved as working and its later change is reported.
pub(super) fn commit_mirror_state(
    deps: &DaemonDeps<'_>,
    view: &WorldView<'_>,
    previous: &BTreeMap<RepoId, ProjectMirrorState>,
    skipped_repos: &BTreeSet<RepoId>,
) -> Result<()> {
    let snapshot = view.snapshot;
    for project in &snapshot.projects {
        if skipped_repos.contains(&project.repo) {
            continue;
        }
        let (Some(open_prs), Some(closed_prs)) = (project.open_prs.as_ref(), project.closed_prs.as_ref()) else {
            continue;
        };
        let prev = previous.get(&project.repo);
        let max_closed_at = closed_prs.iter().map(|pr| pr.closed_at_epoch_secs).max();
        let closed_prs_cursor = Some(match max_closed_at {
            Some(ts) => ts.saturating_add(1),
            None => prev
                .and_then(|s| s.closed_prs_cursor)
                .map_or(snapshot.now_epoch_secs, |cursor| cursor.max(snapshot.now_epoch_secs)),
        });
        let comments_cursor = next_comments_cursor(view, project, prev);
        let observed_prs = open_prs
            .iter()
            .map(|pr| ObservedPr {
                number: pr.number,
                head_sha: pr.head_sha.clone(),
                head_ref: pr.head_ref.clone(),
                base_ref: pr.base_ref.clone(),
                ci_key: pr.ci.summary_key(),
                review_triage: pr.review_triage.clone(),
            })
            .collect();
        let watched = watched_state(prev.and_then(|s| s.watched.as_ref()), project, view.active_terminals());
        let state = ProjectMirrorState { comments_cursor, closed_prs_cursor, observed_prs, watched };
        deps.check(Some(&project.repo), "save mirror state", deps.mirrors.save_project_mirror(&project.repo, &state))?;
    }
    Ok(())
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
