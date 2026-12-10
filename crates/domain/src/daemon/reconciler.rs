//! Pure policy reconcilers transforming [`WorldView`] into idempotent [`Intent`] values.

use std::collections::{BTreeMap, BTreeSet};

use crate::config::TrackerKind;
use crate::daemon::comment_handover::CommentHandover;
use crate::daemon::conflict_handover::ConflictHandover;
use crate::daemon::effect::{
    Intent, LaunchIntent, MessagePurpose, SpecReviewBypass, SpecReviewRequest, StackOutcome, StackSettlement,
};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::issue_triage::IssueTriage;
use crate::daemon::merge_queue::MergeQueue;
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::stall::StallWatch;
use crate::daemon::world::{
    HARNESS_LABEL, Observed, ProjectWorld, STAGE_LABEL, StackedPullRequest, WorktreeState, WorldView,
};
use crate::daemon::{
    DispatchForecast, DispatchPlan, QueuedIssue, Stage, WaitReason, WaitingIssue, select_ci_repairs,
    select_next_dispatch, waiting_issues,
};
use crate::daemon_log::{CleanupReason, ClosedTerminal};
use crate::fingerprint::Fingerprint;
use crate::ports::{
    AgentStage, BranchPullRequestState, ClosedPullRequest, HeadCi, IssueId, OpenPrCiStatus, OpenPullRequest,
    PullRequestBranchState, RepoId, TerminalInfo,
};
use crate::triage::label_gate::{StageGate, gate_ready_transition};
use crate::triage::review_rules::linked_issue_number;

/// Pure policy component deciding which effects a pass should apply given the current [`WorldView`].
pub trait Reconciler {
    /// Returns the name used in daemon logs when reporting a failure from this reconciler.
    fn name(&self) -> &'static str;

    /// Returns the ordered intents called for by `world`, without mutating state or performing I/O.
    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent>;
}

/// Default daemon reconcilers in execution order, which is also the order free harness slots go in: after verdict
/// handover (run before any reconciler), stall nudges to resting agents come first, then agents with work on an open
/// pull request (stacked pull request messages, branch-update notices, CI repair, conflict handover, comment handover),
/// then spec handovers, then new issues in queue order. Release, cleanup, and stopping stalled agents run first to free
/// labels and slots. The merge queue's merges and branch updates take no slot. Conflict handover follows CI repair, so
/// an agent whose pull request is both red and conflicting hears of CI first and of the conflict on a later pass.
/// Comment handover holds back comments on an issue whose spec awaits handover, so they reach the implementing agent
/// instead of waking the finished spec agent. Issue return precedes dispatch, so an issue it reclaims for a reopened
/// pull request gets no new agent in the same pass. Issue triage runs just before dispatch, on the offered issues
/// dispatch would launch, so dispatch claims those that pass in the same pass.
pub const DEFAULT_RECONCILERS: [&dyn Reconciler; 13] = [
    &ClaimRelease,
    &WorktreeCleanup,
    &StallWatch,
    &StackedPullRequests,
    &IssueReturn,
    &MergeQueue,
    &CiRepair,
    &ConflictHandover,
    &CommentHandover,
    &SpecHandover,
    &StageGuard,
    &IssueTriage,
    &Dispatch,
];

/// Releases factory stage labels from closed issues.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaimRelease;

/// Reconciles finished managed worktrees whose pull requests merged or closed, or whose issue an agent closed as
/// already solved.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorktreeCleanup;

/// Records factory pull requests stacked on another pull request's branch, and settles them once that pull request
/// merges or closes.
#[derive(Debug, Clone, Copy, Default)]
pub struct StackedPullRequests;

/// Returns an issue to its pickup stage when the pull request closing it closes unmerged, reclaims it on reopen, and
/// moves it to review while its pull request is open on a tracker that holds a review stage.
#[derive(Debug, Clone, Copy, Default)]
pub struct IssueReturn;

/// Reconciles open pull requests whose head CI failure has outlived the grace period.
#[derive(Debug, Clone, Copy, Default)]
pub struct CiRepair;

/// Hands each specced issue to a fresh implementing agent once its spec agent has stopped working.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpecHandover;

/// Reverts any open issue moved to `Ready` by an unauthorized actor back to its prior stage.
///
/// Acts only on issues the tracker lists, so the `[tracker]` project and assignee filters bound what it may revert,
/// comment on, or claim.
#[derive(Debug, Clone, Copy, Default)]
pub struct StageGuard;

/// Reconciles red default branches and picked-up issues into agent launches and claims. An issue offered on a tracker
/// that triages at pickup must have passed issue triage in this pass.
#[derive(Debug, Clone, Copy, Default)]
pub struct Dispatch;

impl Reconciler for ClaimRelease {
    fn name(&self) -> &'static str {
        "claim release"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            let Observed::Fresh(closed_issues) = &project.closed_issues else {
                continue;
            };
            for issue in closed_issues {
                intents.push(Intent::release_issue(project.repo.clone(), issue.clone()));
            }
        }
        intents
    }
}

impl Reconciler for WorktreeCleanup {
    fn name(&self) -> &'static str {
        "worktree cleanup"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            let Observed::Fresh(worktrees) = &project.worktrees else {
                continue;
            };
            for state in worktrees {
                if !world.is_worktree_removed(&project.repo, &state.worktree.path)
                    && let Some(intent) = removal_intent(world, &project.repo, state)
                {
                    intents.push(intent);
                }
            }
        }
        intents
    }
}

fn removal_intent(world: &WorldView<'_>, repo: &RepoId, state: &WorktreeState) -> Option<Intent> {
    let reason = cleanup_reason(world, repo, state)?;
    if state.dirty {
        return None;
    }
    let occupying: Vec<_> = world.terminals_in(&state.worktree.path).collect();
    if occupying.iter().any(|t| !t.labels.contains_key(HARNESS_LABEL)) {
        return None;
    }
    let terminals = occupying
        .iter()
        .map(|t| ClosedTerminal {
            address: t.address.clone(),
            sigil: t.name.clone(),
            stage: t.labels.get(STAGE_LABEL).cloned(),
        })
        .collect();
    Some(Intent::remove_worktree(repo.clone(), state.worktree.clone(), reason, terminals))
}

fn cleanup_reason(world: &WorldView<'_>, repo: &RepoId, state: &WorktreeState) -> Option<CleanupReason> {
    match state.pull_request {
        PullRequestBranchState::Merged => Some(CleanupReason::PullRequestMerged),
        PullRequestBranchState::Closed => Some(CleanupReason::PullRequestClosed),
        PullRequestBranchState::None if world.is_branch_resolved(repo, &state.worktree.branch) => {
            Some(CleanupReason::IssueResolved)
        }
        PullRequestBranchState::Open | PullRequestBranchState::None => None,
    }
}

impl Reconciler for StackedPullRequests {
    fn name(&self) -> &'static str {
        "stacked pull requests"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            intents.extend(record_intents(project));
            intents.extend(settle_intents(world, &mut slots, project));
        }
        intents
    }
}

/// Records each factory pull request whose base is the head branch of another open factory pull request, once per
/// base it sits on.
fn record_intents(project: &ProjectWorld) -> Vec<Intent> {
    let factory = project.factory_pull_requests();
    let recorded = project.stacked_prs.as_ref().map_or(&[][..], Vec::as_slice);
    factory
        .iter()
        .filter(|pr| factory.iter().any(|underneath| underneath.head_ref == pr.base_ref))
        .filter(|pr| !recorded.iter().any(|entry| entry.pr_number == pr.number && entry.recorded_base == pr.base_ref))
        .map(|pr| Intent::record_stacked_base(project.repo.clone(), pr.number, pr.base_ref.clone()))
        .collect()
}

fn settle_intents(world: &WorldView<'_>, slots: &mut Slots, project: &ProjectWorld) -> Vec<Intent> {
    let (Some(stacked), Some(open_prs)) = (project.stacked_prs.as_ref(), project.open_prs.as_ref()) else {
        return Vec::new();
    };
    let mut intents = Vec::new();
    for (pr, settlement) in stacked.iter().filter_map(|entry| settlement(&project.repo, open_prs, entry)) {
        let on_recorded_base = pr.base_ref == settlement.recorded_base;
        match &settlement.outcome {
            StackOutcome::Merged { new_base, .. } if on_recorded_base => {
                intents.push(Intent::change_stacked_base(&settlement, new_base));
            }
            StackOutcome::Merged { new_base, .. } if pr.base_ref == *new_base => {}
            StackOutcome::Closed if on_recorded_base => {}
            // The pull request moved on, by hand or one level down a stack, and a later row tracks its new base.
            StackOutcome::Merged { .. } | StackOutcome::Closed => continue,
        }
        intents.extend(hand_over(world, slots, settlement, world.pr_agent(&project.repo, pr)));
    }
    intents
}

/// Returns the open stacked pull request and how the pull request underneath it ended, or `None` while that one is
/// open or the stacked one has closed.
fn settlement<'a>(
    repo: &RepoId,
    open_prs: &'a [OpenPullRequest],
    entry: &StackedPullRequest,
) -> Option<(&'a OpenPullRequest, StackSettlement)> {
    let pr = open_prs.iter().find(|pr| pr.number == entry.pr_number)?;
    let underneath = entry.underneath.as_ref()?;
    let outcome = match &underneath.state {
        BranchPullRequestState::Open => return None,
        BranchPullRequestState::Merged { merge_commit_sha } => {
            StackOutcome::Merged { merge_commit_sha: merge_commit_sha.clone(), new_base: underneath.base_ref.clone() }
        }
        BranchPullRequestState::Closed => StackOutcome::Closed,
    };
    let settlement = StackSettlement {
        repo: repo.clone(),
        pr_number: pr.number,
        head_ref: pr.head_ref.clone(),
        recorded_base: entry.recorded_base.clone(),
        underneath: underneath.number,
        outcome,
    };
    Some((pr, settlement))
}

/// Tells `agent`, the one carrying the pull request's fingerprint, once it has a slot, or settles the hand-over silently
/// when no live agent carries it or the pull request has none. A busy agent, or one whose harness has no slot to give,
/// hears of it on a later pass.
fn hand_over(
    world: &WorldView<'_>,
    slots: &mut Slots,
    settlement: StackSettlement,
    agent: ImplementingAgent<'_>,
) -> Option<Intent> {
    match agent {
        ImplementingAgent::Ready(terminal) => Some(match slots.grant(world, terminal) {
            Ok(()) => Intent::message_stack_settled(settlement, terminal.address.clone()),
            Err(reason) => {
                let repo = settlement.repo.clone();
                let purpose = MessagePurpose::StackSettled(Box::new(settlement));
                Intent::hold_message(repo, &terminal.address, &purpose, &reason)
            }
        }),
        ImplementingAgent::Absent => Some(Intent::conclude_stack_handover(&settlement)),
        // An agent stopped on an error still owns the pull request, so it hears once the maintainer resumes it.
        ImplementingAgent::Busy | ImplementingAgent::Errored(_) => None,
    }
}

impl Reconciler for IssueReturn {
    fn name(&self) -> &'static str {
        "issue return"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            let Observed::Fresh(issues) = &project.issues else {
                continue;
            };
            let mut moved = BTreeSet::new();
            if let Observed::Fresh(closed_prs) = &project.closed_prs {
                intents.extend(return_intents(project, issues, closed_prs, &mut moved));
            }
            if let Observed::Fresh(open_prs) = &project.open_prs {
                intents.extend(reclaim_intents(world, project, issues, open_prs, &mut moved));
                if project.tracker.holds(Stage::InReview) {
                    intents.extend(review_intents(&project.repo, issues, open_prs, &moved));
                }
            }
        }
        intents
    }
}

/// Returns the issues of pull requests closed unmerged, skipping an issue that a merged pull request in the same batch
/// closes, because claim release takes care of it once it closes.
fn return_intents(
    project: &ProjectWorld,
    issues: &[QueuedIssue],
    closed_prs: &[ClosedPullRequest],
    moved: &mut BTreeSet<IssueId>,
) -> Vec<Intent> {
    let merging: BTreeSet<&IssueId> = closed_prs
        .iter()
        .filter(|pr| pr.merged)
        .filter_map(|pr| linked_issue(issues, &pr.body, &pr.head_ref))
        .map(|issue| &issue.issue_id)
        .collect();
    let mut intents = Vec::new();
    for pr in closed_prs.iter().filter(|pr| !pr.merged) {
        let Some(issue) = linked_issue(issues, &pr.body, &pr.head_ref) else {
            continue;
        };
        if merging.contains(&issue.issue_id) || !issue.stage.is_claimed() || !moved.insert(issue.issue_id.clone()) {
            continue;
        }
        let to = return_stage(issue, project.tracker);
        intents.push(Intent::return_issue(project.repo.clone(), issue.issue_id.clone(), pr, to));
    }
    intents
}

/// Returns the stage a returned issue goes to: its tracker's pickup stage, unless a GitLab issue also carries a human
/// stage label, which then holds it.
fn return_stage(issue: &QueuedIssue, tracker: TrackerKind) -> Stage {
    if tracker.triages_at_pickup() {
        return tracker.pickup_stage();
    }
    let carries =
        |stage: Stage| stage.label().is_some_and(|label| issue.labels.iter().any(|name| name == label.name()));
    [Stage::UnderSpecified, Stage::Triage].into_iter().find(|stage| carries(*stage)).unwrap_or(tracker.pickup_stage())
}

/// Reclaims the unclaimed issues of reopened pull requests whose earlier close returned the issue.
fn reclaim_intents(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    issues: &[QueuedIssue],
    open_prs: &[OpenPullRequest],
    moved: &mut BTreeSet<IssueId>,
) -> Vec<Intent> {
    let repo = &project.repo;
    let mut intents = Vec::new();
    for pr in open_prs {
        let returns = world.returns_of(repo, pr.number);
        if returns == 0 {
            continue;
        }
        let Some(issue) = linked_issue(issues, &pr.body, &pr.head_ref) else {
            continue;
        };
        if issue.stage != project.tracker.pickup_stage()
            || world.is_issue_claimed(repo, &issue.issue_id)
            || !moved.insert(issue.issue_id.clone())
        {
            continue;
        }
        intents.push(Intent::reclaim_issue(repo.clone(), issue.issue_id.clone(), pr.number, returns));
    }
    intents
}

/// Moves each in-progress issue whose pull request is open to review, unless this pass already moved it. A reclaimed
/// issue therefore reaches review on the next pass.
fn review_intents(
    repo: &RepoId,
    issues: &[QueuedIssue],
    open_prs: &[OpenPullRequest],
    moved: &BTreeSet<IssueId>,
) -> Vec<Intent> {
    let mut reviewed = BTreeSet::new();
    open_prs
        .iter()
        .filter_map(|pr| Some((pr.number, linked_issue(issues, &pr.body, &pr.head_ref)?)))
        .filter(|(_, issue)| {
            issue.stage == Stage::InProgress
                && !moved.contains(&issue.issue_id)
                && reviewed.insert(issue.issue_id.clone())
        })
        .map(|(pr_number, issue)| Intent::review_issue(repo.clone(), issue.issue_id.clone(), pr_number))
        .collect()
}

/// Finds the open issue a pull request closes. Linear issues never match, because Linear's own workflow states already
/// move them when a pull request closes.
fn linked_issue<'i>(issues: &'i [QueuedIssue], body: &str, head_ref: &str) -> Option<&'i QueuedIssue> {
    let number = linked_issue_number(body, head_ref)?;
    issues.iter().find(|issue| matches!(issue.issue_id, IssueId::GitHub(n) | IssueId::GitLab(n) if n == number))
}

impl Reconciler for CiRepair {
    fn name(&self) -> &'static str {
        "CI repair"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let failed = failed_prs(world);
        let repairs = select_ci_repairs(
            &failed,
            &world.busy_branches(),
            world.config.ci_repair_delay_minutes,
            world.config.max_ci_repair_attempts,
            world.snapshot.now_epoch_secs,
        );
        let mut ready_messages = Vec::new();
        let mut cold_launches = Vec::new();
        let mut intents = Vec::new();
        for candidate in repairs {
            match world.fingerprinted_agent(&candidate.fingerprint) {
                ImplementingAgent::Ready(terminal) => ready_messages.push((candidate, terminal)),
                ImplementingAgent::Absent => cold_launches.push(candidate),
                ImplementingAgent::Errored(terminal) => {
                    let work = MessagePurpose::CiRepair(Box::new(candidate.clone())).describe();
                    let reason = WaitReason::AgentErrored { terminal: terminal.address.clone() };
                    intents.push(Intent::launch_waiting(candidate.repo, work, reason));
                }
                ImplementingAgent::Busy => {}
            }
        }

        let mut slots = Slots::from_world(world);
        let mut messaged_terminals = BTreeSet::new();
        let mut claimed_branches = BTreeSet::new();

        for (candidate, terminal) in ready_messages {
            if !messaged_terminals.insert(terminal.address.as_str())
                || !claimed_branches.insert((candidate.repo.clone(), candidate.head_ref.clone()))
            {
                continue;
            }
            intents.push(match slots.grant(world, terminal) {
                Ok(()) => Intent::message_ci_repair(candidate, terminal.address.clone()),
                Err(reason) => {
                    let repo = candidate.repo.clone();
                    let purpose = MessagePurpose::CiRepair(Box::new(candidate));
                    Intent::hold_message(repo, &terminal.address, &purpose, &reason)
                }
            });
        }

        for candidate in cold_launches {
            if !claimed_branches.insert((candidate.repo.clone(), candidate.head_ref.clone())) {
                continue;
            }
            let checkout = match world.launch_checkout(&candidate.repo, &candidate.fingerprint, &candidate.head_ref) {
                Ok(checkout) => checkout.map(|c| c.path.clone()),
                Err(reason) => {
                    let work = MessagePurpose::CiRepair(Box::new(candidate.clone())).describe();
                    intents.push(Intent::launch_waiting(candidate.repo, work, reason));
                    continue;
                }
            };
            let entry = match slots.take(world, Role::Implementation, &candidate.repo) {
                Ok(entry) => entry,
                Err(reason) => {
                    let work = MessagePurpose::CiRepair(Box::new(candidate.clone())).describe();
                    intents.push(Intent::launch_waiting(candidate.repo, work, reason));
                    continue;
                }
            };
            intents.push(Intent::repair_ci(candidate, checkout, entry));
        }
        intents
    }
}

fn failed_prs(world: &WorldView<'_>) -> Vec<(RepoId, OpenPrCiStatus, u32)> {
    let mut failed = Vec::new();
    for project in &world.snapshot.projects {
        let (Some(open_prs), Some(_checkouts)) = (project.open_prs.as_ref(), project.checkouts.as_ref()) else {
            continue;
        };
        for pr in open_prs {
            let (HeadCi::Failed(failure), Some(fingerprint)) = (&pr.ci, world.pr_fingerprint(&project.repo, pr)) else {
                continue;
            };
            let attempts = world.ci_repair_attempts(&project.repo, pr.number, &pr.head_sha);
            let status = OpenPrCiStatus {
                pr_number: pr.number,
                title: pr.title.clone(),
                head_sha: pr.head_sha.clone(),
                head_ref: pr.head_ref.clone(),
                workflow_name: failure.workflow_name.clone(),
                run_url: failure.run_url.clone(),
                failed_at_epoch_secs: failure.failed_at_epoch_secs,
                has_newer_run: failure.has_newer_run,
                fingerprint: fingerprint.clone(),
            };
            failed.push((project.repo.clone(), status, attempts));
        }
    }
    failed
}

impl Reconciler for SpecHandover {
    fn name(&self) -> &'static str {
        "spec handover"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        let mut intents = Vec::new();
        let claimed = world.snapshot.projects.iter().filter_map(|project| project.issues.as_ref()).flatten();
        for issue in claimed.filter(|issue| issue.stage.is_claimed()) {
            let Some(episode) = world.awaiting_handover(&issue.repo, &issue.issue_id) else {
                continue;
            };
            let spec_agents: Vec<&TerminalInfo> =
                world.agents_on(&issue.repo, &issue.issue_id, AgentStage::Spec).collect();
            if spec_agents.iter().any(|t| world.is_terminal_busy(t)) {
                continue;
            }
            let work = || format!("spec hand-over for {}", issue.issue_id);
            let fingerprint = match handover_fingerprint(world, issue, &spec_agents) {
                Ok(fingerprint) => fingerprint,
                Err(reason) => {
                    intents.push(Intent::launch_waiting(issue.repo.clone(), work(), reason));
                    continue;
                }
            };
            let bypass = match (&world.config.demiurge, world.is_spec_reviewed(&issue.repo, &issue.issue_id, episode)) {
                (Some(demiurge_cfg), false) => match world.active_demiurge() {
                    Some(demiurge) => match world.spec_review_requested_at(&issue.repo, &issue.issue_id, episode) {
                        None => {
                            intents.push(Intent::request_spec_review(
                                SpecReviewRequest {
                                    repo: issue.repo.clone(),
                                    issue_id: issue.issue_id.clone(),
                                    title: issue.title.clone(),
                                    episode,
                                },
                                demiurge.address.clone(),
                            ));
                            continue;
                        }
                        Some(requested_at) => {
                            let wait_secs = demiurge_cfg.spec_review_minutes.saturating_mul(60);
                            if world.snapshot.now_epoch_secs.saturating_sub(requested_at) < wait_secs {
                                continue;
                            }
                            Some(SpecReviewBypass::TimedOut { minutes: demiurge_cfg.spec_review_minutes })
                        }
                    },
                    None => Some(SpecReviewBypass::NoDemiurge),
                },
                _ => None,
            };
            let entry = match slots.take(world, Role::Implementation, &issue.repo) {
                Ok(entry) => entry,
                Err(reason) => {
                    intents.push(Intent::launch_waiting(issue.repo.clone(), work(), reason));
                    continue;
                }
            };
            let plan = DispatchPlan { issue: issue.clone(), entry, fingerprint: fingerprint.clone() };
            let addresses = spec_agents.iter().map(|t| t.address.clone()).collect();
            intents.push(Intent::hand_over_spec_with_bypass(plan, addresses, episode, bypass));
        }
        intents
    }
}

/// Returns the fingerprint the implementing agent for `issue` takes over from `spec_agents`.
///
/// # Errors
///
/// Returns why the hand-over waits: the issue was claimed before fingerprints existed, or a live agent other than the
/// spec agents the hand-over closes carries its fingerprint.
fn handover_fingerprint<'a>(
    world: &WorldView<'a>,
    issue: &QueuedIssue,
    spec_agents: &[&TerminalInfo],
) -> Result<&'a Fingerprint, WaitReason> {
    let fingerprint = world.issue_fingerprint(&issue.repo, &issue.issue_id).ok_or(WaitReason::NoFingerprint)?;
    let closing = |terminal: &TerminalInfo| spec_agents.iter().any(|spec| spec.address == terminal.address);
    match world.live_agents_with(fingerprint).find(|terminal| !closing(terminal)) {
        Some(other) => Err(WaitReason::FingerprintLive { terminal: other.address.clone() }),
        None => Ok(fingerprint),
    }
}

impl Reconciler for StageGuard {
    fn name(&self) -> &'static str {
        "stage guard"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            let Observed::Fresh(issues) = &project.issues else {
                continue;
            };
            for issue in issues.iter().filter(|issue| issue.stage == Stage::Ready) {
                if world.is_issue_reverted(&project.repo, &issue.issue_id) {
                    continue;
                }
                let Some(actor) = issue.stage_actor.as_deref() else {
                    continue;
                };
                if let StageGate::Revert { target, note } =
                    gate_ready_transition(Some(actor), &project.maintainer, issue.previous_stage)
                {
                    intents.push(Intent::revert_ready_stage(
                        project.repo.clone(),
                        issue.issue_id.clone(),
                        actor.to_owned(),
                        target,
                        note,
                    ));
                }
            }
        }
        intents
    }
}

impl Reconciler for Dispatch {
    fn name(&self) -> &'static str {
        "dispatch"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut intents: Vec<Intent> = world
            .snapshot
            .projects
            .iter()
            .filter_map(|project| {
                let failed_run_url = project.default_branch_failure.as_ref()?.as_ref()?;
                Some(Intent::record_pause(project.repo.clone(), failed_run_url.clone()))
            })
            .collect();

        let triaged = |project: &ProjectWorld, issue: &QueuedIssue| {
            !project.tracker.triages_at_pickup() || world.passed_triage(&project.repo, &issue.issue_id)
        };
        for plan in forecast(world, triaged).dispatched {
            let repo = plan.issue.repo.clone();
            let issue_id = plan.issue.issue_id.clone();
            let episode = world.claim_episode(&repo, &issue_id);
            let launch = match plan.entry.role {
                Role::Spec => LaunchIntent::Spec(plan),
                Role::Implementation | Role::Demiurge => LaunchIntent::Implement(plan),
            };
            intents.push(Intent::launch_issue(repo.clone(), &issue_id, launch, episode));
            intents.push(Intent::claim_issue(repo, issue_id, episode));
        }
        intents
    }
}

/// Computes the pickup queue forecast split into launches planned now and waiting issues with reasons. Offered issues
/// that issue triage has yet to judge count as candidates.
#[must_use]
pub fn forecast_dispatch(world: &WorldView<'_>) -> DispatchForecast {
    forecast(world, |_, _| true)
}

/// Returns whether `issue` in `project` may take a slot: at the stage its tracker picks issues up at, not marked ready
/// by an untrusted actor, and neither reverted, sent back by issue triage, nor claimed earlier in this pass.
#[must_use]
fn is_pickup_candidate(world: &WorldView<'_>, project: &ProjectWorld, issue: &QueuedIssue) -> bool {
    issue.stage == project.tracker.pickup_stage()
        && issue.untrusted_ready_marker(&project.maintainer).is_none()
        && !world.is_issue_reverted(&project.repo, &issue.issue_id)
        && !world.was_sent_back(&project.repo, &issue.issue_id)
        && !project.left_judged_in_place(issue)
        && !world.is_issue_claimed(&issue.repo, &issue.issue_id)
}

/// Computes the forecast over the pickup candidates that `admit` lets through.
fn forecast(world: &WorldView<'_>, admit: impl Fn(&ProjectWorld, &QueuedIssue) -> bool) -> DispatchForecast {
    let green_repos: BTreeSet<RepoId> = world
        .snapshot
        .projects
        .iter()
        .filter(|project| project.is_default_branch_green())
        .map(|project| project.repo.clone())
        .collect();
    let mut queued: Vec<QueuedIssue> = world
        .snapshot
        .projects
        .iter()
        .filter_map(|project| {
            let issues = project.issues.as_ref()?;
            let admit = &admit;
            Some(issues.iter().filter(move |issue| is_pickup_candidate(world, project, issue) && admit(project, issue)))
        })
        .flatten()
        .cloned()
        .collect();

    let spec_repos: BTreeSet<RepoId> = world
        .snapshot
        .projects
        .iter()
        .filter(|project| world.is_spec_enabled(&project.repo))
        .map(|project| project.repo.clone())
        .collect();
    let mut fingerprints = BTreeMap::new();
    let mut carried = Vec::new();
    queued.retain(|issue| match dispatch_fingerprint(world, issue) {
        Ok(fingerprint) => {
            fingerprints.insert((issue.repo.clone(), issue.issue_id.clone()), fingerprint);
            true
        }
        Err(reason) => {
            carried.push(WaitingIssue { issue: issue.clone(), reason });
            false
        }
    });
    let fingerprint = |issue: &QueuedIssue| {
        fingerprints
            .get(&(issue.repo.clone(), issue.issue_id.clone()))
            .cloned()
            .unwrap_or_else(|| Fingerprint::mint(&issue.repo, &issue.issue_id, &issue.title))
    };
    let hour = world.snapshot.current_hour;
    let mut slots = Slots::from_world(world);
    let mut dispatched = Vec::new();
    while let Some(plan) =
        select_next_dispatch(world.config, &slots, &green_repos, &spec_repos, &queued, hour, fingerprint)
    {
        slots.occupy(&plan.entry, &plan.issue.repo);
        queued.retain(|q| !(q.repo == plan.issue.repo && q.issue_id == plan.issue.issue_id));
        dispatched.push(plan);
    }
    let mut waiting = waiting_issues(world.config, &slots, &green_repos, &spec_repos, &queued, hour);
    waiting.extend(carried);
    DispatchForecast { dispatched, waiting }
}

/// Returns the fingerprint an agent for `issue` launches with: the one the ledger stores, else the one the issue's
/// worktree carries after the ledger lost it, else a new one.
///
/// # Errors
///
/// Returns why the issue waits: a live agent already carries its fingerprint, or its worktree carries other work's.
fn dispatch_fingerprint(world: &WorldView<'_>, issue: &QueuedIssue) -> Result<Fingerprint, WaitReason> {
    let branch = issue.branch();
    let worktree = world
        .active_checkouts(&issue.repo)
        .unwrap_or_default()
        .into_iter()
        .find(|checkout| checkout.branch == branch && checkout.fingerprint.is_some());
    let carried = worktree.and_then(|checkout| checkout.fingerprint.as_ref());
    let fingerprint = match (world.issue_fingerprint(&issue.repo, &issue.issue_id), worktree, carried) {
        (Some(stored), Some(worktree), Some(carried)) if carried != stored => {
            return Err(WaitReason::WorktreeCarriesOther { path: worktree.path.clone(), fingerprint: carried.clone() });
        }
        (Some(stored), _, _) => stored.clone(),
        (None, _, Some(carried)) => carried.clone(),
        (None, _, None) => Fingerprint::mint(&issue.repo, &issue.issue_id, &issue.title),
    };
    let live = world.live_agents_with(&fingerprint).next().map(|terminal| terminal.address.clone());
    live.map_or(Ok(fingerprint), |terminal| Err(WaitReason::FingerprintLive { terminal }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use crate::config::{AutoMergeMode, TrackerKind, TriageOnFail};
    use crate::daemon::effect::{Effect, EffectKey, Intent, LaunchIntent, MessagePurpose, PullRequestEvent, StageMove};
    use crate::daemon::issue_triage::IssueTriage;
    use crate::daemon::roles::Role;
    use crate::daemon::world::{
        FINGERPRINT_LABEL, HARNESS_LABEL, ISSUE_LABEL, LedgerSnapshot, Observed, PassOverlay, ProjectWorld, REPO_LABEL,
        STAGE_LABEL, SourceFailure, StackedPullRequest, WorktreeState, WorldDiff, WorldSnapshot, WorldView,
    };
    use crate::daemon::{DaemonConfig, QueuedIssue, Stage, WaitReason};
    use crate::daemon_log::{CleanupReason, ClosedTerminal};
    use crate::labels::{EgregoreLabel, Priority};
    use crate::ports::Mergeability;
    use crate::ports::{
        BranchPullRequest, BranchPullRequestState, Checkout, CiFailure, ClosedIssue, ClosedPullRequest, HeadCi,
        HeldMessage, IssueId, ManagedWorktree, OpenPullRequest, PullRequestBranchState, RepoId, TerminalActivity,
        TerminalInfo,
    };

    use super::{
        CiRepair, ClaimRelease, DEFAULT_RECONCILERS, Dispatch, IssueReturn, Reconciler, SpecHandover,
        StackedPullRequests, StageGuard, WorktreeCleanup, forecast_dispatch,
    };
    use crate::daemon::slots::{HoldReason, SkippedEntry, WaitingOn, waiting_on};
    use crate::daemon::world::testing::fingerprint_factory_work;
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
ci_repair_delay_minutes = 10
max_ci_repair_attempts = 2

[[harnesses]]
name = "claude"
daytime_slots = 1
nighttime_slots = 1
default_model = "sonnet"
default_effort = "high"

[[harnesses]]
name = "antigravity"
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
            worktree: ManagedWorktree {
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
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                failed_runs: Observed::Skipped,
                repo: green.clone(),
                maintainer: green.owner.clone(),
                spec_enabled: false,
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
                worktrees: Observed::Fresh(vec![
                    worktree_state("merged", PullRequestBranchState::Merged, TreeState::Clean),
                    worktree_state("dirty", PullRequestBranchState::Closed, TreeState::Dirty),
                    worktree_state("open", PullRequestBranchState::Open, TreeState::Clean),
                    worktree_state("human", PullRequestBranchState::Closed, TreeState::Clean),
                ]),
                comments: Observed::Fresh(Vec::new()),
                checkouts: Observed::Fresh(Vec::new()),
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
                worktree: ManagedWorktree {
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
            priority: Priority::P1,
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
            head_ref: head_ref.to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            merged: false,
            closed_at_epoch_secs: 900,
            body: body.to_owned(),
        }
    }

    fn reopened(number: u64, body: &str) -> OpenPullRequest {
        OpenPullRequest { ci: HeadCi::Passed, body: body.to_owned(), ..failed_pr(number, "feature") }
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
            let snapshot = WorldSnapshot {
                projects: vec![project],
                terminals: Vec::new(),
                current_hour: 14,
                now_epoch_secs: 1_000,
            };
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
    fn issue_return_moves_an_in_progress_issue_back_to_ready_when_its_pull_request_closes_unmerged() {
        let world = ReturnWorld::new(
            vec![labelled_issue(IssueId::GitHub(53), &[EgregoreLabel::InProgress])],
            vec![unmerged_close(74, "Closes #53", "feature")],
            Vec::new(),
        );

        let intents = world.reconcile();

        assert_eq!(intents.len(), 1);
        let key = intents[0].key.as_ref().expect("key");
        assert_eq!(
            (key.kind, key.subject.as_str(), key.event.as_str()),
            ("return", "acme/app pull request 74", "closed at 900")
        );
        assert_eq!(
            intents[0].effect,
            Effect::MoveIssueStage(StageMove {
                issue_id: IssueId::GitHub(53),
                pr_number: 74,
                cause: PullRequestEvent::ClosedUnmerged,
                to: Stage::Ready,
            })
        );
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
                vec![labelled_issue(IssueId::GitHub(53), &[held, EgregoreLabel::InProgress])],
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
        let issue = labelled_issue(IssueId::GitHub(53), &[EgregoreLabel::InProgress]);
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
            vec![labelled_issue(IssueId::GitHub(53), &[EgregoreLabel::Implementation])],
            Vec::new(),
            vec![reopened(74, "Closes #53")],
        )
        .returned_before(74, 1);

        let intents = world.reconcile();

        assert_eq!(intents.len(), 1);
        let key = intents[0].key.as_ref().expect("key");
        assert_eq!(
            (key.kind, key.subject.as_str(), key.event.as_str()),
            ("reopen", "acme/app pull request 74", "after return 1")
        );
        assert_eq!(
            intents[0].effect,
            Effect::MoveIssueStage(StageMove {
                issue_id: IssueId::GitHub(53),
                pr_number: 74,
                cause: PullRequestEvent::Reopened,
                to: Stage::InProgress,
            })
        );
    }

    #[test]
    fn a_reopened_pull_request_reclaims_its_returned_github_issue_from_todo() {
        let world =
            ReturnWorld::new(vec![github_issue(53, Stage::Triage)], Vec::new(), vec![reopened(74, "Closes #53")])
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
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                failed_runs: Observed::Skipped,
                repo: green.clone(),
                maintainer: green.owner.clone(),
                spec_enabled: false,
                triage_on_fail: crate::config::TriageOnFail::default(),
                default_branch: "main".to_owned(),
                forge: crate::config::ForgeKind::GitHub,
                tracker: TrackerKind::GitHub,
                default_branch_failure: Observed::Fresh(None),
                issues: Observed::Fresh(Vec::new()),
                closed_issues: Observed::Fresh(Vec::new()),
                open_prs: Observed::Fresh(Vec::new()),
                closed_prs: Observed::Fresh(Vec::new()),
                worktrees: Observed::Fresh(vec![
                    worktree_state("solved", PullRequestBranchState::None, TreeState::Clean),
                    worktree_state("solved-dirty", PullRequestBranchState::None, TreeState::Dirty),
                    worktree_state("solved-open", PullRequestBranchState::Open, TreeState::Clean),
                    worktree_state("unresolved", PullRequestBranchState::None, TreeState::Clean),
                ]),
                checkouts: Observed::Fresh(Vec::new()),
                comments: Observed::Fresh(Vec::new()),
                stacked_prs: Observed::Skipped,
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
                worktree: ManagedWorktree {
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
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                failed_runs: Observed::Skipped,
                repo: green.clone(),
                maintainer: green.owner.clone(),
                spec_enabled: false,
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
                    number: 12,
                    title: "Fix bug".to_owned(),
                    head_sha: "sha-12".to_owned(),
                    head_ref: "fix/bug".to_owned(),
                    base_ref: "main".to_owned(),
                    labels: Vec::new(),
                    ci: HeadCi::Failed(CiFailure {
                        workflow_name: "CI".to_owned(),
                        run_url: "https://ci.example/12".to_owned(),
                        failed_at_epoch_secs: 100,
                        has_newer_run: false,
                    }),
                    review_triage: None,
                    body: fingerprint("fxbg-aaaaaa").marker(),
                    label_actors: Vec::new(),
                }]),
                closed_prs: Observed::Fresh(Vec::new()),
                worktrees: Observed::Fresh(Vec::new()),
                comments: Observed::Fresh(Vec::new()),
                checkouts: Observed::Fresh(Vec::new()),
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
        overlay.cool_down("claude");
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
        assert_eq!(candidate.fingerprint, fingerprint("fxbg-aaaaaa"));
        assert_eq!(entry.harness, "antigravity");
    }

    #[test]
    fn dispatch_emits_red_branch_pauses_and_episode_keyed_launch_and_claim() {
        let green = repo("acme/green");
        let red = repo("acme/red");
        let snapshot = WorldSnapshot {
            projects: vec![
                ProjectWorld {
                    auto_merge: AutoMergeMode::Off,
                    merge_state: Observed::Skipped,
                    failed_runs: Observed::Skipped,
                    repo: red.clone(),
                    maintainer: red.owner.clone(),
                    spec_enabled: false,
                    triage_on_fail: crate::config::TriageOnFail::default(),
                    default_branch: "main".to_owned(),
                    stacked_prs: Observed::Skipped,
                    forge: crate::config::ForgeKind::GitHub,
                    tracker: TrackerKind::GitLab,
                    default_branch_failure: Observed::Fresh(Some("https://ci.example/red".to_owned())),
                    issues: Observed::Fresh(vec![QueuedIssue {
                        repo: red.clone(),
                        issue_id: IssueId::GitHub(1),
                        stage: Stage::Ready,
                        title: "Ignored on red".to_owned(),
                        priority: Priority::P0,
                        issue_type: None,
                        labels: Vec::new(),
                        created_at: "2026-12-07T00:00:00Z".to_owned(),
                        branch_hint: None,
                        open_blockers: Vec::new(),
                        stage_actor: None,
                        previous_stage: None,
                        label_actors: Vec::new(),
                    }]),
                    closed_issues: Observed::Fresh(Vec::new()),
                    open_prs: Observed::Fresh(Vec::new()),
                    closed_prs: Observed::Fresh(Vec::new()),
                    worktrees: Observed::Fresh(Vec::new()),
                    comments: Observed::Fresh(Vec::new()),
                    checkouts: Observed::Fresh(Vec::new()),
                },
                ProjectWorld {
                    auto_merge: AutoMergeMode::Off,
                    merge_state: Observed::Skipped,
                    failed_runs: Observed::Skipped,
                    repo: green.clone(),
                    maintainer: green.owner.clone(),
                    spec_enabled: false,
                    triage_on_fail: crate::config::TriageOnFail::default(),
                    default_branch: "main".to_owned(),
                    stacked_prs: Observed::Skipped,
                    forge: crate::config::ForgeKind::GitHub,
                    tracker: TrackerKind::GitLab,
                    default_branch_failure: Observed::Fresh(None),
                    issues: Observed::Fresh(vec![QueuedIssue {
                        repo: green.clone(),
                        issue_id: IssueId::GitHub(8),
                        stage: Stage::Ready,
                        title: "Ship mirror".to_owned(),
                        priority: Priority::P1,
                        issue_type: None,
                        labels: Vec::new(),
                        created_at: "2026-12-07T00:00:00Z".to_owned(),
                        branch_hint: None,
                        open_blockers: Vec::new(),
                        stage_actor: None,
                        previous_stage: None,
                        label_actors: Vec::new(),
                    }]),
                    closed_issues: Observed::Fresh(Vec::new()),
                    open_prs: Observed::Fresh(Vec::new()),
                    closed_prs: Observed::Fresh(Vec::new()),
                    worktrees: Observed::Fresh(Vec::new()),
                    comments: Observed::Fresh(Vec::new()),
                    checkouts: Observed::Fresh(Vec::new()),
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
            priority: Priority::P2,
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

    fn specced_project(repo: &RepoId, issues: Vec<QueuedIssue>) -> ProjectWorld {
        ProjectWorld { spec_enabled: true, ..plain_project(repo, issues) }
    }

    fn plain_project(repo: &RepoId, issues: Vec<QueuedIssue>) -> ProjectWorld {
        ProjectWorld {
            auto_merge: AutoMergeMode::Off,
            merge_state: Observed::Skipped,
            failed_runs: Observed::Skipped,
            repo: repo.clone(),
            maintainer: repo.owner.clone(),
            spec_enabled: false,
            triage_on_fail: crate::config::TriageOnFail::default(),
            default_branch: "main".to_owned(),
            stacked_prs: Observed::Skipped,
            forge: crate::config::ForgeKind::GitHub,
            tracker: TrackerKind::GitLab,
            default_branch_failure: Observed::Fresh(None),
            issues: Observed::Fresh(issues),
            closed_issues: Observed::Fresh(Vec::new()),
            open_prs: Observed::Fresh(Vec::new()),
            closed_prs: Observed::Fresh(Vec::new()),
            worktrees: Observed::Fresh(Vec::new()),
            comments: Observed::Fresh(Vec::new()),
            checkouts: Observed::Fresh(Vec::new()),
        }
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
                | LaunchIntent::CiRepair { .. }
                | LaunchIntent::Comments { .. }
                | LaunchIntent::ConflictRepair { .. }) => {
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
        ledger.awaiting_handover.insert((green.clone(), IssueId::GitHub(5)), 3);
        ledger.fingerprints.insert((green.clone(), IssueId::GitHub(5)), issue_fingerprint("#5"));

        let working = world("working");
        let view = WorldView { config: &cfg, snapshot: &working, diff: &diff, ledger: &ledger, overlay: &overlay };
        assert!(SpecHandover.reconcile(&view).is_empty(), "a working spec agent keeps the issue");

        let done = world("done");
        let view = WorldView { config: &cfg, snapshot: &done, diff: &diff, ledger: &ledger, overlay: &overlay };
        let intents = SpecHandover.reconcile(&view);

        assert_eq!(intents.len(), 1);
        let key = intents[0].key.as_ref().expect("keyed");
        assert_eq!((key.kind, key.event.as_str()), ("handover", "episode 3"));
        let [LaunchIntent::HandOver { plan, spec_agents, .. }] = launches(&intents)[..] else {
            panic!("expected a handover, got {intents:?}");
        };
        assert_eq!(spec_agents, &["t-spec".to_owned()]);
        assert_eq!((plan.issue.issue_id.clone(), plan.entry.harness.as_str()), (IssueId::GitHub(5), "claude"));
        assert_eq!(
            plan.fingerprint,
            issue_fingerprint("#5"),
            "the implementing agent shares the spec agent's fingerprint"
        );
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
        ledger.awaiting_handover.insert((green.clone(), IssueId::GitHub(5)), 1);
        let reasons = |snapshot: &WorldSnapshot, ledger: &LedgerSnapshot| -> Vec<WaitReason> {
            let view = WorldView { config: &cfg, snapshot, diff: &diff, ledger, overlay: &overlay };
            SpecHandover
                .reconcile(&view)
                .into_iter()
                .map(|intent| {
                    let Effect::LaunchWaiting { reason, .. } = intent.effect else {
                        panic!("expected a wait, got {intent:?}");
                    };
                    reason
                })
                .collect()
        };

        let unfingerprinted = snapshot(vec![spec_agent.clone()]);
        assert_eq!(reasons(&unfingerprinted, &ledger), [WaitReason::NoFingerprint]);

        ledger.fingerprints.insert((green.clone(), IssueId::GitHub(5)), issue_fingerprint("#5"));
        let beside_another = snapshot(vec![spec_agent, other]);
        assert_eq!(reasons(&beside_another, &ledger), [WaitReason::FingerprintLive { terminal: "t-other".to_owned() }]);
    }

    #[test]
    fn a_handover_closes_only_its_own_issues_spec_agent_and_skips_issues_without_a_submitted_spec() {
        let green = repo("acme/green");
        let snapshot = WorldSnapshot {
            projects: vec![specced_project(
                &green,
                vec![issue_at(&green, 5, Stage::InProgress), issue_at(&green, 6, Stage::InProgress)],
            )],
            terminals: vec![
                agent_on("t-5", &green, "#5", "spec", "idle"),
                agent_on("t-6", &green, "#6", "spec", "done"),
            ],
            current_hour: 14,
            now_epoch_secs: 1_000,
        };
        let cfg = base_config();
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let mut ledger = LedgerSnapshot::default();
        ledger.awaiting_handover.insert((green.clone(), IssueId::GitHub(5)), 0);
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
                    auto_merge: AutoMergeMode::Off,
                    merge_state: Observed::Skipped,
                    failed_runs: Observed::Skipped,
                    repo: red.clone(),
                    maintainer: red.owner.clone(),
                    spec_enabled: false,
                    triage_on_fail: crate::config::TriageOnFail::default(),
                    default_branch: "main".to_owned(),
                    stacked_prs: Observed::Skipped,
                    forge: crate::config::ForgeKind::GitHub,
                    tracker: TrackerKind::GitLab,
                    default_branch_failure: Observed::Fresh(Some("https://ci.example/red".to_owned())),
                    issues: Observed::Fresh(vec![QueuedIssue {
                        repo: red,
                        issue_id: IssueId::GitHub(1),
                        stage: Stage::Ready,
                        title: "Blocked by red".to_owned(),
                        priority: Priority::P0,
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
                    open_prs: Observed::Fresh(Vec::new()),
                    closed_prs: Observed::Fresh(Vec::new()),
                    worktrees: Observed::Fresh(Vec::new()),
                    comments: Observed::Fresh(Vec::new()),
                    checkouts: Observed::Fresh(Vec::new()),
                },
                ProjectWorld {
                    auto_merge: AutoMergeMode::Off,
                    merge_state: Observed::Skipped,
                    failed_runs: Observed::Skipped,
                    repo: green.clone(),
                    maintainer: green.owner.clone(),
                    spec_enabled: false,
                    triage_on_fail: crate::config::TriageOnFail::default(),
                    default_branch: "main".to_owned(),
                    stacked_prs: Observed::Skipped,
                    forge: crate::config::ForgeKind::GitHub,
                    tracker: TrackerKind::GitLab,
                    default_branch_failure: Observed::Fresh(None),
                    issues: Observed::Fresh(vec![QueuedIssue {
                        repo: green.clone(),
                        issue_id: IssueId::GitHub(9),
                        stage: Stage::Ready,
                        title: "Blocked issue".to_owned(),
                        priority: Priority::P1,
                        issue_type: None,
                        labels: Vec::new(),
                        created_at: "2026-12-07T00:00:00Z".to_owned(),
                        branch_hint: None,
                        open_blockers: vec!["#2".to_owned()],
                        stage_actor: None,
                        previous_stage: None,
                        label_actors: Vec::new(),
                    }]),
                    closed_issues: Observed::Fresh(Vec::new()),
                    open_prs: Observed::Fresh(Vec::new()),
                    closed_prs: Observed::Fresh(Vec::new()),
                    worktrees: Observed::Fresh(Vec::new()),
                    comments: Observed::Fresh(Vec::new()),
                    checkouts: Observed::Fresh(Vec::new()),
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
        assert_eq!(forecast.waiting[0].reason, WaitReason::DefaultBranchRed);
        assert_eq!(forecast.waiting[1].reason, WaitReason::OpenBlockers(vec!["#2".to_owned()]));
        assert_eq!(green, forecast.waiting[1].issue.repo);
    }

    fn failed_pr(number: u64, head_ref: &str) -> OpenPullRequest {
        OpenPullRequest {
            mergeable: Mergeability::Unknown,
            unresolved_threads: false,
            number,
            title: format!("PR {number}"),
            head_sha: format!("sha-{number}"),
            head_ref: head_ref.to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Failed(CiFailure {
                workflow_name: "CI".to_owned(),
                run_url: format!("https://ci.example/{number}"),
                failed_at_epoch_secs: 100,
                has_newer_run: false,
            }),
            review_triage: None,
            body: String::new(),
            label_actors: Vec::new(),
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
        let maintainer = repo.owner.clone();
        ProjectWorld {
            auto_merge: AutoMergeMode::Off,
            merge_state: Observed::Skipped,
            failed_runs: Observed::Skipped,
            repo,
            maintainer,
            spec_enabled: false,
            triage_on_fail: crate::config::TriageOnFail::default(),
            default_branch: "main".to_owned(),
            stacked_prs: Observed::Skipped,
            forge: crate::config::ForgeKind::GitHub,
            tracker: TrackerKind::GitHub,
            default_branch_failure: Observed::Fresh(None),
            issues: Observed::Fresh(Vec::new()),
            closed_issues: Observed::Fresh(Vec::new()),
            open_prs: Observed::Fresh(open_prs),
            closed_prs: Observed::Fresh(Vec::new()),
            worktrees: Observed::Fresh(Vec::new()),
            comments: Observed::Fresh(Vec::new()),
            checkouts,
        }
    }

    #[test]
    fn with_zero_slots_a_daemon_agents_ci_repair_is_held_and_a_hand_made_pull_request_gets_no_agent() {
        let green = repo("acme/green");
        let cfg = DaemonConfig::parse(
            "ci_repair_delay_minutes = 10\nmax_ci_repair_attempts = 2\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 0\nnighttime_slots = 0\n",
        )
        .expect("cfg");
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

        assert_eq!(intents.len(), 2, "{intents:?}");
        assert_eq!(
            intents[0].effect,
            Effect::LaunchWaiting {
                work: "CI repair for pull request #3".to_owned(),
                reason: WaitReason::AgentErrored { terminal: "t-err".to_owned() },
            }
        );
        let Effect::LaunchAgent(launch) = &intents[1].effect else {
            panic!("expected a launch, got {:?}", intents[1].effect);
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

        let effects: Vec<&Effect> = intents.iter().map(|intent| &intent.effect).collect();
        let reason =
            WaitReason::CheckedOutElsewhere { branch: "feature/reviewed".to_owned(), path: PathBuf::from("/repo") };
        assert_eq!(effects, [&Effect::LaunchWaiting { work: "CI repair for pull request #5".to_owned(), reason }]);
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
            "ci_repair_delay_minutes = 10\nmax_ci_repair_attempts = 2\n\n\
             [[projects]]\nrepo = \"acme/full\"\npath = \"/full\"\nmax_concurrent = 1\n\n\
             [[projects]]\nrepo = \"acme/open\"\npath = \"/open\"\nmax_concurrent = 1\n\n\
             [[harnesses]]\nname = \"claude\"\ndaytime_slots = 2\nnighttime_slots = 2\ndefault_model = \"sonnet\"\ndefault_effort = \"high\"\n",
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
        assert_eq!(intents.len(), 3);
        assert!(matches!(
            &intents[1].effect,
            Effect::LaunchWaiting { work, reason: WaitReason::ProjectFull { limit: 1 } }
                if work == "CI repair for pull request #10"
        ));
        assert!(matches!(
            &intents[0].effect,
            Effect::MessageAgent { terminal, purpose: MessagePurpose::CiRepair(c), .. }
                if terminal == "t-ready" && c.pr_number == 11
        ));
        assert!(matches!(
            &intents[2].effect,
            Effect::LaunchAgent(launch)
                if matches!(launch.as_ref(), LaunchIntent::CiRepair { candidate, checkout: None, .. } if candidate.pr_number == 20)
        ));
    }

    const STACKED_BRANCH: &str = "egregore/issue-105";
    const STACKED_WORKTREE: &str = "/repo/.agents/worktrees/issue-105";
    const RECORDED_BASE: &str = "egregore/issue-87";

    fn open_pr(number: u64, head_ref: &str, base_ref: &str) -> OpenPullRequest {
        OpenPullRequest {
            mergeable: Mergeability::Unknown,
            unresolved_threads: false,
            number,
            title: format!("PR {number}"),
            head_sha: format!("sha-{number}"),
            head_ref: head_ref.to_owned(),
            base_ref: base_ref.to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Passed,
            review_triage: None,
            body: String::new(),
            label_actors: Vec::new(),
        }
    }

    fn managed(path: &str, branch: &str) -> WorktreeState {
        WorktreeState {
            worktree: ManagedWorktree {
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
        let terminals = agent
            .map(|status| term("t7", STACKED_WORKTREE, status, Some("claude"), Some(&green)))
            .into_iter()
            .collect();
        WorldSnapshot {
            projects: vec![ProjectWorld {
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                failed_runs: Observed::Skipped,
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
            kind: "stack",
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

    fn message_text(intent: &Intent) -> &str {
        let Effect::MessageAgent { terminal, message, purpose: MessagePurpose::StackSettled(_) } = &intent.effect
        else {
            panic!("expected a stack message, got {:?}", intent.effect);
        };
        assert_eq!(terminal, "t7");
        message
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
        let open =
            Some(BranchPullRequest { number: 87, base_ref: "main".to_owned(), state: BranchPullRequestState::Open });

        assert_eq!(settle_stacks(&stacked_world(RECORDED_BASE, open, Some("idle"))), Vec::new());
        assert_eq!(settle_stacks(&stacked_world(RECORDED_BASE, None, Some("idle"))), Vec::new());
    }

    #[test]
    fn only_factory_pull_requests_based_on_another_open_factory_pull_request_are_recorded_as_stacked() {
        let green = repo("acme/green");
        let snapshot = WorldSnapshot {
            projects: vec![ProjectWorld {
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                failed_runs: Observed::Skipped,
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
        let open_80 =
            BranchPullRequest { number: 80, base_ref: "main".to_owned(), state: BranchPullRequestState::Open };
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
            "ci_repair_delay_minutes = 10\nmax_ci_repair_attempts = 2\n\n[[harnesses]]\nname = \"claude\"\n\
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
        assert_eq!(intents[1], Intent::claim_issue(green, IssueId::GitHub(8), 0));
        assert_eq!(waiting_on(&world.view(), &world.snapshot.terminals[0]), Some(WaitingOn::Ci));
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
        let waiting: Vec<(IssueId, WaitReason)> =
            live.waiting.into_iter().map(|waiting| (waiting.issue.issue_id, waiting.reason)).collect();
        assert_eq!(waiting, [(IssueId::GitHub(8), WaitReason::FingerprintLive { terminal: "t8".to_owned() })]);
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
        let reasons: Vec<&WaitReason> = refused.waiting.iter().map(|waiting| &waiting.reason).collect();
        let carries = WaitReason::WorktreeCarriesOther {
            path: PathBuf::from("/repo/.agents/worktrees/issue-8"),
            fingerprint: issue_fingerprint("#8"),
        };
        assert_eq!(reasons, [&carries]);
    }

    #[test]
    fn a_due_ci_repair_takes_the_slot_back_and_the_ready_issue_waits_for_one() {
        let green = repo("acme/green");
        let mut world = SlotWorld::new(
            claude_slots(1),
            slot_project(failed_ci(), vec![issue_at(&green, 8, Stage::Ready)]),
            vec![daemon_agent("t5", WAITING_PATH, "#5", "implement", "idle")],
        );

        let intents = world.run(&CiRepair);
        world.overlay.message_terminal("t5");
        let forecast = forecast_dispatch(&world.view());

        assert!(
            matches!(&intents[..], [Intent { effect: Effect::MessageAgent { terminal, .. }, .. }] if terminal == "t5"),
            "{intents:?}"
        );
        assert!(forecast.dispatched.is_empty(), "{forecast:?}");
        let waiting: Vec<(IssueId, WaitReason)> =
            forecast.waiting.into_iter().map(|waiting| (waiting.issue.issue_id, waiting.reason)).collect();
        let full = HoldReason::HarnessFull { harness: "claude".to_owned(), held: 1, limit: 1 };
        let skipped = vec![SkippedEntry { entry: "claude/sonnet".to_owned(), reason: full }];
        assert_eq!(waiting, [(IssueId::GitHub(8), WaitReason::NoFreeSlot { role: Role::Implementation, skipped })]);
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
            world.ledger.awaiting_handover.insert((green.clone(), IssueId::GitHub(6)), 1);
            world.ledger.fingerprints.insert((green.clone(), IssueId::GitHub(6)), issue_fingerprint("#6"));
            world.pass()
        };

        assert_eq!(pass(1), ["message t5"]);
        assert_eq!(pass(2), ["message t5", "hand over #6"]);
        assert_eq!(pass(3), ["message t5", "hand over #6", "launch #8"]);
    }

    #[test]
    fn a_spec_without_a_fingerprint_waits_before_the_demiurge_is_asked_to_review_it() {
        use crate::demiurge::{DEMIURGE_ROLE_LABEL, DEMIURGE_ROLE_VALUE, DEMIURGE_TERMINAL_NAME};

        let green = repo("acme/green");
        let cfg = DaemonConfig::parse(
            "[demiurge]\nspec_review_minutes = 15\n\n[[harnesses]]\nname = \"claude\"\ndaytime_slots = 1\nnighttime_slots = 1\n",
        )
        .expect("cfg");
        let demiurge = TerminalInfo {
            address: "t-demiurge".to_owned(),
            name: Some(DEMIURGE_TERMINAL_NAME.to_owned()),
            cwd: PathBuf::from("/repo"),
            status_state: "working".to_owned(),
            labels: BTreeMap::from([(DEMIURGE_ROLE_LABEL.to_owned(), DEMIURGE_ROLE_VALUE.to_owned())]),
            activity: TerminalActivity::default(),
        };
        let snapshot = WorldSnapshot {
            projects: vec![specced_project(&green, vec![issue_at(&green, 5, Stage::InProgress)])],
            terminals: vec![agent_on("t-spec", &green, "#5", "spec", "done"), demiurge],
            current_hour: 14,
            now_epoch_secs: 1_000,
        };
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let mut ledger = LedgerSnapshot::default();
        ledger.awaiting_handover.insert((green.clone(), IssueId::GitHub(5)), 2);
        let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

        let intents = SpecHandover.reconcile(&view);

        assert_eq!(
            intents,
            [Intent::launch_waiting(green, "spec hand-over for #5".to_owned(), WaitReason::NoFingerprint)]
        );
    }

    #[test]
    fn spec_handover_gates_on_demiurge_review_and_bypasses_when_absent_or_timed_out() {
        use crate::daemon::effect::SpecReviewBypass;
        use crate::demiurge::{DEMIURGE_ROLE_LABEL, DEMIURGE_ROLE_VALUE, DEMIURGE_TERMINAL_NAME};

        let green = repo("acme/green");
        let cfg = DaemonConfig::parse(
            r#"
[demiurge]
spec_review_minutes = 15

[[harnesses]]
name = "claude"
daytime_slots = 1
nighttime_slots = 1
default_model = "sonnet"
default_effort = "high"
"#,
        )
        .expect("cfg");
        let demiurge = TerminalInfo {
            address: "t-demiurge".to_owned(),
            name: Some(DEMIURGE_TERMINAL_NAME.to_owned()),
            cwd: PathBuf::from("/repo"),
            status_state: "working".to_owned(),
            labels: BTreeMap::from([(DEMIURGE_ROLE_LABEL.to_owned(), DEMIURGE_ROLE_VALUE.to_owned())]),
            activity: TerminalActivity::default(),
        };
        let spec_done = agent_on("t-spec", &green, "#5", "spec", "done");
        let make_snapshot = |terminals, now_epoch_secs| WorldSnapshot {
            projects: vec![specced_project(&green, vec![issue_at(&green, 5, Stage::InProgress)])],
            terminals,
            current_hour: 14,
            now_epoch_secs,
        };
        let diff = WorldDiff::default();
        let overlay = PassOverlay::default();

        // 1. Live demiurge, unreviewed, not yet requested -> requests spec review and waits.
        let mut ledger = LedgerSnapshot::default();
        ledger.awaiting_handover.insert((green.clone(), IssueId::GitHub(5)), 2);
        ledger.fingerprints.insert((green.clone(), IssueId::GitHub(5)), issue_fingerprint("#5"));
        let snap1 = make_snapshot(vec![spec_done.clone(), demiurge.clone()], 1_000);
        let view1 = WorldView { config: &cfg, snapshot: &snap1, diff: &diff, ledger: &ledger, overlay: &overlay };
        let intents1 = SpecHandover.reconcile(&view1);
        assert_eq!(intents1.len(), 1);
        assert!(matches!(intents1[0].effect, Effect::MessageAgent { ref terminal, .. } if terminal == "t-demiurge"));

        // 2. Requested at t=1_000, now=1_600 (< 15 min) -> waits silently.
        ledger.spec_review_requested_at.insert((green.clone(), IssueId::GitHub(5), 2), 1_000);
        let snap2 = make_snapshot(vec![spec_done.clone(), demiurge.clone()], 1_600);
        let view2 = WorldView { config: &cfg, snapshot: &snap2, diff: &diff, ledger: &ledger, overlay: &overlay };
        assert!(SpecHandover.reconcile(&view2).is_empty());

        // 3. Timed out at t=1_900 (15 min elapsed) -> hands over with TimedOut bypass.
        let snap3 = make_snapshot(vec![spec_done.clone(), demiurge.clone()], 1_900);
        let view3 = WorldView { config: &cfg, snapshot: &snap3, diff: &diff, ledger: &ledger, overlay: &overlay };
        let intents3 = SpecHandover.reconcile(&view3);
        let [LaunchIntent::HandOver { bypass, .. }] = launches(&intents3)[..] else {
            panic!("expected handover with timeout bypass: {intents3:?}");
        };
        assert_eq!(*bypass, Some(SpecReviewBypass::TimedOut { minutes: 15 }));

        // 4. Reviewed -> hands over with bypass = None.
        ledger.spec_reviewed.insert((green.clone(), IssueId::GitHub(5), 2));
        let view4 = WorldView { config: &cfg, snapshot: &snap2, diff: &diff, ledger: &ledger, overlay: &overlay };
        let intents4 = SpecHandover.reconcile(&view4);
        let [LaunchIntent::HandOver { bypass, .. }] = launches(&intents4)[..] else {
            panic!("expected reviewed handover: {intents4:?}");
        };
        assert_eq!(*bypass, None);

        // 5. No live demiurge -> hands over immediately with NoDemiurge bypass.
        ledger.spec_reviewed.clear();
        ledger.spec_review_requested_at.clear();
        let snap5 = make_snapshot(vec![spec_done], 1_000);
        let view5 = WorldView { config: &cfg, snapshot: &snap5, diff: &diff, ledger: &ledger, overlay: &overlay };
        let intents5 = SpecHandover.reconcile(&view5);
        let [LaunchIntent::HandOver { bypass, .. }] = launches(&intents5)[..] else {
            panic!("expected handover with no-demiurge bypass: {intents5:?}");
        };
        assert_eq!(*bypass, Some(SpecReviewBypass::NoDemiurge));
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
        ProjectWorld { tracker: TrackerKind::GitHub, ..plain_project(repo, issues) }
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
        let urgent = QueuedIssue { priority: Priority::P0, ..issue_at(&green, 9, Stage::Triage) };
        let world = SlotWorld::new(
            claude_slots(1),
            github_project(&green, vec![issue_at(&green, 8, Stage::Triage), urgent]),
            vec![],
        );

        let intents = world.run(&IssueTriage);

        assert_eq!(triaged(&intents), vec![&IssueId::GitHub(9)]);
    }

    #[test]
    fn an_issue_triage_sent_back_leaves_the_queue_and_frees_its_slot_for_the_next() {
        let green = repo("acme/green");
        let urgent = QueuedIssue { priority: Priority::P0, ..issue_at(&green, 9, Stage::Triage) };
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
    fn a_todo_issue_triage_commented_on_and_left_in_place_is_not_triaged_again_until_its_label_is_lifted() {
        let green = repo("acme/green");
        let judged = QueuedIssue {
            labels: vec![EgregoreLabel::UnderSpecified.name().to_owned()],
            ..issue_at(&green, 8, Stage::Triage)
        };
        let project = |on_fail, issues| ProjectWorld { triage_on_fail: on_fail, ..github_project(&green, issues) };
        let comment_only =
            SlotWorld::new(claude_slots(1), project(TriageOnFail::Comment, vec![judged.clone()]), vec![]);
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
        let mut specced = SlotWorld::new(
            claude_slots(1),
            ProjectWorld { spec_enabled: true, ..github_project(&green, todo()) },
            vec![],
        );
        specced.overlay.pass_triage(&green, &IssueId::GitHub(8));

        let intents = passed.run(&Dispatch);

        assert_eq!(untriaged.run(&Dispatch), Vec::new());
        assert!(matches!(launches(&intents)[..], [LaunchIntent::Implement(_)]), "{intents:?}");
        assert_eq!(intents[1], Intent::claim_issue(green, IssueId::GitHub(8), 0));
        assert!(matches!(launches(&specced.run(&Dispatch))[..], [LaunchIntent::Spec(_)]));
    }
}
