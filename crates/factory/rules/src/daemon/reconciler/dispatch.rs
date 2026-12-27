use std::collections::{BTreeMap, BTreeSet};

use crate::daemon::effect::{Intent, LaunchIntent};
use crate::daemon::roles::Role;
use crate::daemon::slots::Slots;
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::daemon::{
    DispatchForecast, QueuedIssue, Stage, WaitReason, WaitingIssue, select_next_dispatch, waiting_issues,
};
use crate::fingerprint::Fingerprint;
use crate::ports::RepoId;

use super::Reconciler;

/// Reconciles red default branches and picked-up issues into agent launches and claims. An issue offered on a tracker
/// that triages at pickup must have passed issue triage in this pass.
#[derive(Debug, Clone, Copy, Default)]
pub struct Dispatch;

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
            !project.tracker.triages_at_pickup()
                || issue.stage == Stage::Ready
                || world.passed_triage(&project.repo, &issue.issue_id)
        };
        for plan in forecast(world, triaged).dispatched {
            let repo = plan.issue.repo.clone();
            let issue_id = plan.issue.issue_id.clone();
            let episode = world.claim_episode(&repo, &issue_id);
            let launch = match plan.entry.role {
                Role::Spec => LaunchIntent::Spec(plan),
                Role::Implementation | Role::Aeon | Role::Archon(_) => LaunchIntent::Implement(plan),
            };
            intents.push(Intent::launch_issue(repo.clone(), &issue_id, launch, episode));
            intents.push(Intent::claim_issue(repo, issue_id, episode));
        }
        intents.extend(unfinished_claims(world));
        intents
    }
}

/// Claims each issue whose agent is live but whose claim failed after the launch. Dispatch plans no launch for such an
/// issue, because a live agent carries its fingerprint.
fn unfinished_claims(world: &WorldView<'_>) -> Vec<Intent> {
    let mut claims = Vec::new();
    for project in &world.snapshot.projects {
        let issues = project.issues.as_ref().into_iter().flatten();
        for issue in issues.filter(|issue| is_pickup_candidate(world, project, issue)) {
            let work = (issue.repo.clone(), issue.issue_id.clone());
            if world.ledger.unclaimed_launches.contains(&work)
                && matches!(dispatch_fingerprint(world, issue), Err(WaitReason::FingerprintLive { .. }))
            {
                let episode = world.claim_episode(&work.0, &work.1);
                claims.push(Intent::claim_issue(work.0, work.1, episode));
            }
        }
    }
    claims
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
    project.tracker.pickup_stages().contains(&issue.stage)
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
        .filter(|project| project.spec_enabled)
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
